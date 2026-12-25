//! Synchronous clipboard transfer: requestor reads (direct + INCR,
//! ~5 s deadline) and persistent owner-side serving of our own writes.
//!
//! `connect` creates a private connection, window, and serving thread so
//! `write` keeps answering conversions after it returns. Reads use
//! short-lived per-call connections and never touch the serving lock while
//! waiting, so a read from our own store cannot deadlock the server.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{Affinity, CaptureOrigin, Error, PayloadMap, Result};
use x11rb14::connection::Connection as _;
use x11rb14::protocol::xfixes;
use x11rb14::protocol::xproto::{self, Window};
use x11rb14::protocol::Event;

use crate::mime;
use crate::session::{self, Atoms, ServerState, TRANSFER_TIMEOUT};

/// Nothing tells whether the reported copy is still the one on the selection.
fn unverified() -> Error {
    Error::Unavailable("x11 selection could not be verified".to_string())
}

/// The server time in a token, or 0 when it names none.
fn named_time(token: &str) -> u32 {
    token
        .split_once("-seen:")
        .map_or(token, |(token, _)| token)
        .rsplit_once("-ts:")
        .and_then(|(_, time)| time.parse().ok())
        .unwrap_or(0)
}

/// X11 clipboard transfer.
pub struct X11Transfer {
    primary: bool,
    display: Option<String>,
    win: Window,
    serving: Arc<ServingConn>,
    shared: Arc<Mutex<TransferShared>>,
    stop: Arc<AtomicBool>,
    health: Arc<AtomicU8>,
    worker: Option<JoinHandle<()>>,
    selection_watch: Arc<CaptureWatch>,
}

type WatchState = crate::watch_policy::WatchPolicy<crate::selection_watch::SelectionWatch>;

struct CaptureWatch {
    display: Option<String>,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    active: AtomicBool,
    guard_unavailable_logged: AtomicBool,
    state: Mutex<Option<WatchState>>,
}

impl CaptureWatch {
    fn needed(&self) -> bool {
        self.active.load(Ordering::Relaxed) && (self.enabled)()
    }

    fn maintain(&self) {
        let Some(mut state) = self.take_state() else {
            return;
        };
        state.update(
            self.needed(),
            || crate::selection_watch::SelectionWatch::connect(self.display.as_deref()),
            || {
                let _ = clipmonger_core::runtime_log::global_emit(
                    clipmonger_core::runtime_log::Role::Daemon,
                    clipmonger_core::runtime_log::Severity::Warn,
                    "capture.office_watch_connect_failed",
                    &[("class", "unavailable")],
                );
            },
        );
        if let Some(watch) = state.watch.as_mut() {
            let _ = watch.drain_pending();
        }
        self.put_state(state);
    }

    // Move the connection out before X calls: neither setup nor capture
    // round trips may hold the shared watch mutex.
    fn take_state(&self) -> Option<WatchState> {
        self.state.try_lock().ok()?.take()
    }

    fn put_state(&self, mut state: WatchState) {
        if state
            .watch
            .as_ref()
            .is_some_and(crate::selection_watch::SelectionWatch::failed)
        {
            state.invalidate();
        }
        if !self.needed() {
            state.update(
                false,
                || Err::<crate::selection_watch::SelectionWatch, ()>(()),
                || {},
            );
        }
        if let Ok(mut slot) = self.state.lock() {
            *slot = Some(state);
        }
    }

    fn snapshot(&self, origin: CaptureOrigin) -> Option<(String, u64, u64)> {
        self.read_watch(|watch, deadline| watch.snapshot(origin, deadline))
            .map(|((token, revision), generation)| (token, revision, generation))
    }

    fn read_guard_snapshot(&self, origin: CaptureOrigin) -> Option<(String, u64, u64)> {
        self.read_watch(|watch, deadline| watch.guard_snapshot(origin, deadline))
            .map(|((token, revision), generation)| (token, revision, generation))
    }

    fn read_guard(
        &self,
        event: &clipmonger_platform::types::CaptureEvent,
    ) -> Result<Option<String>> {
        let expected = event.selection_indicator.as_deref();
        match self.read_guard_snapshot(event.origin) {
            None => self.guard_without_watch(event.origin, expected),
            snapshot => {
                let guard = self.guard_snapshot(expected, snapshot)?;
                self.or_ask_owner(event.origin, expected, guard)
            }
        }
    }

    fn read_guard_after(
        &self,
        event: &clipmonger_platform::types::CaptureEvent,
        before: &str,
    ) -> Result<Option<String>> {
        match self.read_guard_snapshot(event.origin) {
            None => self.guard_without_watch(event.origin, Some(before)),
            snapshot => {
                let guard = self.guard_after_snapshot(before, snapshot)?;
                self.or_ask_owner(event.origin, Some(before), guard)
            }
        }
    }

    /// A reconnected watch knows who owns the selection but not since when, so
    /// a second copy from the same window would pass. The owner is asked.
    fn or_ask_owner(
        &self,
        origin: CaptureOrigin,
        expected: Option<&str>,
        guard: Option<String>,
    ) -> Result<Option<String>> {
        match expected {
            Some(expected) if guard.is_none() && named_time(expected) != 0 => {
                self.check_owner(origin, expected)?;
                Ok(Some(expected.to_string()))
            }
            _ => Ok(guard),
        }
    }

    /// An event can wait while the content is replaced, by a restore that
    /// puts a password back for one, so without the watch the server and the
    /// owner are asked what is there now. Our own writes are never captures.
    /// An event that names nothing cannot be checked and is not read.
    fn guard_without_watch(
        &self,
        origin: CaptureOrigin,
        expected: Option<&str>,
    ) -> Result<Option<String>> {
        self.guard_snapshot(expected, None)?;
        if !self.needed() {
            return Ok(None);
        }
        let expected = expected.ok_or_else(unverified)?;
        self.check_owner(origin, expected)?;
        Ok(Some(expected.to_string()))
    }

