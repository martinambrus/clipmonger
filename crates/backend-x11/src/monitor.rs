//! X11 clipboard monitor: `XFixes` owner-change events plus the
//! freedesktop clipboard-manager role (`CLIPBOARD_MANAGER` + `SAVE_TARGETS`).
//!
//! A worker thread owns the single X connection: it watches both selections,
//! serves `SelectionRequest`s for persisted payloads, claims the manager
//! selection when free (capture-only coexistence otherwise), and performs
//! dying-owner `SAVE_TARGETS` handoffs. `poll` only drains the event queue.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clipmonger_platform::denylist::SharedDenylist;
use clipmonger_platform::traits::ClipboardMonitor;
use clipmonger_platform::types::{
    Affinity, CaptureEvent, CaptureOrigin, Error, FormatOffer, Result, SubscribeKind,
};
use x11rb14::connection::Connection as _;
use x11rb14::protocol::xfixes::{self, SelectionEvent, SelectionEventMask};
use x11rb14::protocol::xproto::{self, Atom, Window};
use x11rb14::protocol::Event;
use x11rb14::rust_connection::RustConnection;

use crate::manager_logic::{self, ManagerState, SaveSession};
use crate::mime;
use crate::primary::PrimaryDebouncer;
use crate::session::{self, Atoms, ServerState, TRANSFER_TIMEOUT};

/// Minimum PRIMARY text length captured (harness: 20-char bursts pass, a
/// 2-byte probe is dropped, so any `3 <= min_len <= 20` works).
const PRIMARY_MIN_LEN: u64 = 3;
/// How long a clipboard whose owner quit has to find a new one before it
/// counts as emptied: a clipboard manager may take over.
const QUIT_SETTLE: Duration = Duration::from_millis(200);
/// Password-hint target marking a capture sensitive.
use clipmonger_platform::types::PASSWORD_HINT;

/// Monitor subscription options (frozen API: exactly these fields).
#[derive(Debug, Clone)]
pub struct MonitorOpts {
    /// Capture the PRIMARY selection (default off).
    pub capture_primary: bool,
    /// PRIMARY quiet period before one coalesced event (ms).
    pub debounce_ms: u64,
    /// Owner window classes never recorded (union of
    /// `monitor.ignores` + `privacy.denylist`), for [`X11Monitor::connect`].
    pub denylist: Vec<String>,
    /// Largest single transfer accepted (bytes).
    pub max_bytes: u64,
}

/// X11 clipboard monitor.
pub struct X11Monitor {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    display: Option<String>,
}

/// The worker's event queue and the condition the poller waits on, so a
/// capture wakes it at once instead of on a timer.
#[derive(Debug, Default)]
struct Shared {
    state: Mutex<MonitorShared>,
    ready: Condvar,
}

impl Shared {
    fn new(state: MonitorShared) -> Self {
        Self {
            state: Mutex::new(state),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, MonitorShared>> {
        self.state.lock()
    }
}

#[derive(Debug, Default)]
struct MonitorShared {
    kinds: Vec<SubscribeKind>,
    queue: Vec<CaptureEvent>,
}

impl X11Monitor {
    /// Connect to `display` (or `$DISPLAY`) and start the worker thread.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] without an X session, or while too many
    /// earlier workers are still stuck on a silent server.
    pub fn connect(display: Option<&str>, opts: MonitorOpts) -> Result<Self> {
        let denylist = opts.denylist.clone().into();
        Self::connect_with_capture_snapshot(display, opts, denylist, Arc::new(|_| None))
    }

    /// Connect with the transfer's snapshot for newly subscribed copies.
    /// `denylist` stands for `opts.denylist` and is read for every copy.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] without an X session.
    pub fn connect_with_capture_snapshot(
        display: Option<&str>,
        opts: MonitorOpts,
        denylist: SharedDenylist,
        snapshot_policy: Arc<dyn Fn(Window) -> Option<String> + Send + Sync>,
    ) -> Result<Self> {
        #[cfg(not(unix))]
        {
            let _ = (display, opts, denylist, snapshot_policy);
            return Err(Error::Unavailable(
                "x11 monitor needs a Unix X11 session".to_string(),
            ));
        }
        #[cfg(unix)]
        {
            let display_name = session::display_name(display);
            crate::abandoned::admit(display_name.as_deref())?;
            let shared = Arc::new(Shared::new(MonitorShared::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let worker_shared = Arc::clone(&shared);
            let worker_stop = Arc::clone(&stop);
            let worker_display = display_name.clone();
            let worker = std::thread::spawn(move || {
                run_worker(
                    worker_display.as_deref(),
                    opts,
                    denylist,
                    snapshot_policy,
                    worker_shared,
                    worker_stop,
                );
            });
            Ok(Self {
                shared,
                stop,
                worker: Some(worker),
                display: display_name,
            })
        }
    }
}

impl Drop for X11Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let deadline = Instant::now() + STOP_WAIT;
            while !worker.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            // A worker stuck past the bound is left behind: joining it would
            // hold up the caller for as long as it stays stuck.
            if worker.is_finished() {
                let _ = worker.join();
            } else {
                crate::abandoned::abandon(self.display.take(), worker);
            }
        }
    }
}

impl ClipboardMonitor for X11Monitor {
    const AFFINITY: Affinity = Affinity::Worker;

