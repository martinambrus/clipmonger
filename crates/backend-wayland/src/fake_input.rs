//! `KWin` paste chord over `org_kde_kwin_fake_input`.
//!
//! `KWin` (Plasma) offers this protocol to clients it trusts. KDE Connect
//! uses it for its remote keyboard. `KWin` trusts a client whose executable
//! has a `.desktop` file declaring
//! `X-KDE-Wayland-Interfaces=org_kde_kwin_fake_input`. Other compositors
//! do not advertise the global, and [`FakeInput::connect`] fails with
//! [`Error::Unavailable`].
//!
//! The chord uses Linux evdev key codes; `KWin` maps them through the
//! active keymap, like a real keyboard. Macro keys are looked up in the first
//! layout of the seat's keymap ([`crate::keys`]): which layout is active
//! cannot be seen, so with several of them letters follow the first.

use std::time::Duration;

use clipmonger_platform::keys::KeyInjector;
use clipmonger_platform::paste_policy::PasteMethod;
use clipmonger_platform::types::{Error, Result};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;

use crate::keys::KeyTable;
use crate::virtual_keyboard::seat_key_table;

/// evdev `KEY_LEFTCTRL`.
const KEY_LEFTCTRL: u32 = 29;
/// evdev `KEY_LEFTSHIFT`.
const KEY_LEFTSHIFT: u32 = 42;
/// evdev `KEY_V`.
const KEY_V: u32 = 47;
/// evdev `KEY_INSERT`.
const KEY_INSERT: u32 = 110;
/// `wl_keyboard` key state: released.
const RELEASED: u32 = 0;
/// `wl_keyboard` key state: pressed.
const PRESSED: u32 = 1;
/// `keyboard_key` exists from version 4.
const MIN_VERSION: u32 = 4;
/// Highest version the bundled protocol file describes.
const MAX_VERSION: u32 = 5;
/// Pause between key events so the target sees a held modifier.
const KEY_GAP: Duration = Duration::from_millis(12);

/// The key events for one paste chord, in order (`(key, state)`).
#[must_use]
pub fn chord_events(shift: bool) -> Vec<(u32, u32)> {
    method_events(if shift {
        PasteMethod::CtrlShiftV
    } else {
        PasteMethod::CtrlV
    })
}

/// Native events for a resolved paste method. Clipboard-only sends none.
#[must_use]
pub fn method_events(method: PasteMethod) -> Vec<(u32, u32)> {
    if method == PasteMethod::None {
        return vec![];
    }
    let shift = matches!(method, PasteMethod::ShiftInsert | PasteMethod::CtrlShiftV);
    let mut mods = if method == PasteMethod::ShiftInsert {
        vec![]
    } else {
        vec![KEY_LEFTCTRL]
    };
    let key = if method == PasteMethod::ShiftInsert {
        KEY_INSERT
    } else {
        KEY_V
    };
    if shift {
        mods.push(KEY_LEFTSHIFT);
    }
    let mut events: Vec<(u32, u32)> = mods.iter().map(|&key| (key, PRESSED)).collect();
    events.push((key, PRESSED));
    events.push((key, RELEASED));
    events.extend(mods.iter().rev().map(|&key| (key, RELEASED)));
    events
}

