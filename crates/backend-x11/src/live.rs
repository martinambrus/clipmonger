//! The live `CLIPBOARD`, replaced only while its content is unchanged.
//!
//! The replacement is claimed as of a server time no later than the last
//! check, never `CurrentTime`: the server ignores a claim older than the last
//! change of the selection.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use clipmonger_platform::denylist::SharedDenylist;
use clipmonger_platform::live::{
    cleared_payloads, LiveClipboard, LiveSelection, Replaced, Replacement,
};
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, Error, Result, PASSWORD_HINT};
use x11rb14::connection::Connection as _;
use x11rb14::protocol::xfixes;
use x11rb14::protocol::xproto::{self, Window};
use x11rb14::protocol::Event;
use x11rb14::rust_connection::RustConnection;

use crate::session::{self, Atoms, DeferredQueue};
use crate::transfer::X11Transfer;

/// X11 [`LiveClipboard`].
pub struct X11Live {
    display: Option<String>,
    denylist: SharedDenylist,
    /// Serves what was put on the clipboard for as long as it is there.
    owner: Mutex<Option<X11Transfer>>,
}

impl X11Live {
    /// Use `display` (or `$DISPLAY`); programs on `denylist` are never read.
    #[must_use]
    pub fn new(display: Option<&str>, denylist: impl Into<SharedDenylist>) -> Self {
        Self {
            display: session::display_name(display),
            denylist: denylist.into(),
            owner: Mutex::new(None),
        }
    }

    /// Claim the clipboard for `payloads` as of `time`.
    fn publish(&self, time: u32, payloads: &[(String, Vec<u8>)]) -> Result<bool> {
        let mut owner = self
            .owner
            .lock()
            .map_err(|_| Error::Unavailable("x11 clipboard owner unavailable".into()))?;
        if owner
            .as_ref()
            .is_some_and(|owner| !matches!(owner.serving_health(), Ok(true)))
        {
            *owner = None;
        }
        if owner.is_none() {
            *owner = Some(X11Transfer::connect(self.display.as_deref())?);
        }
        owner
            .as_ref()
            .ok_or_else(|| Error::Unavailable("x11 clipboard owner unavailable".into()))?
            .write_at(time, payloads)
    }
}

impl LiveClipboard for X11Live {
    fn open(&self, deadline: Instant) -> Result<Option<Box<dyn LiveSelection + '_>>> {
        let (conn, screen) = session::connect(self.display.as_deref())?;
        let atoms = Atoms::intern(&conn)?;
        let win = session::create_window(&conn, screen)?;
        session::mark_reader(&conn, &atoms, win);
        watch_changes(&conn, win, atoms.clipboard, deadline)?;
        let mut selection = Selection {
            live: self,
            conn,
            atoms,
            win,
            owner: 0,
            time: 0,
            changed: false,
            deadline,
            deferred: DeferredQueue::new(),
            event: CaptureEvent {
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: Vec::new(),
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
                ignored_app: false,
            },
        };
        // Taken before the owner is asked: a copy made from here on is newer.
        selection.time = selection.server_time()?;
        selection.owner = session::selection_owner(&selection.conn, selection.atoms.clipboard);
        if selection.owner == 0 {
            return Ok(None);
        }
        selection.describe()?;
        Ok(Some(Box::new(selection)))
    }
}

/// Report every later change of `selection` to `win`.
fn watch_changes(
    conn: &RustConnection,
    win: Window,
    selection: xproto::Atom,
    deadline: Instant,
) -> Result<()> {
    session::bounded(conn, deadline, || {
        xfixes::query_version(conn, 5, 0).ok()?.reply().ok()?;
        xfixes::select_selection_input(
            conn,
            win,
            selection,
            xfixes::SelectionEventMask::SET_SELECTION_OWNER
                | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
                | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )
        .ok()?
        .check()
        .ok()
    })
    .flatten()
    .ok_or_else(|| Error::Unavailable("x11 selection changes cannot be watched".into()))
}

struct Selection<'a> {
    live: &'a X11Live,
    conn: RustConnection,
    atoms: Atoms,
    win: Window,
    owner: Window,
    /// Server time the replacement is claimed at.
    time: u32,
    changed: bool,
    deadline: Instant,
    deferred: DeferredQueue,
    event: CaptureEvent,
}