    fn subscribe(&mut self, kinds: &[SubscribeKind]) -> Result<()> {
        let mut shared = self
            .shared
            .lock()
            .map_err(|e| Error::Io(format!("monitor state lock failed: {e}")))?;
        shared.kinds = kinds.to_vec();
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<CaptureEvent>> {
        let deadline = Instant::now() + timeout;
        let (mut shared, mut poisoned) = match self.shared.lock() {
            Ok(shared) => (shared, false),
            Err(error) => (error.into_inner(), true),
        };
        loop {
            if !shared.queue.is_empty() {
                return Ok(std::mem::take(&mut shared.queue));
            }
            let dead = self.worker.as_ref().is_none_or(JoinHandle::is_finished);
            if poisoned || dead {
                return Err(Error::Unavailable("x11 monitor worker exited".to_string()));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(Vec::new());
            }
            // A push wakes the wait; the bound keeps a dead worker noticed.
            let wait = (deadline - now).min(IDLE_WAIT);
            shared = match self.shared.ready.wait_timeout(shared, wait) {
                Ok((shared, _)) => shared,
                Err(error) => {
                    poisoned = true;
                    error.into_inner().0
                }
            };
        }
    }
}

/// Longest idle wait of the monitor worker: bounds how long `Drop` waits for
/// it to see the stop flag.
const IDLE_WAIT: Duration = Duration::from_millis(250);

/// How long `Drop` waits for the worker: a transfer it is in may use its whole
/// budget, and so may the server reply after it.
const STOP_WAIT: Duration = TRANSFER_TIMEOUT.saturating_mul(2);

/// How often the worker checks whether the clipboard-manager selection
/// became free.
const MANAGER_CHECK: Duration = Duration::from_secs(1);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn push_event(shared: &Arc<Shared>, event: CaptureEvent) {
    if let Ok(mut guard) = shared.lock() {
        guard.queue.push(event);
    }
    shared.ready.notify_all();
}

fn worker_event<T>(
    result: std::result::Result<Option<T>, impl std::fmt::Display>,
) -> Result<Option<T>> {
    result.map_err(|e| Error::Unavailable(format!("x11 monitor disconnected: {e}")))
}

fn is_terminal(error: &Error) -> bool {
    matches!(error, Error::Unavailable(msg) if msg.contains("monitor disconnected"))
}

/// Read properties rotate through this many names.
const PROP_POOL: u8 = 32;

/// Name of read property `generation` (0 is the original property).
fn property_name(generation: u8) -> String {
    if generation == 0 {
        String::from_utf8_lossy(session::TMP_PROP).into_owned()
    } else {
        format!("CLIPMONGER_TMP_{generation}")
    }
}

/// Whether a failed read left the owner mid-transfer on our property.
fn abandons_property<T>(result: &Result<T>) -> bool {
    matches!(
        result,
        Err(Error::TooLarge(_) | Error::ReadLimit(_) | Error::Timeout(_))
    )
}

fn conversion_result<T>(deferred: &session::DeferredQueue, result: Result<T>) -> Result<Option<T>> {
    deferred.check_terminal()?;
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if is_terminal(&e) => Err(e),
        Err(_) => Ok(None),
    }
}

fn next_event(
    deferred: &mut session::DeferredQueue,
    poll: impl FnOnce() -> Result<Option<Event>>,
) -> Result<Option<Event>> {
    deferred.check_terminal()?;
    match deferred.pop_front() {
        Some(event) => Ok(Some(event)),
        None => poll(),
    }
}

struct Worker {
    conn: RustConnection,
    win: Window,
    atoms: Atoms,
    opts: MonitorOpts,
    denylist: SharedDenylist,
    snapshot_policy: Arc<dyn Fn(Window) -> Option<String> + Send + Sync>,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    server: ServerState,
    role: ManagerState,
    snapshotted_kinds: Vec<SubscribeKind>,
    debouncer: PrimaryDebouncer,
    primary_armed: bool,
    primary_initial: bool,
    /// Token of the change that made the pending PRIMARY selection.
    primary_token: Option<String>,
    deferred: session::DeferredQueue,
    /// Owner and time of the last `CLIPBOARD` change handled, subscribed or
    /// not. `None` when the copy is older than the monitor.
    clipboard_seen: Option<(Window, u32)>,
    /// When the `CLIPBOARD` owner quit without releasing it, if nothing has
    /// taken it since.
    owner_quit: Option<Instant>,
    /// The `CLIPBOARD` without an owner is reported, and nobody took it since.
    reported_empty: bool,
    /// Property our reads land in; replaced after an abandoned transfer.
    prop: Atom,
    prop_generation: u8,
}

fn run_worker(
    display: Option<&str>,
    opts: MonitorOpts,
    denylist: SharedDenylist,
    snapshot_policy: Arc<dyn Fn(Window) -> Option<String> + Send + Sync>,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
) {
    let Ok((conn, screen)) = session::connect(display) else {
        return;
    };
    let setup = session::bounded(&conn, Instant::now() + TRANSFER_TIMEOUT, || {
        let win = session::create_window(&conn, screen).ok()?;
        let atoms = Atoms::intern(&conn).ok()?;
        let _ = xfixes::query_version(&conn, 5, 0)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        // The manager selection only for the time we took it, which
        // `TIMESTAMP` reports.
        for selection in [atoms.clipboard, atoms.primary, atoms.manager] {
            let _ = xfixes::select_selection_input(
                &conn,
                win,
                selection,
                SelectionEventMask::SET_SELECTION_OWNER,
            )
            .ok()
            .and_then(|cookie| cookie.check().ok());
        }
        // An owner that quits releases nothing; only these tell of it.
        let _ = xfixes::select_selection_input(
            &conn,
            win,
            atoms.clipboard,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
        session::mark_reader(&conn, &atoms, win);
        Some((win, atoms))
    });
    let Some(Some((win, atoms))) = setup else {
        return;
    };
    let _ = conn.flush();
    let debounce_ms = opts.debounce_ms;
    let prop = atoms.tmp_prop;
    let mut worker = Worker {
        conn,
        win,
        atoms,
        opts,
        denylist,
        snapshot_policy,
        shared,
        stop,
        server: ServerState::new(),
        role: ManagerState::CaptureOnly,
        snapshotted_kinds: Vec::new(),
        debouncer: PrimaryDebouncer::new(debounce_ms, PRIMARY_MIN_LEN),
        primary_armed: false,
        primary_initial: false,
        primary_token: None,
        deferred: session::DeferredQueue::new(),
        clipboard_seen: None,
        owner_quit: None,
        reported_empty: false,
        prop,
        prop_generation: 0,
    };
    let mut manager_checked = Instant::now();
    while !worker.stop.load(Ordering::Relaxed) {
        if worker.snapshot_new_kinds().is_err() {
            break;
        }
        // A rival clipboard manager leaving is rare: one round trip a
        // second, not one per pass.
        if manager_checked.elapsed() >= MANAGER_CHECK {
            manager_checked = Instant::now();
            worker.manager_watch();
        }
        if worker.eval_primary().is_err() || worker.eval_owner_quit().is_err() {
            break;
        }
        // Drain last, so the socket is dry when the wait below starts.
        if worker.pump_events().is_err() {
            break;
        }
        // Wake on the next X event; a pending primary debounce, a quit owner
        // or the stop flag still gets a short timeout.
        let timeout = if worker.primary_armed || worker.owner_quit.is_some() {
            Duration::from_millis(10)
        } else {
            IDLE_WAIT
        };
        session::wait_readable(&worker.conn, timeout);
    }
}

impl Worker {
    /// Classify a read like [`conversion_result`], first retiring the read
    /// property when the transfer was abandoned (too large or timed out).
    fn converted<T>(&mut self, result: Result<T>) -> Result<Option<T>> {
        if abandons_property(&result) {
            self.retire_property();
        }
        conversion_result(&self.deferred, result)
    }

    /// Move reads to a fresh property. The owner of an abandoned INCR
    /// transfer still writes its next chunk into the old one, and a later
    /// read that reused it took that chunk as its answer (a corrupt image
    /// row after an oversized copy on GNOME Xorg).
    fn retire_property(&mut self) {
        self.prop_generation = self.prop_generation.wrapping_add(1) % PROP_POOL;
        let name = property_name(self.prop_generation);
        let deadline = Instant::now() + TRANSFER_TIMEOUT;
        let fresh = xproto::intern_atom(&self.conn, false, name.as_bytes())
            .ok()
            .and_then(|cookie| session::reply_before(&self.conn, cookie, deadline))
            .map(|reply| reply.atom);
        if let Some(fresh) = fresh {
            // A leftover from this name's previous turn must not leak in.
            let _ = xproto::delete_property(&self.conn, self.win, fresh);
            let _ = self.conn.flush();
            self.prop = fresh;
        }
    }

    fn subscribed(&self) -> Vec<SubscribeKind> {
        self.shared
            .lock()
            .map(|guard| guard.kinds.clone())
            .unwrap_or_default()
    }

    fn pump_events(&mut self) -> Result<()> {
        loop {
            match next_event(&mut self.deferred, || {
                worker_event(self.conn.poll_for_event())
            })? {
                Some(Event::XfixesSelectionNotify(event)) => {
                    if event.subtype == SelectionEvent::SET_SELECTION_OWNER {
                        self.note_change(&event);
                        self.on_owner_change(event.selection, capture_event_token(&event))?;
                    } else if event.selection == self.atoms.clipboard {
                        self.owner_quit = Some(Instant::now());
                    }
                }
                Some(Event::SelectionRequest(req))
                    if session::is_save_request(&self.atoms, &req) =>
                {
                    self.save_request(&req)?;
                }
                Some(Event::SelectionRequest(req)) => {
                    session::serve_selection_request(
                        &self.conn,
                        &self.atoms,
                        &req,
                        &mut self.server,
                    );
                }
                Some(Event::SelectionClear(clear)) => {
                    if clear.selection == self.atoms.manager {
                        self.role = manager_logic::on_selection_clear(true);
                    }
                }
                Some(Event::ClientMessage(msg)) => {
                    if msg.type_ == self.atoms.save_targets {
                        self.save_handoff()?;
                    }
                }
                Some(Event::PropertyNotify(event)) if event.state == xproto::Property::DELETE => {
                    session::serve_property_delete(
                        &self.conn,
                        event.window,
                        event.atom,
                        &mut self.server,
                    );
                }
                Some(_) => {}
                None => break,
            }
        }
        self.conn
            .flush()
            .map_err(|e| Error::Unavailable(format!("x11 monitor disconnected: {e}")))
    }

    fn note_change(&mut self, event: &xfixes::SelectionNotifyEvent) {
        self.server.note_owner_change(event);
        if event.selection == self.atoms.clipboard {
            self.clipboard_seen = Some((event.owner, event.selection_timestamp));
            self.owner_quit = None;
        }
    }

    /// Report the clipboard of a quit owner as emptied once
    /// [`QUIT_SETTLE`] has passed and it still has none.
    fn eval_owner_quit(&mut self) -> Result<()> {
        if self.owner_quit.is_none_or(|at| at.elapsed() < QUIT_SETTLE) {
            return Ok(());
        }
        self.owner_quit = None;
        // A change still queued reports the clipboard itself.
        self.defer_pending()?;
        if !self.reported_empty
            && self.queued_copies().next().is_none()
            && session::selection_owner(&self.conn, self.atoms.clipboard) == 0
            && self.listening(SubscribeKind::Clipboard)
        {
            push_event(&self.shared, CaptureEvent::emptied());
        }
        Ok(())
    }

    /// Queue every event the server has sent up to now: it sends the changes
    /// made before a request ahead of the reply.
    fn defer_pending(&mut self) -> Result<()> {
        session::selection_owner(&self.conn, self.atoms.clipboard);
        while let Some(event) = worker_event(self.conn.poll_for_event())? {
            self.deferred.try_push(event)?;
        }
        Ok(())
    }

    /// The `CLIPBOARD` changes still waiting in the queue, oldest first.
    fn queued_copies(&self) -> impl DoubleEndedIterator<Item = (Window, u32)> + '_ {
        self.deferred.iter().filter_map(|event| match event {
            Event::XfixesSelectionNotify(change)
                if change.selection == self.atoms.clipboard
                    && change.subtype == SelectionEvent::SET_SELECTION_OWNER =>
            {
                Some((change.owner, change.selection_timestamp))
            }
            _ => None,
        })
    }

    /// Whether changes of `kind` are reported. A kind subscribed but not yet
    /// snapshotted is left to its snapshot.
    fn listening(&self, kind: SubscribeKind) -> bool {
        self.snapshotted_kinds.contains(&kind) && self.subscribed().contains(&kind)
    }

    fn on_owner_change(&mut self, selection: Atom, indicator: String) -> Result<()> {
        if selection == self.atoms.clipboard && self.listening(SubscribeKind::Clipboard) {
            self.clipboard_changed(false, Some(indicator))?;
        } else if selection == self.atoms.primary
            && self.listening(SubscribeKind::Primary)
            && self.opts.capture_primary
        {
            self.primary_changed(false, Some(indicator))?;
        }
        Ok(())
    }

    /// Snapshot newly subscribed kinds (covers owners that predate us).
    fn snapshot_new_kinds(&mut self) -> Result<()> {
        self.deferred.check_terminal()?;
        let kinds = self.subscribed();
        if kinds == self.snapshotted_kinds {
            return Ok(());
        }
        // Manager role is decided once real kinds arrive.
        let existing = session::selection_owner(&self.conn, self.atoms.manager) != 0;
        let role = manager_logic::on_start(existing);
        self.role = role;
        if role == ManagerState::Serving {
            let _ = session::claim_selection(&self.conn, self.win, self.atoms.manager);
        }
        for kind in &kinds {
            if self.snapshotted_kinds.contains(kind) {
                continue;
            }
            match kind {
                SubscribeKind::Clipboard => {
                    self.drop_covered_changes(self.atoms.clipboard)?;
                    self.clipboard_changed(true, None)?;
                }
                SubscribeKind::Primary => {
                    if self.opts.capture_primary {
                        self.drop_covered_changes(self.atoms.primary)?;
                        self.primary_changed(true, None)?;
                    }
                }
            }
        }
        self.snapshotted_kinds = kinds;
        Ok(())
    }

    /// Forget the ownership changes of `selection` that the snapshot about to
    /// be read covers, so that one copy is not reported twice. The server
    /// sends every earlier change before it answers the owner query.
    fn drop_covered_changes(&mut self, selection: Atom) -> Result<()> {
        self.defer_pending()?;
        let mut covered = Vec::new();
        self.deferred.retain(|event| match event {
            Event::XfixesSelectionNotify(change) if change.selection == selection => {
                // A quit the snapshot covers is dropped with the changes.
                if change.subtype == SelectionEvent::SET_SELECTION_OWNER {
                    covered.push(*change);
                }
                false
            }
            _ => true,
        });
        for change in &covered {
            self.note_change(change);
        }
        Ok(())
    }

    /// Claim the manager when a rival vacates it; note when we lose it.
    fn manager_watch(&mut self) {
        let owner = session::selection_owner(&self.conn, self.atoms.manager);
        if self.role == ManagerState::CaptureOnly && owner == 0 {
            if session::claim_selection(&self.conn, self.win, self.atoms.manager).is_ok() {
                self.role = manager_logic::on_manager_vacated();
            }
        } else if self.role == ManagerState::Serving && owner != 0 && owner != self.win {
            self.role = manager_logic::on_selection_clear(true);
        }
    }

    /// Read the target atoms `selection` offers.
    fn target_atoms(&mut self, selection: Atom) -> Result<Option<Vec<Atom>>> {
        let mut serve = |event: session::OwnerEvent<'_>| {
            session::serve_owner_event(&self.conn, &self.atoms, &mut self.server, event)
        };
        let result = session::read_targets(
            &self.conn,
            selection,
            self.atoms.targets,
            self.win,
            self.prop,
            TRANSFER_TIMEOUT,
            &mut serve,
            &mut self.deferred,
        );
        self.converted(result)
    }

