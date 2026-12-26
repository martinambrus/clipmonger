//! Clipboard-restore paste (seg-08 §4, B-22..B-24): snapshot the
//! pasteboard, write the clip, reactivate the captured app, post Cmd+V via
//! `CGEventPost`, then restore only while the pasteboard is still ours
//! (`changeCount` AND content hash, user copies win).
//!
//! Secure Input and Accessibility refusals after the write leave the clip
//! on the clipboard for Cmd+V (B-29). Other refusals use the guarded restore.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use clipmonger_platform::chord::Chord;
use clipmonger_platform::keys::KeyInjector;
use clipmonger_platform::macos_refusals::{
    ACCESSIBILITY_CLIPBOARD_SUFFIX, SECURE_INPUT_CLIPBOARD, SECURE_INPUT_DENIED,
};
use clipmonger_platform::paste_policy::{guarded_restore_decision, PasteMethod};
use clipmonger_platform::select_back::select_back;
use clipmonger_platform::traits::{ClipboardTransfer as _, PasteEngine};
use clipmonger_platform::types::{Affinity, ClipRef, Error, PasteStrategy, PasteTarget, Result};

use crate::caps::NEEDS_ACCESSIBILITY;
use crate::foreground::{pid_of, FocusedWindow, MacForeground};
use crate::keys::{self, KeyChord, Modifier};
use crate::mime;
use crate::os;
use crate::transfer::{sequence_of, MacTransfer};

/// Dwell holding the clip on the clipboard before the guarded restore.
const DWELL_MS: u64 = 1200;
/// Longest wait for the reactivated target to come to the front.
const ACTIVATE_TIMEOUT_MS: u64 = 600;
/// Poll step while waiting for the target.
const ACTIVATE_POLL_MS: u64 = 25;
/// Pause between activation and the chord (window focus settles).
const CHORD_SETTLE_MS: u64 = 50;
/// Largest clipboard saved for restore.
const SNAPSHOT_MAX: u64 = 64 << 20;
/// UTF-16 units per injected event (`CGEventKeyboardSetUnicodeString`).
const UNICODE_CHUNK: usize = 20;
/// Pause between injected chunks.
const UNICODE_GAP_MS: u64 = 5;
/// Pause after the paste before the pasted text is selected: macOS does not
/// tell when the target has read the pasteboard.
const SELECT_SETTLE_MS: u64 = 200;
/// Gap between Left presses, and after a run of them for the Shift flag to
/// clear before the modifiers are checked again.
const SELECT_KEY_GAP_MS: u64 = 2;
const SELECT_CHUNK_GAP_MS: u64 = 30;

/// Hook invoked around each clipboard write in a paste operation (same
/// shape as the X11 backend): it receives the canonical payload and the
/// actual write, so the daemon can register the self-write first.
pub type ClipboardWriteHook<'a> =
    dyn FnMut(&[(String, Vec<u8>)], &mut dyn FnMut() -> Result<()>) -> Result<()> + 'a;