    /// Whether the selection is still the one `expected` names. The window
    /// does not tell its copies apart, so the owner is asked for the time it
    /// took the selection.
    fn check_owner(&self, origin: CaptureOrigin, expected: &str) -> Result<()> {
        let (conn, screen) = session::connect(self.display.as_deref())?;
        let atoms = Atoms::intern(&conn)?;
        let selection = match origin {
            CaptureOrigin::Clipboard => atoms.clipboard,
            CaptureOrigin::Primary => atoms.primary,
        };
        let owner = session::try_selection_owner(&conn, selection)?;
        let named = expected
            .strip_prefix("owner:")
            .and_then(|token| token.split_once("-ts:"))
            .and_then(|(named, _)| named.parse::<Window>().ok());
        // Our paste writes and restores from one window, so for one of ours
        // the owner alone does not tell which of the two is there.
        if named != Some(owner) || (owner != 0 && session::is_own_writer(&conn, &atoms, owner)?) {
            return Err(Error::CaptureChanged);
        }
        if owner == 0 {
            return Ok(());
        }
        let time = named_time(expected);
        if time == 0 {
            return Err(unverified());
        }
        let win = session::create_window(&conn, screen)?;
        session::mark_reader(&conn, &atoms, win);
        let mut serve = |_: session::OwnerEvent<'_>| false;
        let mut deferred = session::DeferredQueue::new();
        let (actual, value) = session::convert_read(
            &conn,
            selection,
            atoms.timestamp,
            win,
            atoms.tmp_prop,
            4,
            TRANSFER_TIMEOUT,
            &mut serve,
            &mut deferred,
        )
        .map_err(|_| unverified())?;
        let taken = <[u8; 4]>::try_from(value.as_slice())
            .ok()
            .filter(|_| actual == atoms.integer)
            .map_or(0, u32::from_ne_bytes);
        if taken == 0 {
            return Err(unverified());
        }
        // Server time wraps around.
        match taken.wrapping_sub(time).cast_signed() {
            0 => Ok(()),
            later if later > 0 => Err(Error::CaptureChanged),
            _ => Err(unverified()),
        }
    }

    fn guard_snapshot(
        &self,
        expected: Option<&str>,
        snapshot: Option<(String, u64, u64)>,
    ) -> Result<Option<String>> {
        let snapshot_missing = snapshot.is_none();
        if let Some((token, revision, generation)) = snapshot {
            let changed = expected.is_some_and(|expected| {
                let (expected, seen) = expected
                    .split_once("-seen:")
                    .map_or((expected, None), |(token, seen)| {
                        (token, seen.split_once(':'))
                    });
                let observed_change = seen.is_some_and(|(old_generation, old_revision)| {
                    old_generation.parse::<u64>().ok() == Some(generation)
                        && old_revision.parse::<u64>().is_ok_and(|old| old != revision)
                });
                observed_change
                    || match (expected.rsplit_once("-ts:"), token.rsplit_once("-ts:")) {
                        (Some((expected_owner, expected_time)), Some((owner, time))) => {
                            expected_owner != owner
                                || (expected_time != "0" && time != "0" && expected_time != time)
                        }
                        _ => expected != token,
                    }
            });
            if changed {
                return Err(Error::CaptureChanged);
            }
            // A reconnected watch seeds the owner with timestamp zero until a notification arrives.
            if !token.ends_with("-ts:0") {
                return Ok(Some(format!("{token}-seen:{generation}:{revision}")));
            }
        }
        // Warn once, and only for a watch that should have answered.
        if snapshot_missing
            && self.needed()
            && !self.guard_unavailable_logged.swap(true, Ordering::Relaxed)
        {
            let _ = clipmonger_core::runtime_log::global_emit(
                clipmonger_core::runtime_log::Role::Daemon,
                clipmonger_core::runtime_log::Severity::Warn,
                "capture.guard_unavailable",
                &[],
            );
        }
        Ok(None)
    }

    fn guard_after_snapshot(
        &self,
        before: &str,
        snapshot: Option<(String, u64, u64)>,
    ) -> Result<Option<String>> {
        // A reconnect restarts local counters without changing the clipboard.
        self.guard_snapshot(Some(before), snapshot)
            .map(|guard| guard.map(|_| before.to_string()))
    }

    fn subscription_snapshot(&self, owner: Window) -> Option<(String, u64)> {
        self.read_watch(|watch, _| watch.subscription_snapshot(owner))
            .map(|(snapshot, _)| snapshot)
    }