    /// Read TARGETS from `selection` and map to canonical offers.
    fn selection_offers(&mut self, selection: Atom) -> Result<Option<Vec<String>>> {
        let Some(targets) = self.target_atoms(selection)? else {
            return Ok(None);
        };
        let names = session::atom_names(&self.conn, &targets);
        Ok(Some(names.into_iter().flatten().collect()))
    }

    /// Identity of a selection owner, including helper-window fallbacks.
    fn owner_class(&self, selection: Atom) -> String {
        let deadline = std::time::Instant::now() + TRANSFER_TIMEOUT;
        // Identities read before a stalled reply are kept: one may be denied.
        let mut ids = Vec::new();
        session::bounded(&self.conn, deadline, || {
            let owner = xproto::get_selection_owner(&self.conn, selection)
                .ok()
                .and_then(|cookie| cookie.reply().ok());
            if let Some(reply) = owner {
                ids = crate::source_identity::owner_identities(
                    &self.conn,
                    &self.atoms,
                    reply.owner,
                    deadline,
                );
            }
        });
        ids.join("\0")
    }

    fn clipboard_changed(&mut self, initial: bool, mut indicator: Option<String>) -> Result<()> {
        self.deferred.check_terminal()?;
        let owner = session::selection_owner(&self.conn, self.atoms.clipboard);
        self.reported_empty = owner == 0 && !initial;
        if self.reported_empty {
            push_event(&self.shared, CaptureEvent::emptied());
        }
        if owner == 0 || owner == self.win {
            return Ok(());
        }
        if indicator.is_none() {
            indicator = (self.snapshot_policy)(owner);
        }
        let Some(names) = self.selection_offers(self.atoms.clipboard)? else {
            return Ok(());
        };
        let (sensitive, ignored_app, source_apps) =
            classify_owner(&names, &self.denylist.get(), true, || {
                self.owner_class(self.atoms.clipboard)
            });
        let offers = format_offers(&names);
        push_event(
            &self.shared,
            CaptureEvent {
                ignored_app,
                source_apps,
                native_sequence: None,
                initial,
                selection_indicator: indicator,
                offers,
                origin: CaptureOrigin::Clipboard,
                sensitive,
            },
        );
        self.deferred.check_terminal()?;
        Ok(())
    }

