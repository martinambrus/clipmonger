//! Shared X session plumbing (unix only): connections, atoms, synchronous
//! requestor reads (including INCR), and owner-side selection serving.
//!
//! All helpers take `&RustConnection` and never spawn threads; callers own
//! the threading policy (the monitor serves from its worker thread, the
//! transfer reads over short-lived per-call connections).

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use clipmonger_platform::types::{Error, Result};
use x11rb14::connection::Connection as _;
use x11rb14::protocol::xfixes;
use x11rb14::protocol::xproto::{self, Atom, AtomEnum, EventMask, PropMode, Window, WindowClass};
use x11rb14::protocol::Event;
use x11rb14::rust_connection::RustConnection;

use crate::mime;

/// Bounded budget for one selection transfer (A6: ~5 s read deadline).
pub(crate) const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);
/// Sleep backing a bounded poll only.
const POLL_STEP: Duration = Duration::from_millis(5);

/// Block until the X server sends something on `conn` or `timeout` passes.
/// Call it only after `poll_for_event` returned `None`: that read the socket
/// dry, so a buffered event cannot be left waiting. Idle loops wait here
/// instead of sleeping, which keeps an idle daemon near 0 % CPU.
pub(crate) fn wait_readable(conn: &RustConnection, timeout: Duration) {
    use std::os::fd::AsRawFd as _;
    wait_fd(conn.stream().as_raw_fd(), timeout);
}

