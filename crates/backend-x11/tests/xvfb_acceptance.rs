//! Xvfb acceptance harness for the X11 backend (frozen API, ruler-only).
//!
//! Every test takes a process-global serial lock (the binary must still be
//! run with `-- --test-threads=1 --nocapture`), starts its own `Xvfb`
//! display, drives fake selection owners / scratch windows over `x11rb`,
//! and asserts the frozen backend API (`X11Monitor`, `X11Transfer`,
//! `X11Hotkeys`, `X11Paste`, `X11Autostart`, `caps`) end to end.
//!
//! SKIP contract: when the `Xvfb` binary is missing (or no free display
//! exists) each test prints `SKIP ALL: ...` and passes without asserting
//! anything else. A leg that needs an unavailable facility (XTEST, a
//! window manager) prints a `SKIP-note` for that leg only and still
//! asserts the legs that can run.
//!
//! Every process spawned here is timeout-bounded: the `Xvfb` socket wait
//! is 5 s, every selection/poll loop carries an explicit `Instant`
//! deadline, sleeps only ever back a bounded poll (5-100 ms), and the
//! `Drop` impl reaps the server with a 5 s bounded wait.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::sync::mpsc;

use clipmonger_backend_x11::{
    caps, MonitorOpts, X11Autostart, X11Hotkeys, X11Live, X11Monitor, X11Paste, X11Transfer,
};
use clipmonger_platform::live::LiveClipboard;
use clipmonger_platform::traits::{
    AutostartManager, ClipboardMonitor, ClipboardTransfer, HotkeyManager, PasteEngine,
};
use clipmonger_platform::types::{
    AppId, CaptureEvent, CaptureOrigin, ClipRef, HotkeyId, PasteStrategy, PasteTarget,
    PlatformHandle, SubscribeKind,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    self, Atom, ConnectionExt as _, EventMask, PropMode, Window, WindowClass,
};
use x11rb::protocol::xtest;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

// ---------------------------------------------------------------------------
// Serial gate + Xvfb fixture
// ---------------------------------------------------------------------------

/// Process-global serial lock: selection ownership and `DISPLAY` are global.
static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn have_binary(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let candidate = dir.join(name);
            candidate.is_file()
        })
    })
}

/// Owned nested X server for one test. `Drop` kills and reaps it.
struct Xvfb {
    child: Child,
    display: String,
    display_no: u32,
}

