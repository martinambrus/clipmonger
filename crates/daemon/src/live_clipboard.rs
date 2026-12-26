//! Removing a clip also removes it from the live clipboard.
//!
//! The clipboard is emptied only when it provably holds a removed clip: by a
//! token recorded when it got there, or by reading it and finding exactly that
//! content. Anything else, and any doubt, leaves it alone.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use clipmonger_platform::live::{
    LiveClipboard, LiveSelection, Replaced, Replacement, CLEARED_MARKER,
};
use clipmonger_platform::types::Error;

use super::{
    capture_write_payloads, has_text_beside_picture, limit_capture_offers, nothing_plausible,
    sensitive_text_hash, take_office_rendering, trim_text_terminators, wanted_offers, DaemonState,
    IpcError, OversizeEntry,
};

/// The whole clipboard step, so that a silent owner cannot hold up a removal.
const STEP_DEADLINE: Duration = Duration::from_secs(2);

/// Observations of the clipboard kept for recognising it later.
const KNOWN_LIMIT: usize = 32;

/// Something that was on the clipboard.
struct Known {
    ids: Vec<uuid::Uuid>,
    /// Content identities a later read of it can have.
    hashes: Vec<String>,
    /// Identity of its plain text.
    text: Option<String>,
    /// Backend token of that moment.
    token: Option<String>,
    /// A paste put an earlier value back; which clip that was is told by
    /// its text.
    restored: bool,
    /// The one clip it is, if known.
    clip: Option<uuid::Uuid>,
}

/// A copy refused as private that may still be on the clipboard: how to tell
/// that it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refused {
    pub(super) token: Option<String>,
    /// Without a token: the identity of the refused text.
    text: Option<String>,
    /// The text is that of a copy carrying a password mark.
    marked: bool,
}

/// What the capture being handled read.
#[derive(Default)]
struct Note {
    hashes: Vec<String>,
    text: Option<String>,
    companion: Option<uuid::Uuid>,
}

/// A clip and its formats.
type Stored = (uuid::Uuid, Vec<(String, Vec<u8>)>);

/// The clips a removal takes away.
#[derive(Default)]
struct Doomed {
    ids: Vec<uuid::Uuid>,
    /// Content identities, each with its clip.
    hashes: Vec<(uuid::Uuid, String)>,
    /// The newest clip of the history, when it goes and the next one is to be
    /// put back for it.
    newest: Option<uuid::Uuid>,
    texts: HashSet<String>,
}

/// Keeps `status` readers told when the skip note or the offer to clear the
/// clipboard changes.
#[derive(Default)]
pub(super) struct NotePush {
    /// Changes under way, which are pushed together once the last one ends.
    held: AtomicUsize,
    /// The reason and the offer the last push announced.
    announced: Mutex<(Option<&'static str>, bool)>,
}

pub(super) struct NoteHold<'a>(&'a DaemonState);

impl Drop for NoteHold<'_> {
    fn drop(&mut self) {
        let state = self.0;
        if state.note_push.held.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        let mut announced = lock(&state.note_push.announced);
        let reason = state
            .last_skip
            .lock()
            .ok()
            .and_then(|slot| slot.map(|note| note.reason));
        let now = (reason, state.refusal().is_some());
        if *announced != now {
            *announced = now;
            state.notify_caps_changed();
        }
    }
}

#[derive(Default)]
pub(super) struct Live {
    route: RwLock<Option<(&'static str, Arc<dyn LiveClipboard>)>>,
    /// Held while the clipboard is checked and written.
    step: Mutex<()>,
    known: Mutex<VecDeque<Known>>,
    /// Texts of removed clips that a paste must not restore.
    removed_texts: Mutex<HashSet<String>>,
    /// Content identities of removed clips, for what has no text.
    removed_hashes: Mutex<HashSet<String>>,
    note: Mutex<Note>,
    refused: Mutex<Option<Refused>>,
    /// Counts the restores after a paste.
    restores: AtomicUsize,
    restored_as: Mutex<RestoredAs>,
    /// What our latest write left on the clipboard.
    record: Mutex<written::Record>,
}

/// How to recall what the latest restore after a paste put back, as told by
/// that write itself: a later look alone may see a newer copy.
#[derive(Default)]
enum RestoredAs {
    /// The write gave it no name.
    #[default]
    Unnamed,
    /// The name the write reported.
    #[cfg_attr(
        not(any(
            all(windows, feature = "backend-windows"),
            macos_backend,
            all(test, linux_x11)
        )),
        allow(dead_code)
    )]
    Token(String),
    /// The window that wrote it, as a token [`LiveSelection::holds`] takes: a
    /// look names it only while that window owns the clipboard.
    #[cfg_attr(not(linux_x11), allow(dead_code))]
    Writer(String),
}

