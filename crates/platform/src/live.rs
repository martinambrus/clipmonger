//! Replacing the clipboard only while it still holds what was looked at.
//! Used when a clip the user removed is still on the clipboard.

use std::time::Instant;

use crate::types::{CaptureEvent, PayloadMap, Result};

/// Offered next to the empty text a Linux backend leaves behind, so that the
/// capture of it is recognised and dropped before anything is read.
pub const CLEARED_MARKER: &str = "application/x-clipmonger-cleared";

/// What the clipboard is to hold instead.
#[derive(Debug, Clone, Copy)]
pub enum Replacement<'a> {
    /// Nothing. A backend whose clipboard is refilled when it has no owner
    /// publishes [`cleared_payloads`] instead.
    Empty,
    /// These formats.
    Content(&'a [(String, Vec<u8>)]),
}

/// Outcome of [`LiveSelection::replace_if_unchanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replaced {
    /// The replacement is on the clipboard.
    Done,
    /// Something else was copied meanwhile and stays.
    Changed,
    /// The clipboard could not be asked; it may or may not have changed.
    Unknown,
}

/// The empty text of a cleared clipboard, with [`CLEARED_MARKER`].
#[must_use]
pub fn cleared_payloads() -> PayloadMap {
    vec![
        ("text/plain;charset=utf-8".to_string(), Vec::new()),
        ("text/plain".to_string(), Vec::new()),
        (CLEARED_MARKER.to_string(), b"1".to_vec()),
    ]
}

/// The system clipboard as it can be looked at and then replaced.
pub trait LiveClipboard: Send + Sync {
    /// The content at this moment, or `None` when there is none. Every later
    /// call on the returned value gives up at `deadline`.
    ///
    /// # Errors
    /// Returns an error when the clipboard or its owner does not answer.
    fn open(&self, deadline: Instant) -> Result<Option<Box<dyn LiveSelection + '_>>>;

    /// The token of the latest replacement, where the system can name it.
    fn written_token(&self) -> Option<String> {
        None
    }
}

/// One content of the clipboard, named by the token it had when opened.
pub trait LiveSelection {
    /// Offered formats and privacy marking, as a capture would see them. No
    /// content has been read.
    fn event(&self) -> &CaptureEvent;

    /// Read one format of this content, capped at `max_bytes`.
    ///
    /// # Errors
    /// Returns an error when the owner does not deliver it in time.
    fn read(&mut self, mime: &str, max_bytes: u64) -> Result<Vec<u8>>;

    /// Take the token of an earlier observation as this content's. `false`
    /// when it cannot name it. A token that turns out to be stale makes the
    /// replacement report [`Replaced::Changed`].
    fn recall(&mut self, _token: &str) -> bool {
        false
    }

    /// The token that names this content later, where the system can name it.
    fn token(&self) -> Option<String> {
        let event = self.event();
        event
            .selection_indicator
            .clone()
            .or_else(|| event.native_sequence.map(|sequence| sequence.to_string()))
    }

    /// Whether this is the content an earlier observation named `token`. A
    /// look that reads nothing: `true` keeps the content unread.
    fn holds(&self, token: &str) -> bool {
        let event = self.event();
        match (&event.selection_indicator, event.native_sequence) {
            (Some(indicator), _) => indicator == token,
            (None, Some(sequence)) => sequence.to_string() == token,
            (None, None) => false,
        }
    }

    /// Put `with` on the clipboard only while it still holds this content.
    fn replace_if_unchanged(self: Box<Self>, with: Replacement<'_>) -> Replaced;

    /// [`Self::replace_if_unchanged`] where the system numbers its clipboard:
    /// `numbered` gets, before the new content can be seen, its number then,
    /// how many more finishing the write adds to it, and whether all of it was
    /// written. A write that failed halfway is numbered as well: what it did
    /// write stays on the clipboard.
    fn replace_numbered(
        self: Box<Self>,
        with: Replacement<'_>,
        _numbered: &dyn Fn(u32, u32, bool),
    ) -> Replaced {
        self.replace_if_unchanged(with)
    }
}
