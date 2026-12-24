//! XTEST keys for macros. A key pressed here stays down after our connection
//! closes, so keys are only sent through `clipmonger_platform::keys`, which
//! releases them.

use std::time::Duration;

use clipmonger_platform::keys::KeyInjector;
use clipmonger_platform::types::{Error, Result};
use x11rb14::connection::Connection as _;
use x11rb14::protocol::xproto::{self, ConnectionExt as _};
use x11rb14::protocol::xtest::ConnectionExt as _;
use x11rb14::rust_connection::RustConnection;

use crate::hotkeys::keysym_for_key;
use crate::paste::{keycode_in, query_xtest, wait_modifiers_released};
use crate::session;

/// One connection for one key sequence, with the keymap as it was at the
/// start, so that every key resolves before the first press.
pub struct XtestKeys {
    conn: RustConnection,
    root: u32,
    min: u8,
    per: usize,
    keysyms: Vec<u32>,
    display: Option<String>,
}

impl XtestKeys {
    /// Connect to `display` (or `$DISPLAY`).
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] without an X session or XTEST.
    pub fn connect(display: Option<&str>) -> Result<Self> {
        let display = session::display_name(display);
        let (conn, screen) = session::connect(display.as_deref())?;
        if !matches!(crate::xproto_query(&conn), crate::Xtest::Present) {
            return Err(Error::Unavailable("XTEST is not available".into()));
        }
        let setup = conn.setup();
        let root = setup.roots[screen].root;
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let cookie = conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(|e| Error::Io(format!("x11 keymap query failed: {e}")))?;
        let map = session::answered(&conn, "keymap", || cookie.reply())?
            .map_err(|e| Error::Io(format!("x11 keymap reply failed: {e}")))?;
        query_xtest(&conn)?;
        Ok(Self {
            root,
            min,
            per: usize::from(map.keysyms_per_keycode),
            keysyms: map.keysyms,
            conn,
            display,
        })
    }

    fn keycode(&self, key: &str) -> Result<u8> {
        // Modifiers are pressed as their left-hand keys.
        let keysym = match key {
            "shift" => 0xffe1,
            "ctrl" => 0xffe3,
            "alt" => 0xffe9,
            "super" => 0xffeb,
            _ => keysym_for_key(key)?,
        };
        keycode_in(self.min, self.per, &self.keysyms, keysym)
            .ok_or_else(|| Error::Unsupported(format!("no key for '{key}' on this keyboard")))
    }
}

impl KeyInjector for XtestKeys {
    fn check(&mut self, key: &str) -> Result<()> {
        self.keycode(key).map(drop)
    }

    fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        let cookie = self
            .conn
            .xtest_fake_input(
                kind,
                self.keycode(key)?,
                x11rb14::CURRENT_TIME,
                self.root,
                0,
                0,
                0,
            )
            .map_err(|e| Error::Io(format!("synthetic key event failed: {e}")))?;
        session::answered(&self.conn, "key event", || cookie.check())?
            .map_err(|e| Error::Io(format!("synthetic key event failed: {e}")))
    }

    fn modifiers_held(&mut self) -> Result<Option<bool>> {
        match wait_modifiers_released(self.display.as_deref(), Duration::ZERO) {
            Ok(()) => Ok(Some(false)),
            Err(Error::Denied(_)) => Ok(Some(true)),
            Err(error) => Err(error),
        }
    }
}

#[cfg(all(test, unix))]
mod silent_server_tests {
    use super::*;
    use crate::session::silent_server::{finishes, reply, SilentDisplay};

    #[test]
    fn connecting_gives_up_when_the_server_stops_before_the_first_key() {
        // XTEST is there, then a keymap of one keysym for each keycode.
        let mut replies = reply(1, u32::from_ne_bytes([1, 140, 0, 0])).to_vec();
        let mut map = reply(2, 0).to_vec();
        map[1] = 1;
        map[4..8].copy_from_slice(&248_u32.to_ne_bytes());
        map.extend([0_u8; 248 * 4]);
        replies.extend(map);
        let server = SilentDisplay::after_setup_answering(&replies);
        let name = server.name.clone();
        let outcome = finishes(move || XtestKeys::connect(Some(&name)).map(drop));
        assert!(
            matches!(outcome, Some(Err(Error::Timeout(_)))),
            "{outcome:?}"
        );
    }
}
