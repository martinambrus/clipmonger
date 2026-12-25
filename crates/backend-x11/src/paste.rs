//! Clipboard-restore paste: save the current clipboard, write the clip,
//! send Ctrl+V over synthetic input, then restore the saved value only
//! when it is still ours (guarded restore — user copies always win).

use std::time::{Duration, Instant};

use clipmonger_platform::paste_policy::{
    check_target, guarded_restore_decision, resolve_paste_method, PasteMethod,
};
use clipmonger_platform::select_back::select_back;
use clipmonger_platform::traits::{ClipboardTransfer as _, PasteEngine};
use clipmonger_platform::types::{
    Affinity, ClipRef, Error, PasteStrategy, PasteTarget, PlatformHandle, Result, PASSWORD_HINT,
};

use crate::foreground::X11Foreground;
use crate::session::{self, TRANSFER_TIMEOUT};
use crate::transfer::{window_exists, X11Transfer};
use x11rb14::connection::Connection as _;
use x11rb14::protocol::xproto::{self, ConnectionExt as _, EventMask};
use x11rb14::rust_connection::RustConnection;
use x11rb14::wrapper::ConnectionExt as _;

/// Dwell holding the clip on the clipboard before the guarded restore.
const DWELL_MS: u64 = 1200;
/// Pause between the clipboard write and the paste chord (GNOME Terminal
/// pasted nothing without it; 150 ms was enough on GNOME 46 Xorg).
const CHORD_SETTLE_MS: u64 = 200;
/// How long a target may take after the chord to ask for the text before
/// nothing is selected.
const SELECT_READ_WAIT: Duration = Duration::from_millis(1000);
/// Pause after it asked, for it to insert what it received.
const SELECT_SETTLE: Duration = Duration::from_millis(150);
/// Quiet time after a target's last request before it counts as having the
/// text: some programs ask twice.
const READ_GRACE: Duration = Duration::from_millis(200);
/// Canonical text MIME preferred for save/restore comparisons.
const TEXT_MIME: &str = "text/plain;charset=utf-8";
/// Largest clipboard put back after a paste, all its formats together.
const SAVE_MAX: u64 = 64 << 20;
/// How long the owner may take to list its formats, and then to hand over
/// those beside the text: a paste must not wait for a slow one.
const SAVE_WAIT: Duration = Duration::from_millis(500);
/// Most formats saved.
const SAVE_FORMATS: usize = 64;

/// Hook invoked before selection writes; the first argument is true for PRIMARY.
pub type ClipboardWriteHook<'a> =
    dyn FnMut(bool, &[(String, Vec<u8>)], &mut dyn FnMut() -> Result<()>) -> Result<()> + 'a;

/// Wait for physically held modifiers to be released without synthesizing key releases.
///
/// # Errors
/// Returns an error if the X server cannot be queried or the deadline expires.
pub fn wait_modifiers_released(display: Option<&str>, timeout: Duration) -> Result<()> {
    let (conn, _) = session::connect(display)?;
    // Use the server's modifier map rather than assumed keysyms: this also
    // covers layouts with AltGr or remapped modifier keys.
    let cookie = conn
        .get_modifier_mapping()
        .map_err(|e| Error::Io(format!("modifier keymap: {e}")))?;
    let reply = session::answered(&conn, "modifier keymap", || cookie.reply())?
        .map_err(|e| Error::Io(format!("modifier keymap: {e}")))?;
    let codes: Vec<u8> = reply
        .keycodes
        .into_iter()
        .filter(|code| *code != 0)
        .collect();
    if codes.is_empty() {
        return Err(Error::Unavailable("modifier keymap unavailable".into()));
    }
    wait_modifier_state(timeout, || {
        let cookie = conn
            .query_keymap()
            .map_err(|e| Error::Io(format!("modifier state: {e}")))?;
        let keys = session::answered(&conn, "modifier state", || cookie.reply())?
            .map_err(|e| Error::Io(format!("modifier state: {e}")))?
            .keys;
        Ok(codes
            .iter()
            .all(|code| keys[usize::from(*code / 8)] & (1 << (*code % 8)) == 0))
    })
}

/// Wait until no key at all is down, a hotkey's own key included.
///
/// # Errors
/// Returns an error if the X server cannot be queried or the deadline expires.
pub fn wait_keys_released(display: Option<&str>, timeout: Duration) -> Result<()> {
    let (conn, _) = session::connect(display)?;
    wait_modifier_state(timeout, || {
        let cookie = conn
            .query_keymap()
            .map_err(|e| Error::Io(format!("key state: {e}")))?;
        let keys = session::answered(&conn, "key state", || cookie.reply())?
            .map_err(|e| Error::Io(format!("key state: {e}")))?
            .keys;
        Ok(keys.iter().all(|byte| *byte == 0))
    })
}

fn wait_modifier_state(
    timeout: Duration,
    mut released: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if released()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Denied("modifiers remained held".into()));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// CLIPBOARD as it was before a macro's first write, and what the macro has
/// put there since.
pub struct ClipboardSnapshot {
    saved: Option<Vec<(String, Vec<u8>)>>,
    written: Vec<u8>,
    mime: String,
    indicator: Option<String>,
}

impl ClipboardSnapshot {
    /// Have the restore put `payloads` there instead of the saved value.
    pub fn put_back(&mut self, payloads: Vec<(String, Vec<u8>)>) {
        self.saved = Some(payloads);
    }
}