/// [`wait_readable`] on a raw descriptor, for a connection behind a lock
/// that must not be held while waiting.
pub(crate) fn wait_fd(raw: std::os::fd::RawFd, timeout: Duration) {
    let mut fd = libc::pollfd {
        fd: raw,
        events: libc::POLLIN,
        revents: 0,
    };
    // Round up: a sub-millisecond rest rounded down to 0 would spin until
    // the caller's deadline passes.
    let millis = i32::try_from(timeout.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
    // Safety: one valid pollfd for a socket `conn` keeps open for the call.
    #[allow(unsafe_code)]
    unsafe {
        libc::poll(&raw mut fd, 1, millis);
    }
}
/// Scratch property name for requestor conversions.
pub(crate) const TMP_PROP: &[u8] = b"CLIPMONGER_TMP";

/// Bounded FIFO that preserves monitor events consumed during a synchronous
/// conversion so the outer pump can handle them exactly once, in order.
///
/// Ownership:
/// - `Worker` owns one `DeferredQueue` that persists across all its
///   `convert_read`/`read_targets` calls (direct + INCR). It is drained
///   before every outer poll of the X connection.
/// - `X11Transfer` per-call reads own a local ephemeral queue that is
///   discarded after the call; they do not own manager duties (no replay
///   to the monitor). This avoids background threads or cross-lock replay.
///
/// Normal flow: `convert_read`/`incr_receive` push unrelated
/// event (`ClientMessage` `SAVE_TARGETS`, Xfixes ownership changes,
/// `SelectionClear`, `PropertyNotify` DELETE, etc.) via `try_push`; the
/// matching `SelectionNotify` (or current INCR `PropertyNotify` `NEW_VALUE`) is
/// consumed. `SelectionRequest` and active owner-side INCR acknowledgements
/// are served inline to avoid deadlock; scratch-property events are consumed.
///
/// INCR flow: `incr_receive` defers identically; its matching
/// `PropertyNotify` `NEW_VALUE` for the current chunk is consumed, others are
/// deferred.
///
/// Error/overflow: `try_push` fails closed when `len == capacity`; the
/// queue becomes sticky-terminal and every subsequent `check_terminal` and
/// conversion returns `Error::Unavailable("x11 monitor disconnected: ...")`.
/// Poll errors (`poll_for_event` Err) also set the sticky terminal and
/// return the same Unavailable. Normal owner errors (Denied/Timeout/
/// TooLarge/no-selection-owner) remain non-terminal and do not set the
/// terminal flag; callers may swallow them without disconnecting.
///
/// The bound is fixed and small; monitor callers that previously used
/// `.ok()`/`unwrap_or_default` must observe the terminal via
/// `check_terminal` after each conversion, otherwise `pump_events` will
/// surface the terminal on its next drain and fail the worker.
pub(crate) struct DeferredQueue {
    events: std::collections::VecDeque<Event>,
    terminal: Option<String>,
    capacity: usize,
}

impl DeferredQueue {
    pub(crate) const DEFAULT_CAPACITY: usize = 32;

    pub(crate) fn new() -> Self {
        Self {
            events: std::collections::VecDeque::new(),
            terminal: None,
            capacity: Self::DEFAULT_CAPACITY,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            events: std::collections::VecDeque::new(),
            terminal: None,
            capacity,
        }
    }

    pub(crate) fn try_push(&mut self, event: Event) -> Result<()> {
        if let Some(msg) = &self.terminal {
            return Err(Error::Unavailable(format!(
                "x11 monitor disconnected: {msg}"
            )));
        }
        if self.events.len() >= self.capacity {
            self.terminal = Some("deferred queue overflow".to_string());
            return Err(Error::Unavailable(
                "x11 monitor disconnected: deferred queue overflow".to_string(),
            ));
        }
        self.events.push_back(event);
        Ok(())
    }

    pub(crate) fn retain(&mut self, keep: impl FnMut(&Event) -> bool) {
        self.events.retain(keep);
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &Event> {
        self.events.iter()
    }

    pub(crate) fn pop_front(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.events.len()
    }

    #[cfg(test)]
    pub(crate) fn has_terminal(&self) -> bool {
        self.terminal.is_some()
    }

    pub(crate) fn check_terminal(&self) -> Result<()> {
        if let Some(msg) = self.terminal_message() {
            return Err(Error::Unavailable(format!(
                "x11 monitor disconnected: {msg}"
            )));
        }
        Ok(())
    }

    pub(crate) fn set_terminal(&mut self, msg: impl Into<String>) {
        let m = msg.into();
        if self.terminal.is_none() {
            self.terminal = Some(m);
        }
    }

    pub(crate) fn terminal_message(&self) -> Option<&str> {
        self.terminal.as_deref()
    }
}

#[derive(Clone, Copy)]
enum ReceivePhase {
    Direct { selection: Atom, target: Atom },
    Incr,
}

enum Incoming {
    Selection(xproto::SelectionNotifyEvent),
    Chunk,
    Served,
    Deferred,
    Housekeeping,
}

#[derive(Clone, Copy)]
pub(crate) enum OwnerEvent<'a> {
    Request(&'a xproto::SelectionRequestEvent),
    Delete(&'a xproto::PropertyNotifyEvent),
    /// We became a selection's owner.
    Acquired(&'a xfixes::SelectionNotifyEvent),
}

/// Classify exactly the events consumed by the synchronous receive loops.
/// Only notifications for our own scratch property are housekeeping; deletes
/// for another window/property remain available to the owner-side pump.
fn receive_event(
    event: Event,
    requestor: Window,
    property: Atom,
    phase: ReceivePhase,
    serve: &mut dyn FnMut(OwnerEvent<'_>) -> bool,
    deferred: &mut DeferredQueue,
) -> Result<Incoming> {
    deferred.check_terminal()?;
    match event {
        Event::SelectionNotify(notify)
            if matches!(phase, ReceivePhase::Direct { selection, target }
                if notify.requestor == requestor && notify.selection == selection
                    && notify.target == target && (notify.property == property || notify.property == 0)) =>
        {
            Ok(Incoming::Selection(notify))
        }
        Event::PropertyNotify(event)
            if event.state == xproto::Property::DELETE && serve(OwnerEvent::Delete(&event)) =>
        {
            Ok(Incoming::Served)
        }
        Event::PropertyNotify(event) if event.window == requestor && event.atom == property => {
            if matches!(phase, ReceivePhase::Incr) && event.state == xproto::Property::NEW_VALUE {
                Ok(Incoming::Chunk)
            } else {
                Ok(Incoming::Housekeeping)
            }
        }
        // A request served before the outer loop sees this needs the time.
        Event::XfixesSelectionNotify(notify) if notify.owner == notify.window => {
            serve(OwnerEvent::Acquired(&notify));
            deferred.try_push(Event::XfixesSelectionNotify(notify))?;
            Ok(Incoming::Deferred)
        }
        Event::SelectionRequest(req) => {
            if serve(OwnerEvent::Request(&req)) {
                Ok(Incoming::Served)
            } else {
                deferred.try_push(Event::SelectionRequest(req))?;
                Ok(Incoming::Deferred)
            }
        }
        other => {
            deferred.try_push(other)?;
            Ok(Incoming::Deferred)
        }
    }
}

/// Connect to `display` (or `$DISPLAY` when `None`), on a helper thread: a
/// server that does not answer must not hold the caller.
pub(crate) fn connect(display: Option<&str>) -> Result<(RustConnection, usize)> {
    let failed = |e: &dyn std::fmt::Display| Error::Unavailable(format!("x11 connect failed: {e}"));
    let name = display_name(display);
    crate::abandoned::admit(name.as_deref())?;
    let target = name.clone();
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::Builder::new()
        .name("x11-connect".into())
        .spawn(move || {
            let _ = send.send(x11rb14::connect(target.as_deref()));
        })
        .map_err(|e| failed(&e))?;
    match receive.recv_timeout(TRANSFER_TIMEOUT) {
        Ok(outcome) => outcome.map_err(|e| failed(&e)),
        Err(error) => {
            if !worker.is_finished() {
                crate::abandoned::abandon(name, worker);
            }
            Err(failed(&error))
        }
    }
}

/// `$DISPLAY` (or the explicit override) for per-call connections.
pub(crate) fn display_name(explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::to_string)
        .or_else(|| std::env::var("DISPLAY").ok())
}

/// Create a small input-only window on `screen`'s root.
pub(crate) fn create_window(conn: &RustConnection, screen: usize) -> Result<Window> {
    create_window_under(conn, conn.setup().roots[screen].root)
}

fn create_window_under(conn: &RustConnection, root: Window) -> Result<Window> {
    let win: Window = conn
        .generate_id()
        .map_err(|e| Error::Io(format!("x11 generate_id failed: {e}")))?;
    let cookie = xproto::create_window(
        conn,
        x11rb14::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        0,
        0,
        10,
        10,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb14::COPY_FROM_PARENT,
        &xproto::CreateWindowAux::new(),
    )
    .map_err(|e| Error::Io(format!("x11 create_window failed: {e}")))?;
    check_in_time(conn, cookie, "create_window")?;
    conn.flush()
        .map_err(|e| Error::Io(format!("x11 flush failed: {e}")))?;
    Ok(win)
}

/// Current owner of `selection` (`0` = none).
pub(crate) fn selection_owner(conn: &RustConnection, selection: Atom) -> Window {
    try_selection_owner(conn, selection).unwrap_or(0)
}

/// [`selection_owner`], telling an unanswered query from no owner.
pub(crate) fn try_selection_owner(conn: &RustConnection, selection: Atom) -> Result<Window> {
    xproto::get_selection_owner(conn, selection)
        .ok()
        .and_then(|cookie| reply_before(conn, cookie, Instant::now() + TRANSFER_TIMEOUT))
        .map(|reply| reply.owner)
        .ok_or_else(|| Error::Unavailable("x11 selection owner query failed".to_string()))
}

/// Wait for the server to accept `cookie`'s request, within the transfer
/// budget.
fn check_in_time(
    conn: &RustConnection,
    cookie: x11rb14::cookie::VoidCookie<'_, RustConnection>,
    what: &str,
) -> Result<()> {
    answered(conn, what, || cookie.check())?
        .map_err(|e| Error::Io(format!("x11 {what} check failed: {e}")))
}

/// [`bounded`] by the transfer budget, for requests named `what`.
pub(crate) fn answered<T>(
    conn: &RustConnection,
    what: &str,
    wait: impl FnOnce() -> T,
) -> Result<T> {
    bounded(conn, Instant::now() + TRANSFER_TIMEOUT, wait)
        .ok_or_else(|| Error::Timeout(format!("x11 {what} got no answer")))
}

/// Claim `selection` for `win` (best-effort timestamp).
pub(crate) fn claim_selection(conn: &RustConnection, win: Window, selection: Atom) -> Result<()> {
    set_owner(conn, win, selection, x11rb14::CURRENT_TIME)
}

/// Claim `selection` for `win` as of `time`, and report whether `win` owns it.
/// The server ignores a claim older than the last change of the selection, so
/// a copy made since `time` stays.
pub(crate) fn claim_selection_at(
    conn: &RustConnection,
    win: Window,
    selection: Atom,
    time: u32,
) -> Result<bool> {
    set_owner(conn, win, selection, time)?;
    Ok(selection_owner(conn, selection) == win)
}

fn set_owner(conn: &RustConnection, win: Window, selection: Atom, time: u32) -> Result<()> {
    let cookie = xproto::set_selection_owner(conn, win, selection, time)
        .map_err(|e| Error::Io(format!("x11 set_selection_owner failed: {e}")))?;
    check_in_time(conn, cookie, "set_selection_owner")?;
    conn.flush()
        .map_err(|e| Error::Io(format!("x11 flush failed: {e}")))?;
    Ok(())
}

/// Whether `win` still exists (target-existence probe for paste).
pub(crate) fn window_alive(conn: &RustConnection, win: Window) -> bool {
    xproto::get_window_attributes(conn, win)
        .ok()
        .and_then(|cookie| reply_before(conn, cookie, Instant::now() + TRANSFER_TIMEOUT))
        .is_some()
}

/// Mark `win` as one of our own readers. An owner of ours answers its `STRING`
/// requests with the stored bytes: converted to Latin-1, our capture of our
/// own write would differ from what was written and be stored again.
pub(crate) fn mark_reader(conn: &RustConnection, atoms: &Atoms, win: Window) {
    let _ = xproto::change_property(
        conn,
        PropMode::REPLACE,
        win,
        atoms.reader,
        AtomEnum::CARDINAL,
        32,
        1,
        &1u32.to_ne_bytes(),
    );
}

/// Mark `win` as a window this process serves selections from, so that a late
/// report of our own write is not taken for what the window holds now.
pub(crate) fn mark_writer(conn: &RustConnection, atoms: &Atoms, win: Window) -> Result<()> {
    let cookie = xproto::change_property(
        conn,
        PropMode::REPLACE,
        win,
        atoms.writer,
        AtomEnum::CARDINAL,
        32,
        1,
        &std::process::id().to_ne_bytes(),
    )
    .map_err(|e| Error::Io(format!("x11 change_property failed: {e}")))?;
    check_in_time(conn, cookie, "mark_writer")
}

/// Whether this process marked `win` with [`mark_writer`]. An unanswered query
/// is an error, as the answer decides whether content is read.
pub(crate) fn is_own_writer(conn: &RustConnection, atoms: &Atoms, win: Window) -> Result<bool> {
    xproto::get_property(conn, false, win, atoms.writer, AtomEnum::CARDINAL, 0, 1)
        .ok()
        .and_then(|cookie| reply_before(conn, cookie, Instant::now() + TRANSFER_TIMEOUT))
        .map(|reply| {
            reply
                .value32()
                .is_some_and(|mut value| value.next() == Some(std::process::id()))
        })
        .ok_or_else(|| Error::Unavailable("x11 writer mark query failed".to_string()))
}

fn is_reader(conn: &RustConnection, atoms: &Atoms, win: Window) -> bool {
    xproto::get_property(conn, false, win, atoms.reader, AtomEnum::CARDINAL, 0, 1)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|reply| reply.value_len != 0)
}

/// `bytes` as ICCCM `STRING`, which is Latin-1; `None` when a character has
/// no Latin-1 form. Bytes that are not UTF-8 are taken to be Latin-1 already.
fn latin1(bytes: &[u8]) -> Option<Cow<'_, [u8]>> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Some(Cow::Borrowed(bytes));
    };
    text.chars()
        .map(|c| u8::try_from(c).ok())
        .collect::<Option<Vec<u8>>>()
        .map(Cow::Owned)
}

/// Interned atoms used by the backend (one batch at connect time).
#[cfg_attr(test, derive(Default))]
pub(crate) struct Atoms {
    pub clipboard: Atom,
    pub primary: Atom,
    pub manager: Atom,
    pub targets: Atom,
    pub timestamp: Atom,
    pub utf8: Atom,
    pub string_atom: Atom,
    pub text_atom: Atom,
    pub incr: Atom,
    pub integer: Atom,
    pub save_targets: Atom,
    pub html: Atom,
    pub rtf: Atom,
    pub png: Atom,
    pub uri_list: Atom,
    pub tmp_prop: Atom,
    pub net_active: Atom,
    pub net_wm_pid: Atom,
    pub net_wm_name: Atom,
    pub wm_class: Atom,
    pub wm_client_leader: Atom,
    pub wm_client_machine: Atom,
    pub gtk_application_id: Atom,
    pub net_supporting_wm_check: Atom,
    /// Set on the windows we read selections into; see [`mark_reader`].
    pub reader: Atom,
    /// Set on the windows we serve selections from; see [`mark_writer`].
    pub writer: Atom,
}

impl Atoms {
    /// Intern every atom the backend names (creating when absent).
    pub(crate) fn intern(conn: &RustConnection) -> Result<Self> {
        answered(conn, "intern_atom", || Self::intern_all(conn))?
    }

    fn intern_all(conn: &RustConnection) -> Result<Self> {
        let atom = |name: &[u8]| {
            xproto::intern_atom(conn, false, name)
                .map_err(|e| Error::Io(format!("x11 intern_atom failed: {e}")))?
                .reply()
                .map(|reply| reply.atom)
                .map_err(|e| Error::Io(format!("x11 intern_atom reply failed: {e}")))
        };
        Ok(Self {
            clipboard: atom(b"CLIPBOARD")?,
            primary: atom(b"PRIMARY")?,
            manager: atom(b"CLIPBOARD_MANAGER")?,
            targets: atom(b"TARGETS")?,
            timestamp: atom(b"TIMESTAMP")?,
            utf8: atom(b"UTF8_STRING")?,
            string_atom: atom(b"STRING")?,
            text_atom: atom(b"TEXT")?,
            incr: atom(b"INCR")?,
            integer: atom(b"INTEGER")?,
            save_targets: atom(b"SAVE_TARGETS")?,
            html: atom(b"text/html")?,
            rtf: atom(b"text/rtf")?,
            png: atom(b"image/png")?,
            uri_list: atom(b"text/uri-list")?,
            tmp_prop: atom(TMP_PROP)?,
            net_active: atom(b"_NET_ACTIVE_WINDOW")?,
            net_wm_pid: atom(b"_NET_WM_PID")?,
            net_wm_name: atom(b"_NET_WM_NAME")?,
            wm_class: atom(b"WM_CLASS")?,
            wm_client_leader: atom(b"WM_CLIENT_LEADER")?,
            wm_client_machine: atom(b"WM_CLIENT_MACHINE")?,
            gtk_application_id: atom(b"_GTK_APPLICATION_ID")?,
            net_supporting_wm_check: atom(b"_NET_SUPPORTING_WM_CHECK")?,
            reader: atom(b"_CLIPMONGER_READER")?,
            writer: atom(b"_CLIPMONGER_WRITER")?,
        })
    }

    /// Resolve a canonical MIME (or `x-os/<atom>`) to a target atom,
    /// interning passthrough names on demand.
    pub(crate) fn atom_for_mime(&self, conn: &RustConnection, mime: &str) -> Result<Atom> {
        if let Some(mapped) = mime::canonical_to_x11(mime) {
            return Ok(self.named(mapped));
        }
        let name = mime.strip_prefix("x-os/").unwrap_or(mime);
        let cookie = xproto::intern_atom(conn, false, name.as_bytes())
            .map_err(|e| Error::Io(format!("x11 intern target failed: {e}")))?;
        answered(conn, "intern target", || cookie.reply())?
            .map(|reply| reply.atom)
            .map_err(|e| Error::Io(format!("x11 intern target reply failed: {e}")))
    }

    /// Well-known target name to atom (unknown names yield `0`).
    fn named(&self, name: &str) -> Atom {
        match name {
            "TARGETS" => self.targets,
            "TIMESTAMP" => self.timestamp,
            "UTF8_STRING" => self.utf8,
            "STRING" => self.string_atom,
            "TEXT" => self.text_atom,
            "text/html" => self.html,
            "text/rtf" => self.rtf,
            "image/png" => self.png,
            "text/uri-list" => self.uri_list,
            _ => 0,
        }
    }
}

/// Reverse-map one atom to its name (best-effort).
pub(crate) fn atom_name(conn: &RustConnection, atom: Atom) -> Option<String> {
    atom_names(conn, &[atom]).pop().flatten()
}

/// [`atom_name`] for a whole list: every request is sent before the first
/// reply is awaited, and one deadline covers them all.
pub(crate) fn atom_names(conn: &RustConnection, atoms: &[Atom]) -> Vec<Option<String>> {
    let cookies: Vec<_> = atoms
        .iter()
        .map(|&atom| xproto::get_atom_name(conn, atom).ok())
        .collect();
    bounded(conn, Instant::now() + TRANSFER_TIMEOUT, || {
        cookies
            .into_iter()
            .map(|cookie| String::from_utf8(cookie?.reply().ok()?.name).ok())
            .collect()
    })
    .unwrap_or_else(|| vec![None; atoms.len()])
}

/// Raw `SelectionNotify` bytes for `requestor` (trailing pad is zeroes).
/// `time` echoes the request's time: Xt requestors such as xterm match
/// replies on it and drop a reply that carries another time.
fn notify_bytes(
    time: u32,
    requestor: Window,
    selection: Atom,
    target: Atom,
    property: Atom,
) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0] = 31; // SelectionNotify
    bytes[4..8].copy_from_slice(&time.to_ne_bytes());
    bytes[8..12].copy_from_slice(&requestor.to_ne_bytes());
    bytes[12..16].copy_from_slice(&selection.to_ne_bytes());
    bytes[16..20].copy_from_slice(&target.to_ne_bytes());
    bytes[20..24].copy_from_slice(&property.to_ne_bytes());
    bytes
}

