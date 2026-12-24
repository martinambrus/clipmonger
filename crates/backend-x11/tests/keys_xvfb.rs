//! Macro keys and the macro clipboard snapshot against a private Xvfb.
#![cfg(unix)]

use std::io::BufRead as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use clipmonger_backend_x11::{X11Foreground, X11Paste, X11Transfer, XtestKeys};
use clipmonger_platform::chord::parse;
use clipmonger_platform::keys::{copy_chord, send_strokes, KeyStroke};
use clipmonger_platform::paste_policy::PasteMethod;
use clipmonger_platform::traits::ClipboardTransfer as _;
use clipmonger_platform::types::{ClipRef, PasteTarget};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{self, ConnectionExt as _, EventMask, Window, WindowClass};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

const TEXT: &str = "text/plain;charset=utf-8";

/// A private X server, killed on drop.
struct Xvfb {
    child: Child,
    display: String,
}

impl Xvfb {
    fn start() -> Option<Self> {
        let spawned = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "800x600x24"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = spawned else {
            assert!(
                std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
                "required Xvfb unavailable"
            );
            eprintln!("SKIP ALL: Xvfb unavailable");
            return None;
        };
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let display = format!(":{}", line.trim());
        Some(Self { child, display })
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        // SIGTERM lets the server remove its lock and socket.
        let _ = Command::new("kill")
            .arg(self.child.id().to_string())
            .status();
        let _ = self.child.wait();
    }
}

/// A client window that records the key events it is sent, like a text field.
struct Field {
    conn: RustConnection,
    window: Window,
}

impl Field {
    fn open(display: &str) -> Self {
        let (conn, screen) = x11rb::connect(Some(display)).unwrap();
        let window = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            conn.setup().roots[screen].root,
            0,
            0,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &xproto::CreateWindowAux::new()
                .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(window).unwrap().check().unwrap();
        Self { conn, window }
    }

