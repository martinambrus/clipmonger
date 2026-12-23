//! Removing a clip also removes it from the live clipboard.
//!
//! The clipboard is emptied only when it provably holds a removed clip: by a
//! token recorded when it got there, or by reading it and finding exactly that
//! content. Anything else, and any doubt, leaves it alone.

use std::collections::{HashSet, VecDeque};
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
}

/// What the capture being handled read.
#[derive(Default)]
struct Note {
    hashes: Vec<String>,
    text: Option<String>,
    companion: Option<uuid::Uuid>,
}

/// The clips a removal takes away.
#[derive(Default)]
struct Doomed {
    ids: Vec<uuid::Uuid>,
    hashes: HashSet<String>,
    texts: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Live {
    route: RwLock<Option<(&'static str, Arc<dyn LiveClipboard>)>>,
    /// Held while the clipboard is checked and written.
    step: Mutex<()>,
    known: Mutex<VecDeque<Known>>,
    /// Texts of removed clips that a paste must not restore.
    removed_texts: Mutex<HashSet<String>>,
    note: Mutex<Note>,
}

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
        let mut known = lock(&self.known);
        known.push_front(entry);
        known.truncate(KNOWN_LIMIT);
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
    pub fn use_x11_live_clipboard(&self, denylist: Vec<String>) {
        if super::x11_session() {
            let clipboard = clipmonger_backend_x11::X11Live::new(None, denylist);
            self.set_live_clipboard("x11", Arc::new(clipboard));
        }
    }

    /// On a compositor with data-control, empty its clipboard.
    #[cfg(linux_wayland)]
    pub fn use_wayland_live_clipboard(&self) {
        self.set_live_clipboard("wayland", Arc::new(clipmonger_backend_wayland::WlLive));
    }

    /// The latest capture was stored: record what the clipboard holds.
    pub(super) fn remember_capture(&self, token: Option<String>) {
        let Some((id, _)) = lock(&self.last_captured).clone() else {
            return;
        };
        let note = std::mem::take(&mut *lock(&self.live.note));
        let mut ids = vec![id];
        ids.extend(note.companion);
        self.live.remember(Known {
            ids,
            hashes: note.hashes,
            text: note.text,
            token,
            restored: false,
        });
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
        self.live.remember(Known {
            ids: ids.to_vec(),
            hashes: self.written_hashes(payloads),
            text: text_identity(payloads),
            token: None,
            restored: false,
        });
    }

    #[cfg_attr(not(linux_x11), allow(dead_code))]
    /// A paste puts the previous value back through `write`, unless that is
    /// the content of a clip removed meanwhile.
    pub(super) fn restore_write<E>(
        &self,
        payloads: &[(String, Vec<u8>)],
        write: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let _step = lock(&self.live.step);
        let text = text_identity(payloads);
        if text
            .as_ref()
            .is_some_and(|text| lock(&self.live.removed_texts).contains(text))
        {
            return Ok(());
        }
        write()?;
        self.live.remember(Known {
            ids: Vec::new(),
            hashes: self.written_hashes(payloads),
            text,
            token: None,
            restored: true,
        });
        Ok(())
    }

    /// Run `remove` for the clips `only` (every unpinned one for `None`),
    /// then empty the clipboard if it holds one of them. The second value is
    /// `emptied`, `kept` or `unknown`.
    pub(super) fn removing<T>(
        &self,
        only: Option<&[uuid::Uuid]>,
        remove: impl FnOnce() -> Result<T, IpcError>,
    ) -> Result<(T, &'static str), IpcError> {
        // Looked at first: the content is erased by the removal. A failure
        // here must not stop it.
        let doomed = self.doomed(only);
        let removed = remove()?;
        let status = match doomed {
            Some(doomed) if doomed.ids.is_empty() => "kept",
            Some(doomed) => self.empty_clipboard_of(&doomed),
            None => "unknown",
        };
        Ok((removed, status))
    }

    fn doomed(&self, only: Option<&[uuid::Uuid]>) -> Option<Doomed> {
        let restoring = self.config.lock().ok()?.popup.restore_clipboard;
        let guard = self.store_read().ok()?;
        let store = guard.as_ref()?;
        let mut doomed = Doomed::default();
        for (id, hash) in store.live_identities(only).ok()? {
            doomed.ids.push(id);
            let canonical = clipmonger_core::hash::is_canonical_hash(&hash);
            if canonical {
                doomed.hashes.insert(hash);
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
                        .insert(clipmonger_core::hash::content_hash(&payloads));
                }
                doomed.texts.extend(text_identity(&payloads));
            }
        }
        lock(&self.live.removed_texts).extend(doomed.texts.iter().cloned());
        Some(doomed)
    }

    fn empty_clipboard_of(&self, doomed: &Doomed) -> &'static str {
        let route = self.live.route.read().ok().and_then(|route| route.clone());
        let Some((origin, clipboard)) = route else {
            return "unknown";
        };
        let _step = lock(&self.live.step);
        let deadline = Instant::now() + STEP_DEADLINE;
        match self.replace_removed(origin, clipboard.as_ref(), doomed, deadline) {
            Ok(Replaced::Done) => {
                self.forget_last_capture();
                "emptied"
            }
            Ok(Replaced::Changed) => "kept",
            Ok(Replaced::Unknown) | Err(_) => "unknown",
        }
    }

    /// [`Replaced::Changed`] stands for every reason to leave it alone.
    fn replace_removed(
        &self,
        origin: &str,
        clipboard: &dyn LiveClipboard,
        doomed: &Doomed,
        deadline: Instant,
    ) -> Result<Replaced, Error> {
        let removed = |ids: &[uuid::Uuid]| ids.iter().any(|id| doomed.ids.contains(id));
        let tokens: Vec<String> = lock(&self.live.known)
            .iter()
            .filter(|known| removed(&known.ids))
            .filter_map(|known| known.token.clone())
            .collect();
        for token in tokens {
            let Some(mut selection) = clipboard.open(deadline)? else {
                return Ok(Replaced::Changed);
            };
            if selection.recall(&token) {
                match selection.replace_if_unchanged(Replacement::Empty) {
                    Replaced::Changed => break,
                    done => return Ok(done),
                }
            }
        }
        let Some(mut selection) = clipboard.open(deadline)? else {
            return Ok(Replaced::Changed);
        };
        let Some(hash) = self.live_identity(origin, selection.as_mut())? else {
            return Ok(Replaced::Changed);
        };
        let survives = self
            .store_read()
            .ok()
            .and_then(|guard| guard.as_ref()?.has_live_content(&hash).ok());
        if survives != Some(false) {
            return Ok(Replaced::Changed);
        }
        let held = doomed.hashes.contains(&hash)
            || lock(&self.live.known).iter().any(|known| {
                known.hashes.contains(&hash)
                    && (removed(&known.ids)
                        || (known.restored
                            && known
                                .text
                                .as_ref()
                                .is_some_and(|text| doomed.texts.contains(text))))
            });
        if !held {
            return Ok(Replaced::Changed);
        }
        Ok(selection.replace_if_unchanged(Replacement::Empty))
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
        if event.sensitive || cleared {
            return Ok(None);
        }
        let cfg = self
            .config
            .lock()
            .map_err(|_| Error::Unavailable("config state poisoned".into()))?
            .clone();
        let mut wanted = wanted_offers(&event, &cfg);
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