impl Xvfb {
    /// Scan `:99..:130` for a free display, spawn the server, wait for the
    /// socket (5 s budget). Also exports `DISPLAY` for the test binary.
    fn start() -> Result<Self, String> {
        if !have_binary("Xvfb") {
            return Err("Xvfb binary not found on PATH".to_string());
        }
        for n in 99u32..130 {
            let sock = format!("/tmp/.X11-unix/X{n}");
            if Path::new(&sock).exists() {
                continue;
            }
            let display = format!(":{n}");
            let mut child = Command::new("Xvfb")
                .arg(&display)
                .arg("-screen")
                .arg("0")
                .arg("1600x1200x24")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("spawn Xvfb :{n}: {e}"))?;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut up = false;
            while Instant::now() < deadline {
                if Path::new(&sock).exists() {
                    up = true;
                    break;
                }
                thread::sleep(Duration::from_millis(50));
                match child.try_wait() {
                    Ok(Some(status)) => {
                        eprintln!("note: Xvfb :{n} exited early ({status}); trying next display");
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("note: Xvfb :{n} try_wait failed ({e}); trying next display");
                        break;
                    }
                }
            }
            if up {
                std::env::set_var("DISPLAY", &display);
                return Ok(Self {
                    child,
                    display,
                    display_no: n,
                });
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        Err("no free X display in :99..:130".to_string())
    }

    fn addr(&self) -> &str {
        &self.display
    }

    /// Ask this still-owned child to clean up its socket and lock, then reap it.
    #[allow(unsafe_code)] // SIGTERM for the owned, unreaped child only.
    fn stop_gracefully(&mut self) -> Result<(), String> {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        if self
            .child
            .try_wait()
            .map_err(|e| format!("Xvfb status: {e}"))?
            .is_some()
        {
            return Err("owned Xvfb exited before termination".into());
        }
        let pid = i32::try_from(self.child.id()).map_err(|_| "invalid Xvfb pid")?;
        if pid <= 0 {
            return Err("invalid Xvfb pid".into());
        }
        // Safety: this positive PID belongs to our unreaped Child, so it
        // cannot be reused even if it exits between try_wait and kill.
        if unsafe { kill(pid, 15) } != 0 {
            return Err(format!(
                "Xvfb SIGTERM failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if self
                .child
                .try_wait()
                .map_err(|e| format!("Xvfb reap: {e}"))?
                .is_some()
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("Xvfb did not stop after SIGTERM".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Remove the lock file and socket a killed Xvfb leaves behind (SIGKILL
/// gives it no chance to). Only when the lock still names our process:
/// left in place they make later runs find no free display and skip.
fn remove_display_files(display_no: u32, pid: u32) {
    let lock = format!("/tmp/.X{display_no}-lock");
    let ours = std::fs::read_to_string(&lock)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
        == Some(pid);
    if ours {
        let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{display_no}"));
        let _ = std::fs::remove_file(lock);
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let pid = self.child.id();
        // A gracefully stopped child has already been reaped; do not signal a
        // PID that could now belong to a different process.
        match self.child.try_wait() {
            Ok(Some(_)) => return remove_display_files(self.display_no, pid),
            Err(_) => return,
            Ok(None) => {}
        }
        let _ = self.child.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Ok(Some(_)) => return remove_display_files(self.display_no, pid),
                Err(_) => return,
            }
        }
        eprintln!(
            "warn: Xvfb :{} did not exit within 5 s of kill; leaving to init",
            self.display_no
        );
    }
}

/// Take the serial lock and start a display. `None` means SKIP-and-pass.
fn fixture(test: &str) -> Option<(MutexGuard<'static, ()>, Xvfb)> {
    let guard = serial();
    match Xvfb::start() {
        Ok(xvfb) => Some((guard, xvfb)),
        Err(reason) => {
            assert!(
                std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
                "required Xvfb unavailable ({test}): {reason}"
            );
            eprintln!("SKIP ALL ({test}): {reason}");
            None
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// Bounded poll helper: run `f` until it returns `Some`, else `None` after
/// `budget`. Sleeps 20 ms between attempts (backs a bounded poll only).
fn poll_until<T>(budget: Duration, f: impl FnMut() -> Option<T>) -> Option<T> {
    poll_until_with(budget, Duration::from_millis(20), f)
}

fn poll_until_with<T>(
    budget: Duration,
    step: Duration,
    mut f: impl FnMut() -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + budget;
    loop {
        if let Some(value) = f() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(step);
    }
}

// ---------------------------------------------------------------------------
// Atoms + fake selection owner (x11rb)
// ---------------------------------------------------------------------------

/// `SelectionNotify` event code.
const SELECTION_NOTIFY: u8 = 31;
/// `ClientMessage` event code.
const CLIENT_MESSAGE: u8 = 33;
/// INCR chunk size for the 5 MiB leg.
const INCR_CHUNK: usize = 64 * 1024;

struct Atoms {
    clipboard: Atom,
    primary: Atom,
    targets: Atom,
    timestamp: Atom,
    utf8: Atom,
    string: Atom,
    text_atom: Atom,
    html: Atom,
    incr: Atom,
    integer: Atom,
    save_targets: Atom,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self, String> {
        let atom = |name: &[u8]| {
            xproto::intern_atom(conn, false, name)
                .map_err(|e| format!("intern_atom: {e}"))?
                .reply()
                .map(|reply| reply.atom)
                .map_err(|e| format!("intern_atom reply: {e}"))
        };
        Ok(Self {
            clipboard: atom(b"CLIPBOARD")?,
            primary: atom(b"PRIMARY")?,
            targets: atom(b"TARGETS")?,
            timestamp: atom(b"TIMESTAMP")?,
            utf8: atom(b"UTF8_STRING")?,
            string: atom(b"STRING")?,
            text_atom: atom(b"TEXT")?,
            html: atom(b"text/html")?,
            incr: atom(b"INCR")?,
            integer: atom(b"INTEGER")?,
            save_targets: atom(b"SAVE_TARGETS")?,
        })
    }
}

fn atom_bytes(atoms: &[Atom]) -> Vec<u8> {
    let mut out = Vec::with_capacity(atoms.len() * 4);
    for atom in atoms {
        out.extend_from_slice(&atom.to_ne_bytes());
    }
    out
}

/// Hand-rolled `SelectionNotify` for a request (trailing pad is zeroes).
fn notify_bytes(
    req_time: u32,
    requestor: Window,
    selection: Atom,
    target: Atom,
    property: Atom,
) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[0] = SELECTION_NOTIFY;
    bytes[4..8].copy_from_slice(&req_time.to_ne_bytes());
    bytes[8..12].copy_from_slice(&requestor.to_ne_bytes());
    bytes[12..16].copy_from_slice(&selection.to_ne_bytes());
    bytes[16..20].copy_from_slice(&target.to_ne_bytes());
    bytes[20..24].copy_from_slice(&property.to_ne_bytes());
    bytes
}

fn send_notify(
    conn: &RustConnection,
    requestor: Window,
    req_time: u32,
    selection: Atom,
    target: Atom,
    property: Atom,
) -> Result<(), String> {
    xproto::send_event(
        conn,
        false,
        requestor,
        EventMask::NO_EVENT,
        notify_bytes(req_time, requestor, selection, target, property),
    )
    .map_err(|e| format!("send_event notify: {e}"))?
    .check()
    .map_err(|e| format!("send_event notify check: {e}"))
}

/// What the fake owner serves, shared with the test thread.
#[derive(Debug, Clone)]
struct OwnerConfig {
    /// `"CLIPBOARD"` or `"PRIMARY"`.
    selection: &'static str,
    text: Arc<Mutex<Vec<u8>>>,
    html: Arc<Mutex<Vec<u8>>>,
    /// When true, never answer conversions (timeout leg).
    silent: bool,
    refuse_timestamp: bool,
    /// Serve payloads larger than this via INCR (0 = never).
    incr_threshold: usize,
    /// Drop the connection after the first INCR chunk (truncation leg).
    truncate_incr: bool,
    /// Bump to force the owner thread to re-claim ownership itself.
    reown: Arc<AtomicUsize>,
    /// Set once the owner thread holds the selection.
    owned: Arc<AtomicBool>,
    /// Optional gated TARGETS hold for overlap control (None = default ungated).
    targets_gate: Option<Arc<TargetsGate>>,
}

type GateResponseSender = mpsc::Sender<(Instant, Instant, Window, Atom)>;

#[derive(Debug)]
struct TargetsGate {
    gated: AtomicBool,
    publication: Mutex<Option<(Instant, Window)>>,
    signal_tx: Mutex<Option<mpsc::Sender<(Instant, Window, Atom)>>>,
    release_rx: Mutex<Option<mpsc::Receiver<()>>>,
    response_tx: Mutex<Option<GateResponseSender>>,
}

type GateReceipts = (
    Arc<TargetsGate>,
    mpsc::Receiver<(Instant, Window, Atom)>,
    mpsc::Sender<()>,
    mpsc::Receiver<(Instant, Instant, Window, Atom)>,
);

fn make_targets_gate() -> GateReceipts {
    let (sig_tx, sig_rx) = mpsc::channel();
    let (rel_tx, rel_rx) = mpsc::channel();
    let (response_tx, response_rx) = mpsc::channel();
    let gate = Arc::new(TargetsGate {
        gated: AtomicBool::new(true),
        publication: Mutex::new(None),
        signal_tx: Mutex::new(Some(sig_tx)),
        release_rx: Mutex::new(Some(rel_rx)),
        response_tx: Mutex::new(Some(response_tx)),
    });
    (gate, sig_rx, rel_tx, response_rx)
}

#[derive(Debug, Clone)]
enum OwnerNote {
    Served {
        target: String,
    },
    SaveTargetsConvert,
    // Logged by the owner thread for debugging; never asserted, only written.
    #[allow(dead_code)]
    IncrChunk {
        index: usize,
        len: usize,
    },
    IncrTruncated,
    SaveTargetsNotifySeen,
    SaveTargetsNotifyProperty {
        property: u32,
    },
    SelectionCleared,
}

type OwnerLog = Arc<Mutex<Vec<(Instant, OwnerNote)>>>;

fn note(log: &OwnerLog, entry: OwnerNote) {
    log.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((Instant::now(), entry));
}

/// Serve one `SelectionRequest` per the behavior. Returns `OwnerDone` when
/// the thread must exit (truncated INCR drops the connection).
// Test fixture: params mirror SelectionRequest fields; bundling them would obscure the tests.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn serve_request(
    conn: &RustConnection,
    atoms: &Atoms,
    selection: Atom,
    _win: Window,
    req_time: u32,
    requestor: Window,
    target: Atom,
    property: Atom,
    behavior: &OwnerConfig,
    log: &OwnerLog,
    prop_watch: &mut bool,
) -> Result<bool, String> {
    let name_of = |atom: Atom| -> String {
        if atom == atoms.targets {
            "TARGETS".to_string()
        } else if atom == atoms.timestamp {
            "TIMESTAMP".to_string()
        } else if atom == atoms.utf8 || atom == atoms.string || atom == atoms.text_atom {
            "TEXT".to_string()
        } else if atom == atoms.html {
            "text/html".to_string()
        } else if atom == atoms.save_targets {
            "SAVE_TARGETS".to_string()
        } else {
            format!("atom({atom})")
        }
    };
    if behavior.silent {
        return Ok(true);
    }
    if target == atoms.targets {
        let mut release_at = None;
        if let Some(gate) = &behavior.targets_gate {
            if gate.gated.swap(false, Ordering::SeqCst) {
                let tx = gate
                    .signal_tx
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or("missing gate signal")?;
                tx.send((Instant::now(), requestor, property))
                    .map_err(|e| format!("gate signal: {e}"))?;
                let rx = gate
                    .release_rx
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or("missing gate release")?;
                rx.recv_timeout(Duration::from_secs(5))
                    .map_err(|e| format!("gate release not received: {e}"))?;
                release_at = Some(Instant::now());
            }
        }
        let list = atom_bytes(&[
            atoms.targets,
            atoms.timestamp,
            atoms.utf8,
            atoms.string,
            atoms.html,
        ]);
        xproto::change_property(
            conn,
            PropMode::REPLACE,
            requestor,
            property,
            xproto::AtomEnum::ATOM,
            32,
            u32::try_from(list.len() / 4).expect("atom list len fits u32"),
            &list,
        )
        .map_err(|e| format!("serve TARGETS: {e}"))?
        .check()
        .map_err(|e| format!("serve TARGETS check: {e}"))?;
        note(
            log,
            OwnerNote::Served {
                target: "TARGETS".to_string(),
            },
        );
        send_notify(conn, requestor, req_time, selection, target, property)?;
        if let Some(released_at) = release_at {
            let gate = behavior.targets_gate.as_ref().ok_or("missing gate")?;
            let tx = gate
                .response_tx
                .lock()
                .unwrap()
                .take()
                .ok_or("missing response receipt")?;
            tx.send((released_at, Instant::now(), requestor, property))
                .map_err(|e| format!("response receipt: {e}"))?;
        }
        return Ok(true);
    }
    if target == atoms.timestamp {
        if behavior.refuse_timestamp {
            note(
                log,
                OwnerNote::Served {
                    target: "TIMESTAMP".into(),
                },
            );
            send_notify(conn, requestor, req_time, selection, target, 0)?;
            return Ok(true);
        }
        xproto::change_property(
            conn,
            PropMode::REPLACE,
            requestor,
            property,
            atoms.integer,
            32,
            1,
            &req_time.to_ne_bytes(),
        )
        .map_err(|e| format!("serve TIMESTAMP: {e}"))?
        .check()
        .map_err(|e| format!("serve TIMESTAMP check: {e}"))?;
        send_notify(conn, requestor, req_time, selection, target, property)?;
        return Ok(true);
    }
    if target == atoms.save_targets {
        // ICCCM 2.8: the dying owner reports which targets the manager
        // should persist.
        let list = atom_bytes(&[atoms.utf8, atoms.html]);
        xproto::change_property(
            conn,
            PropMode::REPLACE,
            requestor,
            property,
            xproto::AtomEnum::ATOM,
            32,
            u32::try_from(list.len() / 4).expect("atom list len fits u32"),
            &list,
        )
        .map_err(|e| format!("serve SAVE_TARGETS: {e}"))?
        .check()
        .map_err(|e| format!("serve SAVE_TARGETS check: {e}"))?;
        note(log, OwnerNote::SaveTargetsConvert);
        send_notify(conn, requestor, req_time, selection, target, property)?;
        return Ok(true);
    }
    let (payload, reply_type) =
        if target == atoms.utf8 || target == atoms.string || target == atoms.text_atom {
            (
                behavior
                    .text
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
                atoms.utf8,
            )
        } else if target == atoms.html {
            (
                behavior
                    .html
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
                atoms.html,
            )
        } else {
            // Refuse unknown targets with property None.
            send_notify(conn, requestor, req_time, selection, target, x11rb::NONE)?;
            note(
                log,
                OwnerNote::Served {
                    target: format!("refused:{}", name_of(target)),
                },
            );
            return Ok(true);
        };
    if behavior.incr_threshold > 0 && payload.len() > behavior.incr_threshold {
        return serve_incr(
            conn, atoms, selection, requestor, property, target, req_time, &payload, reply_type,
            behavior, log, prop_watch,
        );
    }
    xproto::change_property(
        conn,
        PropMode::REPLACE,
        requestor,
        property,
        reply_type,
        8,
        u32::try_from(payload.len()).expect("payload len fits u32"),
        &payload,
    )
    .map_err(|e| format!("serve text: {e}"))?
    .check()
    .map_err(|e| format!("serve text check: {e}"))?;
    note(
        log,
        OwnerNote::Served {
            target: name_of(target),
        },
    );
    send_notify(conn, requestor, req_time, selection, target, property)?;
    Ok(true)
}

/// Serve `payload` via the INCR protocol. Returns `Ok(false)` when the
/// thread must exit without finishing (truncation leg).
#[allow(clippy::too_many_arguments)]
fn serve_incr(
    conn: &RustConnection,
    atoms: &Atoms,
    selection: Atom,
    requestor: Window,
    property: Atom,
    target: Atom,
    req_time: u32,
    payload: &[u8],
    reply_type: Atom,
    behavior: &OwnerConfig,
    log: &OwnerLog,
    prop_watch: &mut bool,
) -> Result<bool, String> {
    if !*prop_watch {
        xproto::change_window_attributes(
            conn,
            requestor,
            &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(|e| format!("watch requestor props: {e}"))?
        .check()
        .map_err(|e| format!("watch requestor props check: {e}"))?;
        *prop_watch = true;
    }
    let size = u32::try_from(payload.len()).expect("INCR payload len fits u32");
    xproto::change_property(
        conn,
        PropMode::REPLACE,
        requestor,
        property,
        atoms.incr,
        32,
        1,
        &size.to_ne_bytes(),
    )
    .map_err(|e| format!("INCR announce: {e}"))?
    .check()
    .map_err(|e| format!("INCR announce check: {e}"))?;
    send_notify(conn, requestor, req_time, selection, target, property)?;
    for (index, chunk) in payload.chunks(INCR_CHUNK).enumerate() {
        if !wait_property_deleted(conn, requestor, property, Duration::from_secs(10)) {
            return Err("INCR: requestor never deleted property for next chunk".to_string());
        }
        xproto::change_property(
            conn,
            PropMode::REPLACE,
            requestor,
            property,
            reply_type,
            8,
            u32::try_from(chunk.len()).expect("INCR chunk len fits u32"),
            chunk,
        )
        .map_err(|e| format!("INCR chunk {index}: {e}"))?
        .check()
        .map_err(|e| format!("INCR chunk {index} check: {e}"))?;
        note(
            log,
            OwnerNote::IncrChunk {
                index,
                len: chunk.len(),
            },
        );
        if behavior.truncate_incr {
            note(log, OwnerNote::IncrTruncated);
            return Ok(false);
        }
    }
    if !wait_property_deleted(conn, requestor, property, Duration::from_secs(10)) {
        return Err("INCR: requestor never deleted property for end marker".to_string());
    }
    xproto::change_property(
        conn,
        PropMode::REPLACE,
        requestor,
        property,
        reply_type,
        8,
        0,
        &[],
    )
    .map_err(|e| format!("INCR end: {e}"))?
    .check()
    .map_err(|e| format!("INCR end check: {e}"))?;
    Ok(true)
}

/// Wait until `property` on `window` is deleted (bounded).
fn wait_property_deleted(
    conn: &RustConnection,
    window: Window,
    property: Atom,
    budget: Duration,
) -> bool {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        match conn.poll_for_event() {
            Ok(Some(Event::PropertyNotify(event))) => {
                if event.window == window
                    && event.atom == property
                    && event.state == xproto::Property::DELETE
                {
                    return true;
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => return false,
        }
    }
    false
}

/// Spawn the fake owner thread. Returns the join handle plus the shared
/// log; the owner window id is published through `win_slot` once claimed.
// Test fixture: the setup-then-serve flow reads as one sequence; splitting would obscure it.
#[allow(clippy::too_many_lines)]
fn spawn_owner(
    display: &str,
    behavior: OwnerConfig,
    stop: Arc<AtomicBool>,
    log: OwnerLog,
    win_slot: Arc<Mutex<Option<Window>>>,
) -> thread::JoinHandle<()> {
    let display = display.to_string();
    thread::spawn(move || {
        let (conn, screen_num) = match x11rb::connect(Some(display.as_str())) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("owner: connect failed: {e}");
                return;
            }
        };
        let atoms = match Atoms::intern(&conn) {
            Ok(atoms) => atoms,
            Err(e) => {
                eprintln!("owner: {e}");
                return;
            }
        };
        let selection = if behavior.selection == "PRIMARY" {
            atoms.primary
        } else {
            atoms.clipboard
        };
        let root = conn.setup().roots[screen_num].root;
        let win: Window = match conn.generate_id() {
            Ok(id) => id,
            Err(e) => {
                eprintln!("owner: generate_id: {e}");
                return;
            }
        };
        if xproto::create_window(
            &conn,
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            root,
            0,
            0,
            10,
            10,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &xproto::CreateWindowAux::new(),
        )
        .map_err(|e| format!("owner create_window: {e}"))
        .and_then(|cookie| {
            cookie
                .check()
                .map_err(|e| format!("owner create_window check: {e}"))
        })
        .is_err()
        {
            eprintln!("owner: create_window failed");
            return;
        }
        if let Some(gate) = &behavior.targets_gate {
            *gate.publication.lock().unwrap() = Some((Instant::now(), win));
        }
        if xproto::set_selection_owner(&conn, win, selection, x11rb::CURRENT_TIME)
            .map_err(|e| format!("owner set_selection_owner: {e}"))
            .and_then(|cookie| {
                cookie
                    .check()
                    .map_err(|e| format!("owner set_selection_owner check: {e}"))
            })
            .is_err()
        {
            eprintln!("owner: set_selection_owner failed");
            return;
        }
        let _ = conn.flush();
        behavior.owned.store(true, Ordering::SeqCst);
        *win_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(win);
        let mut reown_seen = behavior.reown.load(Ordering::SeqCst);
        let mut prop_watch = false;
        while !stop.load(Ordering::SeqCst) {
            let wanted = behavior.reown.load(Ordering::SeqCst);
            if wanted != reown_seen {
                reown_seen = wanted;
                let _ = xproto::set_selection_owner(&conn, win, selection, x11rb::CURRENT_TIME)
                    .map_err(|e| format!("owner reown: {e}"))
                    .and_then(|cookie| {
                        cookie
                            .check()
                            .map_err(|e| format!("owner reown check: {e}"))
                    });
                let _ = conn.flush();
            }
            let Ok(event) = conn.poll_for_event() else {
                break;
            };
            let Some(event) = event else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            match event {
                Event::SelectionRequest(req) => {
                    if req.selection != selection || req.owner != win {
                        continue;
                    }
                    match serve_request(
                        &conn,
                        &atoms,
                        selection,
                        win,
                        req.time,
                        req.requestor,
                        req.target,
                        req.property,
                        &behavior,
                        &log,
                        &mut prop_watch,
                    ) {
                        Ok(true) => {}
                        Ok(false) => break, // truncated INCR: drop out
                        Err(e) => {
                            eprintln!("owner: serve failed: {e}");
                            break;
                        }
                    }
                    let _ = conn.flush();
                }
                Event::SelectionNotify(notify) => {
                    if notify.target == atoms.save_targets {
                        let mut entries = log
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let at = Instant::now();
                        entries.push((at, OwnerNote::SaveTargetsNotifySeen));
                        entries.push((
                            at,
                            OwnerNote::SaveTargetsNotifyProperty {
                                property: notify.property,
                            },
                        ));
                    }
                }
                Event::SelectionClear(_) => {
                    note(&log, OwnerNote::SelectionCleared);
                }
                _ => {}
            }
        }
    })
}

/// Send a `SAVE_TARGETS` `ClientMessage` to the manager window (ICCCM 2.8).
fn send_save_targets(
    conn: &RustConnection,
    manager_win: Window,
    save_targets: Atom,
    timestamp: u32,
) -> Result<(), String> {
    let mut bytes = [0u8; 32];
    bytes[0] = CLIENT_MESSAGE;
    bytes[1] = 32; // format
    bytes[4..8].copy_from_slice(&manager_win.to_ne_bytes());
    bytes[8..12].copy_from_slice(&save_targets.to_ne_bytes());
    bytes[12..16].copy_from_slice(&timestamp.to_ne_bytes());
    xproto::send_event(conn, false, manager_win, EventMask::NO_EVENT, bytes)
        .map_err(|e| format!("send SAVE_TARGETS: {e}"))?
        .check()
        .map_err(|e| format!("send SAVE_TARGETS check: {e}"))?;
    conn.flush().map_err(|e| format!("flush SAVE_TARGETS: {e}"))
}

/// Create a small mapped scratch window on `display` for paste targeting.
fn make_scratch(display: &str) -> Result<(RustConnection, Window), String> {
    let (conn, screen_num) =
        x11rb::connect(Some(display)).map_err(|e| format!("scratch connect: {e}"))?;
    let root = conn.setup().roots[screen_num].root;
    let win: Window = conn.generate_id().map_err(|e| format!("scratch id: {e}"))?;
    xproto::create_window(
        &conn,
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        10,
        10,
        200,
        100,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &xproto::CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(|e| format!("scratch create: {e}"))?
    .check()
    .map_err(|e| format!("scratch create check: {e}"))?;
    xproto::map_window(&conn, win)
        .map_err(|e| format!("scratch map: {e}"))?
        .check()
        .map_err(|e| format!("scratch map check: {e}"))?;
    conn.flush().map_err(|e| format!("scratch flush: {e}"))?;
    Ok((conn, win))
}

/// Resolve a keysym to its current keycode via the keyboard mapping.
fn keysym_to_keycode(conn: &RustConnection, keysym: u32) -> Result<u8, String> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let max = setup.max_keycode;
    let reply = conn
        .get_keyboard_mapping(min, max - min + 1)
        .map_err(|e| format!("keymap: {e}"))?
        .reply()
        .map_err(|e| format!("keymap reply: {e}"))?;
    let per = reply.keysyms_per_keycode as usize;
    for (index, chunk) in reply.keysyms.chunks(per).enumerate() {
        if chunk.first() == Some(&keysym) {
            return Ok(min + u8::try_from(index).expect("keycode index fits u8"));
        }
    }
    Err(format!("keysym {keysym:#x} has no keycode"))
}

/// `query_extension` presence check for the XTEST leg.
fn has_xtest(display: &str) -> bool {
    let Ok((conn, _)) = x11rb::connect(Some(display)) else {
        return false;
    };
    xproto::query_extension(&conn, b"XTEST")
        .map_err(|e| format!("query_extension: {e}"))
        .and_then(|cookie| {
            cookie
                .reply()
                .map_err(|e| format!("query_extension reply: {e}"))
        })
        .is_ok_and(|reply| reply.present)
}

fn default_opts(capture_primary: bool, debounce_ms: u64) -> MonitorOpts {
    MonitorOpts {
        capture_primary,
        debounce_ms,
        denylist: Vec::new(),
        max_bytes: 64 << 20,
    }
}

fn start_owned_clipboard(
    display: &str,
    text: Vec<u8>,
    html: Vec<u8>,
) -> (
    OwnerConfig,
    Arc<AtomicBool>,
    OwnerLog,
    thread::JoinHandle<()>,
) {
    let behavior = OwnerConfig {
        selection: "CLIPBOARD",
        text: Arc::new(Mutex::new(text)),
        html: Arc::new(Mutex::new(html)),
        silent: false,
        refuse_timestamp: false,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let win_slot = Arc::new(Mutex::new(None));
    let handle = spawn_owner(
        display,
        behavior.clone(),
        Arc::clone(&stop),
        Arc::clone(&log),
        Arc::clone(&win_slot),
    );
    assert!(
        poll_until(Duration::from_secs(5), || {
            behavior.owned.load(Ordering::SeqCst).then_some(())
        })
        .is_some(),
        "fake owner never claimed CLIPBOARD"
    );
    (behavior, stop, log, handle)
}

fn stop_owner(stop: &Arc<AtomicBool>, handle: thread::JoinHandle<()>) {
    stop.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(5);
    // Join is unbounded on its own; bound it by leaking the handle only if
    // it refuses to exit (it checks `stop` every ~5 ms, so this is a guard).
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            eprintln!("warn: owner thread did not exit in 5 s; detaching");
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = handle.join();
}

fn start_gated_clipboard(
    display: &str,
    text: Vec<u8>,
    html: Vec<u8>,
    gate: Arc<TargetsGate>,
) -> (
    OwnerConfig,
    Arc<AtomicBool>,
    OwnerLog,
    thread::JoinHandle<()>,
) {
    let behavior = OwnerConfig {
        selection: "CLIPBOARD",
        text: Arc::new(Mutex::new(text)),
        html: Arc::new(Mutex::new(html)),
        silent: false,
        refuse_timestamp: false,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: Some(gate),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let win_slot = Arc::new(Mutex::new(None));
    let handle = spawn_owner(
        display,
        behavior.clone(),
        Arc::clone(&stop),
        Arc::clone(&log),
        Arc::clone(&win_slot),
    );
    assert!(
        poll_until(Duration::from_secs(5), || {
            behavior.owned.load(Ordering::SeqCst).then_some(())
        })
        .is_some(),
        "gated owner never claimed CLIPBOARD"
    );
    (behavior, stop, log, handle)
}

// ---------------------------------------------------------------------------
// t500: capability probe (xtest present under Xvfb)
// ---------------------------------------------------------------------------

#[test]
fn t500_caps_probe_xtest() {
    let Some((_guard, xvfb)) = fixture("t500_caps_probe_xtest") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let xtest_present = has_xtest(&display);
    let capabilities = caps(Some(display.as_str()));
    assert_eq!(
        capabilities.monitor,
        clipmonger_platform::types::Level::Full
    );
    assert_eq!(
        capabilities.transfer,
        clipmonger_platform::types::Level::Full
    );
    assert!(capabilities.primary_selection, "primary must be supported");
    assert!(capabilities.autostart, "autostart must be supported");
    assert_eq!(capabilities.paste.strategy, PasteStrategy::ClipboardRestore);
    if xtest_present {
        assert_eq!(
            capabilities.paste.level,
            clipmonger_platform::types::Level::Full,
            "paste must be Full when XTEST is present"
        );
    } else {
        eprintln!("SKIP-note (t500): XTEST absent, paste level may degrade");
    }
}

// ---------------------------------------------------------------------------
// t505: capture + readback of text+html from a fake owner
// ---------------------------------------------------------------------------

#[test]
fn t505_capture_and_readback() {
    let Some((_guard, xvfb)) = fixture("t505_capture_and_readback") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let text = b"clipmonger ruler text".to_vec();
    let html = b"<p>clipmonger ruler html</p>".to_vec();

    let (_behavior, stop, _log, owner) =
        start_owned_clipboard(&display, text.clone(), html.clone());

    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe clipboard");

    let event = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(100))
            .ok()
            .and_then(|events| {
                events
                    .into_iter()
                    .find(|event| event.origin == CaptureOrigin::Clipboard && !event.sensitive)
            })
    });
    let event = event.expect("monitor must yield a Clipboard capture within 5 s");
    assert!(
        event.initial,
        "the existing owner is a subscription snapshot"
    );
    assert!(!event.offers.is_empty(), "capture must carry format offers");

    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    let formats = transfer.formats().expect("transfer formats");
    assert!(
        formats
            .iter()
            .any(|mime| mime == "text/plain;charset=utf-8"),
        "formats must be canonical, got {formats:?}"
    );
    assert!(
        formats.iter().any(|mime| mime == "text/html"),
        "formats must include text/html, got {formats:?}"
    );
    let read_text = transfer
        .read("text/plain;charset=utf-8", 64 << 20)
        .expect("transfer read utf8");
    assert_eq!(read_text, text, "utf8 readback must match owner bytes");
    let read_html = transfer
        .read("text/html", 64 << 20)
        .expect("transfer read html");
    assert_eq!(read_html, html, "html readback must match owner bytes");
    assert!(
        transfer.unchanged_indicator().is_some(),
        "unchanged indicator must be present after activity"
    );

    stop_owner(&stop, owner);
    let (_behavior, stop, _log, owner) = start_owned_clipboard(
        &display,
        b"synthetic later owner".to_vec(),
        b"<p>later owner</p>".to_vec(),
    );
    let later = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(100))
            .ok()
            .and_then(|events| {
                events
                    .into_iter()
                    .find(|event| event.origin == CaptureOrigin::Clipboard && !event.sensitive)
            })
    })
    .expect("later owner change must produce a capture");
    assert!(
        !later.initial,
        "owner changes after subscription are ordinary copies"
    );
    stop_owner(&stop, owner);
}

// ---------------------------------------------------------------------------
// t505: we own the clipboard and serve a payload larger than one request
// (INCR send); another client reads it back
// ---------------------------------------------------------------------------

#[test]
fn t505_incr_send_as_owner() {
    let Some((_guard, xvfb)) = fixture("t505_incr_send_as_owner") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend((0..(1200 * 1024)).map(|i: u32| (i % 251) as u8));
    let owner = X11Transfer::connect(Some(display.as_str())).expect("owner connect");
    owner
        .write(&[("image/png".to_string(), png.clone())])
        .expect("owner write");
    let reader = X11Transfer::connect(Some(display.as_str())).expect("reader connect");
    let read = reader
        .read("image/png", 64 << 20)
        .expect("INCR read of our own large selection");
    assert_eq!(read.len(), png.len(), "whole payload must arrive");
    assert_eq!(read, png, "bytes must match");
}

/// Xt requestors such as xterm match a `SelectionNotify` on the time of
/// their request and drop any other reply, so the owner must echo it.
#[test]
fn t505_owner_echoes_request_time() {
    const REQUEST_TIME: u32 = 0x1234_5678;
    let Some((_guard, xvfb)) = fixture("t505_owner_echoes_request_time") else {
        return;
    };
    let display = xvfb.addr().to_string();
    for primary in [false, true] {
        let owner = if primary {
            X11Transfer::connect_primary(Some(display.as_str()))
        } else {
            X11Transfer::connect(Some(display.as_str()))
        }
        .expect("owner connect");
        owner
            .write(&[(
                "text/plain;charset=utf-8".to_string(),
                b"echo-time".to_vec(),
            )])
            .expect("owner write");
        let (conn, win) = make_scratch(&display).expect("requestor window");
        let intern = |name: &[u8]| {
            conn.intern_atom(false, name)
                .expect("intern")
                .reply()
                .expect("intern reply")
                .atom
        };
        let (clipboard, utf8, prop) = (
            intern(if primary { b"PRIMARY" } else { b"CLIPBOARD" }),
            intern(b"UTF8_STRING"),
            intern(b"_XT_SELECTION_0"),
        );
        conn.convert_selection(win, clipboard, utf8, prop, REQUEST_TIME)
            .expect("convert")
            .check()
            .expect("convert check");
        conn.flush().expect("flush");
        let notify = poll_until(Duration::from_secs(5), || {
            if let Some(Event::SelectionNotify(notify)) = conn.poll_for_event().expect("poll") {
                return Some(notify);
            }
            thread::sleep(Duration::from_millis(5));
            None
        })
        .expect("SelectionNotify for the conversion");
        assert_eq!(notify.property, prop, "the conversion must succeed");
        assert_eq!(
            notify.time, REQUEST_TIME,
            "the reply must echo the request's time"
        );
        let value = conn
            .get_property(true, win, prop, xproto::AtomEnum::ANY, 0, 1024)
            .expect("get_property")
            .reply()
            .expect("get_property reply")
            .value;
        assert_eq!(value, b"echo-time");
    }
}

// ---------------------------------------------------------------------------
// t505 SAVE_TARGETS: dying owner asks the backend-as-manager to persist
// ---------------------------------------------------------------------------

#[test]
fn t505_save_targets_dying_owner() {
    let Some((_guard, xvfb)) = fixture("t505_save_targets_dying_owner") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let text = b"save-me text".to_vec();
    let html = b"<p>save-me html</p>".to_vec();

    // The backend monitor starts with no manager rival, so it serves
    // CLIPBOARD_MANAGER itself (Serving role).
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe clipboard");

    let (_behavior, stop, log, owner) = start_owned_clipboard(&display, text.clone(), html.clone());

    let probe = x11rb::connect(Some(display.as_str())).expect("probe connect");
    let probe_conn = probe.0;
    let manager_atom = xproto::intern_atom(&probe_conn, false, b"CLIPBOARD_MANAGER")
        .expect("intern manager")
        .reply()
        .expect("intern manager reply")
        .atom;
    let save_targets_atom = xproto::intern_atom(&probe_conn, false, b"SAVE_TARGETS")
        .expect("intern save_targets")
        .reply()
        .expect("intern save_targets reply")
        .atom;
    // The manager selection must be owned by the backend now (not by us).
    let manager_win = poll_until(Duration::from_secs(5), || {
        let current = xproto::get_selection_owner(&probe_conn, manager_atom)
            .ok()?
            .reply()
            .ok()?
            .owner;
        (current != 0).then_some(current)
    })
    .expect("backend must own CLIPBOARD_MANAGER within 5 s");

    // Dying-owner handshake: ask the manager to save, then drop the owner
    // connection so only the persisted copy can answer afterwards.
    send_save_targets(&probe_conn, manager_win, save_targets_atom, 0).expect("send SAVE_TARGETS");
    let saw_notify = poll_until(Duration::from_secs(15), || {
        let entries = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let convert_at = entries
            .iter()
            .find_map(|(at, entry)| matches!(entry, OwnerNote::SaveTargetsConvert).then_some(*at));
        let notify_at = entries.iter().find_map(|(at, entry)| {
            matches!(entry, OwnerNote::SaveTargetsNotifySeen).then_some(*at)
        });
        match (convert_at, notify_at) {
            (Some(converted), Some(notified)) => Some((converted, notified)),
            _ => None,
        }
    });
    let (converted, notified) = saw_notify.expect("manager must convert SAVE_TARGETS and notify");
    assert!(
        notified >= converted,
        "manager must notify SAVE_TARGETS only after transfers complete"
    );
    // Both payload targets must have been pulled before the notify.
    let entries = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let text_served = entries
        .iter()
        .any(|(_, entry)| matches!(entry, OwnerNote::Served { target } if target == "TEXT"));
    let html_served = entries
        .iter()
        .any(|(_, entry)| matches!(entry, OwnerNote::Served { target } if target == "text/html"));
    assert!(
        text_served && html_served,
        "manager must persist both targets"
    );

    // Owner exits: the backend copy must survive the owner connection drop.
    stop_owner(&stop, owner);
    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    let after_text = transfer
        .read("text/plain;charset=utf-8", 64 << 20)
        .expect("persisted text must remain readable after owner exit");
    assert_eq!(after_text, text);
    let after_html = transfer
        .read("text/html", 64 << 20)
        .expect("persisted html must remain readable after owner exit");
    assert_eq!(after_html, html);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the overlap oracle preserves the ordered timing and handoff assertions"
)]
fn t505_save_targets_gated_overlap() {
    let Some((_guard, xvfb)) = fixture("t505_save_targets_gated_overlap") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let text = b"save-me-gated text".to_vec();
    let html = b"<p>save-me-gated html</p>".to_vec();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");

    let (probe_conn, _) = x11rb::connect(Some(display.as_str())).expect("probe connect");
    let atoms = Atoms::intern(&probe_conn).expect("probe atoms");
    let manager_atom = xproto::intern_atom(&probe_conn, false, b"CLIPBOARD_MANAGER")
        .expect("intern manager request")
        .reply()
        .expect("intern manager reply")
        .atom;
    let manager_win = poll_until(Duration::from_secs(5), || {
        let owner = xproto::get_selection_owner(&probe_conn, manager_atom)
            .ok()?
            .reply()
            .ok()?
            .owner;
        (owner != 0).then_some(owner)
    })
    .expect("backend must own CLIPBOARD_MANAGER within 5 s");
    let previous = xproto::get_selection_owner(&probe_conn, atoms.clipboard)
        .expect("previous owner request")
        .reply()
        .expect("previous owner reply")
        .owner;
    assert_eq!(
        previous, 0,
        "fresh server must have no previous clipboard owner"
    );
    eprintln!("gated: manager={manager_win} previous clipboard={previous}");

    let (gate, sig_rx, rel_tx, response_rx) = make_targets_gate();
    let (_behavior, stop, log, owner) =
        start_gated_clipboard(&display, text.clone(), html.clone(), Arc::clone(&gate));
    let (publication_at, owner_win) = gate
        .publication
        .lock()
        .unwrap()
        .expect("publication submit timestamp");
    let (gate_at, requestor, property) = sig_rx.recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|error| {
            eprintln!("inconclusive: gate error={error:?}, owner log={:?}, owner_finished={}, monitor.poll={:?}",
                log.lock().unwrap().clone(), owner.is_finished(), monitor.poll(Duration::from_millis(200)));
            panic!("TARGETS gate not established");
        });
    assert_eq!(
        requestor, manager_win,
        "inconclusive: TARGETS requestor differs from manager"
    );
    assert_ne!(property, 0, "inconclusive: TARGETS request has no property");
    let current_owner = xproto::get_selection_owner(&probe_conn, atoms.clipboard)
        .expect("clipboard owner request")
        .reply()
        .expect("clipboard owner reply")
        .owner;
    let current_manager = xproto::get_selection_owner(&probe_conn, manager_atom)
        .expect("manager owner request")
        .reply()
        .expect("manager owner reply")
        .owner;
    assert_eq!(
        current_owner, owner_win,
        "inconclusive: clipboard owner changed"
    );
    assert_eq!(
        current_manager, manager_win,
        "inconclusive: manager owner changed"
    );
    let sent_at = Instant::now();
    let send_result = send_save_targets(&probe_conn, manager_win, atoms.save_targets, 0);
    eprintln!("gated: send result={send_result:?}");
    if let Err(error) = send_result {
        eprintln!("inconclusive: send error={error}, owner log={:?}, owner_finished={}, monitor.poll={:?}",
            log.lock().unwrap().clone(), owner.is_finished(), monitor.poll(Duration::from_millis(200)));
        panic!("checked SAVE_TARGETS send failed");
    }
    let roundtrip_owner = xproto::get_selection_owner(&probe_conn, manager_atom)
        .expect("server round trip request")
        .reply()
        .expect("server round trip reply")
        .owner;
    let roundtrip_at = Instant::now();
    assert_eq!(
        roundtrip_owner, manager_win,
        "inconclusive: manager changed during send"
    );
    rel_tx.send(()).expect("inconclusive: gate release failed");
    let (released_at, response_at, response_requestor, response_property) = response_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|error| {
            eprintln!("inconclusive: response error={error:?}, owner log={:?}, owner_finished={}, monitor.poll={:?}",
                log.lock().unwrap().clone(), owner.is_finished(), monitor.poll(Duration::from_millis(200)));
            panic!("owner did not acknowledge release with checked TARGETS response");
        });
    assert_eq!(
        (response_requestor, response_property),
        (requestor, property)
    );
    let overlap_bound = Duration::from_secs(5);
    eprintln!("gated: publication={publication_at:?} gate={gate_at:?} send={sent_at:?} roundtrip={roundtrip_at:?} release_received={released_at:?} response={response_at:?} owner={owner_win} requestor={requestor} property={property} elapsed={:?}", response_at.saturating_duration_since(publication_at));
    assert!(
        publication_at <= gate_at
            && gate_at <= sent_at
            && sent_at <= roundtrip_at
            && roundtrip_at <= released_at
            && released_at <= response_at
            && response_at.duration_since(publication_at) < overlap_bound,
        "inconclusive: conversion timing bound was not established"
    );