    fn read_watch<R>(
        &self,
        read: impl FnOnce(&mut crate::selection_watch::SelectionWatch, std::time::Instant) -> Option<R>,
    ) -> Option<(R, u64)> {
        if !self.needed() {
            return None;
        }
        let deadline = std::time::Instant::now() + TRANSFER_TIMEOUT;
        let mut state = loop {
            if let Some(state) = self.take_state() {
                break state;
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        let snapshot = if self.needed() {
            state.watch.as_mut().and_then(|watch| read(watch, deadline))
        } else {
            None
        };
        let generation = state.generation;
        self.put_state(state);
        snapshot.map(|snapshot| (snapshot, generation))
    }
}

/// Serving connection: locked before [`TransferShared`] everywhere.
struct ServingConn {
    conn: Mutex<x11rb14::rust_connection::RustConnection>,
    atoms: Atoms,
}

#[derive(Default)]
struct TransferShared {
    server: ServerState,
    /// `owner:<win>-ts:<serial>` (X-F3); `None` before any activity.
    indicator: Option<String>,
    serial: u64,
    /// Owner the indicator was recorded for (reads only refresh it when
    /// ownership moved, so a restore check never invalidates itself).
    last_owner: Option<Window>,
    /// Whether one program has asked for what we serve now.
    watch: Option<ReadWatch>,
}

struct ReadWatch {
    /// Any window of the program.
    window: Window,
    /// Cleared once we serve something else.
    open: bool,
    read: bool,
    /// When it last asked for anything or took a part.
    active: Option<Instant>,
    /// Its requests that are being sent in parts.
    parts: Vec<(Window, xproto::Atom)>,
}

impl ReadWatch {
    /// Whether `requestor` belongs to the watched program's own X client; a
    /// clipboard manager or another program does not count.
    fn is_from(&self, conn: &x11rb14::rust_connection::RustConnection, requestor: Window) -> bool {
        let client = !conn.setup().resource_id_mask;
        requestor & client == self.window & client
    }
}

impl TransferShared {
    fn close_watch(&mut self) {
        if let Some(watch) = self.watch.as_mut() {
            watch.open = false;
        }
    }

    /// Note a request made by the watched program, once it is answered;
    /// `served` names the target whose bytes it was given.
    fn note_read(
        &mut self,
        conn: &x11rb14::rust_connection::RustConnection,
        req: &xproto::SelectionRequestEvent,
        served: Option<&str>,
    ) {
        let Some(watch) = self.watch.as_mut().filter(|watch| watch.open) else {
            return;
        };
        if !watch.is_from(conn, req.requestor) {
            return;
        }
        watch.active = Some(Instant::now());
        watch.read |= served.is_some_and(|name| {
            matches!(name, "UTF8_STRING" | "STRING" | "TEXT") || name.starts_with("text/plain")
        });
        // An obsolete requestor names no property (ICCCM 2.2).
        let property = if req.property == 0 {
            req.target
        } else {
            req.property
        };
        if self.server.sending(req.requestor, property) {
            watch.parts.push((req.requestor, property));
        }
    }

    /// Note that the watched program took a part of a transfer.
    fn note_part(&mut self, conn: &x11rb14::rust_connection::RustConnection, requestor: Window) {
        if let Some(watch) = self.watch.as_mut().filter(|watch| watch.open) {
            if watch.is_from(conn, requestor) {
                watch.active = Some(Instant::now());
            }
        }
    }
}

const SERVING_HEALTHY: u8 = 0;
const SERVING_UNKNOWN: u8 = 1;
const SERVING_DEAD: u8 = 2;

fn connection_is_dead(error: &x11rb14::errors::ConnectionError) -> bool {
    match error {
        x11rb14::errors::ConnectionError::IoError(error) => matches!(
            error.kind(),
            std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::NotConnected
        ),
        _ => false,
    }
}

impl X11Transfer {
    /// Connect to `display` (or `$DISPLAY`) and start the serving thread.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] without an X session.
    pub fn connect(display: Option<&str>) -> Result<Self> {
        Self::connect_selection(display, false, Arc::new(|| false))
    }

    /// Connect a persistent PRIMARY owner without taking ownership yet.
    ///
    /// # Errors
    /// Returns an error when the X server is unavailable.
    pub fn connect_primary(display: Option<&str>) -> Result<Self> {
        Self::connect_selection(display, true, Arc::new(|| false))
    }

    /// Connect with a live policy controlling the capture selection watch.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] without an X session.
    pub fn connect_with_capture_policy(
        display: Option<&str>,
        policy: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Self> {
        Self::connect_selection(display, false, policy)
    }

    fn connect_selection(
        display: Option<&str>,
        primary: bool,
        policy: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Self> {
        #[cfg(not(unix))]
        {
            let _ = display;
            return Err(Error::Unavailable(
                "x11 transfer needs a Unix X11 session".to_string(),
            ));
        }
        #[cfg(unix)]
        {
            let display_name = session::display_name(display);
            let (conn, screen) = session::connect(display_name.as_deref())?;
            let win = session::create_window(&conn, screen)?;
            let atoms = Atoms::intern(&conn)?;
            session::mark_writer(&conn, &atoms, win)?;
            let selection = if primary {
                atoms.primary
            } else {
                atoms.clipboard
            };
            watch_acquisitions(&conn, win, selection);
            let serving = Arc::new(ServingConn {
                conn: Mutex::new(conn),
                atoms,
            });
            let shared = Arc::new(Mutex::new(TransferShared::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let health = Arc::new(AtomicU8::new(SERVING_HEALTHY));
            let selection_watch = Arc::new(CaptureWatch {
                display: display_name.clone(),
                enabled: policy,
                active: AtomicBool::new(true),
                guard_unavailable_logged: AtomicBool::new(false),
                state: Mutex::new(Some(crate::watch_policy::WatchPolicy::default())),
            });
            selection_watch.maintain();
            let worker_watch = Arc::clone(&selection_watch);
            let worker_serving = Arc::clone(&serving);
            let worker_shared = Arc::clone(&shared);
            let worker_stop = Arc::clone(&stop);
            let worker_health = Arc::clone(&health);
            let worker = std::thread::spawn(move || {
                serve_loop(
                    &worker_serving,
                    &worker_shared,
                    &worker_stop,
                    &worker_health,
                    &worker_watch,
                );
            });
            Ok(Self {
                primary,
                display: display_name,
                win,
                serving,
                shared,
                stop,
                health,
                worker: Some(worker),
                selection_watch,
            })
        }
    }

    /// Reuse the monitor's owner query for a newly subscribed selection.
    /// No server or owner round trip is made here.
    #[must_use]
    pub fn capture_subscription_indicator(&self, owner: Window) -> Option<String> {
        self.selection_watch
            .subscription_snapshot(owner)
            .map(|(token, _)| token)
    }

    /// Whether this transfer's retained serving connection is known alive.
    ///
    /// # Errors
    /// Returns an error when health is unknown; only `Ok(false)` confirms death.
    pub fn serving_health(&self) -> Result<bool> {
        match self.health.load(Ordering::Acquire) {
            SERVING_DEAD => Ok(false),
            SERVING_HEALTHY
                if self
                    .worker
                    .as_ref()
                    .is_some_and(|worker| !worker.is_finished()) =>
            {
                Ok(true)
            }
            _ => Err(Error::Unavailable(
                "X11 serving connection health unknown".into(),
            )),
        }
    }

    /// Stop and join a confirmed-dead serving worker without retiring it.
    ///
    /// # Errors
    /// Refuses to stop a healthy or unknown selection owner.
    pub fn close_dead_serving(&mut self) -> Result<()> {
        if self.health.load(Ordering::Acquire) != SERVING_DEAD {
            return Err(Error::Denied(
                "X11 serving connection is not known dead".into(),
            ));
        }
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| Error::Unavailable("X11 serving worker failed".into()))?;
        }
        Ok(())
    }

    /// Multi-format atomic write, served persistently afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] without an X session.
    pub fn write(&self, payload: &[(String, Vec<u8>)]) -> Result<()> {
        let conn = self
            .serving
            .conn
            .lock()
            .map_err(|e| Error::Io(format!("transfer conn lock failed: {e}")))?;
        let mut shared = self
            .shared
            .lock()
            .map_err(|e| Error::Io(format!("transfer state lock failed: {e}")))?;
        session::claim_selection(&conn, self.win, self.selection(&self.serving.atoms))?;
        shared.close_watch();
        shared.server.store.payloads = payload.to_vec();
        shared.serial += 1;
        shared.last_owner = Some(self.win);
        shared.indicator = Some(format!("owner:{}-ts:{}", self.win, shared.serial));
        Ok(())
    }

    /// [`Self::write`] claimed as of server time `time`: `false`, with
    /// nothing changed, when the selection changed hands since.
    pub(crate) fn write_at(&self, time: u32, payload: &[(String, Vec<u8>)]) -> Result<bool> {
        let conn = self
            .serving
            .conn
            .lock()
            .map_err(|e| Error::Io(format!("transfer conn lock failed: {e}")))?;
        let mut shared = self
            .shared
            .lock()
            .map_err(|e| Error::Io(format!("transfer state lock failed: {e}")))?;
        let selection = self.selection(&self.serving.atoms);
        if !session::claim_selection_at(&conn, self.win, selection, time)? {
            return Ok(false);
        }
        shared.close_watch();
        shared.server.store.payloads = payload.to_vec();
        shared.serial += 1;
        shared.last_owner = Some(self.win);
        shared.indicator = Some(format!("owner:{}-ts:{}", self.win, shared.serial));
        Ok(true)
    }

    /// A live token naming this transfer's window, at no particular time.
    pub(crate) fn owner_token(&self) -> String {
        format!("owner:{}-ts:0", self.win)
    }

    fn selection(&self, atoms: &Atoms) -> u32 {
        if self.primary {
            atoms.primary
        } else {
            atoms.clipboard
        }
    }

    /// Watch for the program owning `window` to ask for the text now served.
    pub(crate) fn watch_reads(&self, window: Window) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.watch = Some(ReadWatch {
                window,
                open: true,
                read: false,
                active: None,
                parts: Vec::new(),
            });
        }
    }

    /// Whether the watched program has asked.
    pub(crate) fn was_read(&self) -> bool {
        self.shared
            .lock()
            .is_ok_and(|shared| shared.watch.as_ref().is_some_and(|watch| watch.read))
    }

    /// Whether the watched program has asked for the text, and whether it is
    /// done: no transfer unfinished and nothing asked or taken for `grace`.
    /// `None` when nothing is watched.
    pub(crate) fn read_progress(&self, grace: Duration) -> Option<(bool, bool)> {
        let shared = self.shared.lock().ok()?;
        let watch = shared.watch.as_ref()?;
        let sending = watch
            .parts
            .iter()
            .any(|&(requestor, property)| shared.server.sending(requestor, property));
        let quiet = watch.active.is_none_or(|at| at.elapsed() >= grace);
        Some((watch.read, !sending && quiet))
    }

    /// Release PRIMARY only while this transfer still owns it.
    ///
    /// # Errors
    /// Returns an error when ownership cannot be queried or changed.
    pub fn release(&self) -> Result<()> {
        let conn = self
            .serving
            .conn
            .lock()
            .map_err(|e| Error::Io(e.to_string()))?;
        let selection = self.selection(&self.serving.atoms);
        if session::try_selection_owner(&conn, selection)? == self.win {
            session::claim_selection(&conn, 0, selection)?;
        }
        self.shared
            .lock()
            .map_err(|e| Error::Io(e.to_string()))?
            .server
            .store
            .payloads
            .clear();
        Ok(())
    }

    /// Leave the selection without an owner.
    #[cfg(test)]
    pub(crate) fn release_clipboard(&self) {
        self.release().expect("release");
    }

    /// [`ClipboardTransfer::formats`] that gives the owner `wait` to answer.
    pub(crate) fn formats_within(&self, wait: Duration) -> Result<Vec<String>> {
        Ok(mime::offered_mimes(&self.target_names(self.primary, wait)?))
    }

    /// The names the selection's owner gives for `TARGETS`.
    fn target_names(&self, primary: bool, wait: Duration) -> Result<Vec<String>> {
        let (conn, screen) = session::connect(self.display.as_deref())?;
        let atoms = Atoms::intern(&conn)?;
        let win = session::create_window(&conn, screen)?;
        let mut serve = |_: session::OwnerEvent<'_>| false;
        let mut deferred = session::DeferredQueue::new();
        let selection = if primary {
            atoms.primary
        } else {
            atoms.clipboard
        };
        let targets = session::read_targets(
            &conn,
            selection,
            atoms.targets,
            win,
            atoms.tmp_prop,
            wait,
            &mut serve,
            &mut deferred,
        )?;
        Ok(session::atom_names(&conn, &targets)
            .into_iter()
            .flatten()
            .collect())
    }

    fn selection_snapshot(&self, origin: CaptureOrigin) -> Option<(String, u64, u64)> {
        self.selection_watch.snapshot(origin)
    }

    /// Read one canonical MIME with a per-call connection.
    fn read_one(&self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        self.read_selection(self.primary, mime, max_bytes)
    }

    fn read_selection(&self, primary: bool, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        self.read_selection_within(primary, mime, max_bytes, TRANSFER_TIMEOUT)
    }

    /// [`ClipboardTransfer::read`] that gives the owner `wait` to answer.
    pub(crate) fn read_within(
        &self,
        mime: &str,
        max_bytes: u64,
        wait: Duration,
    ) -> Result<Vec<u8>> {
        self.read_selection_within(self.primary, mime, max_bytes, wait)
    }

    fn read_selection_within(
        &self,
        primary: bool,
        mime: &str,
        max_bytes: u64,
        wait: Duration,
    ) -> Result<Vec<u8>> {
        let (conn, screen) = session::connect(self.display.as_deref())?;
        let atoms = Atoms::intern(&conn)?;
        let win = session::create_window(&conn, screen)?;
        session::mark_reader(&conn, &atoms, win);
        let selection = if primary {
            atoms.primary
        } else {
            atoms.clipboard
        };
        let target = atoms.atom_for_mime(&conn, mime)?;
        if target == 0 {
            return Err(Error::Unsupported(format!("unknown target '{mime}'")));
        }
        let mut serve = |_: session::OwnerEvent<'_>| false;
        let mut deferred = session::DeferredQueue::new();
        let (_actual, value) = session::convert_read(
            &conn,
            selection,
            target,
            win,
            atoms.tmp_prop,
            max_bytes,
            wait,
            &mut serve,
            &mut deferred,
        )?;
        let observed = session::selection_owner(&conn, selection);
        drop(conn);
        if let Ok(mut shared) = self.shared.lock() {
            if primary == self.primary && shared.last_owner != Some(observed) {
                shared.last_owner = Some(observed);
                shared.serial += 1;
                shared.indicator = Some(format!("owner:{observed}-ts:{}", shared.serial));
            }
        }
        mime::text_from_x11(mime, value, max_bytes)
    }
}

/// A retired owner: its writer is gone but the serving connection stays
/// alive (still answering conversions) until process exit. X11 selections
/// need a living owner; dropping a writer must not blank the clipboard.
struct RetiredOwner {
    _serving: Arc<ServingConn>,
    _shared: Arc<Mutex<TransferShared>>,
    _stop: Arc<AtomicBool>,
    _worker: JoinHandle<()>,
}

static RETIRED: std::sync::LazyLock<Mutex<Vec<RetiredOwner>>> =
    std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

/// Park a writer's serving state instead of stopping it.
fn retire_serving(
    serving: Arc<ServingConn>,
    shared: Arc<Mutex<TransferShared>>,
    stop: Arc<AtomicBool>,
    worker: JoinHandle<()>,
) {
    if let Ok(mut retired) = RETIRED.lock() {
        retired.push(RetiredOwner {
            _serving: serving,
            _shared: shared,
            _stop: stop,
            _worker: worker,
        });
    } else {
        stop.store(true, Ordering::Relaxed);
        let _ = worker.join();
    }
}

impl Drop for X11Transfer {
    fn drop(&mut self) {
        self.selection_watch.active.store(false, Ordering::Relaxed);
        self.selection_watch.maintain();
        if let Some(worker) = self.worker.take() {
            retire_serving(
                Arc::clone(&self.serving),
                Arc::clone(&self.shared),
                Arc::clone(&self.stop),
                worker,
            );
        }
    }
}

/// Ask to be told when `win` takes `selection`, for the time `TIMESTAMP`
/// reports. Without `XFixes` the request's own time is reported instead.
fn watch_acquisitions(
    conn: &x11rb14::rust_connection::RustConnection,
    win: Window,
    selection: xproto::Atom,
) {
    session::bounded(conn, std::time::Instant::now() + TRANSFER_TIMEOUT, || {
        xfixes::query_version(conn, 5, 0).ok()?.reply().ok()?;
        xfixes::select_selection_input(
            conn,
            win,
            selection,
            xfixes::SelectionEventMask::SET_SELECTION_OWNER,
        )
        .ok()?
        .check()
        .ok()
    });
}

/// Answer conversions of our owned window until `stop`.
fn serve_loop(
    serving: &Arc<ServingConn>,
    shared: &Arc<Mutex<TransferShared>>,
    stop: &Arc<AtomicBool>,
    health: &Arc<AtomicU8>,
    selection_watch: &CaptureWatch,
) {
    while !stop.load(Ordering::Relaxed) {
        selection_watch.maintain();
        let event = if let Ok(conn) = serving.conn.lock() {
            match conn.poll_for_event() {
                Ok(event) => {
                    health.store(SERVING_HEALTHY, Ordering::Release);
                    event
                }
                Err(error) if connection_is_dead(&error) => {
                    health.store(SERVING_DEAD, Ordering::Release);
                    break;
                }
                Err(_) => {
                    health.store(SERVING_UNKNOWN, Ordering::Release);
                    None
                }
            }
        } else {
            health.store(SERVING_UNKNOWN, Ordering::Release);
            None
        };
        match event {
            Some(Event::SelectionRequest(req)) => {
                if let (Ok(conn), Ok(mut guard)) = (serving.conn.lock(), shared.lock()) {
                    let served = session::serve_selection_request(
                        &conn,
                        &serving.atoms,
                        &req,
                        &mut guard.server,
                    );
                    guard.note_read(&conn, &req, served.as_deref());
                }
            }
            Some(Event::PropertyNotify(event)) if event.state == xproto::Property::DELETE => {
                if let (Ok(conn), Ok(mut guard)) = (serving.conn.lock(), shared.lock()) {
                    let part = guard.server.sending(event.window, event.atom);
                    session::serve_property_delete(
                        &conn,
                        event.window,
                        event.atom,
                        &mut guard.server,
                    );
                    if part {
                        guard.note_part(&conn, event.window);
                    }
                }
            }
            Some(Event::XfixesSelectionNotify(event)) => {
                if let Ok(mut guard) = shared.lock() {
                    guard.server.note_owner_change(&event);
                }
            }
            Some(_) => {}
            // Wait on the socket without the lock. Requests made meanwhile on
            // this connection can buffer an event the socket no longer shows,
            // so the wait is bounded.
            None => {
                let fd = serving.conn.lock().ok().map(|conn| {
                    use std::os::fd::AsRawFd as _;
                    conn.stream().as_raw_fd()
                });
                match fd {
                    Some(fd) => session::wait_fd(fd, SERVE_WAIT),
                    None => std::thread::sleep(SERVE_WAIT),
                }
            }
        }
    }
}

/// Longest wait of the serving loop between checks of its buffer and the
/// stop flag.
const SERVE_WAIT: Duration = Duration::from_millis(50);

impl ClipboardTransfer for X11Transfer {
    const AFFINITY: Affinity = Affinity::Worker;

    fn formats(&self) -> Result<Vec<String>> {
        self.formats_within(TRANSFER_TIMEOUT)
    }

    fn read(&self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        self.read_one(mime, max_bytes)
    }

    fn read_capture(
        &self,
        origin: clipmonger_platform::types::CaptureOrigin,
        mime: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        self.read_selection(
            origin == clipmonger_platform::types::CaptureOrigin::Primary,
            mime,
            max_bytes,
        )
    }

    fn write(&self, payload: &PayloadMap) -> Result<()> {
        self.write(payload.as_slice())
    }

    fn capture_read_guard(
        &self,
        event: &clipmonger_platform::types::CaptureEvent,
    ) -> Result<Option<String>> {
        self.selection_watch.read_guard(event)
    }

    fn capture_read_guard_after(
        &self,
        event: &clipmonger_platform::types::CaptureEvent,
        before: &str,
    ) -> Result<Option<String>> {
        self.selection_watch.read_guard_after(event, before)
    }

    fn capture_indicator(&self, selection: CaptureOrigin) -> Option<String> {
        self.selection_snapshot(selection)
            .map(|(token, _, _)| token)
    }

    fn capture_event_indicator(
        &self,
        event: &clipmonger_platform::types::CaptureEvent,
    ) -> Option<String> {
        let expected = event.selection_indicator.as_ref()?;
        let (token, revision, generation) = self.selection_snapshot(event.origin)?;
        (token == *expected).then(|| format!("{token}-seen:{generation}:{revision}"))
    }

    fn capture_marked_secret(&self, event: &clipmonger_platform::types::CaptureEvent) -> bool {
        // A failed request says nothing: the read guard stays the main check,
        // and a copy whose program just quit must not be lost.
        self.target_names(event.origin == CaptureOrigin::Primary, TRANSFER_TIMEOUT)
            .is_ok_and(|names| {
                names
                    .iter()
                    .any(|name| name == clipmonger_platform::types::PASSWORD_HINT)
            })
    }

    fn unchanged_indicator(&self) -> Option<String> {
        self.shared
            .lock()
            .ok()
            .and_then(|guard| guard.indicator.clone())
    }
}

/// Scratch-window liveness helper shared with paste (window must exist).
pub(crate) fn window_exists(display: Option<&str>, win: Window) -> bool {
    let Ok((conn, _)) = session::connect(display) else {
        return false;
    };
    session::window_alive(&conn, win)
}

#[cfg(test)]
mod serving_health_tests {
    use super::connection_is_dead;
    use x11rb14::errors::ConnectionError;

    #[test]
    fn only_terminal_io_errors_confirm_dead_connection() {
        for kind in [
            std::io::ErrorKind::UnexpectedEof,
            std::io::ErrorKind::BrokenPipe,
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::ConnectionAborted,
            std::io::ErrorKind::NotConnected,
        ] {
            assert!(connection_is_dead(&ConnectionError::IoError(
                std::io::Error::from(kind)
            )));
        }
        for kind in [
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::Interrupted,
            std::io::ErrorKind::Other,
        ] {
            assert!(!connection_is_dead(&ConnectionError::IoError(
                std::io::Error::from(kind)
            )));
        }
        assert!(!connection_is_dead(&ConnectionError::UnknownError));
    }
}

#[cfg(test)]
mod capture_guard_tests {
    use super::*;

    #[test]
    fn the_guard_warning_is_kept_for_a_needed_watch_without_a_snapshot() {
        let watch = |needed: bool| CaptureWatch {
            display: None,
            enabled: Arc::new(move || needed),
            active: AtomicBool::new(true),
            guard_unavailable_logged: AtomicBool::new(false),
            state: Mutex::new(Some(WatchState::default())),
        };
        let warned = |watch: &CaptureWatch| watch.guard_unavailable_logged.load(Ordering::Relaxed);

        // The copy present at startup or after a reconnect has no time yet.
        let seeded = watch(true);
        let snapshot = Some(("owner:10-ts:0".into(), 0, 1));
        assert!(matches!(seeded.guard_snapshot(None, snapshot), Ok(None)));
        assert!(!warned(&seeded));

        let unwanted = watch(false);
        assert!(matches!(unwanted.guard_snapshot(None, None), Ok(None)));
        assert!(!warned(&unwanted));

        let broken = watch(true);
        assert!(matches!(broken.guard_snapshot(None, None), Ok(None)));
        assert!(warned(&broken));
    }

    #[test]
    fn owner_changes_observed_between_matching_snapshots_discard_the_read() {
        let watch = CaptureWatch {
            display: None,
            enabled: Arc::new(|| true),
            active: AtomicBool::new(true),
            guard_unavailable_logged: AtomicBool::new(false),
            state: Mutex::new(Some(WatchState::default())),
        };
        let before = watch
            .guard_snapshot(None, Some(("owner:10-ts:8".into(), 1, 1)))
            .unwrap()
            .unwrap();
        assert!(matches!(
            watch.guard_after_snapshot(&before, Some(("owner:0-ts:0".into(), 2, 1))),
            Err(Error::CaptureChanged)
        ));
        assert!(matches!(
            watch.guard_snapshot(Some(&before), Some(("owner:10-ts:8".into(), 3, 1))),
            Err(Error::CaptureChanged)
        ));
    }

    #[test]
    fn reconnect_with_an_unknown_timestamp_does_not_discard_the_read() {
        let watch = CaptureWatch {
            display: None,
            enabled: Arc::new(|| true),
            active: AtomicBool::new(true),
            guard_unavailable_logged: AtomicBool::new(false),
            state: Mutex::new(Some(WatchState::default())),
        };
        let event = clipmonger_platform::types::CaptureEvent {
            ignored_app: false,
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
            native_sequence: None,
            offers: vec![],
            initial: false,
            source_apps: vec![],
            selection_indicator: Some("owner:10-ts:8".into()),
        };
        let before = watch
            .guard_snapshot(
                event.selection_indicator.as_deref(),
                Some(("owner:10-ts:8".into(), 1, 1)),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            Some(before.clone()),
            watch
                .guard_after_snapshot(&before, Some(("owner:10-ts:8".into(), 0, 2)))
                .unwrap()
        );
        assert!(matches!(
            watch.guard_snapshot(
                event.selection_indicator.as_deref(),
                Some(("owner:10-ts:0".into(), 0, 2))
            ),
            Ok(None)
        ));
        assert!(matches!(
            watch.guard_snapshot(
                event.selection_indicator.as_deref(),
                Some(("owner:11-ts:0".into(), 0, 2))
            ),
            Err(Error::CaptureChanged)
        ));
        assert!(matches!(
            watch.guard_snapshot(
                event.selection_indicator.as_deref(),
                Some(("owner:10-ts:9".into(), 1, 1))
            ),
            Err(Error::CaptureChanged)
        ));
    }

    /// A needed watch that does not answer.
    fn unanswering(display: &str) -> CaptureWatch {
        CaptureWatch {
            display: Some(display.to_string()),
            enabled: Arc::new(|| true),
            active: AtomicBool::new(true),
            guard_unavailable_logged: AtomicBool::new(false),
            state: Mutex::new(Some(WatchState::default())),
        }
    }

    fn reported_copy(owner: Window) -> clipmonger_platform::types::CaptureEvent {
        clipmonger_platform::types::CaptureEvent {
            ignored_app: false,
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
            native_sequence: None,
            offers: vec![],
            initial: false,
            source_apps: vec![],
            selection_indicator: Some(format!("owner:{owner}-ts:5")),
        }
    }

    #[derive(Clone, Copy)]
    enum Answer {
        Time(u32),
        Refuse,
        Silent,
    }

    /// An owner of the clipboard, on its own connection, that answers
    /// `TIMESTAMP` as told.
    struct TimeOwner {
        window: Window,
        answer: Arc<Mutex<Answer>>,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl TimeOwner {
        fn claim(display: &str, answer: Answer) -> Self {
            let answer = Arc::new(Mutex::new(answer));
            let stop = Arc::new(AtomicBool::new(false));
            let (claimed, window) = std::sync::mpsc::channel();
            let (display, told, stopped) = (display.to_string(), answer.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                let (conn, screen) = session::connect(Some(&display)).expect("connect");
                let atoms = Atoms::intern(&conn).expect("atoms");
                let window = session::create_window(&conn, screen).expect("window");
                session::claim_selection(&conn, window, atoms.clipboard).expect("claim");
                session::try_selection_owner(&conn, atoms.clipboard).expect("claimed");
                claimed.send(window).expect("claimed");
                while !stopped.load(Ordering::Relaxed) {
                    let Ok(Some(event)) = conn.poll_for_event() else {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    };
                    let Event::SelectionRequest(req) = event else {
                        continue;
                    };
                    let answer = *told.lock().expect("answer");
                    let property = match answer {
                        Answer::Silent => continue,
                        Answer::Time(time) if req.target == atoms.timestamp => {
                            x11rb14::wrapper::ConnectionExt::change_property32(
                                &conn,
                                xproto::PropMode::REPLACE,
                                req.requestor,
                                req.property,
                                atoms.integer,
                                &[time],
                            )
                            .expect("property")
                            .check()
                            .expect("property check");
                            req.property
                        }
                        _ => 0,
                    };
                    session::send_selection_notify(
                        &conn,
                        req.time,
                        req.requestor,
                        req.selection,
                        req.target,
                        property,
                    )
                    .expect("notify");
                }
            });
            Self {
                window: window.recv().expect("owner"),
                answer,
                stop,
                thread: Some(thread),
            }
        }

        fn answers(&self, answer: Answer) {
            *self.answer.lock().expect("answer") = answer;
        }
    }

    impl Drop for TimeOwner {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn unread(outcome: &Result<Option<String>>) -> bool {
        matches!(outcome, Err(error) if !matches!(error, Error::CaptureChanged))
    }

    #[test]
    fn without_a_watch_the_owner_is_asked_when_it_took_the_selection() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let owner = TimeOwner::claim(&display, Answer::Time(5));
        let watch = unanswering(&display);
        let event = reported_copy(owner.window);
        let before = watch.read_guard(&event).expect("same copy").expect("guard");
        assert!(watch.read_guard_after(&event, &before).is_ok());

        // A second copy from the same window.
        owner.answers(Answer::Time(6));
        let outcome = watch.read_guard(&event);
        assert!(matches!(outcome, Err(Error::CaptureChanged)), "{outcome:?}");
        let outcome = watch.read_guard_after(&event, &before);
        assert!(matches!(outcome, Err(Error::CaptureChanged)), "{outcome:?}");

        for answer in [
            Answer::Time(4),
            Answer::Time(0),
            Answer::Refuse,
            Answer::Silent,
        ] {
            owner.answers(answer);
            let outcome = watch.read_guard(&event);
            assert!(unread(&outcome), "{outcome:?}");
        }

        owner.answers(Answer::Time(5));
        let mut timeless = reported_copy(owner.window);
        timeless.selection_indicator = Some(format!("owner:{}-ts:0", owner.window));
        let outcome = watch.read_guard(&timeless);
        assert!(unread(&outcome), "{outcome:?}");
    }

    #[test]
    fn without_a_watch_an_event_with_no_token_is_unread() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let owner = TimeOwner::claim(&display, Answer::Time(5));
        let mut event = reported_copy(owner.window);
        event.selection_indicator = None;
        let outcome = unanswering(&display).read_guard(&event);
        assert!(unread(&outcome), "{outcome:?}");
    }

    #[test]
    fn a_reconnected_watch_asks_the_owner_for_the_time_it_missed() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let owner = TimeOwner::claim(&display, Answer::Time(5));
        let watch = unanswering(&display);
        watch.maintain();
        assert!(watch
            .read_guard_snapshot(CaptureOrigin::Clipboard)
            .is_some_and(|(token, _, _)| token.ends_with("-ts:0")));
        let event = reported_copy(owner.window);
        let before = watch.read_guard(&event).expect("same copy").expect("guard");
        assert!(watch.read_guard_after(&event, &before).is_ok());

        owner.answers(Answer::Time(6));
        let outcome = watch.read_guard(&event);
        assert!(matches!(outcome, Err(Error::CaptureChanged)), "{outcome:?}");
        let outcome = watch.read_guard_after(&event, &before);
        assert!(matches!(outcome, Err(Error::CaptureChanged)), "{outcome:?}");
    }