    fn focus(&self) {
        self.conn
            .set_input_focus(xproto::InputFocus::PARENT, self.window, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    /// Key events since the last call: `+` press, `-` release, the key, and
    /// for a press the modifiers that were down.
    fn keys(&self) -> Vec<String> {
        std::thread::sleep(Duration::from_millis(100));
        self.conn.get_input_focus().unwrap().reply().unwrap();
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self
            .conn
            .get_keyboard_mapping(min, max - min + 1)
            .unwrap()
            .reply()
            .unwrap();
        let per = usize::from(map.keysyms_per_keycode);
        let name = |code: u8| {
            let keysym = map.keysyms[usize::from(code - min) * per];
            match keysym {
                0xff09 => "Tab".into(),
                0xff63 => "Insert".into(),
                0xffe1 => "Shift".into(),
                0xffe3 => "Control".into(),
                _ => char::from_u32(keysym).unwrap().to_string(),
            }
        };
        let mut seen = Vec::new();
        while let Some(event) = self.conn.poll_for_event().unwrap() {
            match event {
                Event::KeyPress(press) => {
                    let state = u16::from(press.state);
                    let held = [(4, "C-"), (1, "S-")]
                        .iter()
                        .filter(|(bit, _)| state & bit != 0)
                        .map(|(_, label)| *label)
                        .collect::<String>();
                    seen.push(format!("+{held}{}", name(press.detail)));
                }
                Event::KeyRelease(release) => seen.push(format!("-{}", name(release.detail))),
                _ => {}
            }
        }
        seen
    }

    fn presses(&self) -> Vec<String> {
        let mut keys = self.keys();
        keys.retain(|key| key.starts_with('+'));
        keys
    }

    fn no_key_down(&self) -> bool {
        let keys = self.conn.query_keymap().unwrap().reply().unwrap().keys;
        keys.iter().all(|byte| *byte == 0)
    }

    fn target(&self, display: &str) -> PasteTarget {
        X11Foreground::connect(Some(display))
            .unwrap()
            .target_for_window(u64::from(self.window))
            .unwrap()
    }
}

fn strokes(chords: &[&str]) -> Vec<KeyStroke> {
    chords
        .iter()
        .map(|chord| KeyStroke::from(&parse(chord).unwrap()))
        .collect()
}

#[test]
fn macro_keys_arrive_in_order_with_their_modifiers() {
    let Some(server) = Xvfb::start() else { return };
    let field = Field::open(&server.display);
    field.focus();
    let mut keys = XtestKeys::connect(Some(&server.display)).unwrap();
    let sequence = strokes(&["a", "b", "c", "Tab", "shift+Tab", "ctrl+a"]);
    assert_eq!(send_strokes(&mut keys, &sequence, || true).unwrap(), 6);
    assert_eq!(
        field.keys(),
        [
            "+a", "-a", "+b", "-b", "+c", "-c", "+Tab", "-Tab", "+Shift", "+S-Tab", "-Tab",
            "-Shift", "+Control", "+C-a", "-a", "-Control"
        ]
    );
    for method in [PasteMethod::CtrlShiftV, PasteMethod::ShiftInsert] {
        send_strokes(&mut keys, &[copy_chord(method)], || true).unwrap();
    }
    assert_eq!(
        field.presses(),
        ["+Control", "+C-Shift", "+C-S-c", "+Control", "+C-Insert"]
    );
    assert!(field.no_key_down());
}

#[test]
fn a_focus_change_halfway_stops_the_keys() {
    let Some(server) = Xvfb::start() else { return };
    let first = Field::open(&server.display);
    let other = Field::open(&server.display);
    first.focus();
    let paste = X11Paste::connect(Some(&server.display)).unwrap();
    let target = first.target(&server.display);
    let mut keys = XtestKeys::connect(Some(&server.display)).unwrap();
    let mut asked = 0;
    let sent = send_strokes(&mut keys, &strokes(&["a", "b", "ctrl+c", "d"]), || {
        asked += 1;
        if asked == 3 {
            other.focus();
        }
        paste.has_focus(&target)
    });
    assert_eq!(sent.unwrap(), 2);
    assert_eq!(first.keys(), ["+a", "-a", "+b", "-b"]);
    assert_eq!(other.keys(), Vec::<String>::new());
    assert!(first.no_key_down());
}

#[test]
fn a_held_modifier_or_an_unknown_key_presses_nothing() {
    let Some(server) = Xvfb::start() else { return };
    let field = Field::open(&server.display);
    field.focus();
    let mut keys = XtestKeys::connect(Some(&server.display)).unwrap();
    assert!(send_strokes(&mut keys, &strokes(&["a", "F13"]), || true).is_err());
    assert_eq!(field.keys(), Vec::<String>::new());

    // The user's own Shift, held down.
    let shift = {
        let setup = field.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = field
            .conn
            .get_keyboard_mapping(min, max - min + 1)
            .unwrap()
            .reply()
            .unwrap();
        let index = map
            .keysyms
            .chunks(usize::from(map.keysyms_per_keycode))
            .position(|chunk| chunk[0] == 0xffe1)
            .unwrap();
        min + u8::try_from(index).unwrap()
    };
    let send = |kind| {
        field
            .conn
            .xtest_fake_input(kind, shift, 0, x11rb::NONE, 0, 0, 0)
            .unwrap()
            .check()
            .unwrap();
    };
    send(xproto::KEY_PRESS_EVENT);
    let started = Instant::now();
    assert!(send_strokes(&mut keys, &strokes(&["a"]), || true).is_err());
    assert!(started.elapsed() >= Duration::from_secs(2));
    send(xproto::KEY_RELEASE_EVENT);
    assert_eq!(field.keys(), ["+Shift", "-Shift"]);
    assert_eq!(
        send_strokes(&mut keys, &strokes(&["a"]), || true).unwrap(),
        1
    );
    assert_eq!(field.keys(), ["+a", "-a"]);
}

fn text(value: &str) -> Vec<(String, Vec<u8>)> {
    vec![(TEXT.to_string(), value.as_bytes().to_vec())]
}

#[test]
fn several_writes_restore_the_original_clipboard_once() {
    let Some(server) = Xvfb::start() else { return };
    let field = Field::open(&server.display);
    field.focus();
    let user = X11Transfer::connect(Some(&server.display)).unwrap();
    let mut original = text("original");
    original.push(("text/html".to_string(), b"<b>original</b>".to_vec()));
    user.write(&original).unwrap();
    let paste = X11Paste::connect(Some(&server.display)).unwrap();
    let read = |mime| {
        X11Transfer::connect(Some(&server.display))
            .unwrap()
            .read(mime, 1024)
            .unwrap()
    };
    let mut write = |_: bool, _: &[(String, Vec<u8>)], run: &mut dyn FnMut() -> _| run();

    let mut snapshot = paste.snapshot_clipboard();
    paste.copy_payloads(&text("one"), &mut write).unwrap();
    paste.expect_clipboard(&mut snapshot, &text("one"));
    let target = field.target(&server.display);
    let clip = ClipRef(uuid::Uuid::nil());
    paste
        .paste_payloads_restoring(&target, &clip, &text("two"), false, &mut write)
        .unwrap();
    let pasted = Instant::now();
    paste.expect_clipboard(&mut snapshot, &text("two"));
    assert_eq!(read(TEXT), b"two");
    paste.restore_clipboard(snapshot, &mut write).unwrap();
    assert!(pasted.elapsed() >= Duration::from_millis(1100));
    assert_eq!(read(TEXT), b"original");
    assert_eq!(read("text/html"), b"<b>original</b>");

    // A copy the macro asked the target for is put back over too.
    let mut snapshot = paste.snapshot_clipboard();
    paste.copy_payloads(&text("one"), &mut write).unwrap();
    paste.expect_clipboard(&mut snapshot, &text("one"));
    user.write(&text("copied by the macro")).unwrap();
    paste.expect_clipboard(&mut snapshot, &text("copied by the macro"));
    paste.restore_clipboard(snapshot, &mut write).unwrap();
    assert_eq!(read(TEXT), b"original");

    // The user's own copy wins.
    let mut snapshot = paste.snapshot_clipboard();
    paste.copy_payloads(&text("one"), &mut write).unwrap();
    paste.expect_clipboard(&mut snapshot, &text("one"));
    user.write(&text("the user's")).unwrap();
    paste.restore_clipboard(snapshot, &mut write).unwrap();
    assert_eq!(read(TEXT), b"the user's");
}