    let outcome = poll_until(Duration::from_secs(15), || {
        let entries = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let converted = entries
            .iter()
            .find_map(|(at, note)| matches!(note, OwnerNote::SaveTargetsConvert).then_some(*at))?;
        let (notified, property) = entries.iter().find_map(|(at, note)| match note {
            OwnerNote::SaveTargetsNotifyProperty { property } => Some((*at, *property)),
            _ => None,
        })?;
        entries
            .iter()
            .any(|(at, note)| *at == notified && matches!(note, OwnerNote::SaveTargetsNotifySeen))
            .then_some((converted, notified, property))
    });
    let entries = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let poll_after = monitor.poll(Duration::from_millis(200));
    eprintln!("gated outcome={outcome:?} owner log={entries:?} post-outcome monitor.poll={poll_after:?} owner_finished={}", owner.is_finished());
    let (converted, notified, notify_property) = outcome.expect(
        "inconclusive failure: SAVE_TARGETS conversion/notify missing; event loss and other failures remain possible",
    );
    assert_ne!(
        notify_property, 0,
        "SAVE_TARGETS notify must indicate success"
    );
    assert!(
        converted < notified,
        "notify must follow SAVE_TARGETS conversion"
    );
    for target in ["TEXT", "text/html"] {
        assert!(
            entries.iter().any(|(at, note)| *at > converted
                && *at < notified
                && matches!(note, OwnerNote::Served { target: served } if served == target)),
            "{target} must be served after SAVE_TARGETS conversion and before notification"
        );
    }
    let persisted_owner = poll_until(Duration::from_secs(5), || {
        let current = xproto::get_selection_owner(&probe_conn, atoms.clipboard)
            .ok()?
            .reply()
            .ok()?
            .owner;
        (current == manager_win).then_some(current)
    })
    .expect("manager did not claim persisted clipboard within 5 s");
    eprintln!("gated: persisted clipboard owner={persisted_owner}");
    stop.store(true, Ordering::SeqCst);
    assert!(
        poll_until(Duration::from_secs(5), || owner.is_finished().then_some(())).is_some(),
        "owner did not exit within 5 s"
    );
    owner.join().expect("owner thread panicked");
    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    assert_eq!(
        transfer
            .read("text/plain;charset=utf-8", 64 << 20)
            .expect("persisted text"),
        text
    );
    assert_eq!(
        transfer
            .read("text/html", 64 << 20)
            .expect("persisted html"),
        html
    );
}

// ---------------------------------------------------------------------------
// t505 INCR: 5 MiB via INCR, then a truncated owner
// ---------------------------------------------------------------------------

#[test]
fn t505_incr_5mib() {
    let Some((_guard, xvfb)) = fixture("t505_incr_5mib") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let big: Vec<u8> = (0..(5 * 1024 * 1024))
        .map(|i| u8::try_from(i % 251).expect("mod 251 fits u8"))
        .collect();

    let behavior = OwnerConfig {
        selection: "CLIPBOARD",
        text: Arc::new(Mutex::new(big.clone())),
        html: Arc::new(Mutex::new(b"<p>incr</p>".to_vec())),
        silent: false,
        refuse_timestamp: false,
        incr_threshold: 1,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let win_slot = Arc::new(Mutex::new(None));
    let owner = spawn_owner(
        &display,
        behavior.clone(),
        Arc::clone(&stop),
        Arc::clone(&log),
        win_slot,
    );
    assert!(
        poll_until(Duration::from_secs(5), || {
            behavior.owned.load(Ordering::SeqCst).then_some(())
        })
        .is_some(),
        "INCR owner never claimed CLIPBOARD"
    );

    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    let started = Instant::now();
    let got = transfer
        .read("text/plain;charset=utf-8", 8 << 20)
        .expect("5 MiB INCR read must succeed");
    assert_eq!(got.len(), big.len(), "INCR byte count must match");
    assert_eq!(
        got, big,
        "INCR bytes must match (hash-equivalent full compare)"
    );
    eprintln!("note: 5 MiB INCR read took {:?}", started.elapsed());
    stop_owner(&stop, owner);

    // Truncated leg: owner drops after the first chunk.
    let small: Vec<u8> = (0..(2 * INCR_CHUNK))
        .map(|i| u8::try_from(i % 251).expect("mod 251 fits u8"))
        .collect();
    let behavior = OwnerConfig {
        selection: "CLIPBOARD",
        text: Arc::new(Mutex::new(small)),
        html: Arc::new(Mutex::new(Vec::new())),
        silent: false,
        refuse_timestamp: false,
        incr_threshold: 1,
        truncate_incr: true,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let win_slot = Arc::new(Mutex::new(None));
    let truncated = spawn_owner(
        &display,
        behavior.clone(),
        Arc::clone(&stop),
        Arc::clone(&log),
        win_slot,
    );
    assert!(
        poll_until(Duration::from_secs(5), || {
            behavior.owned.load(Ordering::SeqCst).then_some(())
        })
        .is_some(),
        "truncated owner never claimed CLIPBOARD"
    );
    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    let started = Instant::now();
    let err = transfer
        .read("text/plain;charset=utf-8", 8 << 20)
        .expect_err("truncated INCR must fail");
    let elapsed = started.elapsed();
    eprintln!("note: truncated INCR failed after {elapsed:?}: {err:?}");
    assert!(
        elapsed <= Duration::from_secs(8),
        "truncated INCR must fail within ~7 s, took {elapsed:?}"
    );
    stop_owner(&stop, truncated);
}

// ---------------------------------------------------------------------------
// t505 owner timeout: silent owner, bounded failure, monitor still polls
// ---------------------------------------------------------------------------

#[test]
fn t505_owner_timeout() {
    let Some((_guard, xvfb)) = fixture("t505_owner_timeout") else {
        return;
    };
    let display = xvfb.addr().to_string();

    let behavior = OwnerConfig {
        selection: "CLIPBOARD",
        text: Arc::new(Mutex::new(b"unreadable".to_vec())),
        html: Arc::new(Mutex::new(Vec::new())),
        silent: true,
        refuse_timestamp: false,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let win_slot = Arc::new(Mutex::new(None));
    let owner = spawn_owner(
        &display,
        behavior.clone(),
        Arc::clone(&stop),
        Arc::clone(&log),
        win_slot,
    );
    assert!(
        poll_until(Duration::from_secs(5), || {
            behavior.owned.load(Ordering::SeqCst).then_some(())
        })
        .is_some(),
        "silent owner never claimed CLIPBOARD"
    );

    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    let started = Instant::now();
    let err = transfer
        .read("text/plain;charset=utf-8", 64 << 20)
        .expect_err("silent owner must produce a read error");
    let elapsed = started.elapsed();
    eprintln!("note: silent-owner read failed after {elapsed:?}: {err:?}");
    assert!(
        elapsed >= Duration::from_secs(4),
        "read must wait out the ~5 s deadline, failed after {elapsed:?}"
    );
    assert!(
        elapsed <= Duration::from_secs(8),
        "read must fail within ~5 s deadline, took {elapsed:?}"
    );

    // The monitor must still be usable afterwards.
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe after timeout");
    monitor
        .poll(Duration::from_millis(200))
        .expect("monitor must still poll after an owner timeout");

    stop_owner(&stop, owner);
}

#[allow(clippy::too_many_lines)]
// ---------------------------------------------------------------------------
// t509: pre-claimed manager -> backend observes, then takes over
// ---------------------------------------------------------------------------
#[test]
fn t509_existing_manager_capture_only() {
    let Some((_guard, xvfb)) = fixture("t509_existing_manager_capture_only") else {
        return;
    };
    let display = xvfb.addr().to_string();

    // Fake rival holds CLIPBOARD_MANAGER before the backend starts.
    let (rival_conn, rival_screen) = x11rb::connect(Some(display.as_str())).expect("rival connect");
    let rival_root = rival_conn.setup().roots[rival_screen].root;
    let rival_win: Window = rival_conn.generate_id().expect("rival id");
    xproto::create_window(
        &rival_conn,
        x11rb::COPY_DEPTH_FROM_PARENT,
        rival_win,
        rival_root,
        0,
        0,
        10,
        10,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &xproto::CreateWindowAux::new(),
    )
    .expect("rival create")
    .check()
    .expect("rival create check");
    let manager_atom = xproto::intern_atom(&rival_conn, false, b"CLIPBOARD_MANAGER")
        .expect("intern manager")
        .reply()
        .expect("intern manager reply")
        .atom;
    xproto::set_selection_owner(&rival_conn, rival_win, manager_atom, x11rb::CURRENT_TIME)
        .expect("rival claim")
        .check()
        .expect("rival claim check");
    rival_conn.flush().expect("rival flush");

    // Backend starts against the pre-claimed manager: Observing role.
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe clipboard");

    // Backend must NOT have stolen the manager.
    let (watch_conn, _) = x11rb::connect(Some(display.as_str())).expect("watch connect");
    let still_rival = xproto::get_selection_owner(&watch_conn, manager_atom)
        .expect("watch query")
        .reply()
        .expect("watch reply")
        .owner;
    assert_eq!(
        still_rival, rival_win,
        "backend must not steal a live CLIPBOARD_MANAGER"
    );

    // Capture still works while observing: fake clipboard owner serves.
    let text = b"observed clipboard".to_vec();
    let (_behavior, clip_stop, _log, clip_owner) =
        start_owned_clipboard(&display, text.clone(), text.clone());
    let event = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(100))
            .ok()
            .and_then(|events| {
                events
                    .into_iter()
                    .find(|event| event.origin == CaptureOrigin::Clipboard)
            })
    });
    event.expect("observing monitor must still capture clipboard");
    stop_owner(&clip_stop, clip_owner);

    // Rival drops: the backend must claim the manager within 5 s.
    drop(rival_conn);
    let claimed = poll_until(Duration::from_secs(5), || {
        let current = xproto::get_selection_owner(&watch_conn, manager_atom)
            .ok()?
            .reply()
            .ok()?
            .owner;
        (current != 0 && current != rival_win).then_some(current)
    });
    claimed.expect("backend must claim CLIPBOARD_MANAGER after rival exit");
}