    #[test]
    fn without_a_watch_an_event_for_a_replaced_owner_is_not_read() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let first = TimeOwner::claim(&display, Answer::Time(5));
        let watch = unanswering(&display);

        // The owner the event names still holds the selection, so it is read,
        // and a replacement during the read can still be told.
        let before = watch
            .read_guard(&reported_copy(first.window))
            .expect("current");
        assert!(before.is_some());

        let _second = TimeOwner::claim(&display, Answer::Time(5));
        assert!(matches!(
            watch.read_guard(&reported_copy(first.window)),
            Err(Error::CaptureChanged)
        ));
    }

    /// A paste writes and restores from one window, so a late report of the
    /// write would pass for the restored content.
    #[test]
    fn without_a_watch_a_report_of_our_own_write_is_not_read() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let transfer = X11Transfer::connect(Some(&display)).expect("transfer");
        transfer
            .write(&[("text/plain".to_string(), b"ours".to_vec())])
            .expect("write");
        let outcome = unanswering(&display).read_guard(&reported_copy(transfer.win));
        assert!(matches!(outcome, Err(Error::CaptureChanged)), "{outcome:?}");
    }

    #[test]
    fn without_a_watch_or_an_owner_query_an_event_is_unread() {
        // No server listens there.
        let watch = unanswering(":59999");
        let outcome = watch.read_guard(&reported_copy(10));
        assert!(
            matches!(outcome, Err(ref error) if !matches!(error, Error::CaptureChanged)),
            "{outcome:?}"
        );
    }

    /// An event with no time cannot show that its window took the selection
    /// again, this time for a password.
    #[test]
    fn a_password_offered_by_the_same_window_after_the_report_is_seen() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let reader = X11Transfer::connect(Some(&display)).expect("reader");
        let text = ("text/plain".to_string(), b"copy".to_vec());
        let hint = format!("x-os/{}", clipmonger_platform::types::PASSWORD_HINT);
        let marked = [text.clone(), (hint, b"secret".to_vec())];
        for origin in [CaptureOrigin::Clipboard, CaptureOrigin::Primary] {
            let primary = origin == CaptureOrigin::Primary;
            let owner = if primary {
                X11Transfer::connect_primary(Some(&display))
            } else {
                X11Transfer::connect(Some(&display))
            }
            .expect("owner");
            let mut event = reported_copy(owner.win);
            event.origin = origin;
            event.selection_indicator = (!primary).then(|| owner.owner_token());
            owner.write(std::slice::from_ref(&text)).expect("copy");
            assert!(!reader.capture_marked_secret(&event), "{origin:?}");
            owner.write(&marked).expect("password");
            assert!(reader.capture_marked_secret(&event), "{origin:?}");
            // With nothing to ask, the read guard alone decides.
            owner.release().expect("release");
            assert!(!reader.capture_marked_secret(&event), "{origin:?}");
        }
    }

    #[test]
    fn an_unwanted_watch_allows_unguarded_capture() {
        let watch = CaptureWatch {
            enabled: Arc::new(|| false),
            ..unanswering(":59999")
        };
        assert!(matches!(watch.read_guard(&reported_copy(10)), Ok(None)));
    }
}

