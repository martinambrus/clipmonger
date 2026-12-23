//! Server-side selection tracking; never asks the selection owner to convert data.
use clipmonger_platform::types::{CaptureOrigin, Result};
use x11rb14::connection::Connection as _;
use x11rb14::protocol::{xfixes, xproto, Event};
use x11rb14::rust_connection::RustConnection;

use crate::session::{self, Atoms};

pub(crate) struct SelectionWatch {
    conn: RustConnection,
    clipboard: xproto::Atom,
    primary: xproto::Atom,
    state: SelectionState,
    failed: bool,
}

#[derive(Default)]
struct SelectionState {
    latest: [Option<Stamp>; 2],
    revision: [u64; 2],
}

impl SelectionState {
    fn observe(&mut self, slot: usize, owner: xproto::Window, timestamp: u32) {
        if self.latest[slot]
            .as_ref()
            .is_some_and(|stamp| stamp.owner == owner && stamp.timestamp == timestamp)
        {
            return;
        }
        self.revision[slot] = self.revision[slot].wrapping_add(1);
        self.latest[slot] = Some(Stamp {
            owner,
            timestamp,
            revision: self.revision[slot],
        });
    }

    fn snapshot(&self, slot: usize, owner: xproto::Window) -> Option<(String, u64)> {
        let stamp = self.latest[slot].as_ref()?;
        (owner != 0 && stamp.owner == owner).then(|| {
            (
                selection_token(stamp.owner, stamp.timestamp),
                stamp.revision,
            )
        })
    }
    fn guard_snapshot(&self, slot: usize, owner: xproto::Window) -> Option<(String, u64)> {
        // An empty selection proves a change to the read guard, but cannot authorize a picture.
        if owner == 0 {
            Some((selection_token(0, 0), self.revision[slot]))
        } else {
            self.snapshot(slot, owner)
        }
    }
}

struct Stamp {
    owner: xproto::Window,
    timestamp: u32,
    revision: u64,
}

pub(crate) fn selection_token(owner: xproto::Window, timestamp: u32) -> String {
    format!("owner:{owner}-ts:{timestamp}")
}

impl SelectionWatch {
    /// Set the watch up on a helper thread: a server that stops answering
    /// must not hold the serving loop.
    pub(crate) fn connect(display: Option<&str>) -> Result<Self> {
        let display = display.map(str::to_string);
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("x11-watch-setup".into())
            .spawn(move || {
                let _ = send.send(Self::set_up(display.as_deref()));
            })
            .map_err(session_error)?;
        receive
            .recv_timeout(session::TRANSFER_TIMEOUT)
            .map_err(session_error)?
    }

    fn set_up(display: Option<&str>) -> Result<Self> {
        let (conn, screen) = session::connect(display)?;
        let win = session::create_window(&conn, screen)?;
        let atoms = Atoms::intern(&conn)?;
        xfixes::query_version(&conn, 5, 0)
            .map_err(session_error)?
            .reply()
            .map_err(session_error)?;
        for selection in [atoms.clipboard, atoms.primary] {
            xfixes::select_selection_input(
                &conn,
                win,
                selection,
                xfixes::SelectionEventMask::SET_SELECTION_OWNER
                    | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE,
            )
            .map_err(session_error)?
            .check()
            .map_err(session_error)?;
        }
        Ok(Self {
            conn,
            clipboard: atoms.clipboard,
            primary: atoms.primary,
            state: SelectionState::default(),
            failed: false,
        })
    }

    pub(crate) fn snapshot(
        &mut self,
        origin: CaptureOrigin,
        deadline: std::time::Instant,
    ) -> Option<(String, u64)> {
        self.read_snapshot(origin, deadline, false)
    }

    pub(crate) fn guard_snapshot(
        &mut self,
        origin: CaptureOrigin,
        deadline: std::time::Instant,
    ) -> Option<(String, u64)> {
        self.read_snapshot(origin, deadline, true)
    }

    fn read_snapshot(
        &mut self,
        origin: CaptureOrigin,
        deadline: std::time::Instant,
        allow_empty: bool,
    ) -> Option<(String, u64)> {
        let (index, selection) = match origin {
            CaptureOrigin::Clipboard => (0, self.clipboard),
            CaptureOrigin::Primary => (1, self.primary),
        };
        // This server round trip fences all earlier XFixes notifications. It
        // does not request any target or property from the clipboard owner.
        let reply = xproto::get_selection_owner(&self.conn, selection)
            .ok()
            .and_then(|cookie| session::reply_before(&self.conn, cookie, deadline));
        let Some(reply) = reply else {
            self.failed = true;
            return None;
        };
        let owner = reply.owner;
        self.drain_pending()?;
        if allow_empty && owner == 0 {
            return self.state.guard_snapshot(index, owner);
        }
        self.snapshot_owner(index, owner)
    }