// ---------------------------------------------------------------------------
// t511: primary policy (disabled, burst coalescing, min-len drop)
// ---------------------------------------------------------------------------

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the primary policy cases share one owner and ordered lifecycle"
)]
fn t511_primary_policy() {
    let Some((_guard, xvfb)) = fixture("t511_primary_policy") else {
        return;
    };
    let display = xvfb.addr().to_string();

    let behavior = OwnerConfig {
        selection: "PRIMARY",
        text: Arc::new(Mutex::new(b"primary-one".to_vec())),
        html: Arc::new(Mutex::new(Vec::new())),
        silent: false,
        refuse_timestamp: false,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let win_slot = Arc::new(Mutex::new(None));
    let owner = spawn_owner(
        &display,
        behavior.clone(),
        Arc::clone(&stop),
        Arc::clone(&log),
        win_slot,
    );
    assert!(
        poll_until(Duration::from_secs(5), || {
            behavior.owned.load(Ordering::SeqCst).then_some(())
        })
        .is_some(),
        "primary owner never claimed PRIMARY"
    );
    let set_primary = |value: &[u8]| {
        *behavior
            .text
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = value.to_vec();
        behavior.reown.fetch_add(1, Ordering::SeqCst);
    };

    // Leg 1: capture disabled -> PRIMARY change yields no event (1.5 s).
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Primary])
        .expect("monitor subscribe primary");
    set_primary(b"primary-two");
    let leaked = poll_until(Duration::from_millis(1500), || {
        monitor
            .poll(Duration::from_millis(100))
            .ok()
            .and_then(|events| {
                events
                    .into_iter()
                    .find(|event| event.origin == CaptureOrigin::Primary)
            })
    });
    assert!(
        leaked.is_none(),
        "capture_primary=false must emit no Primary event"
    );
    drop(monitor);

    // Leg 2: debounce 500 ms -> burst of 5 rapid sets yields exactly 1.
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(true, 500))
        .expect("primary monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Primary])
        .expect("primary monitor subscribe");
    let snapshot = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(100))
            .unwrap()
            .into_iter()
            .find(|event| event.origin == CaptureOrigin::Primary)
    })
    .expect("existing PRIMARY owner must produce a subscription snapshot");
    assert!(
        snapshot.initial,
        "PRIMARY subscription snapshot must be initial"
    );
    for i in 0..5 {
        set_primary(format!("burst-value-{i:02}-padded").as_bytes());
        thread::sleep(Duration::from_millis(50));
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut primary_events = 0;
    while Instant::now() < deadline {
        let batch = monitor
            .poll(Duration::from_millis(100))
            .expect("primary poll");
        for event in batch
            .into_iter()
            .filter(|event| event.origin == CaptureOrigin::Primary)
        {
            assert!(
                !event.initial,
                "later PRIMARY owner changes must be ordinary copies"
            );
            primary_events += 1;
        }
    }
    assert_eq!(
        primary_events, 1,
        "burst of 5 rapid PRIMARY sets must coalesce to exactly 1 event"
    );

    // Leg 3: 2-byte set is below min_len -> no event (1.5 s).
    set_primary(b"ab");
    let short = poll_until(Duration::from_millis(1500), || {
        monitor
            .poll(Duration::from_millis(100))
            .ok()
            .and_then(|events| {
                events
                    .into_iter()
                    .find(|event| event.origin == CaptureOrigin::Primary)
            })
    });
    assert!(
        short.is_none(),
        "2-byte PRIMARY set must be dropped by min_len"
    );

    stop_owner(&stop, owner);
}

#[test]
fn a_short_primary_selection_replaces_the_pending_one() {
    let Some((_guard, xvfb)) = fixture("a_short_primary_selection_replaces_the_pending_one") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let behavior = OwnerConfig {
        selection: "PRIMARY",
        text: Arc::new(Mutex::new(b"already selected".to_vec())),
        html: Arc::new(Mutex::new(Vec::new())),
        silent: false,
        refuse_timestamp: false,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let owner = spawn_owner(
        &display,
        behavior.clone(),
        Arc::clone(&stop),
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(None)),
    );
    assert!(
        poll_until(Duration::from_secs(5), || {
            behavior.owned.load(Ordering::SeqCst).then_some(())
        })
        .is_some(),
        "primary owner never claimed PRIMARY"
    );
    let set_primary = |value: &[u8]| {
        *behavior
            .text
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = value.to_vec();
        behavior.reown.fetch_add(1, Ordering::SeqCst);
    };
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(true, 1000))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Primary])
        .expect("monitor subscribe primary");
    let mut next_primary = |budget: Duration| {
        poll_until(budget, || {
            monitor
                .poll(Duration::from_millis(50))
                .unwrap()
                .into_iter()
                .find(|event| event.origin == CaptureOrigin::Primary)
        })
    };
    assert!(
        next_primary(Duration::from_secs(5)).is_some(),
        "the subscription snapshot never arrived"
    );

    set_primary(b"a long selection still settling");
    thread::sleep(Duration::from_millis(200));
    set_primary(b"x");
    assert_eq!(
        next_primary(Duration::from_millis(2500)),
        None,
        "the replaced selection was still emitted"
    );

    stop_owner(&stop, owner);
}

// ---------------------------------------------------------------------------
// t506: hotkey register conflict + synthesized keypress
// ---------------------------------------------------------------------------

#[test]
fn t506_hotkey_conflict() {
    let Some((_guard, xvfb)) = fixture("t506_hotkey_conflict") else {
        return;
    };
    let chord = "ctrl+alt+F9";
    let display = xvfb.addr().to_string();

    let mut first = X11Hotkeys::connect(Some(display.as_str())).expect("hotkey A connect");
    first
        .register(HotkeyId(7), chord)
        .expect("hotkey A register");

    let mut second = X11Hotkeys::connect(Some(display.as_str())).expect("hotkey B connect");
    let conflict = second.register(HotkeyId(7), chord);
    let err = conflict.expect_err("second grab of the same chord must fail");
    let message = format!("{err:?}").to_lowercase();
    assert!(
        message.contains("already") || message.contains("grab"),
        "conflict error must say already/grab, got {err:?}"
    );
    // The first manager must still be alive after the rival failed.
    first
        .poll(Duration::from_millis(100))
        .expect("first manager must still poll after conflict");

    // Synthesized keypress leg: needs XTEST.
    if !has_xtest(&display) {
        eprintln!("SKIP-note (t506): XTEST absent, synthesized-key leg skipped");
        return;
    }
    let (conn, screen_num) = x11rb::connect(Some(display.as_str())).expect("xtest connect");
    let root = conn.setup().roots[screen_num].root;
    let ctrl = keysym_to_keycode(&conn, 0xffe3).expect("Control_L keycode");
    let alt = keysym_to_keycode(&conn, 0xffe9).expect("Alt_L keycode");
    let f9 = keysym_to_keycode(&conn, 0xffc6).expect("F9 keycode");
    for (code, down) in [
        (ctrl, true),
        (alt, true),
        (f9, true),
        (f9, false),
        (alt, false),
        (ctrl, false),
    ] {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        xtest::fake_input(&conn, kind, code, x11rb::CURRENT_TIME, root, 0, 0, 0)
            .expect("fake_input")
            .check()
            .expect("fake_input check");
    }
    conn.flush().expect("xtest flush");
    let fired = poll_until(Duration::from_secs(3), || {
        first
            .poll(Duration::from_millis(100))
            .ok()
            .and_then(|ids| ids.into_iter().find(|id| *id == HotkeyId(7)))
    });
    fired.expect("synthesized ctrl+alt+F9 must fire the registered hotkey");
}

/// Xvfb twin of the Windows `t406_refused_change_keeps_chord`: a change to a
/// chord another client holds is refused and the old grab stays; a change
/// to a free chord releases the old one (ADR-004 open item 1).
#[test]
fn t506_refused_change_keeps_chord() {
    let Some((_guard, xvfb)) = fixture("t506_refused_change_keeps_chord") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (held, rival_chord, free) = ("ctrl+alt+F9", "ctrl+alt+F10", "ctrl+alt+F11");

    let mut rival = X11Hotkeys::connect(Some(display.as_str())).expect("rival connect");
    rival
        .register(HotkeyId(1), rival_chord)
        .expect("rival holds chord B");
    let mut owner = X11Hotkeys::connect(Some(display.as_str())).expect("owner connect");
    owner
        .register(HotkeyId(1), held)
        .expect("owner holds chord A");

    owner
        .register(HotkeyId(1), rival_chord)
        .expect_err("a change to a held chord must be refused");
    let mut probe = X11Hotkeys::connect(Some(display.as_str())).expect("probe connect");
    probe
        .register(HotkeyId(2), held)
        .expect_err("chord A must stay grabbed after a refused change");

    owner
        .register(HotkeyId(1), free)
        .expect("a change to a free chord succeeds");
    probe
        .register(HotkeyId(2), held)
        .expect("chord A is released once the change lands");
    owner
        .poll(Duration::from_millis(100))
        .expect("owner still polls after the changes");
}

// ---------------------------------------------------------------------------
// t507: paste into a scratch window (transfer + restore halves)
// ---------------------------------------------------------------------------

