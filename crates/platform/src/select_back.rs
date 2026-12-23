//! "Select what was pasted": Shift+Left once per pasted grapheme. A selection
//! in the wrong place is destroyed by the next keystroke, so the presses go in
//! chunks and stop as soon as the target is no longer safe to type into.

use std::time::Duration;

use crate::types::Result;

/// Presses sent between two checks of the target.
pub const CHUNK: usize = 50;
/// How long held modifiers may take to be released before the first press.
pub const FIRST_WAIT: Duration = Duration::from_millis(750);
/// The same between chunks, where the user has already started on something else.
pub const NEXT_WAIT: Duration = Duration::from_millis(50);

/// Press Shift+Left `count` times through `press` (a number of presses with
/// Shift held). `ready` waits up to the given time for the modifiers to be up
/// and says whether the target still has the focus. Returns the presses sent.
pub fn select_back(
    count: usize,
    mut ready: impl FnMut(Duration) -> bool,
    mut press: impl FnMut(usize) -> Result<()>,
) -> usize {
    let mut sent = 0;
    let mut wait = FIRST_WAIT;
    while sent < count && ready(wait) {
        let presses = CHUNK.min(count - sent);
        if press(presses).is_err() {
            break;
        }
        sent += presses;
        wait = NEXT_WAIT;
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Error;

    #[test]
    fn sends_every_press_in_checked_chunks() {
        let mut waits = Vec::new();
        let mut chunks = Vec::new();
        let sent = select_back(
            2 * CHUNK + 3,
            |wait| {
                waits.push(wait);
                true
            },
            |n| {
                chunks.push(n);
                Ok(())
            },
        );
        assert_eq!(sent, 2 * CHUNK + 3);
        assert_eq!(chunks, [CHUNK, CHUNK, 3]);
        assert_eq!(waits, [FIRST_WAIT, NEXT_WAIT, NEXT_WAIT]);
    }

    #[test]
    fn a_target_that_is_not_ready_gets_nothing() {
        let sent = select_back(5, |_| false, |_| panic!("no press"));
        assert_eq!(sent, 0);
    }

    #[test]
    fn a_focus_change_between_chunks_stops_the_presses() {
        let mut checks = 0;
        let mut chunks = 0;
        let sent = select_back(
            3 * CHUNK,
            |_| {
                checks += 1;
                checks == 1
            },
            |_| {
                chunks += 1;
                Ok(())
            },
        );
        assert_eq!((sent, chunks), (CHUNK, 1));
    }

    #[test]
    fn a_failed_press_stops() {
        let sent = select_back(3 * CHUNK, |_| true, |_| Err(Error::Io("x".into())));
        assert_eq!(sent, 0);
    }
}