impl Selection<'_> {
    fn left(&self) -> Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| Error::Timeout("x11 clipboard check ran out of time".into()))
    }

    /// The server's clock, from the notice of an empty append to a property
    /// of ours.
    fn server_time(&mut self) -> Result<u32> {
        let property = self.atoms.timestamp;
        let conn = &self.conn;
        let win = self.win;
        session::bounded(conn, self.deadline, || {
            xproto::change_window_attributes(
                conn,
                win,
                &xproto::ChangeWindowAttributesAux::new()
                    .event_mask(xproto::EventMask::PROPERTY_CHANGE),
            )
            .ok()?
            .check()
            .ok()?;
            xproto::change_property(
                conn,
                xproto::PropMode::APPEND,
                win,
                property,
                xproto::AtomEnum::INTEGER,
                32,
                0,
                &[],
            )
            .ok()?
            .check()
            .ok()
        })
        .flatten()
        .ok_or_else(|| Error::Timeout("x11 server time got no answer".into()))?;
        while let Some(event) = self.poll_event()? {
            if let Event::PropertyNotify(notice) = event {
                if notice.window == win && notice.atom == property {
                    return Ok(notice.time);
                }
            }
        }
        Err(Error::Unavailable("x11 server time unknown".into()))
    }

    /// The next queued event, noting a change of the clipboard.
    fn poll_event(&mut self) -> Result<Option<Event>> {
        let event = self
            .conn
            .poll_for_event()
            .map_err(|e| Error::Io(format!("x11 event poll failed: {e}")))?;
        if matches!(event, Some(Event::XfixesSelectionNotify(_))) {
            self.changed = true;
        }
        Ok(event)
    }

    fn describe(&mut self) -> Result<()> {
        let timeout = self.left()?;
        let mut serve = |_: session::OwnerEvent<'_>| false;
        let targets = session::read_targets(
            &self.conn,
            self.atoms.clipboard,
            self.atoms.targets,
            self.win,
            self.atoms.tmp_prop,
            timeout,
            &mut serve,
            &mut self.deferred,
        )?;
        let names: Vec<String> = session::atom_names(&self.conn, &targets)
            .into_iter()
            .flatten()
            .collect();
        let hinted = names.iter().any(|name| name == PASSWORD_HINT);
        let mut ids = Vec::new();
        if !hinted {
            session::bounded(&self.conn, self.deadline, || {
                ids = crate::source_identity::owner_identities(
                    &self.conn,
                    &self.atoms,
                    self.owner,
                    self.deadline,
                );
            });
        }
        let denylist = self.live.denylist.get();
        let ignored = ids.iter().any(|id| {
            clipmonger_platform::paste_policy::program_matches(&[&id.to_lowercase()], &denylist)
        });
        self.event.sensitive = hinted || ignored;
        self.event.ignored_app = ignored;
        if !ignored {
            self.event.source_apps = ids;
        }
        self.event.offers = crate::monitor::format_offers(&names);
        Ok(())
    }

    /// Whether the clipboard changed hands since it was opened.
    fn changed_since(&mut self) -> Result<bool> {
        // The server sends a change made before this request ahead of its reply.
        let owner = session::selection_owner(&self.conn, self.atoms.clipboard);
        while self.poll_event()?.is_some() {}
        Ok(self.changed
            || owner != self.owner
            || self
                .deferred
                .iter()
                .any(|event| matches!(event, Event::XfixesSelectionNotify(_))))
    }
}

impl LiveSelection for Selection<'_> {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }

    fn read(&mut self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let target = self.atoms.atom_for_mime(&self.conn, mime)?;
        if target == 0 {
            return Err(Error::Unsupported(format!("unknown target '{mime}'")));
        }
        let timeout = self.left()?;
        let mut serve = |_: session::OwnerEvent<'_>| false;
        let (_, value) = session::convert_read(
            &self.conn,
            self.atoms.clipboard,
            target,
            self.win,
            self.atoms.tmp_prop,
            max_bytes,
            timeout,
            &mut serve,
            &mut self.deferred,
        )?;
        crate::mime::text_from_x11(mime, value, max_bytes)
    }

    /// The owner and the server time of this look, as `recall` takes them: a
    /// claim made after it stays.
    fn token(&self) -> Option<String> {
        (self.time != 0).then(|| format!("owner:{}-ts:{}", self.owner, self.time))
    }

    /// A look has no token of its own here, so the window that owned the
    /// clipboard then has to own it now. A later copy of that window has
    /// been captured, and that withdraws the token.
    fn holds(&self, token: &str) -> bool {
        token
            .strip_prefix("owner:")
            .and_then(|rest| rest.split_once("-ts:"))
            .and_then(|(owner, _)| owner.parse::<Window>().ok())
            == Some(self.owner)
    }

    fn recall(&mut self, token: &str) -> bool {
        let recorded = token
            .strip_prefix("owner:")
            .and_then(|rest| rest.split_once("-ts:"))
            .and_then(|(owner, time)| Some((owner.parse().ok()?, time.parse().ok()?)));
        // Time 0 is CurrentTime, which would claim over any newer copy.
        let Some((owner, time)) = recorded.filter(|(_, time): &(Window, u32)| *time != 0) else {
            return false;
        };
        if owner != self.owner {
            return false;
        }
        self.time = time;
        true
    }

    fn replace_if_unchanged(mut self: Box<Self>, with: Replacement<'_>) -> Replaced {
        if self.time == 0 {
            return Replaced::Unknown;
        }
        match self.changed_since() {
            Ok(false) => {}
            Ok(true) => return Replaced::Changed,
            Err(_) => return Replaced::Unknown,
        }
        let cleared;
        let payloads = match with {
            Replacement::Empty => {
                cleared = cleared_payloads();
                &cleared[..]
            }
            Replacement::Content(payloads) => payloads,
        };
        match self.live.publish(self.time, payloads) {
            Ok(true) => Replaced::Done,
            Ok(false) => Replaced::Changed,
            Err(_) => Replaced::Unknown,
        }
    }
}