// Preparation only: run these ignored probes solely under the separately
// reviewed isolated-Xvfb launcher. The fixture owns the display and the
// scratch window; all key and clipboard traffic stays on that display.
#[expect(
    clippy::too_many_lines,
    reason = "keep the isolated probe lifecycle together"
)]
fn permanent_hotkey_paste_probe(chord: Option<&str>, held_alt: bool) {
    let Some((_guard, xvfb)) = fixture("permanent_hotkey_paste_probe") else {
        assert!(
            std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
            "required isolated Xvfb fixture did not start"
        );
        return;
    };
    let display = xvfb.addr().to_string();
    assert!(has_xtest(&display), "probe requires XTEST");
    let (scratch_conn, scratch) = make_scratch(&display).expect("scratch");
    scratch_conn
        .change_window_attributes(
            scratch,
            &xproto::ChangeWindowAttributesAux::new()
                .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )
        .unwrap()
        .check()
        .unwrap();
    scratch_conn
        .set_input_focus(xproto::InputFocus::PARENT, scratch, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    scratch_conn.flush().unwrap();
    let mut hotkeys = chord.map(|chord| {
        let mut hotkeys = X11Hotkeys::connect(Some(&display)).expect("hotkeys");
        hotkeys.register(HotkeyId(7), chord).expect("register");
        hotkeys
    });
    let (input, screen) = x11rb::connect(Some(&display)).expect("input connection");
    let root = input.setup().roots[screen].root;
    let ctrl = keysym_to_keycode(&input, 0xffe3).unwrap();
    let alt = keysym_to_keycode(&input, 0xffe9).unwrap();
    let key = keysym_to_keycode(
        &input,
        if held_alt {
            u32::from(b'j')
        } else {
            u32::from(b'v')
        },
    )
    .unwrap();
    let inject = |code, down| {
        xtest::fake_input(
            &input,
            if down {
                xproto::KEY_PRESS_EVENT
            } else {
                xproto::KEY_RELEASE_EVENT
            },
            code,
            x11rb::CURRENT_TIME,
            root,
            0,
            0,
            0,
        )
        .unwrap()
        .check()
        .unwrap();
    };
    if let Some(hotkeys) = hotkeys.as_mut() {
        inject(ctrl, true);
        if held_alt {
            inject(alt, true);
        }
        inject(key, true);
        inject(key, false);
        input.flush().unwrap();
        let trigger = poll_until(Duration::from_secs(3), || {
            hotkeys
                .poll(Duration::from_millis(100))
                .ok()
                .and_then(|ids| ids.into_iter().find(|id| *id == HotkeyId(7)))
        });
        assert!(trigger.is_some(), "the intended trigger must fire once");
    } else {
        // The positive control uses no registered hotkey and checks both
        // sides of every common modifier before starting the paste.
        let keymap = input.query_keymap().unwrap().reply().unwrap().keys;
        for sym in [
            0xffe1, 0xffe2, 0xffe3, 0xffe4, 0xffe9, 0xffea, 0xffeb, 0xffec,
        ] {
            let code = keysym_to_keycode(&input, sym).expect("modifier keycode");
            assert_eq!(
                keymap[usize::from(code / 8)] & (1 << (code % 8)),
                0,
                "modifier {sym:#x} must be up"
            );
        }
    }
    let target = PasteTarget {
        app: AppId {
            exe: "xvfb-probe".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(scratch)),
        captured_ms: now_ms(),
    };
    if let Some(mut owner) = hotkeys.take() {
        owner.discard_pending().expect("pause owner queue");
        drop(owner);
        // Model the user releasing the trigger modifiers shortly after the
        // press. The production path waits; it never injects these key-ups.
        let release_display = display.clone();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            let (conn, screen) = x11rb::connect(Some(&release_display)).unwrap();
            let root = conn.setup().roots[screen].root;
            for code in if held_alt {
                vec![ctrl, alt]
            } else {
                vec![ctrl]
            } {
                xtest::fake_input(
                    &conn,
                    xproto::KEY_RELEASE_EVENT,
                    code,
                    x11rb::CURRENT_TIME,
                    root,
                    0,
                    0,
                    0,
                )
                .unwrap()
                .check()
                .unwrap();
            }
            conn.flush().unwrap();
        });
        clipmonger_backend_x11::paste::wait_modifiers_released(
            Some(&display),
            Duration::from_millis(750),
        )
        .expect("user releases modifiers");
        release.join().unwrap();
    }
    let paste_display = display.clone();
    let paster = thread::spawn(move || {
        X11Paste::connect(Some(&paste_display))
            .unwrap()
            .paste_payloads(
                &target,
                &ClipRef(uuid::Uuid::now_v7()),
                &[("text/plain;charset=utf-8".into(), b"probe-payload".to_vec())],
            )
    });
    let v = keysym_to_keycode(&scratch_conn, u32::from(b'v')).unwrap();
    let transfer = X11Transfer::connect(Some(&display)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut finished_at = None;
    let mut target_pastes = 0;
    let mut payload_seen = false;
    let mut events_seen = 0;
    let mut v_events = 0;
    while Instant::now() < deadline {
        if paster.is_finished() && finished_at.is_none() {
            finished_at = Some(Instant::now());
        }
        if finished_at.is_some_and(|at| at.elapsed() >= Duration::from_millis(300)) {
            break;
        }
        let event = scratch_conn.poll_for_event().unwrap();
        if let Some(Event::KeyPress(event) | Event::KeyRelease(event)) = event {
            events_seen += 1;
            assert!(events_seen <= 128, "bounded event diagnostic overflow");
            let syms = scratch_conn
                .get_keyboard_mapping(event.detail, 1)
                .unwrap()
                .reply()
                .unwrap()
                .keysyms;
            let state = u16::from(event.state);
            let is_press = event.response_type & 0x7f == xproto::KEY_PRESS_EVENT;
            let is_v = event.detail == v
                || syms.contains(&u32::from(b'v'))
                || syms.contains(&u32::from(b'V'));
            if is_v {
                v_events += 1;
            }
            eprintln!("probe-key: press={is_press} keycode={} keysyms={syms:?} state={state:#06x} v={is_v}", event.detail);
            if is_press && is_v && state & 0x04 != 0 && state & 0x08 == 0 {
                target_pastes += 1;
                if !paster.is_finished() {
                    assert_eq!(
                        transfer.read("text/plain;charset=utf-8", 1024).unwrap(),
                        b"probe-payload"
                    );
                    payload_seen = true;
                }
            }
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(
        paster.is_finished(),
        "paste must complete within the owned probe deadline"
    );
    paster.join().unwrap().unwrap();
    let follow_on = if let Some(chord) = chord {
        let mut replacement = X11Hotkeys::connect(Some(&display)).unwrap();
        replacement.discard_pending().unwrap();
        replacement.register(HotkeyId(7), chord).unwrap();
        replacement.poll(Duration::from_millis(500)).unwrap()
    } else {
        Vec::new()
    };
    eprintln!("probe-summary: key_events={events_seen} v_events={v_events} qualifying_presses={target_pastes} payload_seen={payload_seen} follow_on={}", follow_on.len());
    assert_eq!(
        target_pastes, 1,
        "one unmodified Ctrl+V must reach the target with the payload"
    );
    assert!(
        payload_seen,
        "the target must observe the known payload during the paste"
    );
    assert!(
        follow_on.is_empty(),
        "synthetic paste must not generate a follow-on hotkey"
    );
}

#[test]
#[ignore = "isolated Xvfb probe requires separate safety review"]
fn t508_permanent_ctrl_v_feedback_probe() {
    permanent_hotkey_paste_probe(Some("ctrl+v"), false);
}

#[test]
#[ignore = "isolated Xvfb probe requires separate safety review"]
fn t509_permanent_held_alt_paste_probe() {
    permanent_hotkey_paste_probe(Some("ctrl+alt+j"), true);
}

#[test]
#[ignore = "isolated Xvfb probe requires separate safety review"]
fn t510_plain_paste_positive_control() {
    permanent_hotkey_paste_probe(None, false);
}

#[test]
#[ignore = "isolated Xvfb probe requires separate safety review"]
fn t511_held_modifier_cancels_before_clipboard_change() {
    let Some((_guard, xvfb)) = fixture("held_modifier_cancels") else {
        assert!(
            std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
            "required isolated Xvfb fixture did not start"
        );
        return;
    };
    let display = xvfb.addr();
    assert!(has_xtest(display), "probe requires XTEST");
    let transfer = X11Transfer::connect(Some(display)).unwrap();
    transfer
        .write(&[(
            "text/plain;charset=utf-8".into(),
            b"original-probe".to_vec(),
        )])
        .unwrap();
    let (input, screen) = x11rb::connect(Some(display)).unwrap();
    let root = input.setup().roots[screen].root;
    let alt = keysym_to_keycode(&input, 0xffe9).unwrap();
    xtest::fake_input(
        &input,
        xproto::KEY_PRESS_EVENT,
        alt,
        x11rb::CURRENT_TIME,
        root,
        0,
        0,
        0,
    )
    .unwrap()
    .check()
    .unwrap();
    input.flush().unwrap();
    let result = clipmonger_backend_x11::paste::wait_modifiers_released(
        Some(display),
        Duration::from_millis(250),
    );
    xtest::fake_input(
        &input,
        xproto::KEY_RELEASE_EVENT,
        alt,
        x11rb::CURRENT_TIME,
        root,
        0,
        0,
        0,
    )
    .unwrap()
    .check()
    .unwrap();
    input.flush().unwrap();
    assert!(
        matches!(
            &result,
            Err(clipmonger_platform::types::Error::Denied(message))
                if message == "modifiers remained held"
        ),
        "expected held-modifier deadline rejection, got {result:?}"
    );
    assert_eq!(
        transfer.read("text/plain;charset=utf-8", 1024).unwrap(),
        b"original-probe"
    );
}

#[test]
#[ignore = "isolated Xvfb restart probe requires separate safety review"]
fn t512_serving_health_restart_and_worker_cleanup() {
    let Some((_guard, mut xvfb)) = fixture("serving_health_restart") else {
        assert!(
            std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
            "required isolated Xvfb fixture did not start"
        );
        return;
    };
    let display = xvfb.addr().to_string();
    let baseline = std::fs::read_dir("/proc/self/task").unwrap().count();
    for generation in 0..3 {
        let mut owner = X11Transfer::connect(Some(&display)).expect("owned transfer");
        let payload = format!("probe-generation-{generation}").into_bytes();
        owner
            .write(&[("text/plain;charset=utf-8".into(), payload.clone())])
            .unwrap();
        assert!(owner.serving_health().unwrap());
        assert!(
            owner.close_dead_serving().is_err(),
            "a healthy selection owner cannot be discarded"
        );
        assert_eq!(
            owner.read("text/plain;charset=utf-8", 1024).unwrap(),
            payload,
            "healthy owner must still serve the selection"
        );
        xvfb.stop_gracefully().expect("stop and reap owned Xvfb");
        let dead = poll_until(Duration::from_secs(5), || {
            matches!(owner.serving_health(), Ok(false)).then_some(())
        });
        assert!(
            dead.is_some(),
            "the retained serving connection must report confirmed death"
        );
        owner
            .close_dead_serving()
            .expect("join confirmed-dead worker");
        drop(owner);
        assert!(
            std::fs::read_dir("/proc/self/task").unwrap().count() <= baseline,
            "dead worker must not be parked"
        );
        if generation < 2 {
            let socket = format!("/tmp/.X11-unix/X{}", xvfb.display_no);
            assert!(
                poll_until(Duration::from_secs(5), || (!Path::new(&socket).exists())
                    .then_some(()))
                .is_some(),
                "old socket must disappear"
            );
            let lock = format!("/tmp/.X{}-lock", xvfb.display_no);
            assert!(
                poll_until(Duration::from_secs(5), || (!Path::new(&lock).exists())
                    .then_some(()))
                .is_some(),
                "old X lock must disappear"
            );
            drop(xvfb);
            xvfb = Xvfb::start().expect("restart owned Xvfb");
            assert_eq!(
                xvfb.addr(),
                display,
                "restart must use the same isolated display"
            );
        }
    }
}

#[test]
fn t507_paste_into_scratch() {
    let Some((_guard, xvfb)) = fixture("t507_paste_into_scratch") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (_scratch_conn, scratch) = make_scratch(&display).expect("scratch window");

    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    let original = b"restore-me original".to_vec();
    transfer
        .write(&[("text/plain;charset=utf-8".to_string(), original.clone())])
        .expect("seed clipboard with original");

    let paste = X11Paste::connect(Some(display.as_str())).expect("paste connect");
    assert_eq!(
        paste.strategy(),
        PasteStrategy::ClipboardRestore,
        "X11 paste strategy must be ClipboardRestore"
    );
    let target = PasteTarget {
        app: AppId {
            exe: "xvfb-harness".to_string(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(scratch)),
        captured_ms: now_ms(),
    };
    let clip = ClipRef(uuid::Uuid::now_v7());
    let payloads = vec![(
        "text/plain;charset=utf-8".to_string(),
        b"pasted-clip".to_vec(),
    )];

    // Transfer half: observe the clip bytes on the clipboard while the
    // paste is in flight (reader thread; the windows-pattern restore
    // happens synchronously inside `paste_payloads`, so a post-return
    // read would only ever see the restored original).
    let seen = Arc::new(AtomicBool::new(false));
    let paste_done = Arc::new(AtomicBool::new(false));
    let reader_seen = Arc::clone(&seen);
    let reader_display = display.clone();
    let reader_payload = payloads[0].1.clone();
    let reader_done = Arc::clone(&paste_done);
    let reader = thread::spawn(move || {
        let transfer = X11Transfer::connect(Some(reader_display.as_str())).ok()?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Ok(bytes) = transfer.read("text/plain;charset=utf-8", 64 << 20) {
                if bytes == reader_payload {
                    reader_seen.store(true, Ordering::SeqCst);
                    return Some(());
                }
            }
            if reader_done.load(Ordering::SeqCst) {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    });
    let paste_display = display.clone();
    let paste_flag = Arc::clone(&paste_done);
    let paster = thread::spawn(move || {
        let paste = X11Paste::connect(Some(paste_display.as_str())).ok()?;
        let result = paste.paste_payloads(&target, &clip, &payloads);
        paste_flag.store(true, Ordering::SeqCst);
        Some(result)
    });
    let outcome = poll_until(Duration::from_secs(30), || {
        if paster.is_finished() {
            Some(())
        } else {
            None
        }
    });
    assert!(outcome.is_some(), "paste_payloads must return within 30 s");
    // Join the observer (bounded: it exits on its own deadline regardless).
    let _ = reader.join();
    let paste_result = paster.join().expect("paster join").expect("paster connect");
    paste_result.expect("paste_payloads must succeed against a live target");
    assert!(
        seen.load(Ordering::SeqCst),
        "transfer half: clip bytes must appear on the clipboard during paste"
    );

    // Restore half: once the paste settles, the original must be back.
    let restored = poll_until(Duration::from_secs(15), || {
        transfer
            .read("text/plain;charset=utf-8", 64 << 20)
            .ok()
            .and_then(|bytes| (bytes == original).then_some(()))
    });
    assert!(
        restored.is_some(),
        "restore half: clipboard must hold the original after the dwell when unchanged"
    );

    // Full keystroke leg needs a window manager for focus; bare Xvfb has
    // none, so record that honestly instead of asserting synthetic input.
    eprintln!(
        "SKIP-note (t507): no window manager under bare Xvfb; synthetic-keystroke leg not asserted"
    );
}

/// `popup.restore_clipboard = false`: the paste leaves the clip on the
/// clipboard (no save, no restore), while the engine stays alive to serve it
/// like the daemon's cached engine.
#[test]
fn t507_paste_without_restore_keeps_the_clip() {
    let Some((_guard, xvfb)) = fixture("t507_paste_without_restore_keeps_the_clip") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (_scratch_conn, scratch) = make_scratch(&display).expect("scratch window");
    let transfer = X11Transfer::connect(Some(display.as_str())).expect("transfer connect");
    transfer
        .write(&[(
            "text/plain;charset=utf-8".to_string(),
            b"previous clipboard".to_vec(),
        )])
        .expect("seed clipboard");
    let paste = X11Paste::connect(Some(display.as_str())).expect("paste connect");
    let target = PasteTarget {
        app: AppId {
            exe: "xvfb-harness".to_string(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(scratch)),
        captured_ms: now_ms(),
    };
    let payloads = vec![(
        "text/plain;charset=utf-8".to_string(),
        b"kept-clip".to_vec(),
    )];
    paste
        .paste_payloads_restoring(
            &target,
            &ClipRef(uuid::Uuid::now_v7()),
            &payloads,
            false,
            &mut |_, _, write| write(),
        )
        .expect("paste without restore");
    // Well past the restore dwell, the clip is still what the clipboard holds.
    thread::sleep(Duration::from_millis(1500));
    let reader = X11Transfer::connect(Some(display.as_str())).expect("reader connect");
    assert_eq!(
        reader
            .read("text/plain;charset=utf-8", 64 << 20)
            .expect("clipboard read"),
        b"kept-clip".to_vec(),
        "no restore: the pasted clip stays on the clipboard"
    );
    drop(paste);
}

// ---------------------------------------------------------------------------
// t503: session autostart via desktop entry (no X needed, still serial)
// ---------------------------------------------------------------------------

#[test]
fn t503_session_autostart() {
    let Some((_guard, _xvfb)) = fixture("t503_session_autostart") else {
        return;
    };
    let root = std::env::temp_dir().join(format!(
        "clipmonger-x11-autostart-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let exe = PathBuf::from("/usr/bin/clipmonger-daemon");

    let mut autostart = X11Autostart::new(exe.clone(), root.clone(), false);
    autostart.enable().expect("autostart enable");
    assert!(
        autostart.is_enabled().expect("is_enabled"),
        "enabled must read back true"
    );
    let desktop = root
        .join("autostart")
        .join(clipmonger_backend_x11::autostart::AUTOSTART_FILE);
    assert!(desktop.is_file(), "enable must write {}", desktop.display());
    let body = std::fs::read_to_string(&desktop).expect("read desktop entry");
    assert!(
        body.contains("/usr/bin/clipmonger-daemon"),
        "Exec must name the daemon"
    );

    autostart.disable().expect("autostart disable");
    assert!(
        !autostart.is_enabled().expect("is_enabled after disable"),
        "disable must read back false"
    );

    // Portable mode is a no-op: nothing written, enabled stays false.
    let portable_root = root.join("portable-home");
    let mut portable = X11Autostart::new(exe, portable_root.clone(), true);
    portable.enable().expect("portable enable must still Ok");
    assert!(
        !portable.is_enabled().expect("portable is_enabled"),
        "portable mode must remain disabled (no-op)"
    );
    assert!(
        !portable_root
            .join("autostart")
            .join(clipmonger_backend_x11::autostart::AUTOSTART_FILE)
            .exists(),
        "portable mode must not write a desktop entry"
    );

    std::fs::remove_dir_all(&root).ok();
}

fn primary_text(display: &str) -> Vec<u8> {
    let (conn, win) = make_scratch(display).unwrap();
    let atoms = Atoms::intern(&conn).unwrap();
    conn.convert_selection(
        win,
        atoms.primary,
        atoms.utf8,
        atoms.utf8,
        x11rb::CURRENT_TIME,
    )
    .unwrap()
    .check()
    .unwrap();
    conn.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(Event::SelectionNotify(event)) = conn.poll_for_event().unwrap() {
            assert_ne!(event.property, 0, "PRIMARY must serve UTF8_STRING");
            return conn
                .get_property(
                    false,
                    win,
                    event.property,
                    xproto::AtomEnum::ANY,
                    0,
                    u32::MAX,
                )
                .unwrap()
                .reply()
                .unwrap()
                .value;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("PRIMARY read timed out");
}

#[test]
fn shift_insert_serves_primary_then_restores_it() {
    primary_paste_probe(clipmonger_platform::paste_policy::PasteMethod::ShiftInsert);
}

#[test]
fn ctrl_v_never_touches_primary() {
    primary_paste_probe(clipmonger_platform::paste_policy::PasteMethod::CtrlV);
}

fn primary_paste_probe(method: clipmonger_platform::paste_policy::PasteMethod) {
    let Some((_guard, xvfb)) = fixture("primary_paste_probe") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (conn, scratch) = make_scratch(&display).unwrap();
    let atoms = Atoms::intern(&conn).unwrap();
    let behavior = OwnerConfig {
        selection: "PRIMARY",
        text: Arc::new(Mutex::new(b"previous selection".to_vec())),
        html: Arc::new(Mutex::new(Vec::new())),
        silent: false,
        refuse_timestamp: false,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let owner = spawn_owner(
        &display,
        behavior.clone(),
        stop.clone(),
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(None)),
    );
    assert!(poll_until(Duration::from_secs(3), || behavior
        .owned
        .load(Ordering::SeqCst)
        .then_some(()))
    .is_some());
    let original_owner = conn
        .get_selection_owner(atoms.primary)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    let target = PasteTarget {
        app: AppId {
            exe: "xterm".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(scratch)),
        captured_ms: now_ms(),
    };
    let paste_display = display.clone();
    let paste = thread::spawn(move || {
        let mut engine = X11Paste::connect(Some(&paste_display)).unwrap();
        engine.set_method(method);
        engine.paste_payloads(
            &target,
            &ClipRef(uuid::Uuid::now_v7()),
            &[("text/plain;charset=utf-8".into(), b"picked clip".to_vec())],
        )
    });
    thread::sleep(Duration::from_millis(600));
    let during = primary_text(&display);
    let during_owner = conn
        .get_selection_owner(atoms.primary)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    paste.join().unwrap().unwrap();
    let after = primary_text(&display);
    let after_owner = conn
        .get_selection_owner(atoms.primary)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    stop_owner(&stop, owner);
    assert_eq!(after, b"previous selection");
    if method == clipmonger_platform::paste_policy::PasteMethod::ShiftInsert {
        assert_eq!(during, b"picked clip", "Shift+Insert reads PRIMARY");
        assert_ne!(during_owner, original_owner);
    } else {
        assert_eq!(during, b"previous selection");
        assert_eq!(during_owner, original_owner);
        assert_eq!(after_owner, original_owner);
    }
}

#[test]
fn primary_guard_keeps_user_selection_and_releases_when_previously_empty() {
    use clipmonger_platform::paste_policy::PasteMethod;
    let Some((_guard, xvfb)) = fixture("primary_guard") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (conn, scratch) = make_scratch(&display).unwrap();
    let atoms = Atoms::intern(&conn).unwrap();
    let target = PasteTarget {
        app: AppId {
            exe: "xterm".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(scratch)),
        captured_ms: now_ms(),
    };
    let mut engine = X11Paste::connect(Some(&display)).unwrap();
    engine.set_method(PasteMethod::ShiftInsert);
    let payloads = [("text/plain;charset=utf-8".into(), b"picked clip".to_vec())];
    engine
        .paste_payloads(&target, &ClipRef(uuid::Uuid::now_v7()), &payloads)
        .unwrap();
    assert_eq!(
        conn.get_selection_owner(atoms.primary)
            .unwrap()
            .reply()
            .unwrap()
            .owner,
        0,
        "no previous PRIMARY owner: release after paste"
    );
    let user = X11Transfer::connect_primary(Some(&display)).unwrap();
    engine.set_method(PasteMethod::ShiftInsert);
    engine
        .paste_payloads_restoring(
            &target,
            &ClipRef(uuid::Uuid::now_v7()),
            &payloads,
            true,
            &mut |primary, payload, action| {
                action()?;
                if primary && payload == payloads {
                    user.write(&payloads)?;
                }
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        primary_text(&display),
        b"picked clip",
        "an identical new user selection wins"
    );
    engine.set_method(PasteMethod::ShiftInsert);
    engine
        .paste_payloads_restoring(
            &target,
            &ClipRef(uuid::Uuid::now_v7()),
            &payloads,
            false,
            &mut |_, _, action| action(),
        )
        .unwrap();
    assert_eq!(
        primary_text(&display),
        b"picked clip",
        "restore disabled retains PRIMARY"
    );
}

#[test]
fn primary_write_failure_uses_terminal_clipboard_shortcut_and_restores_clipboard() {
    let Some((_guard, xvfb)) = fixture("primary_write_failure") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (conn, scratch) = make_scratch(&display).unwrap();
    conn.change_window_attributes(
        scratch,
        &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::KEY_PRESS),
    )
    .unwrap()
    .check()
    .unwrap();
    let primary = X11Transfer::connect_primary(Some(&display)).unwrap();
    primary
        .write(&[(
            "text/plain;charset=utf-8".into(),
            b"original selection".to_vec(),
        )])
        .unwrap();
    let clipboard = X11Transfer::connect(Some(&display)).unwrap();
    clipboard
        .write(&[(
            "text/plain;charset=utf-8".into(),
            b"original clipboard".to_vec(),
        )])
        .unwrap();
    let target = PasteTarget {
        app: AppId {
            // xterm has no Ctrl+Shift+V binding and is not in the terminal list.
            exe: "kitty".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(scratch)),
        captured_ms: now_ms(),
    };
    let mut engine = X11Paste::connect(Some(&display)).unwrap();
    engine.set_method(clipmonger_platform::paste_policy::PasteMethod::ShiftInsert);
    let result = engine.paste_payloads_restoring(
        &target,
        &ClipRef(uuid::Uuid::now_v7()),
        &[("text/plain;charset=utf-8".into(), b"picked clip".to_vec())],
        true,
        &mut |primary, _, action| {
            if primary {
                Err(clipmonger_platform::types::Error::Io(
                    "primary write refused".into(),
                ))
            } else {
                action()
            }
        },
    );
    result.unwrap();
    let v = keysym_to_keycode(&conn, u32::from(b'v')).unwrap();
    let mut pressed = Vec::new();
    let key = poll_until(Duration::from_secs(2), || {
        match conn.poll_for_event().unwrap() {
            Some(Event::KeyPress(event)) => {
                pressed.push(event.detail);
                (event.detail == v).then_some(event)
            }
            _ => None,
        }
    })
    .expect("the terminal clipboard shortcut");
    // A round trip first, so that any later key press has arrived.
    conn.get_input_focus().unwrap().reply().unwrap();
    while let Some(event) = conn.poll_for_event().unwrap() {
        if let Event::KeyPress(event) = event {
            pressed.push(event.detail);
        }
    }
    let insert = keysym_to_keycode(&conn, 0xff63).unwrap();
    assert!(!pressed.contains(&insert), "no Insert key: {pressed:?}");
    let modifiers = u16::from(xproto::KeyButMask::CONTROL | xproto::KeyButMask::SHIFT);
    assert_eq!(u16::from(key.state) & modifiers, modifiers);
    assert_eq!(
        clipboard.read("text/plain;charset=utf-8", 1024).unwrap(),
        b"original clipboard"
    );
    assert_eq!(primary_text(&display), b"original selection");
}

#[test]
fn primary_transfer_uses_existing_incr_server_and_capture_selection_reads() {
    let Some((_guard, xvfb)) = fixture("primary_incr") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let primary = X11Transfer::connect_primary(Some(&display)).unwrap();
    let bytes = vec![b'x'; 20 << 20];
    primary
        .write(&[("text/plain;charset=utf-8".into(), bytes.clone())])
        .unwrap();
    let clipboard = X11Transfer::connect(Some(&display)).unwrap();
    clipboard
        .write(&[(
            "text/plain;charset=utf-8".into(),
            b"different clipboard".to_vec(),
        )])
        .unwrap();
    let indicator = clipboard.unchanged_indicator();
    assert_eq!(
        clipboard
            .read_capture(CaptureOrigin::Primary, "text/plain;charset=utf-8", 32 << 20)
            .unwrap(),
        bytes
    );
    assert_eq!(
        clipboard.unchanged_indicator(),
        indicator,
        "PRIMARY reads leave the CLIPBOARD indicator intact"
    );
    assert_eq!(
        clipboard.read("text/plain;charset=utf-8", 1024).unwrap(),
        b"different clipboard"
    );
}

#[test]
fn engine_creates_only_the_clipboard_owner_until_shift_insert() {
    let Some((_guard, xvfb)) = fixture("lazy_primary") else {
        return;
    };
    let (conn, _) = make_scratch(xvfb.addr()).unwrap();
    let root = conn.setup().roots[0].root;
    let before = conn
        .query_tree(root)
        .unwrap()
        .reply()
        .unwrap()
        .children
        .len();
    let _engine = X11Paste::connect(Some(xvfb.addr())).unwrap();
    let after = conn
        .query_tree(root)
        .unwrap()
        .reply()
        .unwrap()
        .children
        .len();
    assert_eq!(after - before, 1, "PRIMARY connection must be lazy");
}

#[test]
fn either_dead_selection_allows_engine_replacement() {
    let Some((_guard, xvfb)) = fixture("partial_owner_death") else {
        return;
    };
    let (conn, scratch) = make_scratch(xvfb.addr()).unwrap();
    let atoms = Atoms::intern(&conn).unwrap();
    let target = PasteTarget {
        app: AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(scratch)),
        captured_ms: now_ms(),
    };
    for selection in [atoms.primary, atoms.clipboard] {
        let mut engine = X11Paste::connect(Some(xvfb.addr())).unwrap();
        engine.set_method(clipmonger_platform::paste_policy::PasteMethod::ShiftInsert);
        engine
            .paste_payloads_restoring(
                &target,
                &ClipRef(uuid::Uuid::now_v7()),
                &[("text/plain;charset=utf-8".into(), b"picked".to_vec())],
                false,
                &mut |_, _, action| action(),
            )
            .unwrap();
        let owner = conn
            .get_selection_owner(selection)
            .unwrap()
            .reply()
            .unwrap()
            .owner;
        assert_ne!(owner, 0);
        conn.kill_client(owner).unwrap().check().unwrap();
        assert!(poll_until(Duration::from_secs(3), || matches!(
            engine.serving_health(),
            Ok(false)
        )
        .then_some(()))
        .is_some());
        engine
            .close_dead_serving()
            .expect("one dead serving side is enough to replace the engine");
    }
}

#[test]
fn method_override_is_consumed_even_when_the_paste_returns_early() {
    let Some((_guard, xvfb)) = fixture("one_paste_method") else {
        return;
    };
    let mut engine = X11Paste::connect(Some(xvfb.addr())).unwrap();
    let target = PasteTarget {
        app: AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(0),
        captured_ms: now_ms(),
    };
    let clip = ClipRef(uuid::Uuid::now_v7());
    let payloads = [("text/plain;charset=utf-8".into(), b"picked".to_vec())];
    engine.set_method(clipmonger_platform::paste_policy::PasteMethod::None);
    engine.paste_payloads(&target, &clip, &payloads).unwrap();
    assert!(
        engine.paste_payloads(&target, &clip, &payloads).is_err(),
        "next paste must revalidate its target using default delivery"
    );
    engine.set_method(clipmonger_platform::paste_policy::PasteMethod::None);
    engine
        .copy_payloads(&payloads, &mut |_, _, action| action())
        .unwrap();
    assert!(
        engine.paste_payloads(&target, &clip, &payloads).is_err(),
        "clipboard-only copies also consume the override"
    );
}

#[test]
fn office_split_selection_indicator_never_requests_timestamp() {
    let Some((_guard, xvfb)) = fixture("office_split_selection_indicator_never_requests_timestamp")
    else {
        return;
    };
    let display = xvfb.addr();
    let transfer =
        X11Transfer::connect_with_capture_policy(Some(display), Arc::new(|| true)).unwrap();
    let behavior = OwnerConfig {
        selection: "CLIPBOARD",
        text: Arc::new(Mutex::new(b"slide".to_vec())),
        html: Arc::new(Mutex::new(b"<b>slide</b>".to_vec())),
        silent: false,
        refuse_timestamp: true,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let owner = spawn_owner(
        display,
        behavior.clone(),
        stop.clone(),
        log.clone(),
        Arc::new(Mutex::new(None)),
    );
    assert!(poll_until(Duration::from_secs(5), || behavior
        .owned
        .load(Ordering::SeqCst)
        .then_some(()))
    .is_some());
    let before = transfer.capture_indicator(CaptureOrigin::Clipboard);
    assert!(
        before.is_some(),
        "owner without TIMESTAMP must have a selection indicator"
    );
    assert_eq!(
        transfer.read("text/plain;charset=utf-8", 1024).unwrap(),
        b"slide"
    );
    assert_eq!(transfer.capture_indicator(CaptureOrigin::Clipboard), before);
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|(_, entry)| matches!(entry, OwnerNote::Served { target } if target == "TIMESTAMP")));
    behavior.reown.fetch_add(1, Ordering::SeqCst);
    assert!(poll_until(Duration::from_secs(5), || (transfer
        .capture_indicator(CaptureOrigin::Clipboard)
        != before)
        .then_some(()))
    .is_some());
    stop_owner(&stop, owner);
}

#[test]
#[allow(unsafe_code)]
fn office_split_stalled_server_bounds_watch_snapshot() {
    let Some((_guard, xvfb)) = fixture("office_split_stalled_server_bounds_watch_snapshot") else {
        return;
    };
    let owner = X11Transfer::connect(Some(xvfb.addr())).unwrap();
    owner
        .write(&[("text/plain".into(), b"slide".to_vec())])
        .unwrap();
    let transfer =
        X11Transfer::connect_with_capture_policy(Some(xvfb.addr()), Arc::new(|| true)).unwrap();
    // Establish the connection before freezing only this fixture's unreaped child.
    let _ = transfer.capture_indicator(CaptureOrigin::Clipboard);
    let pid = i32::try_from(xvfb.child.id()).unwrap();
    // Safety: the fixture owns this positive PID and keeps Child unreaped until join.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    let (indicator, elapsed) = thread::scope(|scope| {
        scope.spawn(move || {
            thread::sleep(Duration::from_secs(7));
            // Safety: the scope joins before the owning fixture can reap this child.
            unsafe { libc::kill(pid, libc::SIGCONT) };
        });
        let started = Instant::now();
        loop {
            let attempt = Instant::now();
            let indicator = transfer.capture_indicator(CaptureOrigin::Clipboard);
            if attempt.elapsed() > Duration::from_millis(100) {
                break (indicator, started.elapsed());
            }
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "watch query was never attempted"
            );
            thread::sleep(Duration::from_millis(1));
        }
    });
    assert_eq!(indicator, None);
    assert!(
        elapsed < Duration::from_secs(6),
        "unbounded watch: {elapsed:?}"
    );
    assert!(
        poll_until(Duration::from_secs(5), || transfer
            .capture_indicator(CaptureOrigin::Clipboard))
        .is_some(),
        "watch did not recover after the server resumed"
    );
}

#[test]
fn release_gives_up_on_a_server_that_stops_answering() {
    let Some((_guard, xvfb)) = fixture("release_gives_up_on_a_server_that_stops_answering") else {
        return;
    };
    let transfer = X11Transfer::connect(Some(xvfb.addr())).unwrap();
    transfer
        .write(&[("text/plain".into(), b"ours".to_vec())])
        .unwrap();
    let (grabber, _) = x11rb::connect(Some(xvfb.addr())).unwrap();
    xproto::grab_server(&grabber).unwrap().check().unwrap();
    let (send, result) = mpsc::channel();
    let releasing = thread::spawn(move || {
        let _ = send.send(transfer.release().is_ok());
    });
    let outcome = result.recv_timeout(Duration::from_secs(8));
    xproto::ungrab_server(&grabber).unwrap();
    grabber.flush().unwrap();
    releasing.join().unwrap();
    assert!(outcome.is_ok(), "release waited for the grabbed server");
}

#[test]
fn write_gives_up_on_a_server_that_stops_answering() {
    let Some((_guard, xvfb)) = fixture("write_gives_up_on_a_server_that_stops_answering") else {
        return;
    };
    let transfer = X11Transfer::connect(Some(xvfb.addr())).unwrap();
    let (grabber, _) = x11rb::connect(Some(xvfb.addr())).unwrap();
    xproto::grab_server(&grabber).unwrap().check().unwrap();
    let (send, result) = mpsc::channel();
    let writing = thread::spawn(move || {
        let outcome = transfer.write(&[("text/plain".into(), b"ours".to_vec())]);
        let _ = send.send((outcome.is_err(), transfer.unchanged_indicator()));
    });
    let outcome = result.recv_timeout(Duration::from_secs(8));
    xproto::ungrab_server(&grabber).unwrap();
    grabber.flush().unwrap();
    writing.join().unwrap();
    assert_eq!(outcome, Ok((true, None)), "the claim was not given up on");
}

/// Forward a client of TCP display `number` to `display` until it selects
/// `XFixes` input, then stop forwarding and keep both ends open.
fn proxy_that_stops_at_select_input(display: &Xvfb) -> u16 {
    use std::io::{Read as _, Write as _};
    let (conn, _) = x11rb::connect(Some(display.addr())).unwrap();
    let xfixes = xproto::query_extension(&conn, b"XFIXES")
        .unwrap()
        .reply()
        .unwrap()
        .major_opcode;
    let server_path = format!("/tmp/.X11-unix/X{}", display.display_no);
    let (listener, number) = (100..200u16)
        .find_map(|number| {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 6000 + number)).ok()?;
            Some((listener, number))
        })
        .expect("a free TCP display port");
    thread::spawn(move || {
        let (client, _) = listener.accept().unwrap();
        let server = std::os::unix::net::UnixStream::connect(server_path).unwrap();
        let (mut from_server, mut to_client) =
            (server.try_clone().unwrap(), client.try_clone().unwrap());
        thread::spawn(move || std::io::copy(&mut from_server, &mut to_client));
        let (mut client, mut server) = (client, server);
        let forward = |from: &mut std::net::TcpStream, length: usize, start: &[u8]| {
            let mut bytes = start.to_vec();
            bytes.resize(length, 0);
            from.read_exact(&mut bytes[start.len()..]).ok()?;
            Some(bytes)
        };
        let mut head = [0; 12];
        client.read_exact(&mut head).unwrap();
        let auth = |at: usize| usize::from(u16::from_ne_bytes([head[at], head[at + 1]]));
        let length = 12 + auth(6).next_multiple_of(4) + auth(8).next_multiple_of(4);
        server
            .write_all(&forward(&mut client, length, &head).unwrap())
            .unwrap();
        loop {
            let mut head = [0; 4];
            if client.read_exact(&mut head).is_err() {
                return;
            }
            if head[0] == xfixes && head[1] == 2 {
                break;
            }
            let length = usize::from(u16::from_ne_bytes([head[2], head[3]])) * 4;
            let Some(request) = forward(&mut client, length, &head) else {
                return;
            };
            if server.write_all(&request).is_err() {
                return;
            }
        }
        let _ = std::io::copy(&mut client, &mut std::io::sink());
        drop(server);
    });
    number
}

#[test]
fn monitor_setup_gives_up_on_a_server_that_stops_answering() {
    let Some((_guard, xvfb)) = fixture("monitor_setup_gives_up_on_a_server_that_stops_answering")
    else {
        return;
    };
    let number = proxy_that_stops_at_select_input(&xvfb);
    let display = format!("127.0.0.1:{number}");
    let mut monitor = X11Monitor::connect(Some(&display), default_opts(false, 0)).unwrap();
    let gave_up = poll_until(Duration::from_secs(9), || {
        monitor
            .poll(Duration::from_millis(20))
            .is_err()
            .then_some(())
    });
    if gave_up.is_none() {
        // The drop would wait for the stuck worker.
        std::mem::forget(monitor);
    }
    assert!(gave_up.is_some(), "the monitor waited for a silent server");
}

#[test]
#[allow(clippy::too_many_lines)]
fn office_split_monitor_event_and_transfer_guard_agree() {
    let Some((_guard, xvfb)) = fixture("office_split_monitor_event_and_transfer_guard_agree")
    else {
        return;
    };
    let display = xvfb.addr();
    let transfer =
        X11Transfer::connect_with_capture_policy(Some(display), Arc::new(|| true)).unwrap();
    let behavior = OwnerConfig {
        selection: "CLIPBOARD",
        text: Arc::new(Mutex::new(b"slide".to_vec())),
        html: Arc::new(Mutex::new(b"<b>slide</b>".to_vec())),
        silent: false,
        refuse_timestamp: true,
        incr_threshold: 0,
        truncate_incr: false,
        reown: Arc::new(AtomicUsize::new(0)),
        owned: Arc::new(AtomicBool::new(false)),
        targets_gate: None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let log: OwnerLog = Arc::new(Mutex::new(Vec::new()));
    let win_slot = Arc::new(Mutex::new(None));
    let owner = spawn_owner(
        display,
        behavior.clone(),
        stop.clone(),
        log.clone(),
        win_slot.clone(),
    );
    let win = poll_until(Duration::from_secs(5), || *win_slot.lock().unwrap())
        .expect("owner claimed clipboard");
    let mut monitor = X11Monitor::connect(Some(display), default_opts(false, 0)).unwrap();
    monitor.subscribe(&[SubscribeKind::Clipboard]).unwrap();
    let initial = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(20))
            .unwrap()
            .into_iter()
            .next()
    })
    .expect("monitor start snapshot");
    assert!(initial.initial);
    // The start snapshot follows XFixes subscription in the worker.
    behavior.reown.fetch_add(1, Ordering::SeqCst);
    let event = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(20))
            .unwrap()
            .into_iter()
            .find(|event| event.selection_indicator.is_some())
    })
    .expect("monitor event with selection token");
    assert!(!event.initial);
    assert!(event.selection_indicator.is_some());
    let before = transfer
        .capture_event_indicator(&event)
        .expect("production guard accepts monitor token");
    let mut wrong = event.clone();
    wrong.selection_indicator = Some("owner:0-ts:0".into());
    assert_eq!(
        transfer.capture_event_indicator(&wrong),
        None,
        "event token equality is required"
    );
    let (conn, screen) = x11rb::connect(Some(display)).unwrap();
    let clipboard = xproto::intern_atom(&conn, false, b"CLIPBOARD")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let timestamp: u32 = event
        .selection_indicator
        .as_ref()
        .unwrap()
        .rsplit(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    // Stop reading TARGETS before the test connection takes ownership.
    drop(monitor);
    // Re-assert the same owner with the same timestamp. This connection now
    // owns the selection and answers no requests, so only the guard is read:
    // it must still see one selection.
    xproto::set_selection_owner(&conn, win, clipboard, timestamp)
        .unwrap()
        .check()
        .unwrap();
    assert_eq!(
        transfer.capture_event_indicator(&event),
        Some(before.clone()),
        "the same owner and timestamp is the same selection"
    );
    let other = conn.generate_id().unwrap();
    xproto::create_window(
        &conn,
        x11rb::COPY_DEPTH_FROM_PARENT,
        other,
        conn.setup().roots[screen].root,
        0,
        0,
        10,
        10,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &xproto::CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    // The owner and selection timestamp return to their original values, but
    // intervening ownership changes must still change the read guard.
    xproto::set_selection_owner(&conn, other, clipboard, timestamp)
        .unwrap()
        .check()
        .unwrap();
    xproto::set_selection_owner(&conn, win, clipboard, timestamp)
        .unwrap()
        .check()
        .unwrap();
    let after = transfer
        .capture_event_indicator(&event)
        .expect("same final owner token");
    assert_ne!(
        after, before,
        "revision suffix detects an ownership round trip"
    );
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|(_, note)| matches!(note, OwnerNote::Served { target } if target == "TIMESTAMP")));
    stop_owner(&stop, owner);
}

