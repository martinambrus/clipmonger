//! "Select what was pasted" on a private Xvfb, against a small target that
//! pastes on Ctrl+V by asking for CLIPBOARD some time later (as toolkits do)
//! and records the keys it gets.
#![cfg(unix)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use clipmonger_backend_x11::X11Paste;
use clipmonger_platform::types::{AppId, ClipRef, PasteTarget, PlatformHandle};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{self, ConnectionExt as _, EventMask, WindowClass};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

static SERIAL: Mutex<()> = Mutex::new(());

struct Xvfb {
    child: Child,
    display: String,
    _serial: MutexGuard<'static, ()>,
}

impl Xvfb {
    fn start() -> Option<Self> {
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        for n in 99u32..130 {
            let socket = format!("/tmp/.X11-unix/X{n}");
            if Path::new(&socket).exists() {
                continue;
            }
            let display = format!(":{n}");
            let Ok(mut child) = Command::new("Xvfb")
                // Or it resets when the check below disconnects, and drops
                // the next connection.
                .args([&display, "-noreset"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                break;
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && child.try_wait().ok().flatten().is_none() {
                if Path::new(&socket).exists() && x11rb::connect(Some(&display)).is_ok() {
                    return Some(Self {
                        child,
                        display,
                        _serial: serial,
                    });
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(
            std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
            "Xvfb is required"
        );
        eprintln!("SKIP ALL: no Xvfb");
        None
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        // SIGTERM lets the server remove its socket.
        let _ = Command::new("kill")
            .arg(self.child.id().to_string())
            .status();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Pasted(String),
    ShiftLeft,
}

#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    Pastes,
    /// Ctrl+V does nothing.
    Ignores,
    /// Ctrl+V does nothing, but another program reads the clipboard then.
    OtherProgramReads,
    /// Only asks which formats there are.
    AsksTargetsOnly,
    /// Pastes, then the focus moves to another window at the first press.
    LosesFocus,
}

struct Target {
    window: u32,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

fn atom(conn: &RustConnection, name: &str) -> u32 {
    conn.intern_atom(false, name.as_bytes())
        .unwrap()
        .reply()
        .unwrap()
        .atom
}

fn window(conn: &RustConnection, screen: usize) -> u32 {
    let window = conn.generate_id().unwrap();
    let root = conn.setup().roots[screen].root;
    conn.create_window(
        0,
        window,
        root,
        0,
        0,
        100,
        100,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &xproto::CreateWindowAux::new().event_mask(EventMask::KEY_PRESS),
    )
    .unwrap();
    conn.map_window(window).unwrap();
    conn.sync().unwrap();
    window
}

fn focus(conn: &RustConnection, window: u32) {
    conn.set_input_focus(xproto::InputFocus::PARENT, window, x11rb::CURRENT_TIME)
        .unwrap();
    conn.sync().unwrap();
}

fn keycode(conn: &RustConnection, keysym: u32) -> u8 {
    let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
    let map = conn
        .get_keyboard_mapping(min, max - min + 1)
        .unwrap()
        .reply()
        .unwrap();
    let index = map
        .keysyms
        .chunks(usize::from(map.keysyms_per_keycode))
        .position(|keys| keys.first() == Some(&keysym))
        .unwrap();
    min + u8::try_from(index).unwrap()
}

/// Read CLIPBOARD as another program would.
fn read_clipboard(display: &str) {
    let (conn, screen) = x11rb::connect(Some(display)).unwrap();
    let win = window(&conn, screen);
    let (clipboard, utf8, prop) = (
        atom(&conn, "CLIPBOARD"),
        atom(&conn, "UTF8_STRING"),
        atom(&conn, "OTHER"),
    );
    conn.convert_selection(win, clipboard, utf8, prop, x11rb::CURRENT_TIME)
        .unwrap();
    conn.sync().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Some(Event::SelectionNotify(_)) = conn.poll_for_event().unwrap() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("the other program got no answer");
}

impl Target {
    fn start(display: &str, behaviour: Behaviour) -> Self {
        let (conn, screen) = x11rb::connect(Some(display)).unwrap();
        let win = window(&conn, screen);
        let elsewhere = window(&conn, screen);
        focus(&conn, win);
        let (v, left) = (keycode(&conn, 0x76), keycode(&conn, 0xff51));
        let (clipboard, utf8, targets, prop) = (
            atom(&conn, "CLIPBOARD"),
            atom(&conn, "UTF8_STRING"),
            atom(&conn, "TARGETS"),
            atom(&conn, "PASTE"),
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, done, display) = (Arc::clone(&seen), Arc::clone(&stop), display.to_string());
        let worker = thread::spawn(move || {
            let mut request = None;
            let mut moved = false;
            while !done.load(Ordering::Relaxed) {
                if request.is_some_and(|at| Instant::now() >= at) {
                    request = None;
                    let wanted = if behaviour == Behaviour::AsksTargetsOnly {
                        targets
                    } else {
                        utf8
                    };
                    conn.convert_selection(win, clipboard, wanted, prop, x11rb::CURRENT_TIME)
                        .unwrap();
                    conn.flush().unwrap();
                }
                match conn.poll_for_event().unwrap() {
                    Some(Event::KeyPress(key)) => {
                        let state = u16::from(key.state);
                        let ctrl = state & u16::from(xproto::KeyButMask::CONTROL) != 0;
                        let shift = state & u16::from(xproto::KeyButMask::SHIFT) != 0;
                        if key.detail == v && ctrl {
                            match behaviour {
                                Behaviour::Ignores => {}
                                Behaviour::OtherProgramReads => read_clipboard(&display),
                                _ => request = Some(Instant::now() + Duration::from_millis(100)),
                            }
                        } else if key.detail == left && shift {
                            log.lock().unwrap().push(Seen::ShiftLeft);
                            if behaviour == Behaviour::LosesFocus && !moved {
                                moved = true;
                                focus(&conn, elsewhere);
                            }
                        }
                    }
                    Some(Event::SelectionNotify(reply)) if reply.property != 0 => {
                        let value = conn
                            .get_property(true, win, prop, xproto::AtomEnum::ANY, 0, 1 << 20)
                            .unwrap()
                            .reply()
                            .unwrap()
                            .value;
                        if reply.target == utf8 {
                            let text = String::from_utf8(value).unwrap();
                            log.lock().unwrap().push(Seen::Pasted(text));
                        }
                    }
                    Some(_) => {}
                    None => thread::sleep(Duration::from_millis(2)),
                }
            }
        });
        Self {
            window: win,
            seen,
            stop,
            worker: Some(worker),
        }
    }

    /// What the target got, once nothing more arrives.
    fn seen(&self) -> Vec<Seen> {
        let mut count = usize::MAX;
        loop {
            thread::sleep(Duration::from_millis(400));
            let seen = self.seen.lock().unwrap();
            if seen.len() == count {
                return seen.clone();
            }
            count = seen.len();
        }
    }

    fn paste_target(&self) -> PasteTarget {
        PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(u64::from(self.window)),
            captured_ms: 0,
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.worker.take().map(thread::JoinHandle::join);
    }
}

const TEXT: &str = "one\r\ntwo";

fn paste(display: &str, target: &Target, count: Option<usize>, restore: bool) {
    let mut engine = X11Paste::connect(Some(display)).unwrap();
    engine.set_select_back(count);
    let payloads = [(
        "text/plain;charset=utf-8".to_string(),
        TEXT.as_bytes().to_vec(),
    )];
    engine
        .paste_payloads_restoring(
            &target.paste_target(),
            &ClipRef(uuid::Uuid::now_v7()),
            &payloads,
            restore,
            &mut |_, _, write| write(),
        )
        .unwrap();
}

fn pasted_then_presses(presses: usize) -> Vec<Seen> {
    let mut expected = vec![Seen::Pasted(TEXT.to_string())];
    expected.extend(std::iter::repeat_n(Seen::ShiftLeft, presses));
    expected
}

#[test]
fn the_presses_follow_the_delivered_text() {
    let Some(server) = Xvfb::start() else { return };
    for restore in [false, true] {
        let target = Target::start(&server.display, Behaviour::Pastes);
        paste(&server.display, &target, Some(7), restore);
        assert_eq!(target.seen(), pasted_then_presses(7), "restore={restore}");
    }
}

#[test]
fn long_selections_arrive_in_full() {
    let Some(server) = Xvfb::start() else { return };
    let target = Target::start(&server.display, Behaviour::Pastes);
    paste(&server.display, &target, Some(2000), false);
    assert_eq!(target.seen(), pasted_then_presses(2000));
}

#[test]
fn nothing_is_pressed_unless_asked_for() {
    let Some(server) = Xvfb::start() else { return };
    let target = Target::start(&server.display, Behaviour::Pastes);
    paste(&server.display, &target, None, false);
    assert_eq!(target.seen(), pasted_then_presses(0));
}

#[test]
fn nothing_is_pressed_when_the_target_never_takes_the_text() {
    let Some(server) = Xvfb::start() else { return };
    for behaviour in [
        Behaviour::Ignores,
        Behaviour::OtherProgramReads,
        Behaviour::AsksTargetsOnly,
    ] {
        let target = Target::start(&server.display, behaviour);
        paste(&server.display, &target, Some(7), false);
        assert_eq!(target.seen(), []);
    }
}

#[test]
fn a_focus_change_stops_the_presses() {
    let Some(server) = Xvfb::start() else { return };
    let target = Target::start(&server.display, Behaviour::LosesFocus);
    paste(&server.display, &target, Some(2000), false);
    let presses = target.seen().len() - 1;
    // Presses into either window are recorded. Chunks already on their way
    // when the focus moved stay; the rest are never sent.
    assert!(presses < 2000, "{presses}");
}

#[test]
fn a_held_modifier_prevents_the_presses() {
    let Some(server) = Xvfb::start() else { return };
    let target = Target::start(&server.display, Behaviour::Pastes);
    let (conn, screen) = x11rb::connect(Some(&server.display)).unwrap();
    let root = conn.setup().roots[screen].root;
    let alt = keycode(&conn, 0xffe9);
    conn.xtest_fake_input(2, alt, x11rb::CURRENT_TIME, root, 0, 0, 0)
        .unwrap();
    conn.sync().unwrap();
    paste(&server.display, &target, Some(7), false);
    assert_eq!(target.seen(), pasted_then_presses(0));
}