/// Answer one conversion with `SelectionNotify` (`property = 0` refuses).
pub(crate) fn send_selection_notify(
    conn: &RustConnection,
    time: u32,
    requestor: Window,
    selection: Atom,
    target: Atom,
    property: Atom,
) -> Result<()> {
    let cookie = xproto::send_event(
        conn,
        false,
        requestor,
        EventMask::NO_EVENT,
        notify_bytes(time, requestor, selection, target, property),
    )
    .map_err(|e| Error::Io(format!("x11 send notify failed: {e}")))?;
    check_in_time(conn, cookie, "send notify")?;
    conn.flush()
        .map_err(|e| Error::Io(format!("x11 flush failed: {e}")))?;
    Ok(())
}

/// Read one property value, deleting it (the INCR ACK).
fn take_property(
    conn: &RustConnection,
    win: Window,
    property: Atom,
    max_bytes: u64,
) -> Result<(Atom, Vec<u8>)> {
    // X11 counts 4-byte units. Request only enough for cap+1 (rounded
    // up), then inspect bytes_after before any concatenation or payload copy.
    let units = u32::try_from(max_bytes.saturating_add(4) / 4).unwrap_or(u32::MAX);
    let cookie = xproto::get_property(conn, true, win, property, 0u32, 0, units)
        .map_err(|e| Error::Io(format!("x11 get_property failed: {e}")))?;
    let reply = bounded(conn, Instant::now() + TRANSFER_TIMEOUT, || cookie.reply())
        .ok_or_else(|| Error::Timeout("x11 get_property got no answer".to_string()))?
        .map_err(|e| Error::Io(format!("x11 get_property reply failed: {e}")))?;
    if reply.bytes_after != 0 || reply.value.len() as u64 > max_bytes {
        let _ = xproto::delete_property(conn, win, property);
        return Err(Error::ReadLimit("X11 property over cap".to_string()));
    }
    Ok((reply.type_, reply.value))
}

/// Convert `target` from `selection` into `property` on `requestor` and
/// return the bytes, following INCR to the zero-length chunk.
///
/// `serve` pumps owner-side duties for the caller's own window while the
/// transfer is in flight (the monitor serves its store from the same
/// connection; per-call transfer connections pass a no-op).
#[allow(clippy::too_many_arguments)]
pub(crate) fn convert_read(
    conn: &RustConnection,
    selection: Atom,
    target: Atom,
    requestor: Window,
    property: Atom,
    max_bytes: u64,
    timeout: Duration,
    serve: &mut dyn FnMut(OwnerEvent<'_>) -> bool,
    deferred: &mut DeferredQueue,
) -> Result<(Atom, Vec<u8>)> {
    if selection_owner(conn, selection) == 0 {
        return Err(Error::Unavailable("no selection owner".to_string()));
    }
    // INCR progress arrives as PropertyNotify on our window: select it or
    // chunk ACKs are never observed (the owner sees its own selection).
    bounded(conn, Instant::now() + TRANSFER_TIMEOUT, || {
        let _ = xproto::change_window_attributes(
            conn,
            requestor,
            &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
        xproto::convert_selection(
            conn,
            requestor,
            selection,
            target,
            property,
            x11rb14::CURRENT_TIME,
        )
        .map_err(|e| Error::Io(format!("x11 convert_selection failed: {e}")))?
        .check()
        .map_err(|e| Error::Io(format!("x11 convert_selection check failed: {e}")))
    })
    .ok_or_else(|| Error::Timeout("x11 convert_selection got no answer".to_string()))??;
    conn.flush()
        .map_err(|e| Error::Io(format!("x11 flush failed: {e}")))?;
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Err(Error::Timeout(
                "selection transfer timed out waiting for the owner".to_string(),
            ));
        }
        deferred.check_terminal()?;
        match conn.poll_for_event() {
            Ok(Some(event)) => {
                if let Incoming::Selection(notify) = receive_event(
                    event,
                    requestor,
                    property,
                    ReceivePhase::Direct { selection, target },
                    serve,
                    deferred,
                )? {
                    if notify.property == 0 {
                        return Err(Error::Denied("owner refused the conversion".to_string()));
                    }
                    let (actual, value) =
                        take_property(conn, requestor, property, max_bytes.max(4))?;
                    if actual == incr_atom(conn) {
                        return incr_receive(
                            conn, requestor, property, &value, max_bytes, deadline, serve, deferred,
                        );
                    }
                    if value.len() as u64 > max_bytes {
                        return Err(Error::ReadLimit("X11 selection over cap".to_string()));
                    }
                    return Ok((actual, value));
                }
            }
            Ok(None) => std::thread::sleep(POLL_STEP),
            Err(e) => {
                deferred.set_terminal(format!("x11 event poll failed: {e}"));
                return Err(Error::Unavailable(format!(
                    "x11 monitor disconnected: x11 event poll failed: {e}"
                )));
            }
        }
    }
}