    fn primary_changed(&mut self, initial: bool, indicator: Option<String>) -> Result<()> {
        self.primary_initial = initial;
        self.primary_token = indicator;
        // The new selection replaces the pending one, even if it is never read.
        self.debouncer.cancel();
        self.primary_armed = false;
        self.deferred.check_terminal()?;
        let owner = session::selection_owner(&self.conn, self.atoms.primary);
        if owner == 0 || owner == self.win {
            return Ok(());
        }
        let target = self.atoms.utf8;
        let mut serve = |event: session::OwnerEvent<'_>| {
            session::serve_owner_event(&self.conn, &self.atoms, &mut self.server, event)
        };
        let bytes = session::convert_read(
            &self.conn,
            self.atoms.primary,
            target,
            self.win,
            self.prop,
            self.opts.max_bytes,
            TRANSFER_TIMEOUT,
            &mut serve,
            &mut self.deferred,
        )
        .map(|(_, value)| value);
        let bytes = self.converted(bytes)?.unwrap_or_default();
        let at = now_ms();
        if self.debouncer.offer(bytes.len() as u64, at) {
            self.emit_primary()?;
        } else {
            self.primary_armed = self.debouncer.is_pending();
        }
        Ok(())
    }

    fn eval_primary(&mut self) -> Result<()> {
        self.deferred.check_terminal()?;
        if !self.primary_armed {
            return Ok(());
        }
        if self.debouncer.poll(now_ms()).is_some() {
            self.primary_armed = false;
            self.emit_primary()?;
        }
        Ok(())
    }

    fn emit_primary(&mut self) -> Result<()> {
        let names = self
            .selection_offers(self.atoms.primary)?
            .unwrap_or_default();
        self.deferred.check_terminal()?;
        let (sensitive, ignored_app, source_apps) =
            classify_owner(&names, &self.denylist.get(), true, || {
                self.owner_class(self.atoms.primary)
            });
        let offers = format_offers(&names);
        push_event(
            &self.shared,
            CaptureEvent {
                ignored_app,
                source_apps,
                native_sequence: None,
                initial: self.primary_initial,
                selection_indicator: self.primary_token.clone(),
                offers,
                origin: CaptureOrigin::Primary,
                sensitive,
            },
        );
        Ok(())
    }

    /// Answer a `SAVE_TARGETS` conversion of the manager selection (the
    /// freedesktop `ClipboardManager` handoff). The requestor waits for the
    /// reply before it exits, so it goes out only after every transfer.
    fn save_request(&mut self, req: &xproto::SelectionRequestEvent) -> Result<()> {
        let accepted = self.save_for(req)?;
        // Obsolete requestors name no property (ICCCM 2.2).
        let property = if req.property == 0 {
            req.target
        } else {
            req.property
        };
        if accepted {
            self.write_null(req.requestor, property);
        }
        let _ = session::send_selection_notify(
            &self.conn,
            req.time,
            req.requestor,
            req.selection,
            req.target,
            if accepted { property } else { 0 },
        );
        self.deferred.check_terminal()
    }

    /// Take over the clipboard for `req`; `false` refuses the request.
    fn save_for(&mut self, req: &xproto::SelectionRequestEvent) -> Result<bool> {
        self.deferred.check_terminal()?;
        if self.role != ManagerState::Serving {
            return Ok(false);
        }
        let owner = session::selection_owner(&self.conn, self.atoms.clipboard);
        if owner == self.win {
            return Ok(true);
        }
        let Some(copy) = self.copy_to_save()? else {
            return Ok(false);
        };
        let Some(offered) = self.saveable_targets()? else {
            return Ok(false);
        };
        let targets = self
            .listed_targets(req.requestor, req.property)
            .unwrap_or(offered);
        let saved = self.fetch_targets(&targets)?;
        if saved.is_empty() {
            return Ok(false);
        }
        self.take_over(&copy, saved)
    }

    /// The clipboard owner's targets, or `None` when its copy must not
    /// outlive it: capture would call it sensitive, or nothing tells. Its own
    /// list is judged, as a requestor's may leave the password hint out.
    fn saveable_targets(&mut self) -> Result<Option<Vec<Atom>>> {
        let Some(targets) = self.target_atoms(self.atoms.clipboard)? else {
            return Ok(None);
        };
        let names: Vec<String> = session::atom_names(&self.conn, &targets)
            .into_iter()
            .flatten()
            .collect();
        let (sensitive, ..) = classify_owner(&names, &self.denylist.get(), false, || {
            self.owner_class(self.atoms.clipboard)
        });
        Ok((!sensitive).then_some(targets))
    }

    /// Identify the copy about to be read, or `None` when there is none to
    /// take over.
    fn copy_to_save(&mut self) -> Result<Option<SavedCopy>> {
        self.defer_pending()?;
        let owner = session::selection_owner(&self.conn, self.atoms.clipboard);
        if owner == 0 || owner == self.win {
            return Ok(None);
        }
        let latest = self.queued_copies().next_back().or(self.clipboard_seen);
        let time = match latest {
            Some((copier, time)) if copier == owner => time,
            // Changed since the owner query.
            Some(_) => return Ok(None),
            // A copy older than the monitor. The time now is later than that
            // copy and earlier than any newer one. The owner's `TIMESTAMP`
            // is not used: a wrong answer would lose the copy.
            None => match self.server_time()? {
                Some(time) => time,
                None => return Ok(None),
            },
        };
        Ok(Some(SavedCopy {
            owner,
            time,
            changes: self.queued_copies().count(),
        }))
    }

    /// The server's clock, read from the notice of an empty append to a
    /// property of ours.
    fn server_time(&mut self) -> Result<Option<u32>> {
        let property = self.atoms.timestamp;
        session::bounded(&self.conn, Instant::now() + TRANSFER_TIMEOUT, || {
            xproto::change_window_attributes(
                &self.conn,
                self.win,
                &xproto::ChangeWindowAttributesAux::new()
                    .event_mask(xproto::EventMask::PROPERTY_CHANGE),
            )
            .ok()?
            .check()
            .ok()?;
            xproto::change_property(
                &self.conn,
                xproto::PropMode::APPEND,
                self.win,
                property,
                xproto::AtomEnum::INTEGER,
                32,
                0,
                &[],
            )
            .ok()?
            .check()
            .ok()
        });
        let mut time = None;
        while let Some(event) = worker_event(self.conn.poll_for_event())? {
            match event {
                Event::PropertyNotify(notice)
                    if notice.window == self.win && notice.atom == property =>
                {
                    time = Some(notice.time);
                }
                other => self.deferred.try_push(other)?,
            }
        }
        Ok(time)
    }

    /// Serve `saved` in place of `copy`; `false` when something else was
    /// copied since, through any window. No owner and no change means the
    /// app has exited.
    fn take_over(&mut self, copy: &SavedCopy, saved: Vec<(String, Vec<u8>)>) -> Result<bool> {
        self.defer_pending()?;
        let current = session::selection_owner(&self.conn, self.atoms.clipboard);
        if self.queued_copies().count() != copy.changes || (current != copy.owner && current != 0) {
            return Ok(false);
        }
        let claimed =
            session::claim_selection_at(&self.conn, self.win, self.atoms.clipboard, copy.time)
                .unwrap_or(false);
        if claimed {
            self.server.store.payloads = saved;
        }
        Ok(claimed)
    }

    /// The targets a `SAVE_TARGETS` requestor listed in its property.
    fn listed_targets(&self, requestor: Window, property: Atom) -> Option<Vec<Atom>> {
        if property == 0 {
            return None;
        }
        // The property stays: it belongs to the requestor.
        let cookie = xproto::get_property(
            &self.conn,
            false,
            requestor,
            property,
            xproto::AtomEnum::ATOM,
            0,
            1024,
        )
        .ok()?;
        let reply = session::reply_before(&self.conn, cookie, Instant::now() + TRANSFER_TIMEOUT)?;
        if reply.type_ != Atom::from(xproto::AtomEnum::ATOM) {
            return None;
        }
        let listed = reply.value32()?.collect();
        Some(listed)
    }

    /// Mark a target that only has a side effect as done (ICCCM 2.6.3).
    fn write_null(&self, requestor: Window, property: Atom) {
        session::bounded(&self.conn, Instant::now() + TRANSFER_TIMEOUT, || {
            let null = xproto::intern_atom(&self.conn, false, b"NULL")
                .ok()?
                .reply()
                .ok()?
                .atom;
            xproto::change_property(
                &self.conn,
                xproto::PropMode::REPLACE,
                requestor,
                property,
                null,
                32,
                0,
                &[],
            )
            .ok()?
            .check()
            .ok()
        });
    }

    /// Read every data target in `atoms` from the clipboard owner. Empty
    /// means there is nothing to take over.
    fn fetch_targets(&mut self, atoms: &[Atom]) -> Result<Vec<(String, Vec<u8>)>> {
        let offered: Vec<(Atom, String)> = atoms
            .iter()
            .copied()
            .zip(session::atom_names(&self.conn, atoms))
            .filter_map(|(atom, name)| Some((atom, name?)))
            .filter(|(_, name)| !mime::is_meta_target(name))
            .collect();
        let names: Vec<String> = offered.iter().map(|(_, name)| name.clone()).collect();
        let mut session_job = SaveSession::new(&names, 5000);
        let mut saved: Vec<(String, Vec<u8>)> = Vec::new();
        for (atom, name) in offered {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            self.deferred.check_terminal()?;
            let mut serve = |event: session::OwnerEvent<'_>| {
                session::serve_owner_event(&self.conn, &self.atoms, &mut self.server, event)
            };
            let result = session::convert_read(
                &self.conn,
                self.atoms.clipboard,
                atom,
                self.win,
                self.prop,
                self.opts.max_bytes,
                TRANSFER_TIMEOUT,
                &mut serve,
                &mut self.deferred,
            );
            match self.converted(result)? {
                Some((_, bytes)) => {
                    if let Some(canonical) = mime::x11_to_canonical(&name) {
                        saved.push((canonical, bytes));
                    }
                    session_job.add_target_result(&name, true);
                }
                None => session_job.add_target_result(&name, false),
            }
            self.deferred.check_terminal()?;
        }
        if !session_job.complete() {
            saved.clear();
        }
        Ok(saved)
    }

    /// Serve one dying-owner `SAVE_TARGETS` `ClientMessage` handoff (X-F5:
    /// notify only after every transfer completes).
    fn save_handoff(&mut self) -> Result<()> {
        self.deferred.check_terminal()?;
        if self.role != ManagerState::Serving {
            return Ok(());
        }
        let Some(copy) = self.copy_to_save()? else {
            return Ok(());
        };
        let mut serve = |event: session::OwnerEvent<'_>| {
            session::serve_owner_event(&self.conn, &self.atoms, &mut self.server, event)
        };
        let result = session::convert_read(
            &self.conn,
            self.atoms.clipboard,
            self.atoms.save_targets,
            self.win,
            self.prop,
            64 << 10,
            TRANSFER_TIMEOUT,
            &mut serve,
            &mut self.deferred,
        );
        let targets = self
            .converted(result)?
            .map(|(_, value)| value)
            .unwrap_or_default();
        // A list that is not whole atoms saves nothing, and is refused below.
        let chunks: &[[u8; 4]] = match targets.as_chunks::<4>() {
            (chunks, []) => chunks,
            _ => &[],
        };
        let atoms: Vec<Atom> = chunks
            .iter()
            .map(|chunk| Atom::from_ne_bytes(*chunk))
            .collect();
        let saved = match self.saveable_targets()? {
            Some(_) => self.fetch_targets(&atoms)?,
            None => Vec::new(),
        };
        // Notify only after every transfer finished (X-F5) and CLIPBOARD is
        // ours, so the persisted copy stays readable. A `None` property
        // refuses.
        let property = if !saved.is_empty() && self.take_over(&copy, saved)? {
            self.atoms.save_targets
        } else {
            0
        };
        let _ = session::send_selection_notify(
            &self.conn,
            x11rb14::CURRENT_TIME,
            copy.owner,
            self.atoms.manager,
            self.atoms.save_targets,
            property,
        );
        self.deferred.check_terminal()?;
        Ok(())
    }
}

