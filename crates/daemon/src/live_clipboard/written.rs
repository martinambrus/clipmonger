//! What our own latest write left on the clipboard. Captures cannot tell:
//! we do not store what we write, so without this "paste as plain text" and
//! a macro's `[CLIPBRD]` would give an earlier copy.
//!
//! Recorded where the clipboard is written, not where a paste is intended:
//! typed delivery writes nothing. All of it stays in memory and is dropped
//! as soon as something else is on the clipboard.

use std::cell::Cell;
use std::collections::VecDeque;

use clipmonger_platform::live::{cleared_payloads, CLEARED_MARKER};

use super::{lock, text_identity, DaemonState, IpcError, KNOWN_LIMIT};

type Payloads = Vec<(String, Vec<u8>)>;

thread_local! {
    /// The write this thread began last. A write ends on the thread that
    /// began it, also where the two are apart, as with the extension.
    static LAST_WRITE: Cell<u64> = const { Cell::new(0) };
    /// The write under way puts an earlier value back.
    static RESTORING: Cell<bool> = const { Cell::new(false) };
    /// How many writes had begun when the capture on this thread did.
    static CAPTURE_BEGAN: Cell<Option<u64>> = const { Cell::new(None) };
}

/// What the latest write left; `None` in [`Record`] when captures decide.
#[derive(Clone)]
enum Left {
    /// Under way, or failed.
    Writing(u64),
    /// What we wrote, and the clips it was made from.
    Written {
        write: u64,
        payloads: Payloads,
        clips: Vec<uuid::Uuid>,
    },
    /// What a paste put back.
    Restored(Payloads),
    /// Something that must not be offered came after it.
    Withheld,
}

#[derive(Default)]
pub(super) struct Record {
    left: Option<Left>,
    writes: u64,
    /// Text identities of what we wrote, which a restore may put back.
    ours: VecDeque<String>,
    /// The monitor has not yet reported the latest write.
    echo_due: bool,
    /// A Windows write under way: its number in the echo registry and what
    /// it writes, as the end of the write names only the former.
    #[cfg_attr(not(all(windows, feature = "backend-windows")), allow(dead_code))]
    staged: Option<(u64, Payloads)>,
}

impl Record {
    /// Whether a write began while this thread was reading a copy, which is
    /// then older than what the record says.
    fn newer_than_capture(&self) -> bool {
        CAPTURE_BEGAN
            .get()
            .is_some_and(|writes| writes != self.writes)
    }

    /// What was written, not the count of writes.
    pub(super) fn forget_content(&mut self) {
        self.left = None;
        self.ours.clear();
        self.staged = None;
    }

    fn withhold(&mut self) {
        self.left = Some(Left::Withheld);
        self.ours.clear();
        self.staged = None;
    }
}

/// What may be taken from the clipboard.
pub(crate) enum OnClipboard {
    /// It may hold something that must not be offered.
    MayNot,
    /// Nothing to take.
    Nothing,
    Holds {
        payloads: Payloads,
        /// The clips it was made from, if any.
        clips: Vec<uuid::Uuid>,
    },
}

/// Whether `payloads` are those of an emptied clipboard.
pub(crate) fn is_cleared(payloads: &[(String, Vec<u8>)]) -> bool {
    payloads.iter().any(|(mime, _)| mime == CLEARED_MARKER)
}

/// Run the write of a restore. It may put a refused copy back, so it must
/// at no moment count as something we wrote.
#[cfg_attr(not(any(linux_x11, macos_backend)), allow(dead_code))]
pub(super) fn restoring<T>(write: impl FnOnce() -> T) -> T {
    let before = RESTORING.replace(true);
    let done = write();
    RESTORING.set(before);
    done
}

impl DaemonState {
    /// A write to the clipboard begins. Returns its number.
    pub(crate) fn begin_write(&self) -> u64 {
        let mut record = lock(&self.live.record);
        record.writes += 1;
        let write = record.writes;
        record.left = Some(Left::Writing(write));
        record.echo_due = true;
        record.staged = None;
        LAST_WRITE.set(write);
        write
    }

    /// How many writes have begun.
    pub(crate) fn writes_begun(&self) -> u64 {
        lock(&self.live.record).writes
    }