/// The INCR atom of `conn` (interned; always present once used).
fn incr_atom(conn: &RustConnection) -> Atom {
    xproto::intern_atom(conn, false, b"INCR")
        .ok()
        .and_then(|cookie| reply_before(conn, cookie, Instant::now() + TRANSFER_TIMEOUT))
        .map_or(0, |reply| reply.atom)
}

/// Receive INCR chunks after the announce (`announce` holds the total
/// size); each chunk is deleted to ACK it.
#[expect(
    clippy::too_many_arguments,
    reason = "INCR receive needs the transfer bounds and owner service state"
)]
fn incr_receive(
    conn: &RustConnection,
    requestor: Window,
    property: Atom,
    announce: &[u8],
    max_bytes: u64,
    deadline: Instant,
    serve: &mut dyn FnMut(OwnerEvent<'_>) -> bool,
    deferred: &mut DeferredQueue,
) -> Result<(Atom, Vec<u8>)> {
    let mut size_bytes = [0u8; 4];
    let size_len = announce.len().min(4);
    size_bytes[..size_len].copy_from_slice(&announce[..size_len]);
    let total = u64::from(u32::from_ne_bytes(size_bytes));
    if total > max_bytes {
        let _ = xproto::delete_property(conn, requestor, property);
        return Err(Error::ReadLimit(format!(
            "INCR payload of {total} bytes exceeds {max_bytes} bytes"
        )));
    }
    // Reading the announce deleted it, which ACKed it. Deleting again could
    // erase the first chunk.
    let mut buf = Vec::new();
    loop {
        if Instant::now() >= deadline {
            return Err(Error::Timeout(
                "INCR transfer timed out before the final chunk".to_string(),
            ));
        }
        deferred.check_terminal()?;
        match conn.poll_for_event() {
            Ok(Some(event)) => {
                if let Incoming::Chunk = receive_event(
                    event,
                    requestor,
                    property,
                    ReceivePhase::Incr,
                    serve,
                    deferred,
                )? {
                    let (kind, chunk) = take_property(
                        conn,
                        requestor,
                        property,
                        max_bytes.saturating_sub(buf.len() as u64),
                    )?;
                    if chunk.is_empty() {
                        // The end is a zero-length value the owner wrote; a
                        // property that does not exist (type None) is a
                        // stray notification, not the end of the data.
                        if kind == u32::from(AtomEnum::NONE) {
                            continue;
                        }
                        return Ok((kind, buf));
                    }
                    if (buf.len() as u64) + (chunk.len() as u64) > max_bytes {
                        return Err(Error::ReadLimit(format!(
                            "INCR payload exceeds {max_bytes} bytes"
                        )));
                    }
                    buf.extend_from_slice(&chunk);
                }
            }
            Ok(None) => std::thread::sleep(POLL_STEP),
            Err(e) => {
                deferred.set_terminal(format!("x11 event poll failed: {e}"));
                return Err(Error::Unavailable(format!(
                    "x11 monitor disconnected: x11 event poll failed: {e}"
                )));
            }
        }
    }
}

/// Convert `TARGETS` from `selection` and return the offered atom list.
#[expect(
    clippy::too_many_arguments,
    reason = "TARGETS conversion needs the requestor and owner service state"
)]
pub(crate) fn read_targets(
    conn: &RustConnection,
    selection: Atom,
    targets_atom: Atom,
    requestor: Window,
    property: Atom,
    timeout: Duration,
    serve: &mut dyn FnMut(OwnerEvent<'_>) -> bool,
    deferred: &mut DeferredQueue,
) -> Result<Vec<Atom>> {
    let (actual, value) = convert_read(
        conn,
        selection,
        targets_atom,
        requestor,
        property,
        64 << 10,
        timeout,
        serve,
        deferred,
    )?;
    if actual != Atom::from(AtomEnum::ATOM) || !value.len().is_multiple_of(4) {
        return Ok(Vec::new());
    }
    let (chunks, _) = value.as_chunks::<4>();
    Ok(chunks
        .iter()
        .map(|chunk| Atom::from_ne_bytes(*chunk))
        .collect())
}

/// Server limit for one request, in bytes.
pub(crate) fn max_request_bytes(conn: &RustConnection) -> usize {
    (conn.setup().maximum_request_length as usize).saturating_mul(4)
}

/// Payloads currently served as the selection owner.
#[derive(Debug, Default)]
pub(crate) struct ServedStore {
    /// Canonical MIME payloads (`x-os/*` included verbatim).
    pub payloads: Vec<(String, Vec<u8>)>,
}

impl ServedStore {
    /// Look up the bytes served for target atom `name`.
    fn for_target(&self, name: &str) -> Option<(&str, &[u8])> {
        mime::served_target(name, &self.payloads)
    }
}

/// One outstanding INCR send to a requestor.
#[derive(Debug)]
struct IncrSend {
    chunks: Vec<Vec<u8>>,
    next: usize,
    reply_type: Atom,
    selection: Atom,
    target: Atom,
}

/// Owner-side server state shared by the serving threads.
#[derive(Debug, Default)]
pub(crate) struct ServerState {
    /// Payloads served for our owned selections.
    pub store: ServedStore,
    /// INCR sends in flight, keyed by (requestor, property).
    pending: HashMap<(Window, Atom), IncrSend>,
    /// Server time at which we took each selection we own.
    acquired: HashMap<Atom, u32>,
}

impl ServerState {
    pub(crate) fn new() -> Self {
        Self {
            store: ServedStore::default(),
            pending: HashMap::new(),
            acquired: HashMap::new(),
        }
    }

    /// Whether a transfer in parts to this property is unfinished.
    pub(crate) fn sending(&self, requestor: Window, property: Atom) -> bool {
        self.pending.contains_key(&(requestor, property))
    }

    /// Keep the time of an ownership change that made us the owner.
    pub(crate) fn note_owner_change(&mut self, event: &xfixes::SelectionNotifyEvent) {
        if event.owner == event.window {
            self.acquired
                .insert(event.selection, event.selection_timestamp);
        }
    }
}

/// Whether `req` asks the clipboard manager to save the clipboard.
pub(crate) fn is_save_request(atoms: &Atoms, req: &xproto::SelectionRequestEvent) -> bool {
    req.selection == atoms.manager && req.target == atoms.save_targets
}

/// Serve requests and acknowledgements that can progress without starting a
/// nested selection conversion. Other deletes remain ordered in the FIFO.
pub(crate) fn serve_owner_event(
    conn: &RustConnection,
    atoms: &Atoms,
    state: &mut ServerState,
    event: OwnerEvent<'_>,
) -> bool {
    match event {
        // Saving converts from another owner, which cannot start inside a
        // conversion that is still waiting.
        OwnerEvent::Request(req) if is_save_request(atoms, req) => false,
        OwnerEvent::Request(req) => {
            serve_selection_request(conn, atoms, req, state);
            true
        }
        OwnerEvent::Delete(ev) if state.pending.contains_key(&(ev.window, ev.atom)) => {
            serve_property_delete(conn, ev.window, ev.atom, state);
            true
        }
        OwnerEvent::Delete(_) => false,
        OwnerEvent::Acquired(notify) => {
            state.note_owner_change(notify);
            true
        }
    }
}

/// Answer one `SelectionRequest` from `store` (direct or INCR-send).
/// A server that stops answering loses the connection. Returns the target's
/// name when its bytes were stored or their transfer in parts announced.
pub(crate) fn serve_selection_request(
    conn: &RustConnection,
    atoms: &Atoms,
    req: &x11rb14::protocol::xproto::SelectionRequestEvent,
    state: &mut ServerState,
) -> Option<String> {
    bounded(conn, Instant::now() + TRANSFER_TIMEOUT, || {
        answer_selection_request(conn, atoms, req, state)
    })
    .flatten()
}

#[allow(clippy::too_many_lines)]
fn answer_selection_request(
    conn: &RustConnection,
    atoms: &Atoms,
    req: &x11rb14::protocol::xproto::SelectionRequestEvent,
    state: &mut ServerState,
) -> Option<String> {
    // Obsolete requestors name no property (ICCCM 2.2).
    let property = if req.property == 0 {
        req.target
    } else {
        req.property
    };
    let name = atom_name(conn, req.target).unwrap_or_default();
    if req.target == atoms.targets {
        let names = if req.selection == atoms.manager {
            ["TARGETS", "TIMESTAMP", "SAVE_TARGETS"]
                .map(str::to_string)
                .to_vec()
        } else {
            let mimes: Vec<String> = state
                .store
                .payloads
                .iter()
                .map(|(mime, _)| mime.clone())
                .collect();
            mime::targets_for(&mimes)
        };
        let mut bytes = Vec::with_capacity(names.len() * 4);
        for target in &names {
            let atom = match target.as_str() {
                "TARGETS" => atoms.targets,
                "TIMESTAMP" => atoms.timestamp,
                "SAVE_TARGETS" => atoms.save_targets,
                _ => atoms.named(target),
            };
            let atom = if atom == 0 {
                xproto::intern_atom(conn, false, target.as_bytes())
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .map_or(0, |reply| reply.atom)
            } else {
                atom
            };
            bytes.extend_from_slice(&atom.to_ne_bytes());
        }
        let count = u32::try_from(bytes.len() / 4).unwrap_or(u32::MAX);
        let _ = xproto::change_property(
            conn,
            PropMode::REPLACE,
            req.requestor,
            property,
            AtomEnum::ATOM,
            32,
            count,
            &bytes,
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
        let _ = send_selection_notify(
            conn,
            req.time,
            req.requestor,
            req.selection,
            req.target,
            property,
        );
        return None;
    }
    if req.target == atoms.timestamp {
        // The request's own time stands in until ours is known.
        let stamp = state
            .acquired
            .get(&req.selection)
            .copied()
            .unwrap_or(req.time.max(1))
            .to_ne_bytes();
        let _ = xproto::change_property(
            conn,
            PropMode::REPLACE,
            req.requestor,
            property,
            atoms.integer,
            32,
            1,
            &stamp,
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
        let _ = send_selection_notify(
            conn,
            req.time,
            req.requestor,
            req.selection,
            req.target,
            property,
        );
        return None;
    }
    // The saved clipboard is never readable through the manager selection.
    let served = (req.selection != atoms.manager)
        .then(|| state.store.for_target(&name))
        .flatten();
    let string_for_others = name == "STRING" && !is_reader(conn, atoms, req.requestor);
    let served = served.and_then(|(_mime, bytes)| {
        if string_for_others {
            latin1(bytes)
        } else {
            Some(Cow::Borrowed(bytes))
        }
    });
    let Some(bytes) = served else {
        let _ = send_selection_notify(conn, req.time, req.requestor, req.selection, req.target, 0);
        return None;
    };
    let reply_type = match name.as_str() {
        "STRING" if string_for_others => atoms.string_atom,
        "UTF8_STRING" | "STRING" | "TEXT" => atoms.utf8,
        "text/html" => atoms.html,
        "text/rtf" => atoms.rtf,
        "image/png" => atoms.png,
        "text/uri-list" => atoms.uri_list,
        _ => xproto::intern_atom(conn, false, name.as_bytes())
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map_or(atoms.utf8, |reply| reply.atom),
    };
    if bytes.len() <= max_request_bytes(conn).max(1024) {
        let owned: Vec<u8> = bytes.to_vec();
        let count = u32::try_from(owned.len()).unwrap_or(u32::MAX);
        let stored = xproto::change_property(
            conn,
            PropMode::REPLACE,
            req.requestor,
            property,
            reply_type,
            8,
            count,
            &owned,
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
        let _ = send_selection_notify(
            conn,
            req.time,
            req.requestor,
            req.selection,
            req.target,
            property,
        );
        return stored.map(|()| name);
    }
    // INCR send: announce, then feed chunks as the requestor deletes. The
    // deletes are PropertyNotify events on the requestor's window, which
    // reach us only once we select them there; without this the send
    // stalls after the announcement.
    let _ = xproto::change_window_attributes(
        conn,
        req.requestor,
        &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()
    .and_then(|cookie| cookie.check().ok());
    let total = u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_ne_bytes();
    let chunks: Vec<Vec<u8>> = bytes
        .chunks(max_request_bytes(conn).max(1024))
        .map(<[u8]>::to_vec)
        .collect();
    let ok = xproto::change_property(
        conn,
        PropMode::REPLACE,
        req.requestor,
        property,
        atoms.incr,
        32,
        1,
        &total,
    )
    .ok()
    .and_then(|cookie| cookie.check().ok())
    .is_some();
    if !ok {
        let _ = send_selection_notify(conn, req.time, req.requestor, req.selection, req.target, 0);
        return None;
    }
    state.pending.insert(
        (req.requestor, property),
        IncrSend {
            chunks,
            next: 0,
            reply_type,
            selection: req.selection,
            target: req.target,
        },
    );
    let _ = send_selection_notify(
        conn,
        req.time,
        req.requestor,
        req.selection,
        req.target,
        property,
    );
    Some(name)
}

/// Advance INCR sends when a requestor deletes our property.
pub(crate) fn serve_property_delete(
    conn: &RustConnection,
    requestor: Window,
    property: Atom,
    state: &mut ServerState,
) {
    let key = (requestor, property);
    let Some(send) = state.pending.remove(&key) else {
        return;
    };
    bounded(conn, Instant::now() + TRANSFER_TIMEOUT, || {
        send_next_chunk(conn, key, send, state);
    });
}

fn send_next_chunk(
    conn: &RustConnection,
    key: (Window, Atom),
    mut send: IncrSend,
    state: &mut ServerState,
) {
    let (requestor, property) = key;
    if send.next < send.chunks.len() {
        let chunk = send.chunks[send.next].clone();
        send.next += 1;
        let done = send.next == send.chunks.len();
        let count = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
        let _ = xproto::change_property(
            conn,
            PropMode::REPLACE,
            requestor,
            property,
            send.reply_type,
            8,
            count,
            &chunk,
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
        if !done {
            state.pending.insert(key, send);
            return;
        }
        // Final zero-length chunk goes out once the last chunk is ACKed;
        // re-arm with an empty remainder.
        state.pending.insert(
            key,
            IncrSend {
                chunks: Vec::new(),
                next: 1,
                reply_type: send.reply_type,
                selection: send.selection,
                target: send.target,
            },
        );
    } else {
        let _ = xproto::change_property(
            conn,
            PropMode::REPLACE,
            requestor,
            property,
            send.reply_type,
            8,
            0,
            &[],
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
    }
}

/// Abort this connection if a server reply outlives the capture deadline.
/// x11rb's synchronous reply API has no nonblocking reply poll.
pub(crate) fn reply_before<R: x11rb14::x11_utils::TryParse>(
    conn: &RustConnection,
    cookie: x11rb14::cookie::Cookie<'_, RustConnection, R>,
    deadline: Instant,
) -> Option<R> {
    bounded(conn, deadline, || cookie.reply().ok()).flatten()
}

/// Run `wait`, which blocks on replies from `conn`, and shut the connection
/// down if it outlives `deadline`. `None` means the deadline passed.
pub(crate) fn bounded<T>(
    conn: &RustConnection,
    deadline: Instant,
    wait: impl FnOnce() -> T,
) -> Option<T> {
    use std::os::fd::AsRawFd as _;
    let remaining = deadline.checked_duration_since(Instant::now())?;
    let fd = conn.stream().as_raw_fd();
    std::thread::scope(|scope| {
        let (cancel, alarm) = std::sync::mpsc::channel::<()>();
        let watchdog = scope.spawn(move || {
            if matches!(
                alarm.recv_timeout(remaining),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                // Safety: the scoped thread joins before conn can be dropped,
                // so the descriptor still belongs to this stalled connection.
                #[allow(unsafe_code)]
                unsafe {
                    libc::shutdown(fd, libc::SHUT_RDWR);
                }
                return true;
            }
            false
        });
        let value = wait();
        drop(cancel);
        if watchdog.join().ok()? {
            None
        } else {
            Some(value)
        }
    })
}

#[cfg(test)]
mod deferred_tests {
    use super::*;
    use x11rb14::protocol::xproto::{ClientMessageEvent, PropertyNotifyEvent, SelectionClearEvent};
    use x11rb14::protocol::Event;

    fn client_msg(save_targets: u32) -> Event {
        Event::ClientMessage(ClientMessageEvent {
            response_type: 33,
            sequence: 0,
            window: 1,
            type_: save_targets,
            format: 32,
            data: [0u32; 5].into(),
        })
    }

    fn selection_clear(manager: u32) -> Event {
        Event::SelectionClear(SelectionClearEvent {
            response_type: 0,
            sequence: 0,
            time: 0,
            selection: manager,
            owner: 2,
        })
    }

    fn property_delete(window: u32, atom: u32) -> Event {
        Event::PropertyNotify(PropertyNotifyEvent {
            response_type: 0,
            sequence: 0,
            window,
            atom,
            time: 0,
            state: x11rb14::protocol::xproto::Property::DELETE,
        })
    }

    fn notify(selection: u32, target: u32, property: u32) -> Event {
        Event::SelectionNotify(xproto::SelectionNotifyEvent {
            response_type: 31,
            sequence: 0,
            time: 0,
            requestor: 1,
            selection,
            target,
            property,
        })
    }

    fn request() -> Event {
        Event::SelectionRequest(xproto::SelectionRequestEvent {
            response_type: 30,
            sequence: 0,
            time: 0,
            owner: 1,
            requestor: 7,
            selection: 2,
            target: 3,
            property: 8,
        })
    }

    fn owner_change_event() -> Event {
        Event::XfixesSelectionNotify(x11rb14::protocol::xfixes::SelectionNotifyEvent {
            response_type: 0,
            subtype: x11rb14::protocol::xfixes::SelectionEvent::SET_SELECTION_OWNER,
            sequence: 0,
            window: 1,
            owner: 12,
            selection: 2,
            timestamp: 0,
            selection_timestamp: 0,
        })
    }

    #[test]
    fn receive_classifier_preserves_unmatched_and_serves_inline() {
        let mut q = DeferredQueue::new();
        let mut requests = 0;
        let mut acquired = 0;
        let mut serve = |event: OwnerEvent<'_>| match event {
            OwnerEvent::Request(_) => {
                requests += 1;
                true
            }
            OwnerEvent::Delete(_) => false,
            OwnerEvent::Acquired(_) => {
                acquired += 1;
                true
            }
        };
        let phase = ReceivePhase::Direct {
            selection: 2,
            target: 3,
        };
        assert!(matches!(
            receive_event(request(), 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Served
        ));
        assert!(matches!(
            receive_event(notify(2, 5, 4), 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Deferred
        ));
        assert!(matches!(
            receive_event(client_msg(10), 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Deferred
        ));
        assert!(matches!(
            receive_event(selection_clear(20), 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Deferred
        ));
        let owner_change = owner_change_event();
        assert!(matches!(
            receive_event(owner_change, 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Deferred
        ));
        assert!(matches!(
            receive_event(property_delete(7, 8), 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Deferred
        ));
        assert!(matches!(
            receive_event(notify(2, 3, 4), 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Selection(_)
        ));
        assert!(matches!(
            receive_event(notify(2, 3, 0), 1, 4, phase, &mut serve, &mut q).unwrap(),
            Incoming::Selection(_)
        ));
        assert!(matches!(q.pop_front(), Some(Event::SelectionNotify(_))));
        assert!(matches!(q.pop_front(), Some(Event::ClientMessage(_))));
        assert!(matches!(q.pop_front(), Some(Event::SelectionClear(_))));
        assert!(matches!(
            q.pop_front(),
            Some(Event::XfixesSelectionNotify(_))
        ));
        assert!(matches!(q.pop_front(), Some(Event::PropertyNotify(_))));
        // Our own acquisition is recorded at once and still reaches the pump.
        let Event::XfixesSelectionNotify(mut ours) = owner_change_event() else {
            unreachable!();
        };
        ours.owner = ours.window;
        assert!(matches!(
            receive_event(
                Event::XfixesSelectionNotify(ours),
                1,
                4,
                phase,
                &mut serve,
                &mut q
            )
            .unwrap(),
            Incoming::Deferred
        ));
        assert!(matches!(
            q.pop_front(),
            Some(Event::XfixesSelectionNotify(_))
        ));
        drop(serve);
        assert_eq!(requests, 1);
        assert_eq!(acquired, 1, "another owner's change is not ours");
        // A request the pump cannot serve here waits for the outer loop.
        let mut unhandled = |_: OwnerEvent<'_>| false;
        assert!(matches!(
            receive_event(request(), 1, 4, phase, &mut unhandled, &mut q).unwrap(),
            Incoming::Deferred
        ));
        assert!(matches!(q.pop_front(), Some(Event::SelectionRequest(_))));
    }

    #[test]
    fn receive_classifier_handles_many_incr_acknowledgements_and_overflow() {
        let mut q = DeferredQueue::new();
        let mut served_delete = 0;
        let mut serve = |event: OwnerEvent<'_>| match event {
            OwnerEvent::Request(_) | OwnerEvent::Acquired(_) => true,
            OwnerEvent::Delete(e) if e.window == 7 && e.atom == 8 => {
                served_delete += 1;
                true
            }
            OwnerEvent::Delete(_) => false,
        };
        for _ in 0..64 {
            assert!(matches!(
                receive_event(
                    property_delete(1, 4),
                    1,
                    4,
                    ReceivePhase::Incr,
                    &mut serve,
                    &mut q
                )
                .unwrap(),
                Incoming::Housekeeping
            ));
            let Event::PropertyNotify(mut new_value) = property_delete(1, 4) else {
                unreachable!();
            };
            new_value.state = xproto::Property::NEW_VALUE;
            assert!(matches!(
                receive_event(
                    Event::PropertyNotify(new_value),
                    1,
                    4,
                    ReceivePhase::Incr,
                    &mut serve,
                    &mut q
                )
                .unwrap(),
                Incoming::Chunk
            ));
        }
        assert!(q.is_empty());
        assert!(matches!(
            receive_event(
                property_delete(7, 8),
                1,
                4,
                ReceivePhase::Incr,
                &mut serve,
                &mut q
            )
            .unwrap(),
            Incoming::Served
        ));
        assert!(matches!(
            receive_event(
                notify(2, 3, 4),
                1,
                4,
                ReceivePhase::Incr,
                &mut serve,
                &mut q
            )
            .unwrap(),
            Incoming::Deferred
        ));
        for i in 0..31 {
            receive_event(client_msg(i), 1, 4, ReceivePhase::Incr, &mut serve, &mut q).unwrap();
        }
        assert!(receive_event(
            selection_clear(1),
            1,
            4,
            ReceivePhase::Incr,
            &mut serve,
            &mut q
        )
        .is_err());
        assert!(receive_event(request(), 1, 4, ReceivePhase::Incr, &mut serve, &mut q).is_err());
        assert!(q.check_terminal().is_err());
        drop(serve);
        assert_eq!(served_delete, 1);
    }

    #[test]
    fn deferred_queue_preserves_fifo_order() {
        let mut q = DeferredQueue::new();
        let message = client_msg(100);
        let clear = selection_clear(200);
        let deletion = property_delete(3, 400);
        q.try_push(message).unwrap();
        q.try_push(clear).unwrap();
        q.try_push(deletion).unwrap();
        assert_eq!(q.len(), 3);
        let first = q.pop_front().unwrap();
        assert!(matches!(first, Event::ClientMessage(m) if m.type_ == 100));
        let second = q.pop_front().unwrap();
        assert!(matches!(second, Event::SelectionClear(m) if m.selection == 200));
        let third = q.pop_front().unwrap();
        assert!(matches!(third, Event::PropertyNotify(m) if m.atom == 400));
        assert!(q.is_empty());
    }

    #[test]
    fn deferred_queue_overflow_is_terminal_and_sticky() {
        let mut q = DeferredQueue::with_capacity(2);
        q.try_push(client_msg(1)).unwrap();
        q.try_push(client_msg(2)).unwrap();
        let err = q.try_push(client_msg(3)).unwrap_err();
        assert!(matches!(err, Error::Unavailable(m) if m.contains("overflow")));
        assert!(q.has_terminal());
        assert!(q.check_terminal().is_err());
        let err2 = q.try_push(client_msg(4)).unwrap_err();
        assert!(matches!(err2, Error::Unavailable(m) if m.contains("overflow")));
        assert!(q.pop_front().is_some());
        assert!(q.has_terminal());
    }

    #[test]
    fn deferred_queue_poll_error_sets_terminal() {
        let mut q = DeferredQueue::new();
        q.set_terminal("x11 event poll failed: closed");
        assert!(q.has_terminal());
        assert!(q.check_terminal().is_err());
        let err = q.try_push(client_msg(9)).unwrap_err();
        assert!(matches!(err, Error::Unavailable(m) if m.contains("monitor disconnected")));
    }

    #[test]
    fn deferred_queue_direct_and_incr_events_share_same_queue_semantics() {
        let mut q = DeferredQueue::with_capacity(32);
        q.try_push(client_msg(10)).unwrap();
        q.try_push(selection_clear(20)).unwrap();
        q.try_push(property_delete(5, 30)).unwrap();
        assert_eq!(q.len(), 3);
        let mut seen = Vec::new();
        while let Some(ev) = q.pop_front() {
            match ev {
                Event::ClientMessage(m) => seen.push(("client", m.type_)),
                Event::SelectionClear(m) => seen.push(("clear", m.selection)),
                Event::PropertyNotify(m) => seen.push(("prop", m.atom)),
                _ => seen.push(("other", 0)),
            }
        }
        assert_eq!(seen, vec![("client", 10), ("clear", 20), ("prop", 30)]);
    }

    #[test]
    fn deferred_queue_terminal_propagates_through_convert_helpers() {
        let mut q = DeferredQueue::new();
        q.set_terminal("deferred queue overflow");
        assert!(q.check_terminal().is_err());
        let err = q.check_terminal().unwrap_err();
        assert!(matches!(err, Error::Unavailable(m) if m.contains("overflow")));
    }
}

#[cfg(test)]
mod self_write_alias_tests {
    use super::ServedStore;
    use crate::mime;

    #[test]
    fn utf8_owner_serves_the_plain_read_implied_by_text_offer() {
        let store = ServedStore {
            payloads: vec![("text/plain;charset=utf-8".into(), b"hello".to_vec())],
        };
        let targets = mime::targets_for(&["text/plain;charset=utf-8".into()]);
        assert!(targets.iter().any(|target| target == "TEXT"));
        assert_eq!(
            mime::x11_to_canonical("TEXT").as_deref(),
            Some("text/plain")
        );
        assert_eq!(mime::canonical_to_x11("text/plain"), Some("STRING"));
        assert_eq!(
            store.for_target("STRING").map(|(_, bytes)| bytes),
            Some(b"hello".as_slice())
        );
        let both = ServedStore {
            payloads: vec![
                ("text/plain".into(), b"plain".to_vec()),
                ("text/plain;charset=utf-8".into(), b"utf8".to_vec()),
            ],
        };
        assert_eq!(
            both.for_target("STRING").map(|(_, bytes)| bytes),
            Some(b"plain".as_slice())
        );
    }
}

#[cfg(test)]
pub(crate) mod incr_receive_tests {
    use super::*;
    use std::io::BufRead as _;
    use std::process::{Child, Command, Stdio};
    use x11rb14::protocol::Event;

    pub(crate) struct TestServer(Child);

    impl Drop for TestServer {
        fn drop(&mut self) {
            // SIGTERM rather than `Child::kill`, so the server removes its
            // lock file and socket.
            if let Ok(pid) = i32::try_from(self.0.id()) {
                // Safety: the child is not reaped yet, so the id is still ours.
                #[allow(unsafe_code)]
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
            let _ = self.0.wait();
        }
    }

    pub(crate) fn start_server() -> Option<(TestServer, String)> {
        let spawned = Command::new("Xvfb")
            .args(["-displayfd", "1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut server = match spawned {
            Ok(child) => TestServer(child),
            Err(e) => {
                assert!(
                    std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
                    "required Xvfb unavailable: {e}"
                );
                eprintln!("SKIP ALL (incr_receive): {e}");
                return None;
            }
        };
        let mut number = String::new();
        std::io::BufReader::new(server.0.stdout.take().expect("piped stdout"))
            .read_line(&mut number)
            .expect("display number");
        assert!(!number.trim().is_empty(), "Xvfb exited without a display");
        Some((server, format!(":{}", number.trim())))
    }

    #[test]
    fn a_claim_older_than_the_newest_copy_is_refused() {
        let Some((_server, display)) = start_server() else {
            return;
        };
        let (conn, screen) = super::connect(Some(&display)).expect("connect");
        let first = create_window(&conn, screen).expect("first window");
        let second = create_window(&conn, screen).expect("second window");
        let clipboard = Atoms::intern(&conn).expect("atoms").clipboard;
        xfixes::query_version(&conn, 5, 0)
            .expect("xfixes")
            .reply()
            .expect("xfixes reply");
        xfixes::select_selection_input(
            &conn,
            first,
            clipboard,
            xfixes::SelectionEventMask::SET_SELECTION_OWNER,
        )
        .expect("select")
        .check()
        .expect("select check");
        claim_selection(&conn, second, clipboard).expect("older copy");
        let older = loop {
            if let Event::XfixesSelectionNotify(change) = conn.wait_for_event().expect("event") {
                break change.selection_timestamp;
            }
        };
        assert!(claim_selection_at(&conn, first, clipboard, older).expect("claim"));
        std::thread::sleep(Duration::from_millis(5));
        claim_selection(&conn, second, clipboard).expect("newer copy");
        assert!(!claim_selection_at(&conn, first, clipboard, older).expect("claim"));
        assert_eq!(selection_owner(&conn, clipboard), second);
    }

    /// Our readers are served the stored bytes, so an owner of ours holding
    /// Latin-1 bytes answers `STRING` as any Latin-1 program would.
    fn latin1_owner(display: &str, bytes: &[u8]) -> crate::transfer::X11Transfer {
        let owner = crate::transfer::X11Transfer::connect(Some(display)).expect("owner");
        owner
            .write(&[("text/plain".to_string(), bytes.to_vec())])
            .expect("write");
        owner
    }

    #[test]
    fn string_text_is_read_as_utf8() {
        use clipmonger_platform::traits::ClipboardTransfer as _;
        let Some((_server, display)) = start_server() else {
            return;
        };
        let reader = crate::transfer::X11Transfer::connect(Some(&display)).expect("reader");
        for (sent, read) in [
            (b"caf\xe9".as_slice(), "caf\u{e9}"),
            // Many programs send UTF-8 as STRING; it is kept as it is.
            ("caf\u{e9} \u{142}".as_bytes(), "caf\u{e9} \u{142}"),
        ] {
            let _owner = latin1_owner(&display, sent);
            let got = reader.read("text/plain", 64).expect("read");
            assert_eq!(got, read.as_bytes());
        }
        let _owner = latin1_owner(&display, b"\xe9\xe9\xe9");
        let over = reader.read("text/plain", 4);
        assert!(matches!(over, Err(Error::ReadLimit(_))), "{over:?}");
    }

    #[test]
    fn a_live_read_of_string_text_is_utf8() {
        use clipmonger_platform::live::LiveClipboard as _;
        let Some((_server, display)) = start_server() else {
            return;
        };
        let _owner = latin1_owner(&display, b"caf\xe9");
        let live = crate::live::X11Live::new(Some(&display), Vec::new());
        let mut selection = live
            .open(Instant::now() + TRANSFER_TIMEOUT)
            .expect("open")
            .expect("an owner");
        let got = selection.read("text/plain", 64).expect("read");
        assert_eq!(got, "caf\u{e9}".as_bytes());
    }

    fn write_chunk(conn: &RustConnection, window: Window, property: Atom, chunk: &[u8]) {
        xproto::change_property(
            conn,
            xproto::PropMode::REPLACE,
            window,
            property,
            Atom::from(AtomEnum::STRING),
            8,
            u32::try_from(chunk.len()).expect("small chunk"),
            chunk,
        )
        .expect("write chunk")
        .check()
        .expect("write chunk check");
    }

    /// An owner may write its first chunk as soon as the announce is deleted,
    /// before the receiver does anything else.
    #[test]
    fn a_first_chunk_written_right_after_the_announce_is_kept() {
        let Some((_server, display)) = start_server() else {
            return;
        };
        let (conn, screen) = x11rb14::connect(Some(&display)).expect("requestor");
        let requestor = conn.generate_id().expect("window id");
        xproto::create_window(
            &conn,
            x11rb14::COPY_DEPTH_FROM_PARENT,
            requestor,
            conn.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_OUTPUT,
            x11rb14::COPY_FROM_PARENT,
            &xproto::CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .expect("create")
        .check()
        .expect("create check");
        let property = xproto::intern_atom(&conn, false, b"INCR_TEST")
            .expect("intern")
            .reply()
            .expect("intern reply")
            .atom;

        let (owner, _) = x11rb14::connect(Some(&display)).expect("owner");
        xproto::change_window_attributes(
            &owner,
            requestor,
            &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .expect("watch")
        .check()
        .expect("watch check");
        write_chunk(&owner, requestor, property, b"first ");

        let deadline = Instant::now() + Duration::from_secs(5);
        let sender = std::thread::spawn(move || {
            let mut rest = [b"second".as_slice(), b""].into_iter();
            let mut next = rest.next();
            while let Some(chunk) = next {
                if Instant::now() >= deadline {
                    break;
                }
                match owner.poll_for_event().expect("owner poll") {
                    Some(Event::PropertyNotify(event))
                        if event.atom == property && event.state == xproto::Property::DELETE =>
                    {
                        write_chunk(&owner, requestor, property, chunk);
                        next = rest.next();
                    }
                    Some(_) => {}
                    None => std::thread::sleep(POLL_STEP),
                }
            }
        });

        let (_, received) = incr_receive(
            &conn,
            requestor,
            property,
            &12u32.to_ne_bytes(),
            1024,
            deadline,
            &mut |_| false,
            &mut DeferredQueue::new(),
        )
        .expect("transfer");
        sender.join().expect("owner thread");
        assert_eq!(String::from_utf8_lossy(&received), "first second");
    }
}

/// Connections to a server that stops answering.
#[cfg(test)]
pub(crate) mod silent_server {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use x11rb14::protocol::xproto::{Screen, Setup};
    use x11rb14::rust_connection::{DefaultStream, RustConnection};
    use x11rb14::x11_utils::Serialize as _;

    /// A connection whose server sends `replies` and then nothing more. The
    /// returned stream is the server side: keep it open.
    pub(crate) fn connection(replies: &[u8]) -> (RustConnection, UnixStream) {
        let (client, mut server) = UnixStream::pair().unwrap();
        server.write_all(replies).unwrap();
        let (stream, _) = DefaultStream::from_unix_stream(client).unwrap();
        let setup = Setup {
            resource_id_base: 0x20_0000,
            resource_id_mask: 0x1f_ffff,
            maximum_request_length: u16::MAX,
            ..Setup::default()
        };
        let conn = RustConnection::for_connected_stream(stream, setup).unwrap();
        (conn, server)
    }

    /// The reply to request `sequence` with `value` as its first field.
    pub(crate) fn reply(sequence: u16, value: u32) -> [u8; 32] {
        let mut bytes = [0; 32];
        bytes[0] = 1;
        bytes[2..4].copy_from_slice(&sequence.to_ne_bytes());
        bytes[8..12].copy_from_slice(&value.to_ne_bytes());
        bytes
    }

    /// A display whose server accepts clients and says nothing until
    /// [`Self::hang_up`].
    pub(crate) struct SilentDisplay {
        pub(crate) name: String,
        held: std::sync::Arc<std::sync::Mutex<Option<Vec<std::net::TcpStream>>>>,
    }

    impl SilentDisplay {
        pub(crate) fn new() -> Self {
            Self::serve(None)
        }

        /// A server that completes the connection setup, so that the first
        /// request is what goes unanswered.
        pub(crate) fn after_setup() -> Self {
            Self::serve(Some(setup_reply()))
        }

        /// As [`Self::after_setup`], and the first requests are answered
        /// with `replies` before the server goes silent.
        pub(crate) fn after_setup_answering(replies: &[u8]) -> Self {
            let mut greeting = setup_reply();
            greeting.extend_from_slice(replies);
            Self::serve(Some(greeting))
        }

        fn serve(greeting: Option<Vec<u8>>) -> Self {
            let (listener, number) = (200..300u16)
                .find_map(|number| {
                    let port = ("127.0.0.1", 6000 + number);
                    Some((std::net::TcpListener::bind(port).ok()?, number))
                })
                .expect("a free TCP display port");
            let held = std::sync::Arc::new(std::sync::Mutex::new(Some(Vec::new())));
            let server = std::sync::Arc::clone(&held);
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    if let Some(greeting) = &greeting {
                        // The client sends its setup request before reading.
                        let _ = stream.read(&mut [0; 1024]);
                        let _ = stream.write_all(greeting);
                    }
                    if let Some(held) = server.lock().unwrap().as_mut() {
                        held.push(stream);
                    }
                }
            });
            Self {
                name: format!("127.0.0.1:{number}"),
                held,
            }
        }

        /// Drop the clients waiting, and every later one at once.
        pub(crate) fn hang_up(&self) {
            self.held.lock().unwrap().take();
        }
    }

    fn setup_reply() -> Vec<u8> {
        let mut setup = Setup {
            status: 1,
            protocol_major_version: 11,
            resource_id_base: 0x20_0000,
            resource_id_mask: 0x1f_ffff,
            maximum_request_length: u16::MAX,
            min_keycode: 8,
            max_keycode: 255,
            roots: vec![Screen::default()],
            ..Setup::default()
        };
        let length = (setup.serialize().len() - 8) / 4;
        setup.length = u16::try_from(length).unwrap();
        setup.serialize()
    }

    /// `work`'s result, or `None` when it is still waiting after the deadline
    /// a bounded request has.
    pub(crate) fn finishes<T: Send + 'static>(
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(work());
        });
        result
            .recv_timeout(super::TRANSFER_TIMEOUT + Duration::from_secs(3))
            .ok()
    }
}

#[cfg(test)]
mod silent_server_tests {
    use super::silent_server::{connection, finishes, reply, SilentDisplay};
    use super::*;

    #[test]
    fn a_claim_the_server_never_confirms_is_an_error() {
        let (conn, _server) = connection(&[]);
        let outcome = finishes(move || claim_selection(&conn, 1, 2));
        assert!(
            matches!(outcome, Some(Err(Error::Timeout(_)))),
            "{outcome:?}"
        );
    }

    #[test]
    fn connection_setup_requests_give_up_on_a_silent_server() {
        let (conn, _server) = connection(&[]);
        let window = finishes(move || create_window_on(&conn).is_err());
        assert_eq!(window, Some(true), "create_window");
        let (conn, _server) = connection(&[]);
        let atoms = finishes(move || Atoms::intern(&conn).is_err());
        assert_eq!(atoms, Some(true), "intern");
        let (conn, _server) = connection(&[]);
        let target = finishes(move || Atoms::default().atom_for_mime(&conn, "x-os/Other").is_err());
        assert_eq!(target, Some(true), "atom_for_mime");
    }

    /// [`create_window`] for a setup that lists no screen.
    fn create_window_on(conn: &RustConnection) -> Result<Window> {
        create_window_under(conn, 1)
    }

    #[test]
    fn connecting_gives_up_on_a_silent_server() {
        let server = SilentDisplay::new();
        let name = server.name.clone();
        let outcome = finishes(move || {
            matches!(
                crate::transfer::X11Transfer::connect(Some(&name)),
                Err(Error::Unavailable(_))
            )
        });
        assert_eq!(outcome, Some(true), "transfer");
        let name = server.name.clone();
        let probe = finishes(move || crate::caps(Some(&name)));
        assert!(probe.is_some(), "capability probe");
        // Workers left on this display are counted, and more are refused.
        for _ in 0..3 {
            let _ = connect(Some(&server.name));
        }
        let refused = connect(Some(&server.name)).map(drop).unwrap_err();
        assert!(refused.to_string().contains("too many"), "{refused}");
        server.hang_up();
    }

    #[test]
    fn a_window_probe_gives_up_on_a_silent_server() {
        let (conn, _server) = connection(&[]);
        assert_eq!(finishes(move || window_alive(&conn, 1)), Some(false));
    }

    #[test]
    fn a_selection_notify_gives_up_on_a_silent_server() {
        let (conn, _server) = connection(&[]);
        let outcome = finishes(move || send_selection_notify(&conn, 0, 1, 2, 3, 4));
        assert!(
            matches!(outcome, Some(Err(Error::Timeout(_)))),
            "{outcome:?}"
        );
    }

    #[test]
    fn serving_a_request_gives_up_on_a_silent_server() {
        // The target's name is answered, the property write is not.
        let mut name = reply(1, 0).to_vec();
        name[4..8].copy_from_slice(&3u32.to_ne_bytes());
        name[8..10].copy_from_slice(&11u16.to_ne_bytes());
        name.extend_from_slice(b"UTF8_STRING\0");
        let (conn, _server) = connection(&name);
        let outcome = finishes(move || {
            let atoms = Atoms {
                targets: 90,
                timestamp: 91,
                ..Atoms::default()
            };
            let mut state = ServerState::new();
            state.store.payloads = vec![("text/plain;charset=utf-8".into(), b"text".to_vec())];
            let request = xproto::SelectionRequestEvent {
                response_type: 30,
                sequence: 0,
                time: 1,
                owner: 1,
                requestor: 2,
                selection: 3,
                target: 4,
                property: 5,
            };
            serve_selection_request(&conn, &atoms, &request, &mut state);
        });
        assert_eq!(outcome, Some(()));
    }

    #[test]
    fn serving_a_chunk_gives_up_on_a_silent_server() {
        let (conn, _server) = connection(&[]);
        let outcome = finishes(move || {
            let mut state = ServerState::new();
            state.pending.insert(
                (2, 5),
                IncrSend {
                    chunks: vec![b"chunk".to_vec()],
                    next: 0,
                    reply_type: 4,
                    selection: 3,
                    target: 4,
                },
            );
            serve_property_delete(&conn, 2, 5, &mut state);
        });
        assert_eq!(outcome, Some(()));
    }

    #[test]
    fn a_conversion_gives_up_on_a_server_that_stops_answering() {
        // The owner query is answered, the requests after it are not.
        let (conn, _server) = connection(&reply(1, 7));
        let outcome = finishes(move || {
            convert_read(
                &conn,
                1,
                2,
                3,
                4,
                64,
                TRANSFER_TIMEOUT,
                &mut |_| false,
                &mut DeferredQueue::new(),
            )
        });
        assert!(matches!(outcome, Some(Err(_))), "{outcome:?}");
    }
}