/// X11 paste engine (`ClipboardRestore` only).
pub struct X11Paste {
    method: std::cell::Cell<Option<PasteMethod>>,
    select_back: std::cell::Cell<Option<usize>>,
    unrestored: std::cell::RefCell<Vec<String>>,
    chord_at: std::cell::Cell<Option<Instant>>,
    /// Whether the last chord's paste also served PRIMARY.
    primary_served: std::cell::Cell<bool>,
    transfer: X11Transfer,
    primary: std::sync::Mutex<Option<X11Transfer>>,
    display: Option<String>,
}

impl X11Paste {
    /// Set the method resolved by the daemon for this operation.
    pub fn set_method(&mut self, method: PasteMethod) {
        self.method.set(Some(method));
    }

    /// Press Shift+Left `count` times after the next paste, once the target
    /// has asked for the text.
    pub fn set_select_back(&mut self, count: Option<usize>) {
        self.select_back.set(count);
    }

    /// Names the window a restore writes `CLIPBOARD` from, as a token the
    /// live clipboard's `holds` takes.
    #[must_use]
    pub fn restore_writer(&self) -> String {
        self.transfer.owner_token()
    }

    /// Formats a restore leaves out, by their canonical names.
    pub fn set_unrestored(&mut self, mimes: Vec<String>) {
        self.unrestored.replace(mimes);
    }