#[cfg(all(test, unix))]
mod silent_server_tests {
    use super::*;
    use crate::session::silent_server::{connection, finishes, SilentDisplay};

    /// A transfer whose serving connection gets no more answers.
    fn stalled(conn: x11rb14::rust_connection::RustConnection) -> X11Transfer {
        X11Transfer {
            primary: true,
            display: None,
            win: 7,
            serving: Arc::new(ServingConn {
                conn: Mutex::new(conn),
                atoms: Atoms::default(),
            }),
            shared: Arc::default(),
            stop: Arc::default(),
            health: Arc::default(),
            worker: None,
            selection_watch: Arc::new(CaptureWatch {
                display: None,
                enabled: Arc::new(|| false),
                active: AtomicBool::new(false),
                guard_unavailable_logged: AtomicBool::new(false),
                state: Mutex::new(None),
            }),
        }
    }

    #[test]
    fn a_read_gives_up_connecting_to_a_silent_server() {
        let server = SilentDisplay::new();
        let (conn, _server) = connection(&[]);
        let mut transfer = stalled(conn);
        transfer.display = Some(server.name.clone());
        let outcome = finishes(move || transfer.read("text/plain", 64).is_err());
        assert_eq!(outcome, Some(true));
    }

    #[test]
    fn a_release_whose_owner_query_fails_is_an_error() {
        let (conn, _server) = connection(&[]);
        let transfer = stalled(conn);
        let outcome = finishes(move || transfer.release());
        assert!(matches!(outcome, Some(Err(_))), "{outcome:?}");
    }
}
