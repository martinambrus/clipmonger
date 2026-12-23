//! The live pasteboard, replaced only while its `changeCount` is the one it
//! was looked at with. `NSPasteboard` has no compare-and-write: the count is
//! checked again right before the one call that clears it.

use std::time::Instant;

use clipmonger_platform::live::{LiveClipboard, LiveSelection, Replaced, Replacement};
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, Error, FormatOffer, Result};

use crate::mime;
use crate::os;
use crate::transfer::{sequence_of, MacTransfer};

/// macOS [`LiveClipboard`].
pub struct MacLive;

impl LiveClipboard for MacLive {
    fn open(&self, deadline: Instant) -> Result<Option<Box<dyn LiveSelection + '_>>> {
        let transfer = MacTransfer::new()?;
        let sequence = sequence_of(os::change_count()?);
        let types = os::types()?;
        if types.is_empty() {
            return Ok(None);
        }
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
            sensitive: mime::is_sensitive(&types),
            ignored_app: false,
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

/// Run `write` only while the pasteboard is still at `expected`.
fn replace_at(
    expected: u32,
    current: &Result<isize>,
    write: impl FnOnce() -> Result<()>,
) -> Replaced {
    match current {
        Ok(count) if sequence_of(*count) == expected => {
            write().map_or(Replaced::Unknown, |()| Replaced::Done)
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
        replace_at(self.sequence, &os::change_count(), || match with {
            Replacement::Empty => os::clear(),
            Replacement::Content(payloads) => self.transfer.write_counted(payloads).map(drop),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unchanged_count_is_written_over() {
        let writes = std::cell::Cell::new(0);
        let write = || {
            writes.set(writes.get() + 1);
            Ok(())
        };
        assert_eq!(replace_at(7, &Ok(8), write), Replaced::Changed);
        assert_eq!(
            replace_at(7, &Err(Error::Unavailable("gone".into())), write),
            Replaced::Unknown
        );
        assert_eq!(writes.get(), 0);
        assert_eq!(replace_at(7, &Ok(7), write), Replaced::Done);
        assert_eq!(writes.get(), 1);
    }
}