    /// Run the reading and storing of a copy the monitor reported.
    pub(crate) fn during_capture<T>(&self, capture: impl FnOnce() -> T) -> T {
        Self::during_capture_since(self.writes_begun(), capture)
    }

    /// [`Self::during_capture`] for a copy that began to arrive when `writes`
    /// writes had begun.
    pub(crate) fn during_capture_since<T>(writes: u64, capture: impl FnOnce() -> T) -> T {
        let before = CAPTURE_BEGAN.replace(Some(writes));
        let done = capture();
        CAPTURE_BEGAN.set(before);
        done
    }

    /// The write `write` put `payloads` on the clipboard. Anything that
    /// happened since it began is newer and stays.
    pub(crate) fn wrote_clipboard(&self, write: u64, payloads: &[(String, Vec<u8>)]) {
        if RESTORING.get() {
            return;
        }
        let clips = self.clips_of(payloads);
        let mut record = lock(&self.live.record);
        if !matches!(record.left, Some(Left::Writing(current)) if current == write) {
            return;
        }
        if let Some(text) = text_identity(payloads) {
            record.ours.retain(|known| *known != text);
            record.ours.push_front(text);
            record.ours.truncate(KNOWN_LIMIT);
        }
        record.left = Some(Left::Written {
            write,
            payloads: payloads.to_vec(),
            clips,
        });
    }