/// Wait until the user has let go of Shift, Control, Option and Command
/// (a hotkey's own modifiers would otherwise join the synthetic Cmd+V).
///
/// # Errors
///
/// [`Error::Denied`] when a modifier is still held after `timeout`.
pub fn wait_modifiers_released(timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while os::held_modifier_flags() != 0 {
        if Instant::now() >= deadline {
            return Err(Error::Denied("modifier keys stayed held".to_string()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Whether this process may post synthetic input; `prompt` shows the
/// system Accessibility prompt when not yet trusted.
#[must_use]
pub fn accessibility_trusted(prompt: bool) -> bool {
    os::accessibility_trusted(prompt)
}

/// Whether Secure Event Input is on (it swallows synthetic keys).
#[must_use]
pub fn secure_input_enabled() -> bool {
    os::secure_input_enabled()
}

/// Refuse synthetic input that macOS would drop.
fn input_allowed() -> Result<()> {
    if secure_input_enabled() {
        return Err(Error::Denied(SECURE_INPUT_DENIED.to_string()));
    }
    if !accessibility_trusted(false) {
        return Err(Error::Denied(NEEDS_ACCESSIBILITY.to_string()));
    }
    Ok(())
}

/// Post `chord` (modifiers down, key, release in reverse).
fn post_chord(chord: &KeyChord) -> Result<()> {
    keys::press_sequence(chord, os::post_key)
}

/// Macro keys. The window in front gets them, so the caller watches the focus.
#[derive(Debug, Default)]
pub struct MacKeys {
    held: keys::KeyState,
}

impl MacKeys {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyInjector for MacKeys {
    fn check(&mut self, key: &str) -> Result<()> {
        keys::code_of(key)?;
        input_allowed()
    }

    fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
        // A release is always posted: it must not leave a key down because
        // secure input came on in between.
        if down {
            input_allowed()?;
        }
        let (code, flags) = self.held.event(key, down)?;
        os::post_key(code, down, flags)
    }

    fn modifiers_held(&mut self) -> Result<Option<bool>> {
        Ok(Some(os::held_modifier_flags() != 0))
    }
}

/// Cmd+V.
fn paste_chord() -> KeyChord {
    KeyChord {
        mods: vec![Modifier {
            code: keys::KVK_COMMAND,
            flag: keys::FLAG_COMMAND,
        }],
        key: keys::KVK_V,
    }
}

fn method_chord(method: PasteMethod) -> Option<KeyChord> {
    match method {
        PasteMethod::None => None,
        PasteMethod::ShiftInsert => Some(KeyChord {
            mods: vec![Modifier {
                code: keys::KVK_SHIFT,
                flag: keys::FLAG_SHIFT,
            }],
            key: 0x72,
        }),
        PasteMethod::CtrlShiftV => Some(KeyChord {
            mods: vec![
                Modifier {
                    code: keys::KVK_CONTROL,
                    flag: keys::FLAG_CONTROL,
                },
                Modifier {
                    code: keys::KVK_SHIFT,
                    flag: keys::FLAG_SHIFT,
                },
            ],
            key: keys::KVK_V,
        }),
        PasteMethod::CtrlV | PasteMethod::Type => Some(paste_chord()),
    }
}

/// Bytes compared by the guarded restore: the text payload when present,
/// else the first payload.
fn primary_payload(payloads: &[(String, Vec<u8>)]) -> Option<&(String, Vec<u8>)> {
    payloads
        .iter()
        .find(|(m, _)| mime::canonical_kind(m) == Some(mime::Kind::Text))
        .or_else(|| payloads.first())
}

fn content_hash(bytes: &[u8]) -> u64 {
    clipmonger_core::hash::fnv1a64(bytes)
}

/// A program can stay in front while its focused window changes.
fn select_pasted_with(
    count: usize,
    mut ready: impl FnMut(Duration) -> bool,
    mut still: impl FnMut() -> bool,
    press: impl FnMut(usize) -> Result<()>,
) -> usize {
    select_back(count, |wait| ready(wait) && still(), press)
}

/// macOS paste engine (`ClipboardRestore`).
pub struct MacPaste {
    method: PasteMethod,
    transfer: MacTransfer,
    foreground: MacForeground,
    select_back: Option<usize>,
    still: Option<Box<dyn Fn() -> bool + Send>>,
    window: RefCell<Option<(i32, Option<FocusedWindow>)>>,
}

impl MacPaste {
    /// Ask `still` right before writing the clipboard for a paste and again
    /// before pasting and each typing or select-back chunk; on a no, do
    /// nothing further.
    #[must_use]
    pub fn with_still(mut self, still: Box<dyn Fn() -> bool + Send>) -> Self {
        self.still = Some(still);
        self
    }

    fn check_still(&self) -> Result<()> {
        if self.still.as_ref().is_some_and(|still| !still()) {
            return Err(Error::Denied("target changed".to_string()));
        }
        if let Some((pid, window)) = self.window.borrow().as_ref() {
            if MacForeground::focused_pid() != Some(*pid) {
                return Err(Error::Denied("target changed".to_string()));
            }
            if let Some(noted) = window {
                // A busy program may time out while processing our last chunk.
                // Only an answer can establish that its window changed.
                for _ in 0..3 {
                    match MacForeground::focused_window(*pid) {
                        Ok(current) => {
                            if current.as_ref() != Some(noted) {
                                return Err(Error::Denied("target changed".to_string()));
                            }
                            break;
                        }
                        Err(error @ Error::Denied(_)) => return Err(error),
                        Err(_) => input_allowed()?,
                    }
                }
                if MacForeground::focused_pid() != Some(*pid) {
                    return Err(Error::Denied("target changed".to_string()));
                }
            }
        }
        Ok(())
    }

    fn note_window(&self, pid: i32) -> Result<()> {
        input_allowed()?;
        // A newly activated program may be busy before it can name its window.
        // Retry once before falling back to program focus.
        let mut window = None;
        for _ in 0..2 {
            match MacForeground::focused_window(pid) {
                Ok(current) => {
                    window = current;
                    break;
                }
                Err(error @ Error::Denied(_)) => return Err(error),
                Err(_) => input_allowed()?,
            }
        }
        input_allowed()?;
        *self.window.borrow_mut() = Some((pid, window));
        Ok(())
    }

    /// Press Shift+Left this many times after the paste, to select it.
    #[must_use]
    pub fn with_select_back(mut self, count: Option<usize>) -> Self {
        self.select_back = count;
        self
    }

    /// Select the text just typed into `target` ([`Self::type_unicode`]).
    pub fn select_typed(&self, target: &PasteTarget) {
        if let Some(pid) = pid_of(target) {
            self.select_pasted(pid);
        }
    }

    /// Shift+Left while `pid` and the bound window stay focused.
    fn select_pasted(&self, pid: i32) {
        let Some(count) = self.select_back else {
            return;
        };
        std::thread::sleep(Duration::from_millis(SELECT_SETTLE_MS));
        let chord = KeyChord {
            mods: vec![Modifier {
                code: keys::KVK_SHIFT,
                flag: keys::FLAG_SHIFT,
            }],
            key: keys::KVK_LEFT,
        };
        select_pasted_with(
            count,
            |wait| {
                wait_modifiers_released(wait).is_ok() && MacForeground::focused_pid() == Some(pid)
            },
            || self.check_still().is_ok(),
            |presses| {
                input_allowed()?;
                for _ in 0..presses {
                    post_chord(&chord)?;
                    std::thread::sleep(Duration::from_millis(SELECT_KEY_GAP_MS));
                }
                std::thread::sleep(Duration::from_millis(SELECT_CHUNK_GAP_MS));
                Ok(())
            },
        );
    }

    /// Override the standard paste shortcut for this operation.
    #[must_use]
    pub fn with_method(mut self, method: PasteMethod) -> Self {
        self.method = method;
        self
    }

    /// Bind to the pasteboard and workspace.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] off macOS or without a user session.
    pub fn new() -> Result<Self> {
        Ok(Self {
            method: PasteMethod::CtrlV,
            select_back: None,
            still: None,
            window: RefCell::new(None),
            transfer: MacTransfer::new()?,
            foreground: MacForeground::new()?,
        })
    }

    /// Reactivate `pid` and wait until it is frontmost.
    ///
    /// # Errors
    ///
    /// [`Error::Denied`] for activation timeout, missing Accessibility (including
    /// AX refusal), or Secure Input; other AX query errors use program focus.
    pub fn bring_to_front(&self, pid: i32) -> Result<()> {
        if MacForeground::focused_pid() == Some(pid) {
            return self.note_window(pid);
        }
        let _ = self.foreground.activate(pid);
        let deadline = Instant::now() + Duration::from_millis(ACTIVATE_TIMEOUT_MS);
        loop {
            if MacForeground::focused_pid() == Some(pid) {
                std::thread::sleep(Duration::from_millis(CHORD_SETTLE_MS));
                return self.note_window(pid);
            }
            if Instant::now() >= deadline {
                return Err(Error::Denied("target changed".to_string()));
            }
            std::thread::sleep(Duration::from_millis(ACTIVATE_POLL_MS));
        }
    }

    /// Paste stored `payloads` into `target` with a pass-through hook.
    ///
    /// # Errors
    ///
    /// As [`Self::paste_payloads_restoring`].
    pub fn paste_payloads(
        &self,
        target: &PasteTarget,
        clip: &ClipRef,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<()> {
        self.paste_payloads_restoring(target, clip, payloads, true, &mut |_, write| write())
            .map(drop)
    }

    /// Paste with a hook around each clipboard write, including guarded restore.
    ///
    /// # Errors
    ///
    /// As [`Self::paste_payloads_restoring`].
    pub fn paste_payloads_with(
        &self,
        target: &PasteTarget,
        clip: &ClipRef,
        payloads: &[(String, Vec<u8>)],
        write: &mut ClipboardWriteHook<'_>,
    ) -> Result<()> {
        self.paste_payloads_restoring(target, clip, payloads, true, write)
            .map(drop)
    }

    /// Paste `payloads` into `target`; `restore` false leaves the clip on
    /// the clipboard instead of saving and restoring the previous value.
    /// Returns the number ([`sequence_of`]) the restore's own write was
    /// given, when one was made.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] for a dead target, [`Error::Denied`] when the
    /// target cannot be brought back, Secure Input is on or Accessibility
    /// is missing, and write/hook errors. Secure Input and Accessibility refusals
    /// keep the clip for manual paste; other refusals use the guarded restore.
    /// A no from [`Self::with_still`] before the write leaves the clipboard
    /// alone.
    pub fn paste_payloads_restoring(
        &self,
        target: &PasteTarget,
        clip: &ClipRef,
        payloads: &[(String, Vec<u8>)],
        restore: bool,
        write: &mut ClipboardWriteHook<'_>,
    ) -> Result<Option<u32>> {
        let mut restored = None;
        self.paste_payloads_restoring_numbered(
            target,
            clip,
            payloads,
            restore,
            write,
            &mut restored,
        )?;
        Ok(restored)
    }

    /// Paste as [`Self::paste_payloads_restoring`], naming any restore in
    /// `restored` even when the paste fails.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::paste_payloads_restoring`].
    pub fn paste_payloads_restoring_numbered(
        &self,
        target: &PasteTarget,
        clip: &ClipRef,
        payloads: &[(String, Vec<u8>)],
        restore: bool,
        write: &mut ClipboardWriteHook<'_>,
        restored: &mut Option<u32>,
    ) -> Result<()> {
        *restored = None;
        *self.window.borrow_mut() = None;
        let _ = clip;
        if self.method == PasteMethod::None {
            write(payloads, &mut || {
                self.transfer.write_counted(payloads).map(drop)
            })?;
            return Ok(());
        }
        if payloads.is_empty() {
            return Err(Error::Unsupported("nothing to paste".to_string()));
        }
        let pid = pid_of(target)
            .ok_or_else(|| Error::Unavailable("paste target is not a macOS process".into()))?;
        let current = self.foreground.target_for_pid(pid)?;
        if current.app.exe != target.app.exe {
            return Err(Error::Denied(format!(
                "app changed: {} -> {}",
                target.app.exe, current.app.exe
            )));
        }

        // A clipboard too large to save is not restored (the paste goes on).
        let saved = if restore {
            self.transfer
                .snapshot(SNAPSHOT_MAX)
                .ok()
                .filter(|items| !items.is_empty())
        } else {
            None
        };
        let mut written = None;
        self.check_still()?;
        let write_result = write(payloads, &mut || {
            written = Some(self.transfer.write_counted(payloads)?);
            Ok(())
        });
        let Some(written) = written else {
            write_result?;
            return Ok(());
        };
        let primary = primary_payload(payloads);
        let written_hash = primary.map(|(_, bytes)| content_hash(bytes));

        let pasted = write_result.and_then(|()| {
            self.bring_to_front(pid)?;
            input_allowed()?;
            if let Some(chord) = method_chord(self.method) {
                self.check_still()?;
                post_chord(&chord)?;
                self.select_pasted(pid);
            }
            Ok(())
        });

        // The selected clip must remain available for manual paste after either refusal.
        if matches!(&pasted, Err(Error::Denied(reason))
            if reason == SECURE_INPUT_DENIED || reason == NEEDS_ACCESSIBILITY)
        {
            return pasted.map_err(|error| match error {
                Error::Denied(reason) if reason == SECURE_INPUT_DENIED => {
                    Error::Denied(SECURE_INPUT_CLIPBOARD.to_string())
                }
                Error::Denied(reason) if reason == NEEDS_ACCESSIBILITY => Error::Denied(format!(
                    "{NEEDS_ACCESSIBILITY}{ACCESSIBILITY_CLIPBOARD_SUFFIX}"
                )),
                other => other,
            });
        }
        let Some(saved) = saved else {
            return pasted;
        };
        if pasted.is_ok() {
            std::thread::sleep(Duration::from_millis(DWELL_MS));
        }
        let indicator_same = self.transfer.change_count().ok() == Some(written);
        let hash_same = primary.is_some_and(|(mime, _)| {
            self.transfer
                .read(mime, SNAPSHOT_MAX)
                .ok()
                .map(|bytes| content_hash(&bytes))
                == written_hash
        });
        if guarded_restore_decision(indicator_same, hash_same) {
            let canonical = self.transfer.canonical(&saved);
            write(&canonical, &mut || {
                *restored = Some(sequence_of(self.transfer.restore(&saved)?));
                Ok(())
            })?;
        }
        pasted
    }

    /// Type `text` into the frontmost app (`UnicodeInject`), 20 UTF-16
    /// units per event; the clipboard is untouched.
    ///
    /// # Errors
    ///
    /// [`Error::Denied`] for Secure Input, missing Accessibility, or a no
    /// from [`Self::with_still`], a different front program or a window change.
    pub fn type_unicode(&self, text: &str) -> Result<()> {
        input_allowed()?;
        if self.window.borrow().is_none() {
            let pid = MacForeground::focused_pid()
                .ok_or_else(|| Error::Denied("target changed".to_string()))?;
            self.note_window(pid)?;
        }
        for (i, chunk) in crate::text::utf16_chunks(text, UNICODE_CHUNK)
            .iter()
            .enumerate()
        {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(UNICODE_GAP_MS));
            }
            self.check_still()?;
            os::post_unicode(chunk)?;
        }
        Ok(())
    }

    /// Press `chord` (permanent-clip and per-app paste chords).
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for unmapped keys, [`Error::Denied`] for
    /// Secure Input or missing Accessibility.
    pub fn press_chord(&self, chord: &Chord) -> Result<()> {
        let resolved = keys::resolve(chord)?;
        input_allowed()?;
        post_chord(&resolved)
    }
}

impl PasteEngine for MacPaste {
    const AFFINITY: Affinity = Affinity::Worker;

    fn strategy(&self) -> PasteStrategy {
        PasteStrategy::ClipboardRestore
    }

    fn capture_target(&self) -> Result<PasteTarget> {
        self.foreground.capture_target()
    }

    fn paste_to(&self, _target: &PasteTarget, _clip: &ClipRef) -> Result<()> {
        Err(Error::Unsupported(
            "macOS paste needs stored payloads (paste_payloads)".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_back_refuses_another_window_of_the_same_program() {
        let target_pid = 7;
        let focused_pid = 7;
        let sent = select_pasted_with(
            5,
            |_| focused_pid == target_pid,
            || false,
            |_| panic!("the other window must get no Shift+Left"),
        );
        assert_eq!(sent, 0);
    }

    #[test]
    fn select_back_stops_when_window_changes_between_chunks() {
        use clipmonger_platform::select_back::CHUNK;
        use std::cell::Cell;
        let window_kept = Cell::new(true);
        let mut chunks = Vec::new();
        let sent = select_pasted_with(
            2 * CHUNK + 3,
            |_| true,
            || window_kept.get(),
            |n| {
                chunks.push(n);
                window_kept.set(false);
                Ok(())
            },
        );
        assert_eq!(sent, CHUNK);
        assert_eq!(chunks, [CHUNK]);
    }

    #[test]
    fn select_back_with_a_kept_window_selects_every_chunk() {
        use clipmonger_platform::select_back::{CHUNK, FIRST_WAIT, NEXT_WAIT};
        let mut waits = Vec::new();
        let mut chunks = Vec::new();
        let sent = select_pasted_with(
            CHUNK + 3,
            |wait| {
                waits.push(wait);
                true
            },
            || true,
            |n| {
                chunks.push(n);
                Ok(())
            },
        );
        assert_eq!(sent, CHUNK + 3);
        assert_eq!(waits, [FIRST_WAIT, NEXT_WAIT]);
        assert_eq!(chunks, [CHUNK, 3]);
    }

    #[test]
    fn primary_payload_prefers_text() {
        let payloads = vec![
            ("image/png".to_string(), vec![1]),
            (mime::TEXT.to_string(), b"t".to_vec()),
        ];
        assert_eq!(primary_payload(&payloads).unwrap().0, mime::TEXT);
        assert_eq!(primary_payload(&payloads[..1]).unwrap().0, "image/png");
        assert!(primary_payload(&[]).is_none());
    }

    #[test]
    fn paste_chord_is_command_v() {
        let chord = paste_chord();
        assert_eq!(chord.key, 9);
        assert_eq!(chord.flags(), keys::FLAG_COMMAND);
    }

    // Off macOS the stub reports no Accessibility trust.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn macro_keys_without_accessibility_press_nothing() {
        use clipmonger_platform::keys::{send_strokes, KeyStroke};
        let stroke = KeyStroke::from(&clipmonger_platform::chord::parse("a").unwrap());
        let error = send_strokes(&mut MacKeys::new(), &[stroke], || true).unwrap_err();
        assert_eq!(error.sent, 0);
        assert!(matches!(error.error, Error::Denied(_)), "{}", error.error);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unavailable_off_macos() {
        assert!(matches!(MacPaste::new(), Err(Error::Unavailable(_))));
    }
}

#[cfg(test)]
mod method_tests {
    use super::*;
    use clipmonger_platform::paste_policy::PasteMethod;
    #[test]
    fn configured_method_chooses_keys_and_none_sends_nothing() {
        let rules = [clipmonger_core::config::PasteChord {
            app: "com.demo.Console".into(),
            chord: "shift+insert".into(),
        }];
        let method =
            clipmonger_platform::paste_policy::resolve_paste_method(&rules, &["COM.DEMO.CONSOLE"]);
        let chord = method_chord(method).unwrap();
        assert_eq!(chord.key, 0x72);
        assert_eq!(chord.flags(), keys::FLAG_SHIFT);
        assert!(method_chord(PasteMethod::None).is_none());
        assert_eq!(
            method_chord(PasteMethod::CtrlV).unwrap().flags(),
            keys::FLAG_COMMAND
        );
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod ordinary_tests {
    use super::*;
    use crate::stub::session::{self, State};

    fn target() -> PasteTarget {
        PasteTarget {
            app: clipmonger_platform::types::AppId {
                exe: "test.editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: crate::foreground::handle_for(7),
            captured_ms: 0,
        }
    }
    fn paste(paste: &MacPaste) -> Result<Option<u32>> {
        paste.paste_payloads_restoring(
            &target(),
            &ClipRef(uuid::Uuid::nil()),
            &[(mime::TEXT.into(), b"test".to_vec())],
            false,
            &mut |_, write| write(),
        )
    }
    #[test]
    fn fix3_note_window_retries_once_and_keeps_window_checks() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            query_errors_at: vec![1],
            ..State::default()
        });
        let engine = MacPaste::new().unwrap();
        engine.bring_to_front(7).unwrap();
        session::with(|s| {
            assert_eq!(s.window_reads, 2);
            s.window = Some(2);
        });
        assert!(matches!(engine.type_unicode("x"), Err(Error::Denied(_))));
        session::with(|s| assert_eq!(s.unicode_chunks, 0));
    }

    #[test]
    fn fix3_note_window_retry_is_bounded_before_program_only_fallback() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            query_errors_at: vec![1, 2],
            ..State::default()
        });
        let engine = MacPaste::new().unwrap();
        engine.bring_to_front(7).unwrap();
        engine.type_unicode("x").unwrap();
        session::with(|s| {
            assert_eq!(s.window_reads, 2);
            assert_eq!(s.unicode_chunks, 1);
        });
    }

    #[test]
    fn fix3_note_window_query_denied_never_becomes_program_only() {
        for errors in [vec![], vec![1]] {
            let denied_at = errors.len() + 1;
            let _guard = session::start(State {
                front: true,
                window: Some(1),
                query_errors_at: errors,
                query_denied_at: vec![denied_at],
                ..State::default()
            });
            let engine = MacPaste::new().unwrap();
            assert!(matches!(engine.bring_to_front(7),
                Err(Error::Denied(reason)) if reason == NEEDS_ACCESSIBILITY));
            session::with(|s| {
                assert_eq!(s.window_reads, denied_at);
                assert_eq!(s.unicode_chunks + s.paste_presses + s.left_presses, 0);
                assert!(!s.refuse_input);
            });
        }
    }

    #[test]
    fn fix3_chunk_window_query_denied_stops_before_typing() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            query_denied_at: vec![2],
            ..State::default()
        });
        let engine = MacPaste::new().unwrap();
        engine.bring_to_front(7).unwrap();
        assert!(matches!(engine.type_unicode("x"),
            Err(Error::Denied(reason)) if reason == NEEDS_ACCESSIBILITY));
        session::with(|s| {
            assert_eq!(s.window_reads, 2);
            assert_eq!(s.unicode_chunks, 0);
            assert!(!s.refuse_input);
        });
    }

    #[test]
    fn fix2_unanswered_window_query_pastes_and_types_in_a_trusted_session() {
        let _guard = session::start(State {
            front: true,
            query_fails: true,
            ..State::default()
        });
        let engine = MacPaste::new().unwrap();
        paste(&engine).unwrap();
        engine.type_unicode("x").unwrap();
        session::with(|s| {
            assert_eq!(s.paste_presses, 1);
            assert_eq!(s.unicode_chunks, 1);
        });
    }

    #[test]
    fn refusal_typing_never_offers_the_previous_clipboard() {
        let saved = vec![vec![(
            crate::mime::test_names().string,
            b"previous".to_vec(),
        )]];
        let _guard = session::start(State {
            front: true,
            secure_input: true,
            clipboard: saved.clone(),
            ..State::default()
        });
        let error = MacPaste::new()
            .unwrap()
            .type_unicode("selected")
            .unwrap_err();
        assert!(!error.to_string().contains("Cmd+V"));
        session::with(|s| {
            assert_eq!(s.clipboard, saved);
            assert_eq!(s.unicode_chunks, 0);
        });
    }

    #[test]
    fn refusal_clipboard_accessibility_offers_manual_paste() {
        let _guard = session::start(State {
            front: true,
            deny_after_write: true,
            ..State::default()
        });
        let error = paste(&MacPaste::new().unwrap()).unwrap_err();
        assert!(error.to_string().contains("Cmd+V"));
        session::with(|s| {
            assert_eq!(s.clipboard[0][0].1, b"test");
            assert_eq!(s.paste_presses, 0);
        });
    }

    #[test]
    fn fix3_manual_paste_refusals_keep_the_selected_clipboard() {
        for secure in [false, true] {
            let saved = vec![vec![(
                crate::mime::test_names().string,
                b"previous".to_vec(),
            )]];
            let _guard = session::start(State {
                front: true,
                clipboard: saved,
                ..State::default()
            });
            let result = MacPaste::new().unwrap().paste_payloads_restoring(
                &target(),
                &ClipRef(uuid::Uuid::nil()),
                &[(mime::TEXT.into(), b"test".to_vec())],
                true,
                &mut |_, write| {
                    write()?;
                    session::with(|s| {
                        s.secure_input = secure;
                        s.refuse_input = !secure;
                    });
                    Ok(())
                },
            );
            assert!(matches!(&result, Err(Error::Denied(_))));
            if secure {
                assert!(result.unwrap_err().to_string().contains("Cmd+V"));
            }
            session::with(|s| {
                assert_eq!(s.restores, 0);
                assert_eq!(s.clipboard[0][0].1, b"test");
                assert_eq!(s.paste_presses, 0);
            });
        }
    }

    #[test]
    fn fix3_target_refusals_restore_the_previous_clipboard() {
        for reason in ["window", "program", "activation"] {
            let saved = vec![vec![(
                crate::mime::test_names().string,
                b"previous".to_vec(),
            )]];
            let _guard = session::start(State {
                front: reason != "activation",
                refuse_activation: reason == "activation",
                window: Some(1),
                change_on_window_check: reason == "window",
                clipboard: saved.clone(),
                ..State::default()
            });
            let engine = MacPaste::new().unwrap().with_still(Box::new(move || {
                reason != "program" || session::with(|s| s.clipboard_count == 0)
            }));
            let result = engine.paste_payloads_restoring(
                &target(),
                &ClipRef(uuid::Uuid::nil()),
                &[(mime::TEXT.into(), b"test".to_vec())],
                true,
                &mut |_, write| write(),
            );
            assert!(matches!(result, Err(Error::Denied(_))), "{reason}");
            session::with(|s| {
                assert_eq!(s.restores, 1, "{reason}");
                assert_eq!(s.clipboard, saved);
                assert_eq!(s.paste_presses, 0);
            });
        }
    }

    #[test]
    fn unrestored_refusals_do_not_report_an_old_restore_number() {
        for reason in ["secure_input", "accessibility", "newer_copy", "no_snapshot"] {
            let saved = vec![vec![(
                crate::mime::test_names().string,
                b"previous".to_vec(),
            )]];
            let _guard = session::start(State {
                front: true,
                clipboard: saved,
                ..State::default()
            });
            let mut restored = Some(99);
            let result = MacPaste::new().unwrap().paste_payloads_restoring_numbered(
                &target(),
                &ClipRef(uuid::Uuid::nil()),
                &[(mime::TEXT.into(), b"test".to_vec())],
                reason != "no_snapshot",
                &mut |_, write| {
                    write()?;
                    session::with(|s| {
                        s.secure_input = reason == "secure_input";
                        s.refuse_input = reason == "accessibility";
                        if reason == "newer_copy" {
                            s.clipboard_count += 1;
                        }
                    });
                    if matches!(reason, "newer_copy" | "no_snapshot") {
                        Err(Error::Denied("target changed".into()))
                    } else {
                        Ok(())
                    }
                },
                &mut restored,
            );
            assert!(result.is_err(), "{reason}");
            assert_eq!(restored, None, "{reason}");
            session::with(|s| assert_eq!(s.restores, 0, "{reason}"));
        }
    }

    #[test]
    fn failed_pastes_report_the_restores_own_number() {
        for reason in ["window", "program", "activation", "write_hook"] {
            let saved = vec![vec![(
                crate::mime::test_names().string,
                b"previous".to_vec(),
            )]];
            let _guard = session::start(State {
                front: reason != "activation",
                refuse_activation: reason == "activation",
                window: Some(1),
                change_on_window_check: reason == "window",
                clipboard: saved.clone(),
                ..State::default()
            });
            let engine = MacPaste::new().unwrap().with_still(Box::new(move || {
                reason != "program" || session::with(|s| s.clipboard_count == 0)
            }));
            let mut restored = Some(99);
            let result = engine.paste_payloads_restoring_numbered(
                &target(),
                &ClipRef(uuid::Uuid::nil()),
                &[(mime::TEXT.into(), b"test".to_vec())],
                true,
                &mut |_, write| {
                    write()?;
                    if reason == "write_hook" {
                        Err(Error::Denied("write hook refused".into()))
                    } else {
                        Ok(())
                    }
                },
                &mut restored,
            );
            assert!(matches!(result, Err(Error::Denied(_))), "{reason}");
            session::with(|s| {
                assert_eq!(s.restores, 1, "{reason}");
                assert_eq!(s.clipboard, saved);
                assert_eq!(restored, Some(sequence_of(s.clipboard_count)), "{reason}");
            });
        }
    }

    #[test]
    fn fix3_refused_paste_never_overwrites_a_newer_user_copy() {
        for manual in [false, true] {
            for change_count in [false, true] {
                let saved = vec![vec![(
                    crate::mime::test_names().string,
                    b"previous".to_vec(),
                )]];
                let newer = vec![vec![(crate::mime::test_names().string, b"newer".to_vec())]];
                let _guard = session::start(State {
                    front: true,
                    clipboard: saved,
                    ..State::default()
                });
                let result = MacPaste::new().unwrap().paste_payloads_restoring(
                    &target(),
                    &ClipRef(uuid::Uuid::nil()),
                    &[(mime::TEXT.into(), b"test".to_vec())],
                    true,
                    &mut |_, write| {
                        write()?;
                        session::with(|s| {
                            s.clipboard.clone_from(&newer);
                            if change_count {
                                s.clipboard_count += 1;
                            }
                        });
                        Err(Error::Denied(
                            if manual {
                                NEEDS_ACCESSIBILITY
                            } else {
                                "target changed"
                            }
                            .into(),
                        ))
                    },
                );
                assert!(matches!(result, Err(Error::Denied(_))));
                session::with(|s| {
                    assert_eq!(s.restores, 0);
                    assert_eq!(s.clipboard, newer);
                });
            }
        }
    }

    #[test]
    fn fix2_busy_query_between_typing_chunks_is_retried() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            query_errors_at: vec![3],
            ..State::default()
        });
        let paste = MacPaste::new().unwrap();
        paste.bring_to_front(7).unwrap();
        paste.type_unicode(&"x".repeat(UNICODE_CHUNK * 3)).unwrap();
        session::with(|s| {
            assert_eq!(s.unicode_chunks, 3);
            assert_eq!(s.window_reads, 5);
        });
    }

    #[test]
    fn fix2_busy_query_between_select_chunks_is_retried() {
        use clipmonger_platform::select_back::CHUNK;
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            query_errors_at: vec![4],
            ..State::default()
        });
        paste(&MacPaste::new().unwrap().with_select_back(Some(CHUNK + 1))).unwrap();
        session::with(|s| assert_eq!(s.left_presses, CHUNK + 1));
    }

    #[test]
    fn fix2_query_retry_still_refuses_a_different_window() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            query_errors_at: vec![2],
            change_on_window_check: true,
            ..State::default()
        });
        let paste = MacPaste::new().unwrap();
        paste.bring_to_front(7).unwrap();
        assert!(paste.type_unicode("x").is_err());
        session::with(|s| {
            assert_eq!(s.unicode_chunks, 0);
            assert_eq!(s.window_reads, 3);
        });
    }

    #[test]
    fn fix2_unanswered_chunk_query_has_a_bounded_retry_and_checks_program_focus() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            query_errors_at: vec![2, 3, 4],
            ..State::default()
        });
        let paste = MacPaste::new().unwrap();
        paste.bring_to_front(7).unwrap();
        paste.type_unicode("x").unwrap();
        session::with(|s| {
            assert_eq!(s.window_reads, 4);
            assert_eq!(s.unicode_chunks, 1);
            s.front = false;
        });
        assert!(paste.type_unicode("y").is_err());
    }

    #[test]
    fn fix2_reused_paste_clears_the_previous_window_before_writing() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            ..State::default()
        });
        let engine = MacPaste::new().unwrap();
        paste(&engine).unwrap();
        session::with(|s| s.window = Some(2));
        paste(&engine).unwrap();
        session::with(|s| assert_eq!(s.paste_presses, 2));
    }

    #[test]
    fn fix2_bring_to_front_polls_until_delayed_activation() {
        let _guard = session::start(State {
            activate_after_polls: 3,
            ..State::default()
        });
        let paste = MacPaste::new().unwrap();
        paste.bring_to_front(7).unwrap();
        session::with(|s| {
            assert!(s.front);
            assert_eq!(s.front_polls, 3);
            assert_eq!(s.window_reads, 1);
            assert_eq!(s.unicode_chunks, 0);
        });
        paste.type_unicode("x").unwrap();
        session::with(|s| assert_eq!(s.unicode_chunks, 1));
    }

    #[test]
    fn ordinary_paste_reports_input_denial_before_querying_the_window() {
        let _guard = session::start(State {
            front: true,
            refuse_input: true,
            ..State::default()
        });
        assert!(matches!(
            paste(&MacPaste::new().unwrap()),
            Err(Error::Denied(_))
        ));
    }

    #[test]
    fn ordinary_paste_checks_its_own_window_before_command_v() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            change_on_window_check: true,
            ..State::default()
        });
        assert!(matches!(
            paste(&MacPaste::new().unwrap()),
            Err(Error::Denied(_))
        ));
        session::with(|s| assert_eq!(s.paste_presses, 0));
    }
    #[test]
    fn ordinary_paste_checks_its_own_window_before_select_back() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            change_after_input: true,
            ..State::default()
        });
        paste(&MacPaste::new().unwrap().with_select_back(Some(5))).unwrap();
        session::with(|s| {
            assert_eq!(s.paste_presses, 1);
            assert_eq!(s.left_presses, 0);
        });
    }
    #[test]
    fn ordinary_select_back_checks_each_chunk() {
        use clipmonger_platform::select_back::CHUNK;
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            change_after_left: CHUNK,
            ..State::default()
        });
        paste(
            &MacPaste::new()
                .unwrap()
                .with_select_back(Some(CHUNK * 2 + 1)),
        )
        .unwrap();
        session::with(|s| assert_eq!(s.left_presses, CHUNK));
    }

    #[test]
    fn ordinary_typing_checks_each_chunk() {
        let _guard = session::start(State {
            front: true,
            window: Some(1),
            change_after_input: true,
            ..State::default()
        });
        let paste = MacPaste::new().unwrap();
        paste.bring_to_front(7).unwrap();
        assert!(matches!(
            paste.type_unicode(&"x".repeat(UNICODE_CHUNK * 3)),
            Err(Error::Denied(_))
        ));
        session::with(|s| assert_eq!(s.unicode_chunks, 1));
    }
    // Pins today's backend activation semantics used by ordinary typing.
    #[test]
    fn ordinary_typing_wait_tolerates_refused_activation_when_already_front() {
        let _guard = session::start(State {
            front: true,
            refuse_activation: true,
            ..State::default()
        });
        let paste = MacPaste::new().unwrap();
        paste.bring_to_front(7).unwrap();
        paste.type_unicode("x").unwrap();
        session::with(|s| {
            assert_eq!(s.activations, 0);
            assert_eq!(s.unicode_chunks, 1);
        });
    }

    // Pins today's bounded backend wait: a timeout never proceeds to typing.
    #[test]
    fn ordinary_typing_wait_timeout_sends_no_text() {
        let _guard = session::start(State {
            refuse_activation: true,
            ..State::default()
        });
        let paste = MacPaste::new().unwrap();
        let result = paste
            .bring_to_front(7)
            .and_then(|()| paste.type_unicode("x"));
        assert!(matches!(result, Err(Error::Denied(_))));
        session::with(|s| {
            assert_eq!(s.activations, 1);
            assert_eq!(s.unicode_chunks, 0);
        });
    }

    // Pins the lenience for applications that report no focused window at all.
    #[test]
    fn ordinary_paste_without_a_reported_window_uses_program_focus() {
        let _guard = session::start(State {
            front: true,
            ..State::default()
        });
        paste(&MacPaste::new().unwrap().with_select_back(Some(3))).unwrap();
        session::with(|s| {
            assert_eq!(s.paste_presses, 1);
            assert_eq!(s.left_presses, 3);
        });
    }
}