/// The copy a `SAVE_TARGETS` handoff reads.
struct SavedCopy {
    owner: Window,
    /// Server time the takeover claims with: not older than this copy.
    time: u32,
    /// `CLIPBOARD` changes queued before the reading began.
    changes: usize,
}

pub(crate) fn format_offers(targets: &[String]) -> Vec<FormatOffer> {
    mime::offered_mimes(targets)
        .into_iter()
        .map(|mime| FormatOffer {
            mime,
            bytes_hint: None,
        })
        .collect()
}

fn capture_event_token(event: &xfixes::SelectionNotifyEvent) -> String {
    crate::selection_watch::selection_token(event.owner, event.selection_timestamp)
}

/// Whether a capture is sensitive (password-manager hint or denylisted owner),
/// whether only the denylist makes it so, and the source identities it
/// carries if `identify` is set, resolving the owner at most once. A
/// sensitive copy is never named.
fn classify_owner(
    names: &[String],
    denylist: &[String],
    identify: bool,
    resolve: impl FnOnce() -> String,
) -> (bool, bool, Vec<String>) {
    let class = std::cell::LazyCell::new(resolve);
    let hinted = names.iter().any(|name| name == PASSWORD_HINT);
    let ignored_app = !hinted && !denylist.is_empty() && {
        let class = class.to_lowercase();
        !class.is_empty() && clipmonger_platform::paste_policy::program_matches(&[&class], denylist)
    };
    let sensitive = hinted || ignored_app;
    let source_apps = if identify && !sensitive {
        class
            .split('\0')
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    (sensitive, ignored_app, source_apps)
}

#[cfg(test)]
mod capture_token_tests {
    #[test]
    fn office_split_monitor_token_uses_selection_timestamp() {
        let event = super::xfixes::SelectionNotifyEvent {
            response_type: 0,
            subtype: super::SelectionEvent::SET_SELECTION_OWNER,
            sequence: 0,
            window: 1,
            owner: 10,
            selection: 2,
            timestamp: 999,
            selection_timestamp: 123,
        };
        assert_eq!(super::capture_event_token(&event), "owner:10-ts:123");
    }
}

#[cfg(test)]
mod source_identity_tests {
    #[test]
    fn an_owner_is_resolved_at_most_once_per_copy() {
        let hint = vec![super::PASSWORD_HINT.to_string()];
        for (names, denylist, identify, expected) in [
            (vec![], vec!["keepass".to_string()], true, 1),
            (vec![], vec![], true, 1),
            (vec![], vec!["keepass".to_string()], false, 1),
            (vec![], vec![], false, 0),
            (hint, vec!["keepass".to_string()], true, 0),
        ] {
            let queries = std::cell::Cell::new(0);
            super::classify_owner(&names, &denylist, identify, || {
                queries.set(queries.get() + 1);
                "libreoffice\0".into()
            });
            assert_eq!(queries.get(), expected, "{names:?} {denylist:?} {identify}");
        }
    }

    #[test]
    fn a_sensitive_copy_carries_no_source_apps() {
        let hint = vec![super::PASSWORD_HINT.to_string()];
        for (names, denylist) in [(hint, vec![]), (vec![], vec!["keepass".to_string()])] {
            let (sensitive, _, source_apps) =
                super::classify_owner(&names, &denylist, true, || "keepassxc\0".into());
            assert!(sensitive, "{names:?} {denylist:?}");
            assert_eq!(source_apps, Vec::<String>::new(), "{names:?} {denylist:?}");
        }
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::sync::mpsc;

    fn finished(panic: bool) -> JoinHandle<()> {
        finish_worker(move || {
            assert!(!panic, "worker panic fixture");
        })
    }

    fn finish_worker(work: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
        let handle = std::thread::spawn(work);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !handle.is_finished() {
            assert!(Instant::now() < deadline, "finite worker gate timed out");
            std::thread::yield_now();
        }
        handle
    }

    #[test]
    fn a_primary_event_names_the_selection_it_was_read_from() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let opts = MonitorOpts {
            capture_primary: true,
            debounce_ms: 0,
            denylist: Vec::new(),
            max_bytes: 1 << 20,
        };
        let mut monitor = X11Monitor::connect(Some(&display), opts).expect("monitor");
        monitor
            .subscribe(&[SubscribeKind::Primary])
            .expect("subscribe");
        let owner = crate::transfer::X11Transfer::connect_primary(Some(&display)).expect("owner");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        // Written again until the monitor has taken up the subscription.
        while events.is_empty() {
            assert!(Instant::now() < deadline, "no PRIMARY event");
            owner
                .write(&[("text/plain;charset=utf-8".to_string(), b"selected".to_vec())])
                .expect("select");
            events = monitor.poll(Duration::from_millis(200)).expect("poll");
            events.retain(|event| !event.initial);
        }
        let token = events[0].selection_indicator.as_deref();
        assert!(
            token.is_some_and(|token| token.starts_with("owner:") && !token.ends_with("-ts:0")),
            "{token:?}"
        );
    }

    #[test]
    fn a_clipboard_left_without_an_owner_is_reported_as_emptied() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let opts = MonitorOpts {
            capture_primary: false,
            debounce_ms: 0,
            denylist: Vec::new(),
            max_bytes: 1 << 20,
        };
        let mut monitor = X11Monitor::connect(Some(&display), opts).expect("monitor");
        monitor
            .subscribe(&[SubscribeKind::Clipboard])
            .expect("subscribe");
        let owner = crate::transfer::X11Transfer::connect(Some(&display)).expect("owner");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while events.is_empty() {
            assert!(Instant::now() < deadline, "no copy event");
            owner
                .write(&[("text/plain".to_string(), b"copied".to_vec())])
                .expect("copy");
            events = monitor.poll(Duration::from_millis(200)).expect("poll");
            events.retain(|event| !event.initial);
        }
        owner.release_clipboard();
        while !events.iter().any(CaptureEvent::is_emptied) {
            assert!(Instant::now() < deadline, "no emptied event");
            events = monitor.poll(Duration::from_millis(200)).expect("poll");
        }
    }

    /// A program that owns `CLIPBOARD` and leaves without releasing it.
    struct OwnerApp {
        stop: Arc<AtomicBool>,
        leave: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl OwnerApp {
        /// `keeps_running`: on [`Self::leave`] only the owner window goes, and
        /// the connection stays until the drop.
        fn copy(display: &str, keeps_running: bool) -> Self {
            let (conn, screen) = session::connect(Some(display)).expect("owner");
            let win = session::create_window(&conn, screen).expect("window");
            let atoms = Atoms::intern(&conn).expect("atoms");
            session::claim_selection(&conn, win, atoms.clipboard).expect("claim");
            let stop = Arc::new(AtomicBool::new(false));
            let leave = Arc::new(AtomicBool::new(false));
            let (stopping, leaving) = (Arc::clone(&stop), Arc::clone(&leave));
            let thread = std::thread::spawn(move || {
                let mut server = ServerState::new();
                server.store.payloads = vec![("text/plain".to_string(), b"copied".to_vec())];
                let mut window = true;
                while !stopping.load(Ordering::Relaxed) {
                    while let Ok(Some(event)) = conn.poll_for_event() {
                        if let Event::SelectionRequest(req) = event {
                            session::serve_selection_request(&conn, &atoms, &req, &mut server);
                        }
                    }
                    if window && leaving.load(Ordering::Relaxed) {
                        if !keeps_running {
                            return;
                        }
                        window = false;
                        xproto::destroy_window(&conn, win).expect("destroy");
                        conn.flush().expect("flush");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            Self {
                stop,
                leave,
                thread: Some(thread),
            }
        }

        /// Returns once a program that does not keep running has quit.
        fn leave(&mut self, keeps_running: bool) {
            self.leave.store(true, Ordering::Relaxed);
            if !keeps_running {
                if let Some(thread) = self.thread.take() {
                    thread.join().expect("owner thread");
                }
            }
        }
    }

    impl Drop for OwnerApp {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn clipboard_monitor(display: &str) -> X11Monitor {
        let opts = MonitorOpts {
            capture_primary: false,
            debounce_ms: 0,
            denylist: Vec::new(),
            max_bytes: 1 << 20,
        };
        let mut monitor = X11Monitor::connect(Some(display), opts).expect("monitor");
        monitor
            .subscribe(&[SubscribeKind::Clipboard])
            .expect("subscribe");
        // Let the snapshot of the empty clipboard pass.
        assert_eq!(watch(&mut monitor, Duration::from_millis(600)), Vec::new());
        monitor
    }

    fn watch(monitor: &mut X11Monitor, time: Duration) -> Vec<CaptureEvent> {
        let until = Instant::now() + time;
        let mut events = Vec::new();
        while Instant::now() < until {
            events.extend(monitor.poll(Duration::from_millis(50)).expect("poll"));
        }
        events
    }

    #[test]
    fn an_owner_that_quits_leaves_an_emptied_clipboard() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let mut monitor = clipboard_monitor(&display);
        for keeps_running in [false, true] {
            let mut owner = OwnerApp::copy(&display, keeps_running);
            let copied = watch(&mut monitor, Duration::from_millis(600));
            assert_eq!(copied.len(), 1, "{copied:?}");
            assert!(!copied[0].is_emptied(), "{copied:?}");
            owner.leave(keeps_running);
            let events = watch(&mut monitor, Duration::from_millis(900));
            assert_eq!(
                events,
                vec![CaptureEvent::emptied()],
                "keeps running: {keeps_running}"
            );
        }
    }

    // Pins today's behaviour.
    #[test]
    fn a_clipboard_taken_over_right_after_a_quit_is_not_emptied() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let mut monitor = clipboard_monitor(&display);
        let mut first = OwnerApp::copy(&display, false);
        assert_eq!(watch(&mut monitor, Duration::from_millis(600)).len(), 1);
        first.leave(false);
        let _second = OwnerApp::copy(&display, false);
        let events = watch(&mut monitor, Duration::from_millis(900));
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(!events[0].is_emptied(), "{events:?}");
    }

    #[test]
    fn a_copy_left_before_it_is_read_is_reported_as_emptied_once() {
        let Some((_server, display)) = crate::session::incr_receive_tests::start_server() else {
            return;
        };
        let mut monitor = clipboard_monitor(&display);
        let (conn, screen) = session::connect(Some(&display)).expect("owner");
        let win = session::create_window(&conn, screen).expect("window");
        let atoms = Atoms::intern(&conn).expect("atoms");
        // One flush: the window is gone before anybody can ask who owns it.
        xproto::set_selection_owner(&conn, win, atoms.clipboard, x11rb14::CURRENT_TIME)
            .expect("claim");
        xproto::destroy_window(&conn, win).expect("destroy");
        conn.flush().expect("flush");
        let events = watch(&mut monitor, Duration::from_millis(900));
        assert_eq!(events, vec![CaptureEvent::emptied()]);
    }

    #[test]
    fn a_monitor_that_cannot_connect_reports_it() {
        let server = crate::session::silent_server::SilentDisplay::new();
        let opts = MonitorOpts {
            capture_primary: false,
            debounce_ms: 0,
            denylist: Vec::new(),
            max_bytes: 1 << 20,
        };
        let mut monitor = X11Monitor::connect(Some(&server.name), opts).expect("connect");
        let outcome = monitor.poll(TRANSFER_TIMEOUT + Duration::from_secs(3));
        // Lets a worker still connecting end, so that dropping does not wait.
        server.hang_up();
        assert!(matches!(outcome, Err(Error::Unavailable(_))), "{outcome:?}");
    }

    #[test]
    fn workers_left_on_a_silent_server_are_limited() {
        let server = crate::session::silent_server::SilentDisplay::new();
        let connect = || {
            let opts = MonitorOpts {
                capture_primary: false,
                debounce_ms: 0,
                denylist: Vec::new(),
                max_bytes: 1 << 20,
            };
            X11Monitor::connect(Some(&server.name), opts)
        };
        let monitors: Vec<_> = (0..4).map(|_| connect().expect("connect")).collect();
        std::thread::scope(|scope| {
            for monitor in monitors {
                scope.spawn(move || drop(monitor));
            }
        });
        let refused = connect().map(drop).map_err(|error| error.to_string());
        assert!(
            matches!(&refused, Err(why) if why.contains("too many")),
            "{refused:?}"
        );

        server.hang_up();
        let deadline = Instant::now() + Duration::from_secs(5);
        while connect().is_err() {
            assert!(Instant::now() < deadline, "no place was freed");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn exited_or_panicked_worker_delivers_queue_then_unavailable() {
        for panic in [false, true] {
            let shared = Arc::new(Shared::new(MonitorShared {
                queue: vec![CaptureEvent {
                    ignored_app: false,
                    source_apps: Vec::new(),
                    native_sequence: None,
                    initial: false,
                    selection_indicator: None,
                    offers: Vec::new(),
                    origin: CaptureOrigin::Clipboard,
                    sensitive: true,
                }],
                ..MonitorShared::default()
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let handle = finished(panic);
            let mut monitor = X11Monitor {
                shared,
                stop,
                worker: Some(handle),
                display: None,
            };
            let events = monitor.poll(Duration::ZERO).unwrap();
            assert_eq!(events.len(), 1);
            assert!(events[0].sensitive);
            assert!(matches!(
                monitor.poll(Duration::ZERO),
                Err(Error::Unavailable(_))
            ));
        }
    }

    #[test]
    fn dropping_a_monitor_does_not_wait_forever_for_a_stuck_worker() {
        let (release, stuck) = mpsc::channel::<()>();
        let monitor = X11Monitor {
            shared: Arc::new(Shared::default()),
            stop: Arc::new(AtomicBool::new(false)),
            worker: Some(std::thread::spawn(move || {
                let _ = stuck.recv();
            })),
            display: None,
        };
        let (done, dropped) = mpsc::channel();
        std::thread::spawn(move || {
            drop(monitor);
            let _ = done.send(());
        });
        let outcome = dropped.recv_timeout(Duration::from_secs(20));
        drop(release);
        assert!(outcome.is_ok(), "drop waited for the stuck worker");
    }

    #[test]
    fn retiring_a_read_property_gives_up_on_a_silent_server() {
        use session::silent_server::{connection, finishes};
        let (conn, _server) = connection(&[]);
        let outcome = finishes(move || {
            Worker {
                conn,
                win: 1,
                atoms: Atoms::default(),
                opts: MonitorOpts {
                    capture_primary: false,
                    debounce_ms: 0,
                    denylist: Vec::new(),
                    max_bytes: 64,
                },
                denylist: SharedDenylist::default(),
                snapshot_policy: Arc::new(|_| None),
                shared: Arc::default(),
                stop: Arc::default(),
                server: ServerState::new(),
                role: ManagerState::CaptureOnly,
                snapshotted_kinds: Vec::new(),
                debouncer: PrimaryDebouncer::new(0, 0),
                primary_armed: false,
                primary_initial: false,
                primary_token: None,
                deferred: session::DeferredQueue::new(),
                clipboard_seen: None,
                owner_quit: None,
                reported_empty: false,
                prop: 0,
                prop_generation: 0,
            }
            .retire_property();
        });
        assert_eq!(outcome, Some(()));
    }

    #[test]
    fn panicked_producer_preserves_poisoned_queue_before_terminal_error() {
        let shared = Arc::new(Shared::new(MonitorShared::default()));
        let producer = Arc::clone(&shared);
        let handle = finish_worker(move || {
            let mut queue = producer.lock().unwrap();
            queue.queue.push(CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: Vec::new(),
                origin: CaptureOrigin::Clipboard,
                sensitive: true,
            });
            panic!("producer failed while owning the queue");
        });
        let mut monitor = X11Monitor {
            shared,
            stop: Arc::new(AtomicBool::new(false)),
            worker: Some(handle),
            display: None,
        };
        assert_eq!(monitor.poll(Duration::ZERO).unwrap().len(), 1);
        assert!(matches!(
            monitor.poll(Duration::ZERO),
            Err(Error::Unavailable(_))
        ));
    }

    #[test]
    fn alive_idle_is_empty_and_stopped_worker_is_unavailable() {
        let shared = Arc::new(Shared::new(MonitorShared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (release_tx, release_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        });
        let mut monitor = X11Monitor {
            shared,
            stop: Arc::clone(&stop),
            worker: Some(handle),
            display: None,
        };
        assert_eq!(monitor.poll(Duration::ZERO).unwrap(), []);
        stop.store(true, Ordering::Relaxed);
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !monitor.worker.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline, "finite shutdown gate timed out");
            std::thread::yield_now();
        }
        assert!(matches!(
            monitor.poll(Duration::ZERO),
            Err(Error::Unavailable(_))
        ));
    }
    #[test]
    fn connection_failure_is_terminal_but_idle_connection_is_not() {
        assert!(worker_event::<()>(Ok::<_, &str>(None)).unwrap().is_none());
        assert!(matches!(
            worker_event::<()>(Err("connection closed")),
            Err(Error::Unavailable(_))
        ));
    }
    #[test]
    fn deferred_queue_drains_before_new_poll_and_preserves_order() {
        let mut deferred = session::DeferredQueue::new();
        let save_atom = 999;
        let manager_atom = 888;
        let win = 42;
        let prop = 77;
        deferred
            .try_push(Event::ClientMessage(
                x11rb14::protocol::xproto::ClientMessageEvent {
                    response_type: 33,
                    sequence: 0,
                    window: win,
                    type_: save_atom,
                    format: 32,
                    data: [0u32; 5].into(),
                },
            ))
            .unwrap();
        deferred
            .try_push(Event::SelectionClear(
                x11rb14::protocol::xproto::SelectionClearEvent {
                    response_type: 0,
                    sequence: 0,
                    time: 0,
                    selection: manager_atom,
                    owner: 2,
                },
            ))
            .unwrap();
        deferred
            .try_push(Event::PropertyNotify(
                x11rb14::protocol::xproto::PropertyNotifyEvent {
                    response_type: 0,
                    sequence: 0,
                    window: win,
                    atom: prop,
                    time: 0,
                    state: x11rb14::protocol::xproto::Property::DELETE,
                },
            ))
            .unwrap();
        assert_eq!(deferred.len(), 3);
        let first = deferred.pop_front().unwrap();
        assert!(matches!(first, Event::ClientMessage(m) if m.type_ == 999));
        let second = deferred.pop_front().unwrap();
        assert!(matches!(second, Event::SelectionClear(m) if m.selection == 888));
        let third = deferred.pop_front().unwrap();
        assert!(matches!(third, Event::PropertyNotify(m) if m.atom == 77));
        assert!(deferred.is_empty());
    }

    #[test]
    fn deferred_overflow_fails_closed_and_sticky() {
        let mut deferred = session::DeferredQueue::with_capacity(1);
        deferred
            .try_push(Event::ClientMessage(
                x11rb14::protocol::xproto::ClientMessageEvent {
                    response_type: 33,
                    sequence: 0,
                    window: 1,
                    type_: 1,
                    format: 32,
                    data: [0u32; 5].into(),
                },
            ))
            .unwrap();
        let err = deferred
            .try_push(Event::ClientMessage(
                x11rb14::protocol::xproto::ClientMessageEvent {
                    response_type: 33,
                    sequence: 0,
                    window: 2,
                    type_: 2,
                    format: 32,
                    data: [0u32; 5].into(),
                },
            ))
            .unwrap_err();
        assert!(matches!(err, Error::Unavailable(m) if m.contains("overflow")));
        assert!(deferred.has_terminal());
        assert!(deferred.check_terminal().is_err());
        assert!(deferred
            .try_push(Event::SelectionClear(
                x11rb14::protocol::xproto::SelectionClearEvent {
                    response_type: 0,
                    sequence: 0,
                    time: 0,
                    selection: 10,
                    owner: 2,
                }
            ))
            .is_err());
    }

    #[test]
    fn terminal_error_is_not_swallowed_by_ok_unwrap_paths() {
        let mut deferred = session::DeferredQueue::new();
        deferred.set_terminal("x11 event poll failed: broken pipe");
        let check = deferred.check_terminal();
        assert!(matches!(&check, Err(Error::Unavailable(m)) if m.contains("monitor disconnected")));
        assert!(is_terminal(&check.unwrap_err()));
    }

    #[test]
    fn pump_next_event_rechecks_queue_after_each_handler() {
        fn event(id: u32) -> Event {
            Event::ClientMessage(xproto::ClientMessageEvent {
                response_type: 33,
                sequence: 0,
                window: 1,
                type_: id,
                format: 32,
                data: [0u32; 5].into(),
            })
        }
        let mut queue = session::DeferredQueue::new();
        let mut polls = 0;
        let first = next_event(&mut queue, || {
            polls += 1;
            Ok(Some(event(1)))
        })
        .unwrap();
        assert!(matches!(first, Some(Event::ClientMessage(m)) if m.type_ == 1));
        // An event consumed during this handler precedes the next connection event.
        queue.try_push(event(2)).unwrap();
        let next = next_event(&mut queue, || {
            polls += 1;
            Ok(Some(event(3)))
        })
        .unwrap();
        assert!(matches!(next, Some(Event::ClientMessage(m)) if m.type_ == 2));
        assert_eq!(polls, 1);
        let next = next_event(&mut queue, || {
            polls += 1;
            Ok(Some(event(3)))
        })
        .unwrap();
        assert!(matches!(next, Some(Event::ClientMessage(m)) if m.type_ == 3));
        queue.set_terminal("closed");
        assert!(next_event(&mut queue, || {
            polls += 1;
            Ok(Some(event(4)))
        })
        .is_err());
        assert_eq!(polls, 2);
    }

    #[test]
    fn abandoned_reads_rotate_through_a_bounded_property_pool() {
        assert_eq!(property_name(0), "CLIPMONGER_TMP");
        assert_eq!(property_name(7), "CLIPMONGER_TMP_7");
        let mut generation = 0u8;
        let mut names = std::collections::HashSet::new();
        for _ in 0..PROP_POOL {
            generation = generation.wrapping_add(1) % PROP_POOL;
            names.insert(property_name(generation));
        }
        assert_eq!(
            names.len(),
            usize::from(PROP_POOL),
            "every name used once per cycle"
        );
        assert_eq!(
            generation, 0,
            "the pool wraps back to the original property"
        );
        assert!(abandons_property::<()>(&Err(Error::TooLarge("cap".into()))));
        assert!(abandons_property::<()>(&Err(Error::Timeout("slow".into()))));
        assert!(!abandons_property::<()>(&Err(Error::Denied(
            "refused".into()
        ))));
        assert!(!abandons_property(&Ok(())));
    }

    #[test]
    fn conversion_result_keeps_refusal_nonterminal_and_stops_on_terminal() {
        let mut queue = session::DeferredQueue::new();
        assert!(
            conversion_result::<Vec<u8>>(&queue, Err(Error::Denied("refused".into())))
                .unwrap()
                .is_none()
        );
        assert!(
            conversion_result::<Vec<u8>>(&queue, Err(Error::Timeout("late".into())))
                .unwrap()
                .is_none()
        );
        assert!(conversion_result::<Vec<u8>>(
            &queue,
            Err(Error::Unavailable(
                "x11 monitor disconnected: closed".into()
            ))
        )
        .is_err());
        queue.set_terminal("overflow");
        assert!(conversion_result(&queue, Ok(vec![1])).is_err());
    }
}