/// Convert `CLIPBOARD` to `target` as another application would: the reply's
/// type and bytes, or `None` when the owner refuses.
fn ask_clipboard(conn: &RustConnection, win: Window, target: &[u8]) -> Option<(Atom, Vec<u8>)> {
    let property = intern(conn, b"ASKED");
    conn.convert_selection(
        win,
        intern(conn, b"CLIPBOARD"),
        intern(conn, target),
        property,
        x11rb::CURRENT_TIME,
    )
    .expect("convert")
    .check()
    .expect("convert check");
    conn.flush().expect("flush");
    if wait_notify(conn).property == 0 {
        return None;
    }
    let reply = xproto::get_property(conn, true, win, property, xproto::AtomEnum::ANY, 0, 1024)
        .expect("property")
        .reply()
        .expect("property value");
    Some((reply.type_, reply.value))
}

#[test]
fn a_string_request_is_answered_in_latin_1_or_refused() {
    let Some((_guard, xvfb)) = fixture("a_string_request_is_answered_in_latin_1_or_refused") else {
        return;
    };
    let transfer = X11Transfer::connect(Some(xvfb.addr())).unwrap();
    let (conn, win) = make_scratch(xvfb.addr()).expect("requestor");
    let string = intern(&conn, b"STRING");
    let utf8 = intern(&conn, b"UTF8_STRING");
    let text = "caf\u{e9}".as_bytes().to_vec();
    transfer
        .write(&[
            ("text/plain;charset=utf-8".into(), text.clone()),
            ("text/plain".into(), text.clone()),
        ])
        .unwrap();
    assert_eq!(
        ask_clipboard(&conn, win, b"STRING"),
        Some((string, b"caf\xe9".to_vec()))
    );
    assert_eq!(
        ask_clipboard(&conn, win, b"TEXT"),
        Some((utf8, text.clone()))
    );
    // Our own capture must read back what was written, or the daemon takes
    // its own write for a new copy.
    assert_eq!(transfer.read("text/plain", 1024).unwrap(), text);
    // Bytes that are not UTF-8 are Latin-1 already.
    transfer
        .write(&[("text/plain".into(), b"caf\xe9".to_vec())])
        .unwrap();
    assert_eq!(
        ask_clipboard(&conn, win, b"STRING"),
        Some((string, b"caf\xe9".to_vec()))
    );
    transfer
        .write(&[("text/plain;charset=utf-8".into(), "\u{20ac}".into())])
        .unwrap();
    assert_eq!(ask_clipboard(&conn, win, b"STRING"), None);
}

#[test]
fn a_malformed_save_list_is_refused() {
    let Some((_guard, xvfb)) = fixture("a_malformed_save_list_is_refused") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("dying owner");
    let manager = intern(&conn, b"CLIPBOARD_MANAGER");
    let manager_win = wait_owner(&conn, manager);
    let save_targets = intern(&conn, b"SAVE_TARGETS");
    xproto::set_selection_owner(&conn, win, intern(&conn, b"CLIPBOARD"), x11rb::CURRENT_TIME)
        .expect("own")
        .check()
        .expect("own check");
    send_save_targets(&conn, manager_win, save_targets, 0).expect("send SAVE_TARGETS");
    let answer = poll_until(Duration::from_secs(8), || {
        while let Some(event) = conn.poll_for_event().expect("poll") {
            match event {
                Event::SelectionRequest(req) => {
                    let listing = req.target == save_targets;
                    if listing {
                        xproto::change_property(
                            &conn,
                            PropMode::REPLACE,
                            req.requestor,
                            req.property,
                            xproto::AtomEnum::ATOM,
                            8,
                            3,
                            &[1, 2, 3],
                        )
                        .expect("write list")
                        .check()
                        .expect("write list check");
                    }
                    send_notify(
                        &conn,
                        req.requestor,
                        req.time,
                        req.selection,
                        req.target,
                        if listing { req.property } else { 0 },
                    )
                    .expect("notify");
                    conn.flush().expect("flush");
                }
                Event::SelectionNotify(notify) if notify.selection == manager => {
                    return Some(notify.property);
                }
                _ => {}
            }
        }
        None
    });
    assert_eq!(answer, Some(0), "the dying owner waits for a reply");
}