impl Live {
    /// Forget everything kept about clips and copies, when the history locks.
    pub(super) fn forget_clips(&self) {
        lock(&self.known).clear();
        lock(&self.removed_texts).clear();
        lock(&self.removed_hashes).clear();
        *lock(&self.note) = Note::default();
        *lock(&self.refused) = None;
        *lock(&self.restored_as) = RestoredAs::default();
        lock(&self.record).forget_content();
    }
}

/// Whether the extension can be handed `payloads` in one message.
fn extension_takes(payloads: &[(String, Vec<u8>)]) -> bool {
    #[cfg(linux_wayland)]
    return crate::popup::assist_payload(payloads)
        .is_some_and(|(_, bytes)| bytes.len() <= crate::popup::ASSIST_INLINE_BYTES);
    #[cfg(not(linux_wayland))]
    {
        let _ = payloads;
        false
    }
}

#[cfg(linux_wayland)]
mod extension;
mod written;
pub(super) use written::{is_cleared, OnClipboard};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Identity of the plain text of `payloads`, however its lines end.
fn text_identity(payloads: &[(String, Vec<u8>)]) -> Option<String> {
    let (_, bytes) = payloads
        .iter()
        .find(|(mime, _)| super::capture::plain_text(mime))?;
    let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    Some(sensitive_text_hash(text.trim_end_matches('\0').as_bytes()))
}

impl Live {
    pub(super) fn forget_note(&self) {
        *lock(&self.note) = Note::default();
    }

    pub(super) fn note_content(&self, payloads: &[(String, Vec<u8>)]) {
        let payloads = trim_text_terminators(payloads);
        let mut note = lock(&self.note);
        note.hashes = vec![clipmonger_core::hash::content_hash(&payloads)];
        note.text = text_identity(&payloads);
    }

    /// The picture stored next to the text of the same copy.
    pub(super) fn note_companion(&self, id: uuid::Uuid) {
        lock(&self.note).companion = Some(id);
    }

    fn remember(&self, entry: Known) {
        if let Some(text) = entry.text.as_ref().filter(|_| !entry.ids.is_empty()) {
            // Copied or pasted again since it was removed.
            lock(&self.removed_texts).remove(text);
        }
        if !entry.ids.is_empty() {
            lock(&self.removed_hashes).retain(|hash| !entry.hashes.contains(hash));
        }
        let mut known = lock(&self.known);
        known.push_front(entry);
        known.truncate(KNOWN_LIMIT);
    }
}

#[cfg(test)]
impl Live {
    pub(super) fn forget_known(&self) {
        lock(&self.known).clear();
    }
}

impl DaemonState {
    /// The clipboard to empty when a removed clip is still on it, and the
    /// capture origin our own writes to it are reported under.
    pub fn set_live_clipboard(&self, origin: &'static str, clipboard: Arc<dyn LiveClipboard>) {
        if let Ok(mut route) = self.live.route.write() {
            *route = Some((origin, clipboard));
        }
    }

    /// On an X11 session, empty its `CLIPBOARD`. Under a Wayland compositor
    /// the X11 selection is only a mirror.
    #[cfg(linux_x11)]
    pub fn use_x11_live_clipboard(&self) {
        if super::x11_session() {
            let clipboard = clipmonger_backend_x11::X11Live::new(None, self.native_denylist());
            self.set_live_clipboard("x11", Arc::new(clipboard));
        }
    }

    /// On a compositor with data-control, empty its clipboard.
    #[cfg(linux_wayland)]
    pub fn use_wayland_live_clipboard(&self) {
        self.set_live_clipboard("wayland", Arc::new(clipmonger_backend_wayland::WlLive));
    }

    pub(super) fn refusal(&self) -> Option<Refused> {
        lock(&self.live.refused).clone()
    }