    /// The extension says it wrote one format of `payloads`.
    #[cfg(linux_wayland)]
    pub(crate) fn wrote_by_extension(&self, payloads: &[(String, Vec<u8>)]) {
        if let Some((mime, bytes)) = crate::popup::assist_payload(payloads) {
            self.wrote_clipboard(LAST_WRITE.get(), &[(mime.to_string(), bytes.to_vec())]);
        }
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    pub(crate) fn stage_write(&self, id: u64, payloads: &[(String, Vec<u8>)]) {
        lock(&self.live.record).staged = Some((id, payloads.to_vec()));
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    pub(crate) fn staged_written(&self, id: u64) {
        let staged = lock(&self.live.record)
            .staged
            .take_if(|(staged, _)| *staged == id);
        if let Some((_, payloads)) = staged {
            self.wrote_clipboard(LAST_WRITE.get(), &payloads);
        }
    }

    /// The clip `id` was put back after a removal, by this thread's write.
    /// The GNOME extension reports no other success of it.
    pub(super) fn put_back(&self, id: uuid::Uuid, payloads: &[(String, Vec<u8>)]) {
        let last = LAST_WRITE.get();
        let mut record = lock(&self.live.record);
        if matches!(record.left, Some(Left::Writing(write) | Left::Written { write, .. }) if write == last)
        {
            record.left = Some(Left::Written {
                write: last,
                payloads: payloads.to_vec(),
                clips: vec![id],
            });
        }
    }

    /// A restore of this thread was made.
    pub(super) fn restored_clipboard(&self, payloads: &[(String, Vec<u8>)]) {
        let mut record = lock(&self.live.record);
        if matches!(record.left, Some(Left::Writing(write)) if write == LAST_WRITE.get()) {
            record.left = Some(Left::Restored(payloads.to_vec()));
        }
    }

    pub(crate) fn clipboard_emptied(&self) {
        let mut record = lock(&self.live.record);
        record.left = Some(Left::Written {
            write: record.writes,
            payloads: cleared_payloads(),
            clips: Vec::new(),
        });
    }

    /// Somebody else left the clipboard empty. It is no copy, so only this
    /// record changes; a write of ours under way is newer.
    pub(crate) fn clipboard_found_empty(&self) {
        let mut record = lock(&self.live.record);
        if !matches!(record.left, Some(Left::Writing(_))) {
            record.left = Some(Left::Written {
                write: record.writes,
                payloads: cleared_payloads(),
                clips: Vec::new(),
            });
        }
    }

    /// A copy was stored, which the captures describe.
    pub(crate) fn clipboard_stored(&self) {
        let mut record = lock(&self.live.record);
        if record.newer_than_capture() {
            return;
        }
        record.left = None;
        record.staged = None;
    }

    /// A copy was refused, not read, or made while paused.
    pub(crate) fn clipboard_withheld(&self) {
        lock(&self.live.record).withhold();
    }

    /// A copy that history already holds was seen on the clipboard.
    pub(crate) fn clipboard_seen(&self, payloads: &[(String, Vec<u8>)]) {
        let clips = self.clips_of(payloads);
        let mut record = lock(&self.live.record);
        if record.newer_than_capture() {
            return;
        }
        record.left = Some(Left::Written {
            write: record.writes,
            payloads: payloads.to_vec(),
            clips,
        });
    }

    /// The monitor reported our latest write.
    pub(crate) fn echo_seen(&self) {
        lock(&self.live.record).echo_due = false;
    }

    /// The monitor reported a change while paused. `ours` says that one of
    /// our writes is expected: the first report after it is that one.
    pub(crate) fn seen_while_paused(&self, ours: bool) {
        let mut record = lock(&self.live.record);
        if !(ours && std::mem::take(&mut record.echo_due)) {
            record.withhold();
        }
    }

    /// The clips of the latest observation or write of this content.
    fn clips_of(&self, payloads: &[(String, Vec<u8>)]) -> Vec<uuid::Uuid> {
        let text = text_identity(payloads);
        let hashes = self.written_hashes(payloads);
        lock(&self.live.known)
            .iter()
            .find(|known| {
                !known.ids.is_empty()
                    && ((text.is_some() && known.text == text)
                        || known.hashes.iter().any(|hash| hashes.contains(hash)))
            })
            .map(|known| known.ids.clone())
            .unwrap_or_default()
    }

    /// What "paste as plain text" and a macro may take from the clipboard.
    /// Without `read` a stored clip is only named, its content not loaded.
    pub(crate) fn on_clipboard(&self, read: bool) -> Result<OnClipboard, IpcError> {
        if self.capture_paused()? {
            return Ok(OnClipboard::MayNot);
        }
        // A refused mouse selection says nothing about the clipboard.
        let skipped = || {
            self.last_skip
                .lock()
                .map_or(true, |slot| slot.is_some_and(|note| !note.selection))
        };
        // Not held while the store is read.
        let (left, ours) = {
            let record = lock(&self.live.record);
            let ours = match &record.left {
                Some(Left::Restored(payloads)) => {
                    text_identity(payloads).is_some_and(|text| record.ours.contains(&text))
                }
                _ => false,
            };
            (record.left.clone(), ours)
        };
        let (payloads, clips) = match left {
            None if skipped() => return Ok(OnClipboard::MayNot),
            None => return self.clip_held(read),
            Some(Left::Writing(_) | Left::Withheld) => return Ok(OnClipboard::MayNot),
            Some(Left::Written {
                payloads, clips, ..
            }) => (payloads, clips),
            // A restore also puts back what was never accepted: offer only
            // what we wrote ourselves, or what history holds.
            Some(Left::Restored(payloads)) => {
                if !(ours || is_cleared(&payloads) || !skipped() && self.stored(&payloads)) {
                    return Ok(OnClipboard::MayNot);
                }
                let clips = self.clips_of(&payloads);
                (payloads, clips)
            }
        };
        if !clips.is_empty() && self.live_clips(&clips).len() != clips.len() {
            return Ok(OnClipboard::Nothing);
        }
        Ok(OnClipboard::Holds { payloads, clips })
    }

    fn stored(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        let hashes = self.written_hashes(payloads);
        self.store_read().is_ok_and(|guard| {
            guard.as_ref().is_some_and(|store| {
                hashes
                    .iter()
                    .any(|hash| store.has_live_content(hash).unwrap_or(false))
            })
        })
    }

    /// The content of the clip the captures name.
    fn clip_held(&self, read: bool) -> Result<OnClipboard, IpcError> {
        // Before the store is locked: it may read the history itself.
        let Some(id) = self.clip_on_clipboard()? else {
            return Ok(OnClipboard::Nothing);
        };
        if !read {
            return Ok(OnClipboard::Holds {
                payloads: Vec::new(),
                clips: vec![id],
            });
        }
        let clip = self.with_store(|store| {
            store
                .get_clip(id)
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })?;
        Ok(clip
            .filter(|(clip, payloads)| !clip.removed && !payloads.is_empty())
            .map_or(OnClipboard::Nothing, |(_, payloads)| OnClipboard::Holds {
                payloads,
                clips: vec![id],
            }))
    }
}

#[cfg(all(test, any(linux_x11, linux_wayland, macos_backend)))]
#[path = "written_tests.rs"]
mod tests;
