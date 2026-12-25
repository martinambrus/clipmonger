//! The rectangle of another program's window, on a private Xvfb. No window
//! manager runs: the properties it would set are set by hand.
#![cfg(unix)]

use std::io::BufRead as _;
use std::process::{Child, Command, Stdio};

use clipmonger_backend_x11::window_rect::window_rect;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, PropMode, Window, WindowClass};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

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

struct Desktop {
    conn: RustConnection,
    root: Window,
    server: Xvfb,
}

impl Desktop {
    fn start() -> Option<Self> {
        let server = Xvfb::start()?;
        let (conn, screen) = x11rb::connect(Some(&server.display)).unwrap();
        let root = conn.setup().roots[screen].root;
        Some(Self { conn, root, server })
    }

    fn window(&self, parent: Window, x: i16, y: i16, w: u16, h: u16) -> Window {
        let window = self.conn.generate_id().unwrap();
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                parent,
                x,
                y,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &xproto::CreateWindowAux::new(),
            )
            .unwrap()
            .check()
            .unwrap();
        window
    }

    fn map(&self, window: Window) {
        self.conn.map_window(window).unwrap().check().unwrap();
    }

    fn atom(&self, name: &str) -> u32 {
        self.conn
            .intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom
    }

    fn set(&self, window: Window, name: &str, kind: AtomEnum, values: &[u32]) {
        self.conn
            .change_property32(PropMode::REPLACE, window, self.atom(name), kind, values)
            .unwrap()
            .check()
            .unwrap();
    }

    fn rect(&self, window: Window) -> Option<(i32, i32, i32, i32)> {
        window_rect(Some(&self.server.display), window)
    }

    /// A shown window inside a window manager's frame at (-30, 40).
    fn framed(&self) -> Window {
        let frame = self.window(self.root, -30, 40, 620, 440);
        let client = self.window(frame, 5, 30, 600, 400);
        self.map(client);
        self.map(frame);
        client
    }
}

#[test]
fn the_rectangle_is_the_client_in_root_coordinates_with_the_frame() {
    let Some(desktop) = Desktop::start() else {
        return;
    };
    let client = desktop.framed();
    assert_eq!(desktop.rect(client), Some((-25, 70, 600, 400)));
    // Extents are left, right, top, bottom.
    desktop.set(
        client,
        "_NET_FRAME_EXTENTS",
        AtomEnum::CARDINAL,
        &[5, 6, 30, 7],
    );
    assert_eq!(desktop.rect(client), Some((-30, 40, 611, 437)));
    desktop.set(
        client,
        "_GTK_FRAME_EXTENTS",
        AtomEnum::CARDINAL,
        &[10, 20, 3, 4],
    );
    assert_eq!(desktop.rect(client), Some((-20, 43, 581, 430)));
}

#[test]
fn a_window_that_is_not_shown_has_no_rectangle() {
    let Some(desktop) = Desktop::start() else {
        return;
    };
    let unmapped = desktop.window(desktop.root, 10, 10, 300, 200);
    assert_eq!(desktop.rect(unmapped), None, "never mapped");
    // A mapped child of an unmapped frame is not viewable.
    let frame = desktop.window(desktop.root, 0, 0, 300, 200);
    let child = desktop.window(frame, 0, 0, 300, 200);
    desktop.map(child);
    assert_eq!(desktop.rect(child), None, "unmapped frame");
}

#[test]
fn a_hidden_window_has_no_rectangle() {
    let Some(desktop) = Desktop::start() else {
        return;
    };
    let client = desktop.framed();
    let states = [
        desktop.atom("_NET_WM_STATE_ABOVE"),
        desktop.atom("_NET_WM_STATE_HIDDEN"),
    ];
    desktop.set(client, "_NET_WM_STATE", AtomEnum::ATOM, &states[..1]);
    assert!(desktop.rect(client).is_some(), "another state");
    desktop.set(client, "_NET_WM_STATE", AtomEnum::ATOM, &states);
    assert_eq!(desktop.rect(client), None);
}

#[test]
fn the_desktop_window_has_no_rectangle() {
    let Some(desktop) = Desktop::start() else {
        return;
    };
    let client = desktop.framed();
    let kind = [desktop.atom("_NET_WM_WINDOW_TYPE_DESKTOP")];
    desktop.set(client, "_NET_WM_WINDOW_TYPE", AtomEnum::ATOM, &kind);
    assert_eq!(desktop.rect(client), None);
}

#[test]
fn a_dock_window_has_no_rectangle() {
    let Some(desktop) = Desktop::start() else {
        return;
    };
    let client = desktop.framed();
    let normal = [desktop.atom("_NET_WM_WINDOW_TYPE_NORMAL")];
    desktop.set(client, "_NET_WM_WINDOW_TYPE", AtomEnum::ATOM, &normal);
    assert!(desktop.rect(client).is_some(), "a normal window");
    let dock = [desktop.atom("_NET_WM_WINDOW_TYPE_DOCK")];
    desktop.set(client, "_NET_WM_WINDOW_TYPE", AtomEnum::ATOM, &dock);
    assert_eq!(desktop.rect(client), None);
}

#[test]
fn a_window_that_is_gone_has_no_rectangle() {
    let Some(desktop) = Desktop::start() else {
        return;
    };
    let client = desktop.framed();
    desktop
        .conn
        .destroy_window(client)
        .unwrap()
        .check()
        .unwrap();
    assert_eq!(desktop.rect(client), None);
}

#[test]
fn extents_larger_than_the_window_leave_no_rectangle() {
    let Some(desktop) = Desktop::start() else {
        return;
    };
    let client = desktop.framed();
    desktop.set(
        client,
        "_GTK_FRAME_EXTENTS",
        AtomEnum::CARDINAL,
        &[300, 300, 0, 0],
    );
    assert_eq!(desktop.rect(client), None);
}