    pub(crate) fn subscription_snapshot(&mut self, owner: xproto::Window) -> Option<(String, u64)> {
        self.drain_pending()?;
        self.snapshot_owner(0, owner)
    }

    fn snapshot_owner(&mut self, index: usize, owner: xproto::Window) -> Option<(String, u64)> {
        if self.state.latest[index].is_none() && owner != 0 {
            // Subscription snapshots share this seed with the monitor. It is
            // never used to authorize an event with an unknown timestamp.
            self.state.observe(index, owner, 0);
        }
        self.state.snapshot(index, owner)
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    pub(crate) fn drain_pending(&mut self) -> Option<()> {
        // A busy owner must not monopolize the serving worker. An incomplete
        // batch also refuses the picture until the pending changes are known.
        for _ in 0..MAX_PENDING_EVENTS {
            let event = match self.conn.poll_for_event() {
                Ok(Some(event)) => event,
                Ok(None) => return Some(()),
                Err(_) => {
                    self.failed = true;
                    return None;
                }
            };
            if let Event::XfixesSelectionNotify(event) = event {
                let slot = usize::from(event.selection != self.clipboard);
                let owner = if event.subtype == xfixes::SelectionEvent::SET_SELECTION_OWNER {
                    event.owner
                } else {
                    0
                };
                self.state.observe(slot, owner, event.selection_timestamp);
            }
        }
        None
    }
}

const MAX_PENDING_EVENTS: usize = 256;

fn session_error(error: impl std::fmt::Display) -> clipmonger_platform::types::Error {
    clipmonger_platform::types::Error::Unavailable(format!("x11 selection watch: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_never_answers_fails_setup_in_time() {
        let (listener, number) = (100..200u16)
            .find_map(|number| {
                let listener = std::net::TcpListener::bind(("127.0.0.1", 6000 + number)).ok()?;
                Some((listener, number))
            })
            .expect("a free TCP display port");
        std::thread::spawn(move || {
            // Keep every client open so that none of them sees an EOF.
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });
        let (send, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let display = format!("127.0.0.1:{number}");
            let _ = send.send(SelectionWatch::connect(Some(&display)).map(drop));
        });
        let outcome = result.recv_timeout(std::time::Duration::from_secs(8));
        assert!(matches!(outcome, Ok(Err(_))), "{outcome:?}");
    }

    #[test]
    fn an_observed_empty_selection_is_distinct_from_an_unavailable_watch() {
        let mut state = SelectionState::default();
        state.observe(0, 10, 123);
        assert_eq!(state.guard_snapshot(0, 0), Some((selection_token(0, 0), 1)));
        assert_eq!(state.snapshot(0, 0), None);
    }

    #[test]
    fn office_split_owner_without_timestamp_uses_server_notification() {
        let mut state = SelectionState::default();
        assert_eq!(state.snapshot(0, 10), None);
        state.observe(0, 10, 123);
        assert_eq!(state.snapshot(0, 10), Some(("owner:10-ts:123".into(), 1)));
        assert_eq!(state.snapshot(0, 11), None);
        assert_eq!(state.snapshot(0, 0), None);
        assert_eq!(state.snapshot(1, 10), None);
    }

    #[test]
    fn office_split_same_owner_timestamp_is_the_same_selection() {
        let mut state = SelectionState::default();
        state.observe(0, 10, 123);
        let before = state.snapshot(0, 10);
        state.observe(0, 10, 123);
        assert_eq!(state.snapshot(0, 10), before);
        state.observe(0, 11, 123);
        assert_ne!(state.snapshot(0, 11), before);
    }

    #[test]
    fn office_split_primary_change_does_not_change_clipboard_revision() {
        let mut state = SelectionState::default();
        state.observe(0, 10, 123);
        let before = state.snapshot(0, 10);
        state.observe(1, 20, 200);
        assert_eq!(state.snapshot(0, 10), before);
        state.observe(0, 10, 124);
        assert_eq!(state.snapshot(0, 10).unwrap().1, before.unwrap().1 + 1);
    }
}