    /// Select the pasted text, or nothing when the target never asked for it.
    fn select_pasted(&self, target: &PasteTarget, served: &[&X11Transfer], count: usize) {
        let deadline = Instant::now() + SELECT_READ_WAIT;
        while !served.iter().any(|transfer| transfer.was_read()) {
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(SELECT_SETTLE);
        let display = self.display.as_deref();
        select_back(
            count,
            |wait| wait_modifiers_released(display, wait).is_ok() && self.has_focus(target),
            |presses| press_shift_left(display, presses),
        );
    }

    /// Whether keys sent now still reach `target`. The title is not compared.
    #[must_use]
    pub fn has_focus(&self, target: &PasteTarget) -> bool {
        let window = target_window(target);
        let active = X11Foreground::connect(self.display.as_deref())
            .and_then(|foreground| foreground.capture_target());
        window != 0
            && active.map_or(true, |current| current.handle == target.handle)
            && session::connect(self.display.as_deref()).is_ok_and(|(conn, _)| {
                session::answered(&conn, "focus query", || focus_within(&conn, window))
                    .unwrap_or(false)
            })
    }

    /// Report health of the retained clipboard-serving connection.
    ///
    /// # Errors
    /// Returns an error when health cannot be determined.
    pub fn serving_health(&self) -> Result<bool> {
        let primary = self.primary.lock().map_err(|e| Error::Io(e.to_string()))?;
        let clipboard_health = self.transfer.serving_health();
        let primary_health = primary
            .as_ref()
            .map_or(Ok(true), X11Transfer::serving_health);
        if matches!(clipboard_health, Ok(false)) || matches!(primary_health, Ok(false)) {
            return Ok(false);
        }
        Ok(clipboard_health? && primary_health?)
    }

    /// Stop and join the serving worker only after its connection is known dead.
    ///
    /// # Errors
    /// Refuses to discard a healthy or unknown clipboard owner.
    pub fn close_dead_serving(&mut self) -> Result<()> {
        if self.serving_health()? {
            return Err(Error::Denied("X11 selection owners are healthy".into()));
        }
        if matches!(self.transfer.serving_health(), Ok(false)) {
            self.transfer.close_dead_serving()?;
        }
        let primary = self
            .primary
            .get_mut()
            .map_err(|e| Error::Io(e.to_string()))?;
        if let Some(primary) = primary.as_mut() {
            if matches!(primary.serving_health(), Ok(false)) {
                primary.close_dead_serving()?;
            }
        }
        Ok(())
    }

    /// Connect to `display` (or `$DISPLAY`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] without an X session.
    pub fn connect(display: Option<&str>) -> Result<Self> {
        #[cfg(not(unix))]
        {
            let _ = display;
            return Err(Error::Unavailable(
                "x11 paste needs a Unix X11 session".to_string(),
            ));
        }
        #[cfg(unix)]
        {
            Ok(Self {
                method: std::cell::Cell::new(None),
                select_back: std::cell::Cell::new(None),
                unrestored: std::cell::RefCell::default(),
                chord_at: std::cell::Cell::new(None),
                primary_served: std::cell::Cell::new(false),
                transfer: X11Transfer::connect(display)?,
                primary: std::sync::Mutex::new(None),
                display: session::display_name(display),
            })
        }
    }

    /// Publish stored formats using this engine's retained selection owner.
    /// No foreground window, input injection or restore is involved.
    ///
    /// # Errors
    /// Returns an error when the write or its observer fails.
    pub fn copy_payloads(
        &self,
        payloads: &[(String, Vec<u8>)],
        write: &mut ClipboardWriteHook<'_>,
    ) -> Result<()> {
        self.method.set(None);
        write(false, payloads, &mut || self.transfer.write(payloads))
    }

    /// Paste stored `payloads` into a revalidated `target` (mirrors the
    /// Windows inherent method: the trait `paste_to` has no payload bytes).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] without an X session or when no
    /// target can be focused, [`Error::Denied`] for stale targets, and
    /// [`Error::Io`] when synthetic input fails.
    pub fn paste_payloads(
        &self,
        target: &PasteTarget,
        clip: &ClipRef,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<()> {
        self.paste_payloads_with(target, clip, payloads, &mut |_, _, write| write())
    }

    /// Paste with a hook around each clipboard write, including guarded restore.
    ///
    /// # Errors
    /// Returns an error when the target, transfer, or write hook fails.
    pub fn paste_payloads_with(
        &self,
        target: &PasteTarget,
        clip: &ClipRef,
        payloads: &[(String, Vec<u8>)],
        write: &mut ClipboardWriteHook<'_>,
    ) -> Result<()> {
        self.paste_payloads_restoring(target, clip, payloads, true, write)
    }

    /// Save the CLIPBOARD once, for several writes made without a restore.
    #[must_use]
    pub fn snapshot_clipboard(&self) -> ClipboardSnapshot {
        let skip = self.unrestored.borrow();
        let before = SelectionPaste::snapshot(&self.transfer, &[], true, false, &skip);
        ClipboardSnapshot {
            saved: before.saved,
            written: before.written,
            mime: before.mime,
            indicator: before.indicator,
        }
    }

    /// Note that the CLIPBOARD now holds `payloads` on the macro's behalf:
    /// its own write, or the copy it asked the target for. Call it after each,
    /// or the restore takes the value for the user's and leaves it.
    pub fn expect_clipboard(
        &self,
        snapshot: &mut ClipboardSnapshot,
        payloads: &[(String, Vec<u8>)],
    ) {
        let mut next = SelectionPaste::snapshot(&self.transfer, payloads, false, false, &[]);
        // Reading takes note of a new owner.
        let _ = self.transfer.read(&next.mime, 64 << 20);
        next.indicator = self.transfer.unchanged_indicator();
        snapshot.written = next.written;
        snapshot.mime = next.mime;
        snapshot.indicator = next.indicator;
    }

    /// Wait until the target of the last paste chord has read the text, or has
    /// had time to. Needed before writing the clipboard again.
    pub fn wait_for_paste(&self) {
        if let Some(sent) = self.chord_at.get() {
            while sent.elapsed() < Duration::from_millis(DWELL_MS) && !self.paste_was_read() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Whether the target of the last paste chord has the text. `false` when
    /// that cannot be told.
    #[must_use]
    pub fn paste_was_read(&self) -> bool {
        if self.chord_at.get().is_none() {
            return false;
        }
        let Ok(primary) = self.primary.lock() else {
            return false;
        };
        let primary = primary.as_ref().filter(|_| self.primary_served.get());
        let mut read = false;
        for transfer in std::iter::once(&self.transfer).chain(primary) {
            match transfer.read_progress(READ_GRACE) {
                Some((asked, true)) => read |= asked,
                _ => return false,
            }
        }
        read
    }

    /// Put the snapshot back, unless the clipboard no longer holds what was
    /// last expected there.
    ///
    /// # Errors
    /// Returns an error when the transfer or write hook fails.
    pub fn restore_clipboard(
        &self,
        snapshot: ClipboardSnapshot,
        write: &mut ClipboardWriteHook<'_>,
    ) -> Result<()> {
        self.wait_for_paste();
        SelectionPaste {
            transfer: &self.transfer,
            primary: false,
            saved: snapshot.saved,
            written: snapshot.written,
            mime: snapshot.mime,
            indicator: snapshot.indicator,
        }
        .restore(write)
    }

    /// Bring `target` to the front if it is not, and refuse anything else.
    ///
    /// # Errors
    /// Returns an error when the target is gone or cannot be brought back.
    pub fn revalidate_target(&self, target: &PasteTarget) -> Result<()> {
        let foreground = X11Foreground::connect(self.display.as_deref())?;
        // Revalidate when a foreground window is known (bare Xvfb has no
        // window manager, so an unknown foreground proceeds after an
        // existence probe of the target window instead).
        if foreground.capture_target().ok().is_some() {
            let current = foreground.capture_target().ok();
            if check_target(target, current.as_ref()).is_err() {
                refocus_window(self.display.as_deref(), target_window(target));
                let again = foreground.capture_target().ok();
                check_target(target, again.as_ref())?;
            }
        } else {
            let win = target_window(target);
            if !window_exists(self.display.as_deref(), win) {
                return Err(Error::Unavailable("paste target dead".to_string()));
            }
        }
        Ok(())
    }

    /// Paste like [`Self::paste_payloads_with`]; `restore` false
    /// (`popup.restore_clipboard = false`) leaves the clip on the clipboard
    /// instead of saving and restoring the previous value.
    ///
    /// # Errors
    /// Returns an error when the target, transfer, or write hook fails.
    pub fn paste_payloads_restoring(
        &self,
        target: &PasteTarget,
        clip: &ClipRef,
        payloads: &[(String, Vec<u8>)],
        restore: bool,
        write: &mut ClipboardWriteHook<'_>,
    ) -> Result<()> {
        let _ = clip;
        let method = self
            .method
            .take()
            .unwrap_or_else(|| resolve_paste_method(&[], &[target.app.exe.as_str()]));
        let select = self.select_back.take();
        if payloads.is_empty() {
            return Err(Error::Unsupported("nothing to paste".to_string()));
        }
        if method == PasteMethod::None {
            return write(false, payloads, &mut || self.transfer.write(payloads));
        }
        self.revalidate_target(target)?;

        // Resolved only when PRIMARY fails: it costs an X connection.
        let fallback = || {
            let ids = X11Foreground::connect(self.display.as_deref()).map_or_else(
                |_| vec![target.app.exe.clone()],
                |f| f.identities_for_target(target),
            );
            resolve_paste_method(&[], &ids.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let mut primary_transfer = self.primary.lock().map_err(|e| Error::Io(e.to_string()))?;
        let mut method = prepare_primary(&mut primary_transfer, method, fallback, || {
            X11Transfer::connect_primary(self.display.as_deref())
        });
        let skip = self.unrestored.borrow();
        let mut primary = primary_transfer
            .as_ref()
            .filter(|_| method == PasteMethod::ShiftInsert)
            .map(|transfer| SelectionPaste::snapshot(transfer, payloads, restore, true, &skip));
        let mut clipboard =
            SelectionPaste::snapshot(&self.transfer, payloads, restore, false, &skip);
        clipboard.publish(payloads, write)?;
        if primary
            .as_mut()
            .is_some_and(|primary| primary.publish(payloads, write).is_err())
        {
            warn_primary_unavailable("write");
            primary = None;
            method = fallback();
        }

        // Every GTK app queries TARGETS when the owner changes; GTK3 drops
        // a paste request made while its own query is still in flight.
        std::thread::sleep(Duration::from_millis(CHORD_SETTLE_MS));
        refocus_window(self.display.as_deref(), target_window(target));
        let served: Vec<&X11Transfer> = std::iter::once(&clipboard)
            .chain(primary.as_ref())
            .map(|selection| selection.transfer)
            .collect();
        // Armed now: a read made before the chord is not the paste.
        for transfer in &served {
            transfer.watch_reads(target_window(target));
        }
        self.primary_served.set(primary.is_some());
        let chord = send_paste_chord(self.display.as_deref(), method);
        self.chord_at.set(Some(Instant::now()));
        if let (Ok(()), Some(count)) = (&chord, select) {
            self.select_pasted(target, &served, count);
        }
        if chord.is_ok() && restore {
            std::thread::sleep(Duration::from_millis(DWELL_MS));
        }
        if restore {
            let primary_restored = primary.map_or(Ok(()), |primary| primary.restore(write));
            let clipboard_restored = clipboard.restore(write);
            chord?;
            primary_restored.and(clipboard_restored)?;
        } else {
            chord?;
        }

        Ok(())
    }
}

fn prepare_primary<T>(
    primary: &mut Option<T>,
    method: PasteMethod,
    fallback: impl FnOnce() -> PasteMethod,
    connect: impl FnOnce() -> Result<T>,
) -> PasteMethod {
    if method == PasteMethod::ShiftInsert && primary.is_none() {
        if let Ok(transfer) = connect() {
            *primary = Some(transfer);
        } else {
            warn_primary_unavailable("connect");
            return fallback();
        }
    }
    method
}

fn warn_primary_unavailable(class: &str) {
    static CONNECT: std::sync::Once = std::sync::Once::new();
    static WRITE: std::sync::Once = std::sync::Once::new();
    let warned = if class == "connect" { &CONNECT } else { &WRITE };
    warned.call_once(|| {
        let _ = clipmonger_core::runtime_log::global_emit(
            clipmonger_core::runtime_log::Role::Daemon,
            clipmonger_core::runtime_log::Severity::Warn,
            "paste.primary_unsupported",
            &[("backend", "x11"), ("class", class)],
        );
    });
}

/// Each selection has an independent owner and snapshot: a user selection
/// racing the dwell wins even if CLIPBOARD is still ours, and vice versa.
struct SelectionPaste<'a> {
    transfer: &'a X11Transfer,
    primary: bool,
    saved: Option<Vec<(String, Vec<u8>)>>,
    written: Vec<u8>,
    mime: String,
    indicator: Option<String>,
}

impl<'a> SelectionPaste<'a> {
    fn snapshot(
        transfer: &'a X11Transfer,
        payloads: &[(String, Vec<u8>)],
        restore: bool,
        primary: bool,
        skip: &[String],
    ) -> Self {
        let saved = restore
            .then(|| {
                let formats = transfer.formats_within(SAVE_WAIT).map(|mut formats| {
                    formats.retain(|mime| !skip.contains(mime));
                    formats
                });
                saved_payloads(formats, |mime, max, wait| {
                    transfer.read_within(mime, max, wait)
                })
            })
            .flatten();
        let comparison = payloads
            .iter()
            .find(|(mime, _)| mime == TEXT_MIME)
            .or_else(|| payloads.first());
        Self {
            transfer,
            primary,
            saved,
            written: payload_bytes(payloads).unwrap_or_default(),
            mime: comparison.map(|(mime, _)| mime.clone()).unwrap_or_default(),
            indicator: None,
        }
    }

    fn publish(
        &mut self,
        payloads: &[(String, Vec<u8>)],
        write: &mut ClipboardWriteHook<'_>,
    ) -> Result<()> {
        write(self.primary, payloads, &mut || {
            self.transfer.write(payloads)
        })?;
        self.indicator = self.transfer.unchanged_indicator();
        Ok(())
    }

    fn restore(self, write: &mut ClipboardWriteHook<'_>) -> Result<()> {
        let current = self.transfer.read(&self.mime, 64 << 20).ok();
        let same =
            self.indicator.is_some() && self.transfer.unchanged_indicator() == self.indicator;
        if guarded_restore_decision(same, current.as_deref() == Some(self.written.as_slice())) {
            if let Some(payload) = self.saved {
                write(self.primary, &payload, &mut || {
                    self.transfer.write(&payload)
                })?;
            } else if self.primary {
                self.transfer.release()?;
            }
        }
        Ok(())
    }
}

/// What to put back after a paste, given the clipboard's `formats`: all of
/// them, or only the text when one cannot be read in time and size. Nothing
/// of a clipboard marked by a password manager is read.
fn saved_payloads(
    formats: Result<Vec<String>>,
    mut read: impl FnMut(&str, u64, Duration) -> Result<Vec<u8>>,
) -> Option<Vec<(String, Vec<u8>)>> {
    let mut formats = formats.unwrap_or_default();
    if formats
        .iter()
        .any(|mime| mime.strip_prefix("x-os/") == Some(PASSWORD_HINT))
    {
        return None;
    }
    // These name an object of the program that owns them, not content.
    formats.retain(|mime| {
        !matches!(
            mime.as_str(),
            "x-os/PIXMAP" | "x-os/BITMAP" | "x-os/DRAWABLE" | "x-os/COLORMAP" | "x-os/PIXEL"
        )
    });
    let text = read(TEXT_MIME, SAVE_MAX, TRANSFER_TIMEOUT).ok();
    let text_only = || {
        text.clone()
            .map(|bytes| vec![(TEXT_MIME.to_string(), bytes)])
    };
    if formats.is_empty() || formats.len() > SAVE_FORMATS {
        return text_only();
    }
    let deadline = Instant::now() + SAVE_WAIT;
    let mut left = SAVE_MAX;
    let mut saved = Vec::new();
    for mime in formats {
        let bytes = match &text {
            Some(text) if mime == TEXT_MIME => Some(text.clone()),
            _ => deadline
                .checked_duration_since(Instant::now())
                .and_then(|wait| read(&mime, left, wait).ok()),
        };
        let Some(bytes) = bytes.filter(|bytes| bytes.len() as u64 <= left) else {
            return text_only();
        };
        left -= bytes.len() as u64;
        saved.push((mime, bytes));
    }
    Some(saved)
}

impl PasteEngine for X11Paste {
    const AFFINITY: Affinity = Affinity::Worker;

    fn strategy(&self) -> PasteStrategy {
        PasteStrategy::ClipboardRestore
    }

    fn capture_target(&self) -> Result<PasteTarget> {
        X11Foreground::connect(self.display.as_deref())?.capture_target()
    }

    fn paste_to(&self, _target: &PasteTarget, _clip: &ClipRef) -> Result<()> {
        Err(Error::Unsupported(
            "x11 paste needs stored payloads (paste_payloads)".to_string(),
        ))
    }
}

/// Window id named by a paste target (0 when not an X11 handle).
fn target_window(target: &PasteTarget) -> u32 {
    match target.handle {
        PlatformHandle::X11Window(win) => u32::try_from(win).unwrap_or(0),
        _ => 0,
    }
}

/// Bytes pasted for the guarded-restore comparison: the text payload when
/// present, else the first payload.
fn payload_bytes(payloads: &[(String, Vec<u8>)]) -> Option<Vec<u8>> {
    payloads
        .iter()
        .find(|(mime, _)| mime == TEXT_MIME)
        .or_else(|| payloads.first())
        .map(|(_, bytes)| bytes.clone())
}

/// Best-effort focus of `win` (X-F7: `set_input_focus` first, then the
/// `EWMH` `_NET_ACTIVE_WINDOW` message; failures are ignored).
fn refocus_window(display: Option<&str>, win: u32) {
    if win == 0 {
        return;
    }
    let Ok((conn, _)) = session::connect(display) else {
        return;
    };
    // Best-effort, so a server that stops answering is simply given up on.
    let _ = session::answered(&conn, "refocus", || refocus_on(&conn, display, win));
}

fn refocus_on(conn: &x11rb14::rust_connection::RustConnection, display: Option<&str>, win: u32) {
    // Already focused (on the window or inside it): leave it alone. GTK3
    // keeps the focus on a child of its toplevel, and moving it to the
    // toplevel itself makes the app drop the synthetic keys.
    if focus_within(conn, win) {
        return;
    }
    let Ok(atoms) = session::Atoms::intern(conn) else {
        return;
    };
    let win32 = win;
    let _ = xproto::set_input_focus(
        conn,
        xproto::InputFocus::PARENT,
        win32,
        x11rb14::CURRENT_TIME,
    )
    .ok()
    .and_then(|cookie| cookie.check().ok());
    let mut bytes = [0u8; 32];
    bytes[0] = 33; // ClientMessage
    bytes[1] = 32; // format
    bytes[4..8].copy_from_slice(&win32.to_ne_bytes());
    bytes[8..12].copy_from_slice(&atoms.net_active.to_ne_bytes());
    if let Ok(screen) = session::connect(display).map(|(_, screen)| screen) {
        let root = conn.setup().roots[screen].root;
        let _ = xproto::send_event(conn, false, root, EventMask::SUBSTRUCTURE_REDIRECT, bytes)
            .ok()
            .and_then(|cookie| cookie.check().ok());
    }
    let _ = conn.flush();
}

/// Whether the input focus is `win` or one of its descendants.
fn focus_within(conn: &impl x11rb14::connection::Connection, win: u32) -> bool {
    let Some(mut current) = xproto::get_input_focus(conn)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.focus)
    else {
        return false;
    };
    // Bounded walk up the tree (nesting is shallow in practice).
    for _ in 0..32 {
        if current == win {
            return true;
        }
        if current <= 1 {
            return false;
        }
        let Some(tree) = xproto::query_tree(conn, current)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            return false;
        };
        if tree.parent == 0 || tree.parent == tree.root {
            return false;
        }
        current = tree.parent;
    }
    false
}

const XK_CONTROL_L: u32 = 0xffe3;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_V: u32 = 0x0076;
const XK_INSERT: u32 = 0xff63;
const XK_LEFT: u32 = 0xff51;

/// The first keycode whose base keysym is `keysym` in a keyboard mapping
/// that starts at `min` with `per` keysyms per keycode.
pub(crate) fn keycode_in(min: u8, per: usize, keysyms: &[u32], keysym: u32) -> Option<u8> {
    if per == 0 {
        return None;
    }
    let index = keysyms
        .chunks(per)
        .position(|chunk| chunk.first() == Some(&keysym))?;
    min.checked_add(u8::try_from(index).ok()?)
}

/// Logical keys of the resolved paste chord, before keymap lookup.
fn chord_keysyms(method: PasteMethod) -> Vec<u32> {
    match method {
        PasteMethod::None => vec![],
        PasteMethod::ShiftInsert => vec![XK_SHIFT_L, XK_INSERT],
        PasteMethod::CtrlShiftV => vec![XK_CONTROL_L, XK_SHIFT_L, XK_V],
        PasteMethod::CtrlV | PasteMethod::Type => vec![XK_CONTROL_L, XK_V],
    }
}

fn mapped_chord(mut method: PasteMethod, min: u8, per: usize, map: &[u32]) -> Result<Vec<u8>> {
    if method == PasteMethod::ShiftInsert && keycode_in(min, per, map, XK_INSERT).is_none() {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            let _ = clipmonger_core::runtime_log::global_emit(
                clipmonger_core::runtime_log::Role::Daemon,
                clipmonger_core::runtime_log::Severity::Warn,
                "paste.method_unsupported",
                &[("backend", "x11"), ("class", "insert_keycode")],
            );
        });
        method = PasteMethod::CtrlV;
    }
    chord_keysyms(method)
        .into_iter()
        .map(|keysym| {
            keycode_in(min, per, map, keysym).ok_or_else(|| {
                Error::Unavailable(format!("no keycode mapped to keysym {keysym:#x}"))
            })
        })
        .collect()
}

/// Ask for XTEST while the wait can still be bounded: otherwise the first
/// synthetic key asks for it and waits for the answer for ever.
pub(crate) fn query_xtest(conn: &RustConnection) -> Result<()> {
    use x11rb14::connection::RequestConnection as _;

    session::answered(conn, "XTEST", || {
        conn.extension_information(x11rb14::protocol::xtest::X11_EXTENSION_NAME)
            .map(drop)
    })?
    .map_err(|e| Error::Io(format!("x11 XTEST query failed: {e}")))
}

fn send_paste_chord(display: Option<&str>, method: PasteMethod) -> Result<()> {
    use x11rb14::protocol::xtest::ConnectionExt as _;

    let (conn, screen) = session::connect(display)?;
    let setup = conn.setup();
    let root = setup.roots[screen].root;
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let cookie = conn
        .get_keyboard_mapping(min, max - min + 1)
        .map_err(|e| Error::Io(format!("x11 keymap query failed: {e}")))?;
    let map = session::answered(&conn, "keymap", || cookie.reply())?
        .map_err(|e| Error::Io(format!("x11 keymap reply failed: {e}")))?;
    query_xtest(&conn)?;
    let per = usize::from(map.keysyms_per_keycode);
    let chord = mapped_chord(method, min, per, &map.keysyms)?;
    let sent = press_and_release(&chord, |press, keycode| {
        let kind = if press {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        conn.xtest_fake_input(kind, keycode, x11rb14::CURRENT_TIME, root, 0, 0, 0)
            .map(drop)
            .map_err(|e| Error::Io(format!("synthetic key event failed: {e}")))
    });
    let synced = session::answered(&conn, "paste chord", || conn.sync()).and_then(|synced| {
        synced.map_err(|e| Error::Io(format!("synthetic paste chord failed: {e}")))
    });
    sent.and(synced)
}

/// Press Left `presses` times with Shift held.
fn press_shift_left(display: Option<&str>, presses: usize) -> Result<()> {
    use x11rb14::protocol::xtest::ConnectionExt as _;

    let (conn, screen) = session::connect(display)?;
    let setup = conn.setup();
    let root = setup.roots[screen].root;
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let cookie = conn
        .get_keyboard_mapping(min, max - min + 1)
        .map_err(|e| Error::Io(format!("x11 keymap query failed: {e}")))?;
    let map = session::answered(&conn, "keymap", || cookie.reply())?
        .map_err(|e| Error::Io(format!("x11 keymap reply failed: {e}")))?;
    let per = usize::from(map.keysyms_per_keycode);
    let keycode = |keysym| {
        keycode_in(min, per, &map.keysyms, keysym)
            .ok_or_else(|| Error::Unavailable(format!("no keycode mapped to keysym {keysym:#x}")))
    };
    let (shift, left) = (keycode(XK_SHIFT_L)?, keycode(XK_LEFT)?);
    query_xtest(&conn)?;
    let send = |press: bool, code: u8| {
        let kind = if press {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        conn.xtest_fake_input(kind, code, x11rb14::CURRENT_TIME, root, 0, 0, 0)
            .map(drop)
            .map_err(|e| Error::Io(format!("synthetic key event failed: {e}")))
    };
    let mut outcome = send(true, shift);
    for _ in 0..presses {
        outcome = outcome.and_then(|()| send(true, left));
        // Released even after a failure, so no key stays down.
        outcome = outcome.and(send(false, left));
    }
    let released = send(false, shift);
    let synced = session::answered(&conn, "selection keys", || conn.sync()).and_then(|synced| {
        synced.map_err(|e| Error::Io(format!("synthetic selection failed: {e}")))
    });
    outcome.and(released).and(synced)
}

/// Press `keys` in order, then release them in reverse. Every key that was
/// pressed is released even when a later event fails, so a failed chord
/// never leaves Ctrl or Shift held down. Returns the first failure.
fn press_and_release(keys: &[u8], mut send: impl FnMut(bool, u8) -> Result<()>) -> Result<()> {
    let mut pressed = 0;
    let mut outcome = Ok(());
    for &keycode in keys {
        match send(true, keycode) {
            Ok(()) => pressed += 1,
            Err(error) => {
                outcome = Err(error);
                break;
            }
        }
    }
    for &keycode in keys[..pressed].iter().rev() {
        let released = send(false, keycode);
        if outcome.is_ok() {
            outcome = released;
        }
    }
    outcome
}

#[cfg(test)]
mod chord_tests {
    use super::*;

    #[test]
    fn a_failed_chord_releases_every_pressed_key() {
        let mut events = Vec::new();
        let result = press_and_release(&[37, 50, 55], |press, keycode| {
            events.push((press, keycode));
            if press && keycode == 55 {
                Err(Error::Io("v press failed".into()))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(
            events,
            [(true, 37), (true, 50), (true, 55), (false, 50), (false, 37)],
            "Shift and Ctrl are released; the key that failed is not"
        );
        let mut events = Vec::new();
        assert!(press_and_release(&[37, 55], |press, keycode| {
            events.push((press, keycode));
            Ok(())
        })
        .is_ok());
        assert_eq!(events, [(true, 37), (true, 55), (false, 55), (false, 37)]);
    }

    #[test]
    fn primary_connect_is_lazy_and_failure_keeps_clipboard_delivery_available() {
        let mut primary = None::<()>;
        prepare_primary(
            &mut primary,
            PasteMethod::CtrlV,
            || panic!("Ctrl+V never resolves a fallback"),
            || panic!("Ctrl+V never connects PRIMARY"),
        );
        assert_eq!(
            prepare_primary(
                &mut primary,
                PasteMethod::ShiftInsert,
                || PasteMethod::CtrlShiftV,
                || Err(Error::Unavailable("PRIMARY connect".into())),
            ),
            PasteMethod::CtrlShiftV
        );
        assert!(primary.is_none());
    }

    #[test]
    fn connected_primary_is_cached_and_never_resolves_a_fallback() {
        let mut primary = None;
        for connected in [false, true] {
            let method = prepare_primary(
                &mut primary,
                PasteMethod::ShiftInsert,
                || panic!("a connected PRIMARY needs no fallback"),
                || {
                    assert!(!connected, "the cached transfer is reused");
                    Ok(())
                },
            );
            assert_eq!(method, PasteMethod::ShiftInsert);
            assert_eq!(primary, Some(()));
        }
    }

    #[test]
    fn unavailable_primary_uses_the_builtin_program_chord() {
        // macOS terminals keep Command+V in the built-in table.
        let terminal = if cfg!(target_os = "macos") {
            PasteMethod::CtrlV
        } else {
            PasteMethod::CtrlShiftV
        };
        for (app, expected) in [("KITTY.desktop", terminal), ("editor", PasteMethod::CtrlV)] {
            let mut primary = None::<()>;
            assert_eq!(
                prepare_primary(
                    &mut primary,
                    PasteMethod::ShiftInsert,
                    || resolve_paste_method(&[], &[app]),
                    || Err(Error::Unavailable("PRIMARY".into()))
                ),
                expected
            );
        }
    }

    #[test]
    fn missing_insert_uses_ctrl_v_from_the_actual_keymap() {
        let map = [XK_CONTROL_L, XK_SHIFT_L, XK_V];
        assert_eq!(
            mapped_chord(PasteMethod::ShiftInsert, 8, 1, &map).unwrap(),
            [8, 10]
        );
        let map = [XK_CONTROL_L, XK_SHIFT_L, XK_V, XK_INSERT];
        assert_eq!(
            mapped_chord(PasteMethod::ShiftInsert, 8, 1, &map).unwrap(),
            [9, 11]
        );
    }

    #[test]
    fn keycode_lookup_uses_the_base_keysym_of_each_keycode() {
        // Keycodes 8.. with two keysyms each: 8 = a/A, 9 = v/V, 10 = Shift_L.
        let map = [0x61, 0x41, 0x76, 0x56, XK_SHIFT_L, 0];
        assert_eq!(keycode_in(8, 2, &map, XK_V), Some(9));
        assert_eq!(keycode_in(8, 2, &map, XK_SHIFT_L), Some(10));
        assert_eq!(
            keycode_in(8, 2, &map, 0x56),
            None,
            "a shifted level is not a base"
        );
        assert_eq!(keycode_in(8, 2, &map, XK_CONTROL_L), None);
        assert_eq!(keycode_in(8, 0, &map, XK_V), None);
        assert_eq!(
            keycode_in(255, 2, &map, XK_SHIFT_L),
            None,
            "keycode overflow"
        );
    }
}

#[cfg(test)]
mod modifier_wait_tests {
    use super::*;
    #[test]
    fn waits_until_released_and_refuses_timeout_or_query_failure() {
        let mut reads = 0;
        assert!(wait_modifier_state(Duration::from_secs(1), || {
            reads += 1;
            Ok(reads == 2)
        })
        .is_ok());
        assert_eq!(reads, 2);
        assert!(wait_modifier_state(Duration::ZERO, || Ok(false)).is_err());
        assert!(
            wait_modifier_state(Duration::from_secs(1), || Err(Error::Unavailable(
                "query".into()
            )))
            .is_err()
        );
    }
}

#[cfg(test)]
mod method_tests {
    use super::*;
    use clipmonger_platform::paste_policy::PasteMethod;
    #[test]
    fn configured_methods_choose_keys_and_none_sends_nothing() {
        assert_eq!(
            chord_keysyms(PasteMethod::ShiftInsert),
            vec![XK_SHIFT_L, XK_INSERT]
        );
        assert_eq!(
            chord_keysyms(PasteMethod::CtrlShiftV),
            vec![XK_CONTROL_L, XK_SHIFT_L, XK_V]
        );
        assert_eq!(chord_keysyms(PasteMethod::None), Vec::<u32>::new());
    }
}

#[cfg(test)]
mod warning_tests {
    use clipmonger_core::runtime_log::{global_tail, init_global, Role};

    #[test]
    fn each_primary_failure_class_is_logged_once() {
        // The warnings are once per process, and other tests here raise them:
        // count them in a process of their own.
        if std::env::var_os("CM_PRIMARY_WARNING_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "paste::warning_tests::each_primary_failure_class_is_logged_once",
                ])
                .env("CM_PRIMARY_WARNING_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let profile =
            std::env::temp_dir().join(format!("cm-primary-warning-{}", std::process::id()));
        std::fs::create_dir_all(&profile).unwrap();
        init_global(&profile, Role::Daemon).unwrap();
        for class in ["connect", "write", "connect", "write"] {
            super::warn_primary_unavailable(class);
        }
        let lines = global_tail(&profile, Role::Daemon, 100).unwrap();
        let _ = std::fs::remove_dir_all(&profile);
        let logged = |class: &str| {
            lines
                .iter()
                .filter(|line| line.contains("paste.primary_unsupported") && line.contains(class))
                .count()
        };
        assert_eq!((logged("connect"), logged("write")), (1, 1), "{lines:?}");
    }
}

#[cfg(all(test, unix))]
mod silent_server_tests {
    use super::*;
    use crate::session::silent_server::{finishes, SilentDisplay};

    #[test]
    fn key_and_focus_requests_give_up_on_a_silent_server() {
        let server = SilentDisplay::after_setup();
        let wait = Duration::from_millis(100);
        let name = server.name.clone();
        let modifiers = finishes(move || wait_modifiers_released(Some(&name), wait).is_err());
        let name = server.name.clone();
        let keys = finishes(move || wait_keys_released(Some(&name), wait).is_err());
        let name = server.name.clone();
        let chord = finishes(move || send_paste_chord(Some(&name), PasteMethod::CtrlV).is_err());
        let name = server.name.clone();
        let select = finishes(move || press_shift_left(Some(&name), 1).is_err());
        let name = server.name.clone();
        let refocus = finishes(move || refocus_window(Some(&name), 5));
        assert_eq!(
            (modifiers, keys, chord, select, refocus),
            (Some(true), Some(true), Some(true), Some(true), Some(()))
        );
    }
}

#[cfg(all(test, unix))]
mod silent_xtest_tests {
    use super::*;
    use crate::session::silent_server::{finishes, reply, SilentDisplay};

    /// The answer to the first request: a keymap holding the keys of a paste
    /// and of a selection, one keysym for each of the 248 keycodes.
    fn keymap_reply() -> Vec<u8> {
        let mut map = [0_u32; 248];
        map[..4].copy_from_slice(&[XK_CONTROL_L, XK_V, XK_SHIFT_L, XK_LEFT]);
        // The first field of this reply is padding; its length is in words.
        let mut bytes = reply(1, 0).to_vec();
        bytes[1] = 1;
        bytes[4..8].copy_from_slice(&248_u32.to_ne_bytes());
        bytes.extend(map.iter().flat_map(|keysym| keysym.to_ne_bytes()));
        bytes
    }

    #[test]
    fn synthetic_keys_give_up_when_the_server_stops_after_the_keymap() {
        let server = SilentDisplay::after_setup_answering(&keymap_reply());
        let name = server.name.clone();
        let chord = finishes(move || send_paste_chord(Some(&name), PasteMethod::CtrlV));
        assert!(
            matches!(chord, Some(Err(Error::Timeout(_)))),
            "paste chord: {chord:?}"
        );
        let name = server.name.clone();
        let select = finishes(move || press_shift_left(Some(&name), 1));
        assert!(
            matches!(select, Some(Err(Error::Timeout(_)))),
            "selection keys: {select:?}"
        );
    }
}

#[cfg(test)]
mod save_tests {
    use super::*;

    fn saved(
        formats: &[&str],
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Option<Vec<(String, Vec<u8>)>> {
        let formats = Ok(formats.iter().map(ToString::to_string).collect());
        saved_payloads(formats, |mime, max, _| {
            let bytes = read(mime)?;
            if bytes.len() as u64 > max {
                return Err(Error::ReadLimit("too large".into()));
            }
            Ok(bytes)
        })
    }

    #[test]
    fn a_format_that_cannot_be_saved_leaves_the_text() {
        let text = vec![(TEXT_MIME.to_string(), b"plain".to_vec())];
        let refused = saved(&["text/html", TEXT_MIME], |mime| {
            if mime == TEXT_MIME {
                Ok(b"plain".to_vec())
            } else {
                Err(Error::Timeout("no answer".into()))
            }
        });
        assert_eq!(refused, Some(text.clone()));
        let over = saved(&[TEXT_MIME, "image/png"], |mime| {
            let len = if mime == TEXT_MIME { 5 } else { SAVE_MAX };
            Ok(if len == 5 {
                b"plain".to_vec()
            } else {
                vec![0; usize::try_from(len).unwrap()]
            })
        });
        assert_eq!(over, Some(text.clone()));
        let too_many: Vec<String> = (0..=SAVE_FORMATS).map(|n| format!("x-os/{n}")).collect();
        let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
        assert_eq!(saved(&too_many, |_| Ok(b"plain".to_vec())), Some(text));
    }

    #[test]
    fn a_marked_clipboard_is_not_read_and_references_are_left() {
        let hint = format!("x-os/{PASSWORD_HINT}");
        assert_eq!(
            saved(&[TEXT_MIME, &hint], |_| panic!("nothing is read")),
            None
        );
        let kept = saved(&[TEXT_MIME, "x-os/PIXMAP"], |mime| {
            assert_eq!(mime, TEXT_MIME);
            Ok(b"plain".to_vec())
        });
        assert_eq!(kept, Some(vec![(TEXT_MIME.to_string(), b"plain".to_vec())]));
    }
}