    /// Until the returned guard drops, changes to the note and the offer are
    /// gathered into one push, sent only if they then differ.
    pub(super) fn hold_note_push(&self) -> NoteHold<'_> {
        self.note_push.held.fetch_add(1, Ordering::SeqCst);
        NoteHold(self)
    }

    /// Offer (or withdraw) emptying the clipboard of a refused copy.
    pub(super) fn set_refused(&self, refused: Option<Refused>) {
        let _push = self.hold_note_push();
        *lock(&self.live.refused) = refused;
    }

    /// `event`, refused as private, is what the clipboard holds now.
    pub(super) fn note_refused(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
    ) {
        let text = {
            let slots = lock(&self.sensitive_text);
            slots.private[0]
                .clone()
                .filter(|_| !slots.private_textless[0])
        };
        self.offer_clear(origin, event, text.filter(|_| !event.ignored_app), true);
    }

    /// [`Self::note_refused`] for a copy that a rule refused.
    pub(super) fn note_ruled_out(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
    ) {
        let text = {
            let slots = lock(&self.sensitive_text);
            slots.ruled[0].clone().filter(|_| !slots.ruled_textless[0])
        };
        self.offer_clear(origin, event, text, false);
    }

    /// A refused copy offered again without its mark: without a token, only
    /// its own text can tell that it is still there.
    pub(super) fn note_offered_again(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        payloads: &[(String, Vec<u8>)],
    ) {
        let text = ["text/plain;charset=utf-8", "text/plain"]
            .iter()
            .find_map(|mime| payloads.iter().find(|(name, _)| name == mime))
            .map(|(_, bytes)| sensitive_text_hash(bytes));
        self.offer_clear(origin, event, text, false);
    }

    fn offer_clear(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        text: Option<String>,
        marked: bool,
    ) {
        let route = self
            .live
            .route
            .read()
            .ok()
            .and_then(|route| route.as_ref().map(|(registered, _)| *registered));
        if route != Some(origin) {
            return;
        }
        // Wayland names no content: only the text itself can be checked.
        let (token, text) = if origin == "wayland" {
            (None, text)
        } else {
            // Time 0 names no particular X11 copy.
            let token = super::event_token(event).filter(|token| !token.ends_with("-ts:0"));
            (token, None)
        };
        if token.is_some() || text.is_some() {
            self.set_refused(Some(Refused {
                token,
                text,
                marked,
            }));
        }
    }

    /// [`Self::note_refused`] for a copy the GNOME extension refused, which
    /// its report names.
    pub(super) fn note_refused_report(&self, params: &serde_json::Value) {
        let token = params.get("token").and_then(serde_json::Value::as_str);
        let other_route = self.live.route.read().map_or(true, |route| route.is_some());
        if let Some(token) = token.filter(|_| !other_route) {
            self.set_refused(Some(Refused {
                token: Some(token.to_string()),
                text: None,
                marked: false,
            }));
        }
    }

    /// `clipboard.clear_refused`: empty the clipboard while it still holds the
    /// refused copy. The reply is `emptied`, `changed` or `unknown`.
    pub(super) fn clear_refused(&self) -> serde_json::Value {
        let Some(refused) = self.refusal() else {
            return serde_json::json!({"clipboard": "changed"});
        };
        let limit = self.refused_text_limit();
        let outcome = self.with_live(|origin, clipboard, deadline| {
            Self::empty_refused(origin, clipboard, &refused, limit, deadline)
        });
        let status = match outcome {
            Some(Ok(Replaced::Done)) => {
                self.set_last_capture(None);
                self.clipboard_emptied();
                "emptied"
            }
            Some(Ok(Replaced::Changed)) => "changed",
            _ => "unknown",
        };
        // A copy refused meanwhile has its own offer.
        if status != "unknown" && self.refusal().as_ref() == Some(&refused) {
            self.set_refused(None);
        }
        serde_json::json!({"clipboard": status})
    }

    fn empty_refused(
        origin: &str,
        clipboard: &dyn LiveClipboard,
        refused: &Refused,
        limit: u64,
        deadline: Instant,
    ) -> Result<Replaced, Error> {
        let Some(mut selection) = clipboard.open(deadline)? else {
            // Without the extension nothing is known; otherwise it is empty.
            return Ok(if origin == "gnome" {
                Replaced::Unknown
            } else {
                Replaced::Done
            });
        };
        if let Some(token) = &refused.token {
            if !selection.recall(token) {
                return Ok(Replaced::Changed);
            }
        } else {
            let event = selection.event();
            let mime = ["text/plain;charset=utf-8", "text/plain"]
                .into_iter()
                .find(|mime| event.offers.iter().any(|offer| offer.mime == *mime));
            let Some(mime) = mime.filter(|_| event.sensitive || !refused.marked) else {
                return Ok(Replaced::Changed);
            };
            let bytes = selection.read(mime, limit)?;
            if refused.text != Some(sensitive_text_hash(&bytes)) {
                return Ok(Replaced::Changed);
            }
        }
        Ok(selection.replace_if_unchanged(Replacement::Empty))
    }

    /// The latest capture was stored: record what the clipboard holds.
    pub(super) fn remember_capture(&self, token: Option<String>) {
        let Some((id, _)) = lock(&self.last_captured).clone() else {
            return;
        };
        self.macros.copy_stored(id);
        let note = std::mem::take(&mut *lock(&self.live.note));
        let mut ids = vec![id];
        ids.extend(note.companion);
        self.live.remember(Known {
            ids,
            hashes: note.hashes,
            text: note.text,
            token,
            restored: false,
            clip: Some(id),
        });
    }

    /// The clip whose content is on the clipboard, given that the latest copy
    /// was stored. The top of the history is another one after a clip was
    /// moved there or typed out.
    pub(super) fn clip_on_clipboard(&self) -> Result<Option<uuid::Uuid>, IpcError> {
        // Kept until we write something ourselves.
        if let Some((id, _)) = lock(&self.last_captured).as_ref() {
            return Ok(Some(*id));
        }
        if let Some(latest) = lock(&self.live.known).front() {
            return Ok(latest.clip);
        }
        // Nothing was copied since the start.
        self.with_store(|store| {
            store
                .list_history(1, 0, false)
                .map(|clips| clips.first().map(|clip| clip.id))
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })
    }

    /// The identities a capture of our write of `payloads` can have.
    fn written_hashes(&self, payloads: &[(String, Vec<u8>)]) -> Vec<String> {
        let Ok(cfg) = self.config.lock().map(|cfg| cfg.clone()) else {
            return Vec::new();
        };
        let spellings = [
            payloads.to_vec(),
            #[cfg(linux_x11)]
            Self::x11_projection(payloads),
            #[cfg(linux_wayland)]
            clipmonger_backend_wayland::transfer::with_text_twin(payloads),
        ];
        spellings
            .iter()
            .filter_map(|payloads| {
                let mut wanted = capture_write_payloads(payloads, &cfg);
                cfg.monitor.filter_format_limits(&mut wanted);
                (!wanted.is_empty())
                    .then(|| clipmonger_core::hash::content_hash(&trim_text_terminators(&wanted)))
            })
            .collect()
    }

    /// We are about to put `payloads`, made from the clips `ids`, on the
    /// clipboard.
    pub(super) fn remember_written(&self, ids: &[uuid::Uuid], payloads: &[(String, Vec<u8>)]) {
        self.remember_named(ids, payloads, None);
    }

    fn remember_named(
        &self,
        ids: &[uuid::Uuid],
        payloads: &[(String, Vec<u8>)],
        token: Option<String>,
    ) {
        self.live.remember(Known {
            ids: ids.to_vec(),
            hashes: self.written_hashes(payloads),
            text: text_identity(payloads),
            token,
            restored: false,
            clip: match ids {
                [id] => Some(*id),
                _ => None,
            },
        });
    }

    /// The extension named the clipboard after writing `payloads`, one format
    /// of what was last remembered as written.
    #[cfg(linux_wayland)]
    pub(super) fn name_written(&self, payloads: &[(String, Vec<u8>)], token: &str) {
        let hashes = self.written_hashes(payloads);
        let text = text_identity(payloads);
        if let Some(latest) = lock(&self.live.known).front_mut().filter(|known| {
            (text.is_some() && known.text == text)
                || known.hashes.iter().any(|hash| hashes.contains(hash))
        }) {
            latest.token = Some(token.to_string());
        }
    }

    /// Run `paste`, which writes a clip over the clipboard and may then
    /// restore what was there. A refused copy that comes back is still
    /// refused, under the token the restore gave it; the offer stays
    /// withdrawn when that is unknown.
    #[cfg_attr(
        not(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend)),
        allow(dead_code)
    )]
    pub(super) fn keeping_refusal<T>(&self, paste: impl FnOnce() -> T) -> T {
        let held = self.refusal().and_then(|refused| {
            self.with_live(|_, clipboard, deadline| {
                let selection = clipboard.open(deadline).ok()??;
                self.holds_refused(selection.as_ref()).then_some(refused)
            })
            .flatten()
        });
        let before = self.live.restores.load(Ordering::SeqCst);
        let done = paste();
        let restored = self.live.restores.load(Ordering::SeqCst) != before;
        if let Some(mut refused) = held.clone().filter(|_| restored) {
            let restored_as = std::mem::take(&mut *lock(&self.live.restored_as));
            let token = match restored_as {
                RestoredAs::Unnamed => None,
                RestoredAs::Token(token) => Some(token),
                RestoredAs::Writer(writer) => self
                    .with_live(|_, clipboard, deadline| {
                        let selection = clipboard.open(deadline).ok()??;
                        selection.holds(&writer).then(|| selection.token())?
                    })
                    .flatten(),
            };
            if let Some(token) = token {
                refused.token = Some(token);
                let _push = self.hold_note_push();
                let mut current = lock(&self.live.refused);
                // A copy refused during the paste is the newer one.
                if current.is_none() || *current == held {
                    *current = Some(refused);
                }
            }
        }
        done
    }

    /// A paste puts the previous value back through `write`, unless that is
    /// the content of a clip removed meanwhile. `clipboard` is false for a
    /// selection beside the clipboard, which holds no refused copy.
    #[cfg_attr(not(any(linux_x11, macos_backend)), allow(dead_code))]
    pub(super) fn restore_write<E>(
        &self,
        payloads: &[(String, Vec<u8>)],
        clipboard: bool,
        write: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let _step = lock(&self.live.step);
        let text = text_identity(payloads);
        let hashes = self.written_hashes(payloads);
        if self.was_removed(text.as_ref(), &hashes) || self.picture_removed(payloads) {
            return Ok(());
        }
        written::restoring(write)?;
        self.remember_restored(hashes, text, clipboard.then_some(RestoredAs::Unnamed));
        if clipboard {
            self.restored_clipboard(payloads);
        }
        Ok(())
    }

    /// Name the restore before returning the paste's result, including a
    /// refusal after the clipboard was already restored.
    #[cfg(any(macos_backend, all(test, linux_x11)))]
    pub(super) fn with_numbered_restore<T, E>(
        &self,
        paste: impl FnOnce(&mut Option<u32>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut restored = None;
        let result = paste(&mut restored);
        if let Some(sequence) = restored {
            self.restore_numbered(sequence);
        }
        result
    }

    /// The write of the latest [`Self::restore_write`] was given the number
    /// `sequence`.
    #[cfg(any(macos_backend, all(test, linux_x11)))]
    pub(super) fn restore_numbered(&self, sequence: u32) {
        *lock(&self.live.restored_as) = RestoredAs::Token(sequence.to_string());
    }

    /// The latest [`Self::restore_write`] was made by the window `writer`
    /// names, which nothing else writes from until the paste is over.
    #[cfg(linux_x11)]
    pub(super) fn restore_written_by(&self, writer: String) {
        *lock(&self.live.restored_as) = RestoredAs::Writer(writer);
    }

    /// Whether a paste restore would put a removed clip back.
    fn was_removed(&self, text: Option<&String>, hashes: &[String]) -> bool {
        text.is_some_and(|text| lock(&self.live.removed_texts).contains(text)) || {
            let removed = lock(&self.live.removed_hashes);
            hashes.iter().any(|hash| removed.contains(hash))
        }
    }

    /// Whether the picture beside the other formats of `payloads` is a
    /// removed clip: a split copy stores it apart. A restore is one write, so
    /// all of it is then left out.
    fn picture_removed(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        let pictures: Vec<_> = payloads
            .iter()
            .filter(|(mime, _)| mime.starts_with("image/"))
            .cloned()
            .collect();
        !pictures.is_empty()
            && pictures.len() < payloads.len()
            && self.was_removed(None, &self.written_hashes(&pictures))
    }

    fn remember_restored(
        &self,
        hashes: Vec<String>,
        text: Option<String>,
        clipboard: Option<RestoredAs>,
    ) {
        // A restored selection leaves the clipboard as it was.
        let beside = clipboard.is_none();
        if let Some(named) = clipboard {
            *lock(&self.live.restored_as) = named;
            self.live.restores.fetch_add(1, Ordering::SeqCst);
        }
        let clip = lock(&self.live.known)
            .iter()
            .find(|known| {
                beside
                    || (text.is_some() && known.text == text)
                    || known.hashes.iter().any(|hash| hashes.contains(hash))
            })
            .and_then(|known| known.clip);
        self.live.remember(Known {
            ids: Vec::new(),
            hashes,
            text,
            token: None,
            restored: true,
            clip,
        });
    }

    /// [`Self::restore_write`] for a paste that asks first, writes on its own
    /// and reports [`Self::restore_made`], with the clipboard open so that
    /// nothing can come in between.
    #[cfg(any(all(windows, feature = "backend-windows"), all(test, linux_x11)))]
    pub(super) fn restore_allowed(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        let text = text_identity(payloads);
        let hashes = self.written_hashes(payloads);
        !(self.was_removed(text.as_ref(), &hashes) || self.picture_removed(payloads))
    }

    /// The restore [`Self::restore_allowed`] let through was written, and the
    /// clipboard now has the number `sequence`.
    #[cfg(any(all(windows, feature = "backend-windows"), all(test, linux_x11)))]
    pub(super) fn restore_made(&self, payloads: &[(String, Vec<u8>)], sequence: Option<u32>) {
        let named = sequence
            .filter(|&sequence| sequence != 0)
            .map_or(RestoredAs::Unnamed, |sequence| {
                RestoredAs::Token(sequence.to_string())
            });
        self.remember_restored(
            self.written_hashes(payloads),
            text_identity(payloads),
            Some(named),
        );
        self.restored_clipboard(payloads);
    }

    /// Run `remove` for the clips `only` (every unpinned one for `None`),
    /// then empty the clipboard if it holds one of them, or put the next clip
    /// there (`popup.put_back_after_delete`). The second value is `emptied`,
    /// `put_back`, `kept` or `unknown`.
    pub(super) fn removing<T>(
        &self,
        only: Option<&[uuid::Uuid]>,
        remove: impl FnOnce() -> Result<T, IpcError>,
    ) -> Result<(T, &'static str), IpcError> {
        // Looked at first: the content is erased by the removal. A failure
        // here must not stop it.
        let doomed = self.doomed(only);
        let removed = remove()?;
        self.release_merge_window();
        let status = match doomed {
            Some(doomed) if doomed.ids.is_empty() => "kept",
            Some(doomed) => self.empty_clipboard_of(&doomed),
            None => "unknown",
        };
        Ok((removed, status))
    }

    /// History lost content, so a copy of it made right away is not a
    /// duplicate of the one captured before.
    pub(super) fn release_merge_window(&self) {
        self.end_stub_bridge();
        #[cfg(linux_wayland)]
        if let Ok(mut merger) = self.merger.lock() {
            merger.release();
        }
    }

    fn doomed(&self, only: Option<&[uuid::Uuid]>) -> Option<Doomed> {
        let (restoring, put_back) = self
            .config
            .lock()
            .ok()
            .map(|cfg| (cfg.popup.restore_clipboard, cfg.popup.put_back_after_delete))?;
        let guard = self.store_read().ok()?;
        let store = guard.as_ref()?;
        let mut doomed = Doomed::default();
        for (id, hash) in store.live_identities(only).ok()? {
            doomed.ids.push(id);
            let canonical = clipmonger_core::hash::is_canonical_hash(&hash);
            if canonical {
                doomed.hashes.push((id, hash));
            }
            // An older identity is made comparable, and a pending paste
            // restore needs the text.
            if !canonical || restoring {
                let loaded = if canonical {
                    store.get_clip_text(id)
                } else {
                    store.get_clip(id)
                };
                let Ok(Some((_, payloads))) = loaded else {
                    continue;
                };
                if !canonical && !payloads.is_empty() {
                    doomed
                        .hashes
                        .push((id, clipmonger_core::hash::content_hash(&payloads)));
                }
                doomed.texts.extend(text_identity(&payloads));
            }
        }
        if put_back {
            doomed.newest = store
                .list_history(1, 0, false)
                .ok()?
                .first()
                .map(|clip| clip.id)
                .filter(|id| doomed.ids.contains(id));
        }
        lock(&self.live.removed_texts).extend(doomed.texts.iter().cloned());
        if restoring {
            let hashes = doomed.hashes.iter().map(|(_, hash)| hash.clone());
            lock(&self.live.removed_hashes).extend(hashes);
        }
        Some(doomed)
    }

    /// Run `step` against the clipboard of this session, one step at a time:
    /// the registered one, or else the GNOME extension's.
    fn with_live<T>(&self, step: impl FnOnce(&str, &dyn LiveClipboard, Instant) -> T) -> Option<T> {
        let route = self.live.route.read().ok().and_then(|route| route.clone());
        let _step = lock(&self.live.step);
        let deadline = Instant::now() + STEP_DEADLINE;
        if let Some((origin, clipboard)) = route {
            return Some(step(origin, clipboard.as_ref(), deadline));
        }
        #[cfg(linux_wayland)]
        if self.extension_connected() || self.extension_clears() {
            return Some(step(
                "gnome",
                &extension::ExtensionLive::new(self),
                deadline,
            ));
        }
        None
    }

    fn empty_clipboard_of(&self, doomed: &Doomed) -> &'static str {
        let outcome = self.with_live(|origin, clipboard, deadline| {
            self.replace_removed(origin, clipboard, doomed, deadline)
        });
        let Some(outcome) = outcome else {
            return "unknown";
        };
        match outcome {
            Ok((Replaced::Done, put_back)) => {
                if put_back {
                    "put_back"
                } else {
                    self.set_last_capture(None);
                    self.clipboard_emptied();
                    "emptied"
                }
            }
            Ok((Replaced::Changed, _)) => "kept",
            Ok((Replaced::Unknown, _)) | Err(_) => "unknown",
        }
    }

    /// [`Replaced::Changed`] stands for every reason to leave it alone; the
    /// flag says that a clip was put back.
    fn replace_removed(
        &self,
        origin: &str,
        clipboard: &dyn LiveClipboard,
        doomed: &Doomed,
        deadline: Instant,
    ) -> Result<(Replaced, bool), Error> {
        const KEPT: (Replaced, bool) = (Replaced::Changed, false);
        let removed = |ids: &[uuid::Uuid]| ids.iter().any(|id| doomed.ids.contains(id));
        let tokens: Vec<(Vec<uuid::Uuid>, String)> = lock(&self.live.known)
            .iter()
            .filter(|known| removed(&known.ids))
            .filter_map(|known| Some((known.ids.clone(), known.token.clone()?)))
            .collect();
        for (ids, token) in tokens {
            let Some(mut selection) = clipboard.open(deadline)? else {
                return Ok(KEPT);
            };
            // Nothing may be written over a refused copy: that withdraws the
            // refusal, and macOS and Windows recall any token, so the copy
            // would be read once the write failed.
            if self.holds_refused(selection.as_ref()) {
                return Ok(KEPT);
            }
            if selection.recall(&token) {
                match self.replace(origin, clipboard, selection, doomed, &ids) {
                    (Replaced::Changed, _) => break,
                    done => return Ok(done),
                }
            }
        }
        let Some(mut selection) = clipboard.open(deadline)? else {
            return Ok(KEPT);
        };
        let Some(hash) = self.live_identity(origin, selection.as_mut())? else {
            return Ok(KEPT);
        };
        let survives = self
            .store_read()
            .ok()
            .and_then(|guard| guard.as_ref()?.has_live_content(&hash).ok());
        if survives != Some(false) {
            return Ok(KEPT);
        }
        // The removed clips this content is.
        let mut held: Vec<uuid::Uuid> = doomed
            .hashes
            .iter()
            .filter(|(_, stored)| *stored == hash)
            .map(|(id, _)| *id)
            .collect();
        let mut restored = false;
        for known in lock(&self.live.known)
            .iter()
            .filter(|known| known.hashes.contains(&hash))
        {
            if removed(&known.ids) {
                held.extend(&known.ids);
            }
            restored |= known.restored
                && known
                    .text
                    .as_ref()
                    .is_some_and(|text| doomed.texts.contains(text));
        }
        if held.is_empty() && !restored {
            return Ok(KEPT);
        }
        Ok(self.replace(origin, clipboard, selection, doomed, &held))
    }

    /// Empty `selection`, which holds the removed clips `held`, or put the
    /// next clip there when the newest was among them.
    fn replace(
        &self,
        origin: &str,
        clipboard: &dyn LiveClipboard,
        selection: Box<dyn LiveSelection + '_>,
        doomed: &Doomed,
        held: &[uuid::Uuid],
    ) -> (Replaced, bool) {
        let next = doomed
            .newest
            .filter(|newest| held.contains(newest))
            .and_then(|_| self.next_clip())
            .filter(|(_, payloads)| origin != "gnome" || extension_takes(payloads));
        match next {
            Some((id, payloads)) => {
                let outcome = self.write_back(origin, clipboard, &payloads, |numbered| {
                    selection.replace_numbered(Replacement::Content(&payloads), numbered)
                });
                if outcome == Replaced::Done {
                    self.remember_named(&[id], &payloads, clipboard.written_token());
                    self.put_back(id, &payloads);
                }
                (outcome, true)
            }
            None => (selection.replace_if_unchanged(Replacement::Empty), false),
        }
    }

    /// The newest clip left, unless its content was not kept.
    fn next_clip(&self) -> Option<Stored> {
        let guard = self.store_read().ok()?;
        let store = guard.as_ref()?;
        let id = store.list_history(1, 0, false).ok()?.first()?.id;
        let (_, payloads) = store.get_clip(id).ok()??;
        (!payloads.is_empty()).then_some((id, payloads))
    }

    /// Run `write` as our own: its capture is not stored, counted or moved.
    /// `write` is [`LiveSelection::replace_numbered`].
    #[cfg_attr(
        not(any(linux_x11, linux_wayland, macos_backend)),
        allow(unused_variables, clippy::unused_self)
    )]
    #[cfg_attr(
        not(all(windows, feature = "backend-windows")),
        allow(unused_variables)
    )]
    pub(super) fn write_back(
        &self,
        origin: &str,
        clipboard: &dyn LiveClipboard,
        payloads: &[(String, Vec<u8>)],
        write: impl FnOnce(&dyn Fn(u32, u32, bool)) -> Replaced,
    ) -> Replaced {
        // The extension knows its own writes.
        #[cfg(linux_wayland)]
        if origin == "gnome" {
            self.forget_last_capture();
            return write(&|_, _, _| {});
        }
        #[cfg(all(windows, feature = "backend-windows"))]
        if origin == "windows" {
            use clipmonger_backend_windows::paste::ClipboardWriteObserver as _;
            let observer = super::WindowsWriteObserver(self);
            let pending = observer.begin(payloads);
            let numbered = std::cell::Cell::new(false);
            // Registered while the clipboard is still open: the event of this
            // write can arrive as soon as it closes.
            let outcome = write(&|open, synthesised, whole| {
                let id = match pending {
                    Some(id) if whole => Some(id),
                    // What is there was not described, or only in part: its
                    // number alone can name it.
                    _ => {
                        if let Some(id) = pending {
                            observer.failed(id);
                        }
                        observer.begin_restore(&[], &|_| None, None)
                    }
                };
                if let Some(id) = id {
                    observer.written(id, Some(open), synthesised);
                }
                numbered.set(true);
            });
            if let Some(id) = pending.filter(|_| !numbered.get()) {
                observer.failed(id);
            }
            return outcome;
        }
        let write = || match write(&|_, _, _| {}) {
            Replaced::Done => Ok(()),
            other => Err(other),
        };
        #[cfg(linux_wayland)]
        if origin == "wayland" {
            let offered = clipmonger_backend_wayland::transfer::with_text_twin(payloads);
            return self
                .wayland_self_write(&offered, write)
                .map_or_else(|other| other, |()| Replaced::Done);
        }
        #[cfg(linux_x11)]
        let written = self.x11_self_write(payloads, write);
        #[cfg(all(not(linux_x11), any(linux_wayland, macos_backend)))]
        let written = self.self_write_with(payloads, None, origin, write);
        #[cfg(not(any(linux_x11, linux_wayland, macos_backend)))]
        let written = write();
        written.map_or_else(|other| other, |()| Replaced::Done)
    }

    /// Whether `selection` is the refused copy.
    fn holds_refused(&self, selection: &dyn LiveSelection) -> bool {
        let token = self.refusal().and_then(|refused| refused.token);
        token.is_some_and(|token| selection.holds(&token))
    }

    /// The content identity a capture of `selection` would store; `None` for
    /// content that must not be read or cannot be compared.
    fn live_identity(
        &self,
        origin: &str,
        selection: &mut dyn LiveSelection,
    ) -> Result<Option<String>, Error> {
        let event = selection.event().clone();
        let cleared = event
            .offers
            .iter()
            .any(|offer| offer.mime.ends_with(CLEARED_MARKER));
        // A refused copy stays unread, also when the clipboard looked at
        // here does not say again that it is private.
        if event.sensitive || cleared || self.holds_refused(selection) {
            return Ok(None);
        }
        let cfg = self
            .config
            .lock()
            .map_err(|_| Error::Unavailable("config state poisoned".into()))?
            .clone();
        // A capture would leave out what the rules skip. Programs the
        // clipboard does not name are recognised by the token instead.
        let ids = event.source_apps.iter().map(String::as_str).collect();
        let rules = self
            .capture_decision(&[ids])
            .map_err(|error| Error::Unavailable(error.message))?;
        let mut wanted = wanted_offers(&event, &cfg, |mime| !rules.skips(mime));
        let rendering = take_office_rendering(&event, &mut wanted);
        let mut drops = limit_capture_offers(&mut wanted, &cfg.monitor);
        let mut payloads = Vec::new();
        let mut read = |entries: Vec<OversizeEntry>,
                        drops: &mut super::FormatDrops,
                        payloads: &mut Vec<(String, Vec<u8>)>|
         -> Result<bool, Error> {
            for entry in entries {
                // Native formats are no part of a content identity.
                let native = entry.mime.starts_with("x-os/") || entry.mime.starts_with("x-os:");
                if native || drops.companion(&entry.mime) {
                    continue;
                }
                let limit = clipmonger_core::config::format_class(&entry.mime)
                    .and_then(|class| cfg.monitor.format_limits.get(class))
                    .copied()
                    .filter(|limit| *limit > 0 && *limit <= cfg.monitor.max_bytes);
                match selection.read(&entry.mime, limit.unwrap_or(cfg.monitor.max_bytes)) {
                    Ok(bytes) => payloads.push((entry.mime, bytes)),
                    Err(Error::ReadLimit(_)) if limit.is_some() => drops.record(&entry.mime),
                    // Larger than anything stored with content.
                    Err(Error::ReadLimit(_) | Error::TooLarge(_)) => return Ok(false),
                    Err(error) => return Err(error),
                }
            }
            Ok(true)
        };
        if !read(wanted, &mut drops, &mut payloads)? {
            return Ok(None);
        }
        if !rendering.is_empty()
            && !drops.text
            && !has_text_beside_picture(&payloads, cfg.monitor.drop_blank)
            && !read(rendering, &mut drops, &mut payloads)?
        {
            return Ok(None);
        }
        payloads.retain(|(mime, _)| !drops.companion(mime));
        if nothing_plausible(origin, &mut payloads) {
            return Ok(None);
        }
        Ok(Some(clipmonger_core::hash::content_hash(
            &trim_text_terminators(&payloads),
        )))
    }
}
