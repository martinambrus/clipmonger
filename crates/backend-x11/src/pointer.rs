//! The pointer, the monitors and a full-screen window, for the screen-edge
//! trigger. One connection is kept: the trigger reads it several times a
//! second, on a thread of its own, so a server that stops answering holds up
//! nothing else.

use clipmonger_platform::types::PointerSample;
use x11rb14::connection::Connection as _;
use x11rb14::protocol::randr;
use x11rb14::protocol::xproto::{self, Atom, KeyButMask, Window};
use x11rb14::rust_connection::RustConnection;

use crate::session;

pub struct Pointer {
    conn: RustConnection,
    root: Window,
    screen: (i32, i32),
    active_window: Atom,
    state: Atom,
    fullscreen: Atom,
}

impl Pointer {
    /// `None` when the display (or `$DISPLAY`) cannot be opened.
    #[must_use]
    pub fn connect(display: Option<&str>) -> Option<Self> {
        let (conn, screen) = session::connect(session::display_name(display).as_deref()).ok()?;
        let setup = conn.setup().roots.get(screen)?;
        let root = setup.root;
        let screen = (
            i32::from(setup.width_in_pixels),
            i32::from(setup.height_in_pixels),
        );
        let atom = |name: &str| {
            Some(
                xproto::intern_atom(&conn, false, name.as_bytes())
                    .ok()?
                    .reply()
                    .ok()?
                    .atom,
            )
        };
        let active_window = atom("_NET_ACTIVE_WINDOW")?;
        let state = atom("_NET_WM_STATE")?;
        let fullscreen = atom("_NET_WM_STATE_FULLSCREEN")?;
        // A server without RandR has one monitor: the screen.
        if let Ok(version) = randr::query_version(&conn, 1, 5) {
            let _ = version.reply();
        }
        Some(Self {
            conn,
            root,
            screen,
            active_window,
            state,
            fullscreen,
        })
    }

    /// `None` when the server no longer answers.
    #[must_use]
    pub fn sample(&self) -> Option<PointerSample> {
        let pointer = xproto::query_pointer(&self.conn, self.root)
            .ok()?
            .reply()
            .ok()?;
        let buttons = KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3;
        let mut monitors: Vec<_> = randr::get_monitors(&self.conn, self.root, true)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| {
                reply
                    .monitors
                    .iter()
                    .map(|m| {
                        (
                            i32::from(m.x),
                            i32::from(m.y),
                            i32::from(m.width),
                            i32::from(m.height),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if monitors.is_empty() {
            monitors.push((0, 0, self.screen.0, self.screen.1));
        }
        // On another X screen the coordinates are not this root's.
        if !pointer.same_screen {
            monitors.clear();
        }
        Some(PointerSample {
            x: i32::from(pointer.root_x),
            y: i32::from(pointer.root_y),
            button_down: u16::from(pointer.mask) & u16::from(buttons) != 0,
            monitors,
        })
    }

    /// Whether the active window says it is full screen. Its size is not
    /// looked at: a lone tiled window covers the screen too.
    #[must_use]
    pub fn fullscreen_in_front(&self) -> bool {
        let values = |window: Window, property: Atom| -> Option<Vec<u32>> {
            let reply = xproto::get_property(&self.conn, false, window, property, 0u32, 0, 64)
                .ok()?
                .reply()
                .ok()?;
            let values = reply.value32().map(Iterator::collect);
            values
        };
        values(self.root, self.active_window)
            .and_then(|active| active.first().copied())
            .filter(|window| *window != 0)
            .and_then(|window| values(window, self.state))
            .is_some_and(|states| states.contains(&self.fullscreen))
    }
}