/// A copy made while the start snapshot waits on the other selection is
/// read by the snapshot of its own, and must not be reported again.
fn one_report_at_start(test: &str, first: SubscribeKind) {
    let Some((_guard, xvfb)) = fixture(test) else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (second, held, copied, origin) = match first {
        SubscribeKind::Clipboard => (
            SubscribeKind::Primary,
            "CLIPBOARD",
            "PRIMARY",
            CaptureOrigin::Primary,
        ),
        SubscribeKind::Primary => (
            SubscribeKind::Clipboard,
            "PRIMARY",
            "CLIPBOARD",
            CaptureOrigin::Clipboard,
        ),
    };
    let (gate, asked, release, _response) = make_targets_gate();
    let owner = |selection, targets_gate| {
        let behavior = OwnerConfig {
            selection,
            text: Arc::new(Mutex::new(b"at start".to_vec())),
            html: Arc::new(Mutex::new(b"<p>at start</p>".to_vec())),
            silent: false,
            refuse_timestamp: false,
            incr_threshold: 0,
            truncate_incr: false,
            reown: Arc::new(AtomicUsize::new(0)),
            owned: Arc::new(AtomicBool::new(false)),
            targets_gate,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_owner(
            &display,
            behavior.clone(),
            stop.clone(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(None)),
        );
        assert!(poll_until(Duration::from_secs(5), || behavior
            .owned
            .load(Ordering::SeqCst)
            .then_some(()))
        .is_some());
        (behavior, stop, handle)
    };
    let (_, stop_held, held_owner) = owner(held, Some(gate));
    let (behavior, stop, handle) = owner(copied, None);
    let mut monitor = X11Monitor::connect(Some(&display), default_opts(true, 0)).unwrap();
    monitor.subscribe(&[first, second]).unwrap();
    asked
        .recv_timeout(Duration::from_secs(5))
        .expect("the start snapshot asks for TARGETS");
    behavior.reown.fetch_add(1, Ordering::SeqCst);
    thread::sleep(Duration::from_millis(300));
    release.send(()).expect("release the snapshot");

    let mut reports = |budget: Duration| {
        let deadline = Instant::now() + budget;
        let mut initial = Vec::new();
        while Instant::now() < deadline {
            let events = monitor.poll(Duration::from_millis(50)).unwrap();
            initial.extend(
                events
                    .into_iter()
                    .filter(|event| event.origin == origin)
                    .map(|event| event.initial),
            );
        }
        initial
    };
    assert_eq!(reports(Duration::from_secs(1)), [true], "one start report");
    behavior.reown.fetch_add(1, Ordering::SeqCst);
    assert_eq!(reports(Duration::from_secs(1)), [false], "a later copy");
    stop_owner(&stop, handle);
    stop_owner(&stop_held, held_owner);
}

#[test]
fn a_clipboard_copy_at_start_is_reported_once() {
    one_report_at_start(
        "a_clipboard_copy_at_start_is_reported_once",
        SubscribeKind::Primary,
    );
}

#[test]
fn a_primary_selection_at_start_is_reported_once() {
    one_report_at_start(
        "a_primary_selection_at_start_is_reported_once",
        SubscribeKind::Clipboard,
    );
}

// ---------------------------------------------------------------------------
// SAVE_TARGETS as a selection conversion (freedesktop ClipboardManager)
// ---------------------------------------------------------------------------

fn intern(conn: &RustConnection, name: &[u8]) -> Atom {
    conn.intern_atom(false, name)
        .expect("intern")
        .reply()
        .expect("intern reply")
        .atom
}

/// Next `SelectionNotify` delivered to `conn` within five seconds.
fn wait_notify(conn: &RustConnection) -> xproto::SelectionNotifyEvent {
    poll_until(Duration::from_secs(5), || {
        while let Some(event) = conn.poll_for_event().expect("poll") {
            if let Event::SelectionNotify(notify) = event {
                return Some(notify);
            }
        }
        None
    })
    .expect("SelectionNotify for the conversion")
}

fn wait_owner(conn: &RustConnection, selection: Atom) -> Window {
    poll_until(Duration::from_secs(5), || {
        let owner = xproto::get_selection_owner(conn, selection)
            .ok()?
            .reply()
            .ok()?
            .owner;
        (owner != 0).then_some(owner)
    })
    .expect("selection gets an owner")
}

/// Ask the manager to save the clipboard the way GTK and Qt do. `listed`
/// names the targets through the request's property; `None` sends the
/// request without a property.
fn request_save(conn: &RustConnection, win: Window, listed: Option<&[Atom]>) -> Atom {
    let manager = intern(conn, b"CLIPBOARD_MANAGER");
    let save_targets = intern(conn, b"SAVE_TARGETS");
    let property = listed.map_or(0, |targets| {
        let property = intern(conn, b"SAVE_LIST");
        xproto::change_property(
            conn,
            PropMode::REPLACE,
            win,
            property,
            xproto::AtomEnum::ATOM,
            32,
            u32::try_from(targets.len()).expect("few targets"),
            &atom_bytes(targets),
        )
        .expect("list targets")
        .check()
        .expect("list targets check");
        property
    });
    conn.convert_selection(win, manager, save_targets, property, x11rb::CURRENT_TIME)
        .expect("convert")
        .check()
        .expect("convert check");
    conn.flush().expect("flush");
    property
}

fn assert_saved(display: &str, stop: &Arc<AtomicBool>, owner: thread::JoinHandle<()>) {
    stop_owner(stop, owner);
    let transfer = X11Transfer::connect(Some(display)).expect("transfer connect");
    assert_eq!(
        transfer
            .read("text/plain;charset=utf-8", 1 << 20)
            .expect("saved text outlives its owner"),
        b"kept text"
    );
    assert_eq!(
        transfer
            .read("text/html", 1 << 20)
            .expect("saved html outlives its owner"),
        b"<p>kept</p>"
    );
}

fn save_targets_conversion(test: &str, with_property: bool) {
    let Some((_guard, xvfb)) = fixture(test) else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    wait_owner(&conn, intern(&conn, b"CLIPBOARD_MANAGER"));
    let (_behavior, stop, log, owner) =
        start_owned_clipboard(&display, b"kept text".to_vec(), b"<p>kept</p>".to_vec());

    let listed = [intern(&conn, b"UTF8_STRING"), intern(&conn, b"text/html")];
    let property = request_save(&conn, win, with_property.then_some(&listed[..]));
    let notify = wait_notify(&conn);
    let expected = if with_property {
        property
    } else {
        intern(&conn, b"SAVE_TARGETS")
    };
    assert_eq!(notify.property, expected, "the save must be accepted");
    assert_eq!(notify.selection, intern(&conn, b"CLIPBOARD_MANAGER"));
    assert_eq!(notify.target, intern(&conn, b"SAVE_TARGETS"));
    let reply = xproto::get_property(&conn, false, win, expected, xproto::AtomEnum::ANY, 0, 16)
        .expect("reply property")
        .reply()
        .expect("reply property value");
    assert_eq!(
        reply.type_,
        intern(&conn, b"NULL"),
        "ICCCM 2.6.3 reply type"
    );
    assert_eq!(reply.value, Vec::<u8>::new());
    let saved_save_targets = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|(_, entry)| matches!(entry, OwnerNote::SaveTargetsConvert));
    assert!(!saved_save_targets, "meta targets are never converted");
    assert_saved(&display, &stop, owner);
}

#[test]
fn save_targets_conversion_saves_the_listed_targets() {
    save_targets_conversion("save_targets_conversion_saves_the_listed_targets", true);
}

#[test]
fn save_targets_conversion_without_a_property_saves_the_offered_targets() {
    save_targets_conversion(
        "save_targets_conversion_without_a_property_saves_the_offered_targets",
        false,
    );
}

/// The request can arrive while the monitor waits on the same owner for its
/// capture; it must be served afterwards instead of being refused.
#[test]
fn save_targets_conversion_during_a_capture_is_served_afterwards() {
    let Some((_guard, xvfb)) = fixture("save_targets_conversion_during_a_capture") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    wait_owner(&conn, intern(&conn, b"CLIPBOARD_MANAGER"));
    let (gate, sig_rx, rel_tx, _response_rx) = make_targets_gate();
    let (_behavior, stop, _log, owner) = start_gated_clipboard(
        &display,
        b"kept text".to_vec(),
        b"<p>kept</p>".to_vec(),
        gate,
    );
    sig_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the capture asks for TARGETS");
    let listed = [intern(&conn, b"UTF8_STRING"), intern(&conn, b"text/html")];
    let property = request_save(&conn, win, Some(&listed));
    // Give the monitor time to read the request inside its wait.
    thread::sleep(Duration::from_millis(300));
    rel_tx.send(()).expect("release the capture");
    assert_eq!(wait_notify(&conn).property, property);
    assert_saved(&display, &stop, owner);
}

#[test]
fn manager_selection_offers_only_its_own_targets() {
    let Some((_guard, xvfb)) = fixture("manager_selection_offers_only_its_own_targets") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    let manager = intern(&conn, b"CLIPBOARD_MANAGER");
    wait_owner(&conn, manager);
    let property = intern(&conn, b"MANAGER_PROBE");
    let targets = intern(&conn, b"TARGETS");
    conn.convert_selection(win, manager, targets, property, x11rb::CURRENT_TIME)
        .expect("convert")
        .check()
        .expect("convert check");
    conn.flush().expect("flush");
    assert_eq!(wait_notify(&conn).property, property);
    let offered: Vec<Atom> =
        xproto::get_property(&conn, true, win, property, xproto::AtomEnum::ATOM, 0, 64)
            .expect("targets")
            .reply()
            .expect("targets value")
            .value32()
            .expect("atom list")
            .collect();
    assert_eq!(
        offered,
        [
            targets,
            intern(&conn, b"TIMESTAMP"),
            intern(&conn, b"SAVE_TARGETS")
        ]
    );
}

// ---------------------------------------------------------------------------
// Owner-side ICCCM details: TIMESTAMP and obsolete requestors
// ---------------------------------------------------------------------------

/// A client that records when `selection` changes owner.
fn owner_change_watch(display: &str, selection: &[u8]) -> x11rb14::rust_connection::RustConnection {
    use x11rb14::connection::Connection as _;
    use x11rb14::protocol::xfixes;
    let (conn, screen) = x11rb14::connect(Some(display)).expect("watch connect");
    let root = conn.setup().roots[screen].root;
    xfixes::query_version(&conn, 5, 0)
        .expect("xfixes")
        .reply()
        .expect("xfixes reply");
    let atom = x11rb14::protocol::xproto::intern_atom(&conn, false, selection)
        .expect("intern")
        .reply()
        .expect("intern reply")
        .atom;
    xfixes::select_selection_input(
        &conn,
        root,
        atom,
        xfixes::SelectionEventMask::SET_SELECTION_OWNER,
    )
    .expect("select")
    .check()
    .expect("select check");
    conn
}

fn acquisition_time(watch: &x11rb14::rust_connection::RustConnection) -> u32 {
    use x11rb14::connection::Connection as _;
    poll_until(Duration::from_secs(5), || {
        while let Some(event) = watch.poll_for_event().expect("poll") {
            if let x11rb14::protocol::Event::XfixesSelectionNotify(notify) = event {
                return Some(notify.selection_timestamp);
            }
        }
        None
    })
    .expect("owner change")
}

/// The owner's `TIMESTAMP` answer to a request made well after `acquired`.
fn asked_timestamp(display: &str, selection: &[u8], acquired: u32) -> Vec<u32> {
    let (conn, win) = make_scratch(display).expect("requestor window");
    let property = intern(&conn, b"TIME_PROBE");
    conn.convert_selection(
        win,
        intern(&conn, selection),
        intern(&conn, b"TIMESTAMP"),
        property,
        acquired.wrapping_add(60_000),
    )
    .expect("convert")
    .check()
    .expect("convert check");
    conn.flush().expect("flush");
    assert_eq!(wait_notify(&conn).property, property);
    xproto::get_property(&conn, true, win, property, xproto::AtomEnum::ANY, 0, 4)
        .expect("timestamp")
        .reply()
        .expect("timestamp value")
        .value32()
        .expect("one CARD32")
        .collect()
}

#[test]
fn timestamp_is_the_time_the_selection_was_acquired() {
    let Some((_guard, xvfb)) = fixture("timestamp_is_the_time_the_selection_was_acquired") else {
        return;
    };
    let display = xvfb.addr().to_string();
    for (selection, primary) in [(&b"CLIPBOARD"[..], false), (&b"PRIMARY"[..], true)] {
        let owner = if primary {
            X11Transfer::connect_primary(Some(display.as_str()))
        } else {
            X11Transfer::connect(Some(display.as_str()))
        }
        .expect("owner connect");
        let watch = owner_change_watch(&display, selection);
        owner
            .write(&[("text/plain;charset=utf-8".to_string(), b"when".to_vec())])
            .expect("owner write");
        let acquired = acquisition_time(&watch);
        assert_eq!(asked_timestamp(&display, selection, acquired), [acquired]);
    }
}

#[test]
fn manager_timestamp_is_the_time_the_selection_was_acquired() {
    let Some((_guard, xvfb)) = fixture("manager_timestamp_is_the_time_it_was_acquired") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let watch = owner_change_watch(&display, b"CLIPBOARD_MANAGER");
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let acquired = acquisition_time(&watch);
    assert_eq!(
        asked_timestamp(&display, b"CLIPBOARD_MANAGER", acquired),
        [acquired]
    );
}

/// Obsolete requestors name no property; ICCCM 2.2 says to use the target.
#[test]
fn a_request_without_a_property_is_answered_in_the_target_atom() {
    let Some((_guard, xvfb)) = fixture("a_request_without_a_property") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let owner = X11Transfer::connect(Some(display.as_str())).expect("owner connect");
    owner
        .write(&[("text/plain;charset=utf-8".to_string(), b"old".to_vec())])
        .expect("owner write");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    let utf8 = intern(&conn, b"UTF8_STRING");
    conn.convert_selection(
        win,
        intern(&conn, b"CLIPBOARD"),
        utf8,
        x11rb::NONE,
        x11rb::CURRENT_TIME,
    )
    .expect("convert")
    .check()
    .expect("convert check");
    conn.flush().expect("flush");
    assert_eq!(wait_notify(&conn).property, utf8);
    let value = xproto::get_property(&conn, true, win, utf8, xproto::AtomEnum::ANY, 0, 16)
        .expect("data")
        .reply()
        .expect("data value")
        .value;
    assert_eq!(value, b"old");
}

/// Our writes also offer the legacy `TEXT` alias, which must not come back
/// as a second format.
#[test]
fn an_own_utf8_write_is_captured_as_utf8_only() {
    let Some((_guard, xvfb)) = fixture("an_own_utf8_write_is_captured_as_utf8_only") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let writer = X11Transfer::connect(Some(display.as_str())).expect("writer connect");
    writer
        .write(&[("text/plain;charset=utf-8".to_string(), b"once".to_vec())])
        .expect("write");
    assert_eq!(
        writer.formats().expect("formats"),
        ["text/plain;charset=utf-8"]
    );
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let event = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(20))
            .expect("poll")
            .into_iter()
            .next()
    })
    .expect("capture of our own write");
    let offered: Vec<&str> = event
        .offers
        .iter()
        .map(|offer| offer.mime.as_str())
        .collect();
    assert_eq!(offered, ["text/plain;charset=utf-8"]);
}

// ---------------------------------------------------------------------------
// When the SAVE_TARGETS handoff must refuse
// ---------------------------------------------------------------------------

/// The two ways a dying owner asks the manager to take over.
#[derive(Debug, Clone, Copy)]
enum Handoff {
    Conversion,
    Message,
}

/// A clipboard owner with a chosen target list, which can hold back its data.
struct HandoffOwner {
    win: Window,
    stop: Arc<AtomicBool>,
    handle: thread::JoinHandle<()>,
    /// The data target was requested.
    asked: mpsc::Receiver<()>,
    /// Lets a held data request be answered.
    release: mpsc::Sender<()>,
    /// Property of the manager's `SAVE_TARGETS` notify (`Handoff::Message`).
    notified: mpsc::Receiver<Atom>,
}

fn start_handoff_owner(display: &str, offered: &[&str], hold: bool) -> HandoffOwner {
    start_handoff_owner_that(display, offered, hold, false, None, "CLIPBOARD")
}

fn set_wm_class(conn: &impl x11rb::connection::Connection, win: Window, class: &[u8]) {
    conn.change_property(
        PropMode::REPLACE,
        win,
        xproto::AtomEnum::WM_CLASS,
        xproto::AtomEnum::STRING,
        8,
        u32::try_from(class.len()).expect("short class"),
        class,
    )
    .expect("set class")
    .check()
    .expect("set class check");
}

/// With `leaves`, the owner is gone by the time its data is announced.
fn start_handoff_owner_that(
    display: &str,
    offered: &[&str],
    hold: bool,
    leaves: bool,
    wm_class: Option<&[u8]>,
    selection: &str,
) -> HandoffOwner {
    let (conn, win) = make_scratch(display).expect("owner window");
    // Named before it owns, so a monitor judges the copy by this class.
    if let Some(class) = wm_class {
        set_wm_class(&conn, win, class);
    }
    let clipboard = intern(&conn, selection.as_bytes());
    let targets = intern(&conn, b"TARGETS");
    let utf8 = intern(&conn, b"UTF8_STRING");
    let save_targets = intern(&conn, b"SAVE_TARGETS");
    let offered: Vec<Atom> = offered
        .iter()
        .map(|name| intern(&conn, name.as_bytes()))
        .collect();
    xproto::set_selection_owner(&conn, win, clipboard, x11rb::CURRENT_TIME)
        .expect("own")
        .check()
        .expect("own check");
    let stop = Arc::new(AtomicBool::new(false));
    let (asked_tx, asked) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let (notified_tx, notified) = mpsc::channel();
    let stopped = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !stopped.load(Ordering::SeqCst) {
            let Ok(Some(event)) = conn.poll_for_event() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let req = match event {
                Event::SelectionRequest(req) => req,
                Event::SelectionNotify(notify) if notify.target == save_targets => {
                    let _ = notified_tx.send(notify.property);
                    continue;
                }
                _ => continue,
            };
            let put_atoms = |list: &[Atom]| {
                conn.change_property(
                    PropMode::REPLACE,
                    req.requestor,
                    req.property,
                    xproto::AtomEnum::ATOM,
                    32,
                    u32::try_from(list.len()).expect("few targets"),
                    &atom_bytes(list),
                )
                .expect("serve atoms")
                .check()
                .expect("serve atoms check");
            };
            if req.target == targets {
                put_atoms(&offered);
            } else if req.target == save_targets {
                put_atoms(&[utf8]);
            } else {
                if hold && req.target == utf8 {
                    let _ = asked_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                }
                conn.change_property(
                    PropMode::REPLACE,
                    req.requestor,
                    req.property,
                    utf8,
                    8,
                    9,
                    b"kept text",
                )
                .expect("serve data")
                .check()
                .expect("serve data check");
                if leaves {
                    conn.destroy_window(win)
                        .expect("destroy")
                        .check()
                        .expect("destroy check");
                }
            }
            send_notify(
                &conn,
                req.requestor,
                req.time,
                clipboard,
                req.target,
                req.property,
            )
            .expect("notify");
            conn.flush().expect("flush");
        }
    });
    HandoffOwner {
        win,
        stop,
        handle,
        asked,
        release,
        notified,
    }
}