struct State;

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<OrgKdeKwinFakeInput, ()> for State {
    fn event(
        _: &mut Self,
        _: &OrgKdeKwinFakeInput,
        _: <OrgKdeKwinFakeInput as wayland_client::Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// What `KWin` shows when it asks whether to allow the input.
fn reason() -> String {
    clipmonger_core::i18n::messages::text("daemon.kwin_paste_reason").to_string()
}

/// One authenticated fake-input connection.
pub struct FakeInput {
    queue: EventQueue<State>,
    input: OrgKdeKwinFakeInput,
    /// Read on the first macro key; the paste chord does not need it.
    keys: Option<KeyTable>,
}

impl FakeInput {
    /// Connect to the session compositor and bind its fake-input global.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] without a Wayland connection or when the
    /// compositor does not offer `org_kde_kwin_fake_input` (v4+) to us.
    pub fn connect() -> Result<Self> {
        let conn = Connection::connect_to_env()
            .map_err(|e| Error::Unavailable(format!("wayland connect: {e}")))?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)
            .map_err(|e| Error::Unavailable(format!("wayland registry: {e}")))?;
        let input: OrgKdeKwinFakeInput = globals
            .bind(&queue.handle(), MIN_VERSION..=MAX_VERSION, ())
            .map_err(|e| Error::Unavailable(format!("kwin fake input: {e}")))?;
        input.authenticate("Clipmonger".to_string(), reason());
        queue
            .roundtrip(&mut State)
            .map_err(|e| Error::Unavailable(format!("kwin fake input: {e}")))?;
        Ok(Self {
            queue,
            input,
            keys: None,
        })
    }

    /// Press and release the paste chord (`Ctrl+V`, or `Ctrl+Shift+V`).
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when the compositor connection fails. `KWin`
    /// drops events from an untrusted client without an error, so success
    /// here does not prove the chord arrived.
    pub fn paste_chord(&mut self, shift: bool) -> Result<()> {
        self.paste_method(if shift {
            PasteMethod::CtrlShiftV
        } else {
            PasteMethod::CtrlV
        })
    }

    /// Send a resolved method through the compositor.
    /// # Errors
    /// Returns an error when the compositor connection fails.
    pub fn paste_method(&mut self, method: PasteMethod) -> Result<()> {
        for (key, state) in method_events(method) {
            self.input.keyboard_key(key, state);
            self.queue
                .flush()
                .map_err(|e| Error::Unavailable(format!("kwin fake input: {e}")))?;
            std::thread::sleep(KEY_GAP);
        }
        self.queue
            .roundtrip(&mut State)
            .map_err(|e| Error::Unavailable(format!("kwin fake input: {e}")))?;
        Ok(())
    }
}

impl FakeInput {
    fn code(&mut self, key: &str) -> Result<u32> {
        let keys = match self.keys.take() {
            Some(keys) => keys,
            None => seat_key_table()?,
        };
        self.keys.insert(keys).code(key)
    }
}

/// Macro keys. As with the paste chord, `KWin` drops them without an error
/// when it does not trust us.
impl KeyInjector for FakeInput {
    fn check(&mut self, key: &str) -> Result<()> {
        self.code(key).map(drop)
    }

    fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
        let code = self.code(key)?;
        self.input
            .keyboard_key(code, if down { PRESSED } else { RELEASED });
        self.queue
            .roundtrip(&mut State)
            .map_err(|e| Error::Unavailable(format!("kwin fake input: {e}")))?;
        std::thread::sleep(KEY_GAP);
        Ok(())
    }

    fn modifiers_held(&mut self) -> Result<Option<bool>> {
        Ok(None)
    }
}

impl Drop for FakeInput {
    fn drop(&mut self) {
        if wayland_client::Proxy::version(&self.input) >= 5 {
            self.input.destroy();
            let _ = self.queue.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_presses_modifiers_first_and_releases_in_reverse() {
        assert_eq!(chord_events(false), [(29, 1), (47, 1), (47, 0), (29, 0)]);
        assert_eq!(
            chord_events(true),
            [(29, 1), (42, 1), (47, 1), (47, 0), (42, 0), (29, 0)]
        );
    }
}

#[cfg(test)]
mod method_tests {
    use super::*;
    use clipmonger_platform::paste_policy::PasteMethod;
    #[test]
    fn configured_method_selects_shift_insert_and_none() {
        assert_eq!(
            method_events(PasteMethod::ShiftInsert),
            [(42, 1), (110, 1), (110, 0), (42, 0)]
        );
        assert_eq!(method_events(PasteMethod::None), Vec::<(u32, u32)>::new());
    }
}

#[cfg(test)]
mod reason_tests {
    #[test]
    fn the_reason_kwin_shows_is_translated() {
        let profile = std::env::temp_dir().join(format!("cm-kwin-reason-{}", std::process::id()));
        std::fs::create_dir_all(profile.join("locales")).unwrap();
        std::fs::write(
            profile.join("locales/sk-XX.toml"),
            "[catalog]\n[messages]\n\"daemon.kwin_paste_reason\" = \"Prilepenie položky\"\n",
        )
        .unwrap();
        clipmonger_core::i18n::init(Some(&profile), Vec::new());
        clipmonger_core::i18n::apply(Some("sk-XX"), None);
        let _ = std::fs::remove_dir_all(&profile);
        assert_eq!(super::reason(), "Prilepenie položky");
    }
}
