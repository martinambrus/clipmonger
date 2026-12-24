//! The live clipboard, replaced only while its sequence number is the one it
//! was looked at with. Comparing and writing happen with the clipboard open,
//! so no other program can copy in between.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use clipmonger_platform::live::{LiveClipboard, LiveSelection, Replaced, Replacement};
use clipmonger_platform::types::{CaptureEvent, Error, Result};

use crate::capture_policy::CapturePolicy;
use crate::clip_orchestrator::same_sequence;

/// Windows [`LiveClipboard`].
pub struct WinLive {
    policy: CapturePolicy,
    written: Mutex<Option<u32>>,
}

impl WinLive {
    /// Programs `policy` refuses are never read.
    #[must_use]
    pub fn new(policy: CapturePolicy) -> Self {
        Self {
            policy,
            written: Mutex::new(None),
        }
    }
}

impl LiveClipboard for WinLive {
    fn open(&self, deadline: Instant) -> Result<Option<Box<dyn LiveSelection + '_>>> {
        let event = crate::monitor::current_event(
            &self.policy,
            &crate::capture_policy::RefusedCopy::shared(),
        )?;
        if event.offers.is_empty() {
            return Ok(None);
        }
        Ok(Some(Box::new(Selection {
            live: self,
            sequence: event.native_sequence,
            event,
            deadline,
        })))
    }

    fn written_token(&self) -> Option<String> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map(|sequence| sequence.to_string())
    }
}

fn current_sequence() -> Option<u32> {
    clipboard_win::raw::seq_num().map(std::num::NonZeroU32::get)
}

struct Selection<'a> {
    live: &'a WinLive,
    sequence: Option<u32>,
    event: CaptureEvent,
    deadline: Instant,
}

impl Selection<'_> {
    fn in_time(&self) -> Result<()> {
        if Instant::now() < self.deadline {
            Ok(())
        } else {
            Err(Error::Timeout("clipboard check ran out of time".into()))
        }
    }
}

impl LiveSelection for Selection<'_> {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }

    fn read(&mut self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        self.in_time()?;
        crate::transfer::imp::with_open("read", || {
            if !same_sequence(self.sequence, current_sequence()) {
                return Err(Error::Unavailable("the clipboard changed".into()));
            }
            let bytes = crate::transfer::read_open(mime, max_bytes)?;
            // A delayed format moves the number when its owner renders it,
            // and nobody else can while the clipboard is open here.
            self.sequence = current_sequence();
            Ok(bytes)
        })
    }

    fn recall(&mut self, token: &str) -> bool {
        match token.parse() {
            Ok(sequence) if sequence != 0 => {
                self.sequence = Some(sequence);
                true
            }
            _ => false,
        }
    }

    fn replace_if_unchanged(self: Box<Self>, with: Replacement<'_>) -> Replaced {
        self.replace_numbered(with, &|_, _, _| {})
    }

    fn replace_numbered(
        self: Box<Self>,
        with: Replacement<'_>,
        numbered: &dyn Fn(u32, u32, bool),
    ) -> Replaced {
        let Some(expected) = self.sequence.filter(|_| self.in_time().is_ok()) else {
            return Replaced::Unknown;
        };
        let payloads = match with {
            Replacement::Empty => &[][..],
            Replacement::Content(payloads) => payloads,
        };
        let mut closed_as = None;
        let outcome = crate::transfer::WinTransfer::new().replace_at(
            expected,
            payloads,
            |open, synthesised, whole| {
                numbered(open, synthesised, whole);
                closed_as = Some(open.wrapping_add(synthesised));
            },
        );
        if matches!(outcome, Ok(true)) {
            *self
                .live
                .written
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = closed_as;
        }
        match outcome {
            Ok(true) => Replaced::Done,
            Ok(false) => Replaced::Changed,
            Err(_) => Replaced::Unknown,
        }
    }
}
