//! The live pasteboard, replaced only while its `changeCount` is the one it
//! was looked at with. `NSPasteboard` has no compare-and-write: the count is
//! checked again right before the one call that clears it.

use std::time::Instant;

use clipmonger_platform::denylist::SharedDenylist;
use clipmonger_platform::live::{LiveClipboard, LiveSelection, Replaced, Replacement};
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, Error, FormatOffer, Result};

use crate::foreground::MacForeground;
use crate::mime;
use crate::os;
use crate::transfer::{sequence_of, MacTransfer};

/// macOS [`LiveClipboard`].
pub struct MacLive {
    denylist: SharedDenylist,
}

impl MacLive {
    /// Content is not to be read while a program on `denylist` is in front.
    #[must_use]
    pub fn new(denylist: SharedDenylist) -> Self {
        Self { denylist }
    }
}

impl LiveClipboard for MacLive {
    fn open(&self, deadline: Instant) -> Result<Option<Box<dyn LiveSelection + '_>>> {
        let transfer = MacTransfer::new()?;
        let sequence = sequence_of(os::change_count()?);
        let types = os::types()?;
        if types.is_empty() {
            return Ok(None);
        }
        // The pasteboard does not name who copied. The program in front may
        // have, and keeping its clipboard is the safe answer.
        let denylist = self.denylist.get();
        let ignored_app =
            MacForeground::frontmost_app().is_some_and(|app| app.denylisted(&denylist));
        let event = CaptureEvent {
            source_apps: Vec::new(),
            native_sequence: Some(sequence),
            initial: false,
            selection_indicator: None,
            offers: mime::offers_for(&types, transfer.names())
                .into_iter()
                .map(|mime| FormatOffer {
                    mime,
                    bytes_hint: None,
                })
                .collect(),
            origin: CaptureOrigin::Clipboard,
            sensitive: ignored_app || mime::is_sensitive(&types),
            ignored_app,
        };
        Ok(Some(Box::new(Selection {
            transfer,
            sequence,
            event,
            deadline,
        })))
    }
}

struct Selection {
    transfer: MacTransfer,
    sequence: u32,
    event: CaptureEvent,
    deadline: Instant,
}

/// Run `write` only while the pasteboard is still at `expected`. The plan is
/// built first, so nothing slow sits between the check and the write.
fn replace_at<P>(
    expected: u32,
    plan: impl FnOnce() -> Result<P>,
    current: impl FnOnce() -> Result<isize>,
    write: impl FnOnce(P) -> Result<()>,
) -> Replaced {
    let Ok(plan) = plan() else {
        return Replaced::Unknown;
    };
    match current() {
        Ok(count) if sequence_of(count) == expected => {
            write(plan).map_or(Replaced::Unknown, |()| Replaced::Done)
        }
        Ok(_) => Replaced::Changed,
        Err(_) => Replaced::Unknown,
    }
}

impl LiveSelection for Selection {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }

    fn read(&mut self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        if Instant::now() >= self.deadline {
            return Err(Error::Timeout("pasteboard check ran out of time".into()));
        }
        self.transfer.read_at(self.sequence, mime, max_bytes)
    }

    fn recall(&mut self, token: &str) -> bool {
        token.parse().is_ok_and(|sequence| {
            self.sequence = sequence;
            true
        })
    }

    fn replace_if_unchanged(self: Box<Self>, with: Replacement<'_>) -> Replaced {
        let expected = self.sequence;
        match with {
            Replacement::Empty => {
                replace_at(expected, || Ok(()), os::change_count, |()| os::clear())
            }
            Replacement::Content(payloads) => replace_at(
                expected,
                || self.transfer.plan(payloads),
                os::change_count,
                |plan| os::write(&plan).map(drop),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unchanged_count_is_written_over() {
        let writes = std::cell::Cell::new(0);
        let write = |()| {
            writes.set(writes.get() + 1);
            Ok(())
        };
        let replace = |count: Result<isize>| replace_at(7, || Ok(()), || count, write);
        assert_eq!(replace(Ok(8)), Replaced::Changed);
        assert_eq!(
            replace(Err(Error::Unavailable("gone".into()))),
            Replaced::Unknown
        );
        assert_eq!(writes.get(), 0);
        assert_eq!(replace(Ok(7)), Replaced::Done);
        assert_eq!(writes.get(), 1);
    }

    /// Planning can convert a picture, long enough for another copy to land.
    #[test]
    fn the_count_is_checked_after_the_plan_is_built() {
        let steps = std::cell::RefCell::new(Vec::new());
        let step = |name| steps.borrow_mut().push(name);
        let replaced = replace_at(
            7,
            || {
                step("plan");
                Ok(())
            },
            || {
                step("count");
                Ok(7)
            },
            |()| {
                step("write");
                Ok(())
            },
        );
        assert_eq!(replaced, Replaced::Done);
        assert_eq!(*steps.borrow(), ["plan", "count", "write"]);
    }
}