/// Start the handoff, listing only the text target.
fn ask_handoff(path: Handoff, conn: &RustConnection, win: Window, manager_win: Window) {
    match path {
        Handoff::Conversion => {
            request_save(conn, win, Some(&[intern(conn, b"UTF8_STRING")]));
        }
        Handoff::Message => {
            send_save_targets(conn, manager_win, intern(conn, b"SAVE_TARGETS"), 0)
                .expect("send SAVE_TARGETS");
        }
    }
}

/// The property the manager answered with; `0` is a refusal.
fn handoff_answer(path: Handoff, conn: &RustConnection, owner: &HandoffOwner) -> Atom {
    match path {
        Handoff::Conversion => wait_notify(conn).property,
        Handoff::Message => owner
            .notified
            .recv_timeout(Duration::from_secs(5))
            .expect("SAVE_TARGETS notify"),
    }
}

fn clipboard_owner(conn: &RustConnection) -> Window {
    xproto::get_selection_owner(conn, intern(conn, b"CLIPBOARD"))
        .expect("owner query")
        .reply()
        .expect("owner reply")
        .owner
}

fn newer_copy_during_the_handoff(test: &str, path: Handoff) {
    let Some((_guard, xvfb)) = fixture(test) else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    let manager_win = wait_owner(&conn, intern(&conn, b"CLIPBOARD_MANAGER"));
    let owner = start_handoff_owner(&display, &["TARGETS", "UTF8_STRING"], true);

    ask_handoff(path, &conn, win, manager_win);
    owner
        .asked
        .recv_timeout(Duration::from_secs(5))
        .expect("the manager asks for the text");
    let (newer, newer_win) = make_scratch(&display).expect("second client");
    xproto::set_selection_owner(
        &newer,
        newer_win,
        intern(&newer, b"CLIPBOARD"),
        x11rb::CURRENT_TIME,
    )
    .expect("own")
    .check()
    .expect("own check");
    owner.release.send(()).expect("release the text");

    assert_eq!(handoff_answer(path, &conn, &owner), 0, "refused");
    assert_eq!(clipboard_owner(&conn), newer_win, "the newer copy stays");
    stop_owner(&owner.stop, owner.handle);
}

#[test]
fn save_targets_conversion_keeps_a_copy_made_during_the_transfer() {
    newer_copy_during_the_handoff(
        "save_targets_conversion_keeps_a_copy_made_during_the_transfer",
        Handoff::Conversion,
    );
}

#[test]
fn save_targets_message_keeps_a_copy_made_during_the_transfer() {
    newer_copy_during_the_handoff(
        "save_targets_message_keeps_a_copy_made_during_the_transfer",
        Handoff::Message,
    );
}

/// The same app copies again through the same window while the manager reads.
fn same_window_copy_during_the_handoff(test: &str, path: Handoff) {
    let Some((_guard, xvfb)) = fixture(test) else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    let manager_win = wait_owner(&conn, intern(&conn, b"CLIPBOARD_MANAGER"));
    let owner = start_handoff_owner(&display, &["TARGETS", "UTF8_STRING"], true);

    ask_handoff(path, &conn, win, manager_win);
    owner
        .asked
        .recv_timeout(Duration::from_secs(5))
        .expect("the manager asks for the text");
    xproto::set_selection_owner(
        &conn,
        owner.win,
        intern(&conn, b"CLIPBOARD"),
        x11rb::CURRENT_TIME,
    )
    .expect("own again")
    .check()
    .expect("own again check");
    owner.release.send(()).expect("release the text");

    assert_eq!(handoff_answer(path, &conn, &owner), 0, "refused");
    assert_eq!(clipboard_owner(&conn), owner.win, "the newer copy stays");
    stop_owner(&owner.stop, owner.handle);
}

#[test]
fn save_targets_conversion_keeps_a_new_copy_from_the_same_window() {
    same_window_copy_during_the_handoff(
        "save_targets_conversion_keeps_a_new_copy_from_the_same_window",
        Handoff::Conversion,
    );
}

#[test]
fn save_targets_message_keeps_a_new_copy_from_the_same_window() {
    same_window_copy_during_the_handoff(
        "save_targets_message_keeps_a_new_copy_from_the_same_window",
        Handoff::Message,
    );
}

/// The monitor never saw this copy being made.
fn handoff_of_an_older_copy(test: &str, path: Handoff) {
    let Some((_guard, xvfb)) = fixture(test) else {
        return;
    };
    let display = xvfb.addr().to_string();
    let owner = start_handoff_owner(&display, &["TARGETS", "UTF8_STRING"], false);
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    let manager_win = wait_owner(&conn, intern(&conn, b"CLIPBOARD_MANAGER"));

    ask_handoff(path, &conn, win, manager_win);
    assert_ne!(handoff_answer(path, &conn, &owner), 0, "accepted");
    assert_eq!(clipboard_owner(&conn), manager_win);
    stop_owner(&owner.stop, owner.handle);
}

#[test]
fn save_targets_conversion_saves_a_copy_from_before_the_monitor() {
    handoff_of_an_older_copy(
        "save_targets_conversion_saves_a_copy_from_before_the_monitor",
        Handoff::Conversion,
    );
}

#[test]
fn save_targets_message_saves_a_copy_from_before_the_monitor() {
    handoff_of_an_older_copy(
        "save_targets_message_saves_a_copy_from_before_the_monitor",
        Handoff::Message,
    );
}

#[test]
fn save_targets_conversion_takes_over_from_an_owner_that_left() {
    let Some((_guard, xvfb)) = fixture("save_targets_conversion_owner_left") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(false, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    let manager_win = wait_owner(&conn, intern(&conn, b"CLIPBOARD_MANAGER"));
    let owner = start_handoff_owner_that(
        &display,
        &["TARGETS", "UTF8_STRING"],
        false,
        true,
        None,
        "CLIPBOARD",
    );

    ask_handoff(Handoff::Conversion, &conn, win, manager_win);
    assert_ne!(
        handoff_answer(Handoff::Conversion, &conn, &owner),
        0,
        "accepted"
    );
    assert_eq!(clipboard_owner(&conn), manager_win);
    stop_owner(&owner.stop, owner.handle);
}

/// A secret must go away with its app: the owner keeps the selection and
/// nothing is taken over.
fn sensitive_handoff(test: &str, path: Handoff, offered: &[&str], wm_class: Option<&[u8]>) {
    let Some((_guard, xvfb)) = fixture(test) else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut opts = default_opts(false, 0);
    opts.denylist = vec!["keepassxc".to_string()];
    let mut monitor = X11Monitor::connect(Some(display.as_str()), opts).expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let (conn, win) = make_scratch(&display).expect("requestor window");
    let manager_win = wait_owner(&conn, intern(&conn, b"CLIPBOARD_MANAGER"));
    let owner = start_handoff_owner(&display, offered, false);
    if let Some(class) = wm_class {
        set_wm_class(&conn, owner.win, class);
    }

    ask_handoff(path, &conn, win, manager_win);
    assert_eq!(handoff_answer(path, &conn, &owner), 0, "refused");
    assert_eq!(clipboard_owner(&conn), owner.win, "the owner keeps it");
    stop_owner(&owner.stop, owner.handle);
}

const HINTED: &[&str] = &["TARGETS", "UTF8_STRING", "x-kde-passwordManagerHint"];
const PLAIN: &[&str] = &["TARGETS", "UTF8_STRING"];
const DENIED_CLASS: &[u8] = b"keepassxc\0KeePassXC\0";

/// The reason flag of a denylisted owner's refused copy.
fn denylisted_copy_is_ignored_app(test: &str, offered: &[&str]) -> Option<bool> {
    let (_guard, xvfb) = fixture(test)?;
    let display = xvfb.addr().to_string();
    let mut opts = default_opts(false, 0);
    opts.denylist = vec!["keepassxc".to_string()];
    let mut monitor = X11Monitor::connect(Some(display.as_str()), opts).expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let owner = start_handoff_owner_that(
        &display,
        offered,
        false,
        false,
        Some(DENIED_CLASS),
        "CLIPBOARD",
    );
    let event = poll_until(Duration::from_secs(5), || {
        monitor
            .poll(Duration::from_millis(100))
            .expect("poll")
            .pop()
    })
    .expect("a capture event");
    assert!(event.sensitive, "refused either way");
    assert_eq!(event.source_apps, Vec::<String>::new());
    stop_owner(&owner.stop, owner.handle);
    Some(event.ignored_app)
}

#[test]
fn a_denylisted_owner_is_refused_as_an_ignored_app() {
    let flag =
        denylisted_copy_is_ignored_app("a_denylisted_owner_is_refused_as_an_ignored_app", PLAIN);
    assert_ne!(flag, Some(false));
}

#[test]
fn a_password_hint_of_a_denylisted_owner_stays_private() {
    let flag = denylisted_copy_is_ignored_app(
        "a_password_hint_of_a_denylisted_owner_stays_private",
        HINTED,
    );
    assert_ne!(flag, Some(true));
}

#[test]
fn save_targets_conversion_refuses_a_password_hint() {
    sensitive_handoff(
        "save_targets_conversion_refuses_a_password_hint",
        Handoff::Conversion,
        HINTED,
        None,
    );
}

#[test]
fn save_targets_message_refuses_a_password_hint() {
    sensitive_handoff(
        "save_targets_message_refuses_a_password_hint",
        Handoff::Message,
        HINTED,
        None,
    );
}

#[test]
fn save_targets_conversion_refuses_a_denylisted_owner() {
    sensitive_handoff(
        "save_targets_conversion_refuses_a_denylisted_owner",
        Handoff::Conversion,
        PLAIN,
        Some(DENIED_CLASS),
    );
}

#[test]
fn save_targets_message_refuses_a_denylisted_owner() {
    sensitive_handoff(
        "save_targets_message_refuses_a_denylisted_owner",
        Handoff::Message,
        PLAIN,
        Some(DENIED_CLASS),
    );
}

/// The next capture of a copy that `class` makes on `selection`.
fn event_of_a_copy_by(
    display: &str,
    monitor: &mut X11Monitor,
    offered: &[&str],
    class: &[u8],
    selection: &str,
) -> CaptureEvent {
    let owner = start_handoff_owner_that(display, offered, false, false, Some(class), selection);
    let event = monitor
        .poll(Duration::from_secs(5))
        .expect("poll")
        .pop()
        .expect("capture");
    stop_owner(&owner.stop, owner.handle);
    event
}

#[test]
fn a_capture_names_the_program_it_came_from() {
    let Some((_guard, xvfb)) = fixture("a_capture_names_the_program_it_came_from") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), default_opts(true, 0))
        .expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard, SubscribeKind::Primary])
        .expect("monitor subscribe");
    let _ = monitor.poll(Duration::from_millis(200)).expect("drain");
    let class = b"editor\0Editor\0";

    for (selection, origin) in [
        ("CLIPBOARD", CaptureOrigin::Clipboard),
        ("PRIMARY", CaptureOrigin::Primary),
    ] {
        let offered = ["TARGETS", "UTF8_STRING"];
        let event = event_of_a_copy_by(&display, &mut monitor, &offered, class, selection);
        assert_eq!(event.origin, origin);
        assert_eq!(event.source_apps, ["editor", "Editor"], "{selection}");
        let hinted = event_of_a_copy_by(&display, &mut monitor, HINTED, class, selection);
        assert!(hinted.sensitive, "{selection}");
        assert_eq!(hinted.source_apps, Vec::<String>::new(), "{selection}");
    }
}

/// Seed the clipboard with `original`, paste another clip over it and hand
/// back the engine, which serves what it restored.
fn paste_over(
    display: &str,
    window: u32,
    original: &[(String, Vec<u8>)],
) -> (X11Paste, X11Transfer) {
    let owner = X11Transfer::connect(Some(display)).expect("owner connect");
    owner.write(original).expect("seed clipboard");
    let paste = X11Paste::connect(Some(display)).expect("paste connect");
    let target = PasteTarget {
        app: AppId {
            exe: "xvfb-harness".to_string(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(window)),
        captured_ms: now_ms(),
    };
    let clip = [(
        "text/plain;charset=utf-8".to_string(),
        b"pasted-clip".to_vec(),
    )];
    paste
        .paste_payloads(&target, &ClipRef(uuid::Uuid::now_v7()), &clip)
        .expect("paste");
    (paste, owner)
}

#[test]
fn a_paste_puts_back_every_format_of_the_clipboard() {
    let Some((_guard, xvfb)) = fixture("a_paste_puts_back_every_format_of_the_clipboard") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (_scratch_conn, scratch) = make_scratch(&display).expect("scratch window");
    let format = |mime: &str, bytes: &[u8]| (mime.to_string(), bytes.to_vec());
    for original in [
        vec![
            format("text/plain;charset=utf-8", b"rich original"),
            format("text/html", b"<b>rich original</b>"),
            format("x-os/x-special/gnome-copied-files", b"copy\nfile:///tmp/a"),
        ],
        // No text at all.
        vec![format("image/png", b"\x89PNG\r\n\x1a\n\0picture")],
    ] {
        let (_paste, _owner) = paste_over(&display, scratch, &original);
        let reader = X11Transfer::connect(Some(display.as_str())).expect("reader connect");
        for (mime, bytes) in &original {
            assert_eq!(
                reader.read(mime, 1 << 20).ok().as_ref(),
                Some(bytes),
                "{mime}"
            );
        }
    }
}

#[test]
fn a_paste_does_not_copy_a_password_marked_clipboard() {
    let Some((_guard, xvfb)) = fixture("a_paste_does_not_copy_a_password_marked_clipboard") else {
        return;
    };
    let display = xvfb.addr().to_string();
    let (_scratch_conn, scratch) = make_scratch(&display).expect("scratch window");
    let original = [
        ("text/plain;charset=utf-8".to_string(), b"hunter2".to_vec()),
        (
            format!("x-os/{}", clipmonger_platform::types::PASSWORD_HINT),
            b"secret".to_vec(),
        ),
    ];
    let (_paste, _owner) = paste_over(&display, scratch, &original);
    let reader = X11Transfer::connect(Some(display.as_str())).expect("reader connect");
    assert_eq!(
        reader
            .read("text/plain;charset=utf-8", 1 << 20)
            .expect("clipboard read"),
        b"pasted-clip".to_vec()
    );
}

// ---------------------------------------------------------------------------
// An owner that names itself nowhere (Qt), in a process of its own
// ---------------------------------------------------------------------------

/// What [`bare_owner_child`] is to do: the display, then `plain` or `wm`.
const BARE_OWNER_ENV: &str = "CLIPMONGER_TEST_BARE_OWNER";

/// Not a test of its own: the child process of the tests below, which owns
/// `CLIPBOARD` through a window without any property until it is killed.
#[test]
fn bare_owner_child() {
    let Ok(job) = std::env::var(BARE_OWNER_ENV) else {
        return;
    };
    let (display, role) = job.split_once(' ').expect("display and role");
    let owner = start_handoff_owner(display, PLAIN, false);
    if role == "wm" {
        let (conn, _) = x11rb::connect(Some(display)).expect("connect");
        let check = intern(&conn, b"_NET_SUPPORTING_WM_CHECK");
        conn.change_property(
            PropMode::REPLACE,
            conn.setup().roots[0].root,
            check,
            xproto::AtomEnum::WINDOW,
            32,
            1,
            &owner.win.to_ne_bytes(),
        )
        .expect("announce the window manager")
        .check()
        .expect("announce check");
    }
    thread::sleep(Duration::from_secs(30));
    stop_owner(&owner.stop, owner.handle);
}

struct BareOwner(Child);

impl Drop for BareOwner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The copy of a bare owner in another process, as monitored and as read live.
fn bare_owner_copy(
    test: &str,
    role: &str,
    denylist: &[String],
) -> Option<(CaptureEvent, CaptureEvent)> {
    let (_guard, xvfb) = fixture(test)?;
    let display = xvfb.addr().to_string();
    let mut opts = default_opts(false, 0);
    opts.denylist = denylist.to_vec();
    let mut monitor = X11Monitor::connect(Some(display.as_str()), opts).expect("monitor connect");
    monitor
        .subscribe(&[SubscribeKind::Clipboard])
        .expect("monitor subscribe");
    let _child = BareOwner(
        Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "bare_owner_child"])
            .env(BARE_OWNER_ENV, format!("{display} {role}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn the owner"),
    );
    let captured = poll_until(Duration::from_secs(10), || {
        monitor
            .poll(Duration::from_millis(100))
            .expect("poll")
            .pop()
    })
    .expect("a capture event");
    let live = X11Live::new(Some(display.as_str()), denylist.to_vec());
    let selection = live
        .open(Instant::now() + Duration::from_secs(5))
        .expect("live open")
        .expect("an owned clipboard");
    Some((captured, selection.event().clone()))
}

fn test_binary_name() -> String {
    let exe = std::env::current_exe().expect("test binary");
    exe.file_name()
        .and_then(|name| name.to_str())
        .expect("a name")
        .to_string()
}

#[test]
fn a_bare_owner_is_named_by_its_process() {
    let Some((captured, live)) = bare_owner_copy("bare_owner_named", "plain", &[]) else {
        return;
    };
    for event in [captured, live] {
        assert!(
            event.source_apps.contains(&test_binary_name()),
            "{:?}",
            event.source_apps
        );
        assert!(!event.sensitive);
    }
}

#[test]
fn a_denylisted_bare_owner_is_refused() {
    let denylist = [test_binary_name()];
    let Some((captured, live)) = bare_owner_copy("bare_owner_denied", "plain", &denylist) else {
        return;
    };
    for event in [captured, live] {
        assert!(event.ignored_app && event.sensitive);
        assert_eq!(event.source_apps, Vec::<String>::new());
    }
}

#[test]
fn a_bare_window_manager_selection_stays_unnamed() {
    let denylist = [test_binary_name()];
    let Some((captured, live)) = bare_owner_copy("bare_owner_wm", "wm", &denylist) else {
        return;
    };
    for event in [captured, live] {
        assert!(!event.ignored_app && !event.sensitive);
        assert_eq!(event.source_apps, Vec::<String>::new());
    }
}
