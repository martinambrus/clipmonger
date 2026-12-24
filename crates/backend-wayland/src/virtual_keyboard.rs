//! Paste chord over `zwp_virtual_keyboard_manager_v1` (wlroots family, COSMIC).
//!
//! Sway, Hyprland, other wlroots-based compositors and COSMIC offer the virtual
//! keyboard protocol to ordinary clients (`wtype` uses it). A virtual
//! keyboard brings its own XKB keymap. It uploads the seat's current keymap
//! (read from a `wl_keyboard`): a different keymap makes the compositor send
//! the focused client a new one in the middle of the chord, and GTK3 then
//! drops the modified key. Only when the seat sends no keymap does it fall
//! back to [`keymap_text`], a US keymap with every key a macro can name.
//! Compositors that do not advertise the global make
//! [`VirtualKeyboard::connect`] fail with [`Error::Unavailable`].
//!
//! Key codes are Linux evdev codes; the keymap names them by XKB keycode
//! (evdev + 8), as `wl_keyboard` does. The paste chord sends fixed codes;
//! macro keys are looked up in the uploaded keymap ([`crate::keys`]).

use std::fs::File;
use std::io::Write as _;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clipmonger_platform::keys::KeyInjector;
use clipmonger_platform::paste_policy::PasteMethod;
use clipmonger_platform::types::{Error, Result};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_keyboard::{self, KeymapFormat, WlKeyboard};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy as _, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;

pub use crate::keys::keymap_text;
use crate::keys::KeyTable;

/// Interface name of the manager global.
const MANAGER_INTERFACE: &str = "zwp_virtual_keyboard_manager_v1";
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
/// XKB `Shift` modifier mask. XKB fixes the real modifiers' indices
/// (Shift 0, Lock 1, Control 2, Mod1..Mod5), so the masks hold for the
/// seat's keymap as well as for [`keymap_text`].
pub const SHIFT_MASK: u32 = 1;
/// XKB `Control` modifier mask (see [`SHIFT_MASK`]).
pub const CONTROL_MASK: u32 = 4;
/// XKB `Mod1` mask, which Alt sets.
const ALT_MASK: u32 = 8;
/// XKB `Mod4` mask, which Super sets.
const SUPER_MASK: u32 = 64;
/// Roundtrips to wait for the seat keyboard's `keymap` event.
const KEYMAP_ROUNDTRIPS: usize = 3;
/// Longest wait for the seat keyboard's `keymap` event.
const KEYMAP_WAIT: Duration = Duration::from_millis(300);
/// Pause between requests so the target sees a held modifier.
const KEY_GAP: Duration = Duration::from_millis(12);

/// Pause between the warm-up Shift tap and the chord.
const WARM_UP: Duration = Duration::from_millis(80);

/// One request of the paste chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `key(evdev code, state)`.
    Key(u32, u32),
    /// `modifiers(depressed mask, 0, 0, 0)`.
    Modifiers(u32),
}

/// The requests for one paste chord, in order: each modifier key followed
/// by the modifier state it leaves, `v` pressed and released, then the
/// modifiers released in reverse.
#[must_use]
pub fn chord_steps(shift: bool) -> Vec<Step> {
    method_steps(if shift {
        PasteMethod::CtrlShiftV
    } else {
        PasteMethod::CtrlV
    })
}

/// Key and modifier requests for a resolved method.
#[must_use]
pub fn method_steps(method: PasteMethod) -> Vec<Step> {
    if method == PasteMethod::None {
        return vec![];
    }
    let shift = matches!(method, PasteMethod::ShiftInsert | PasteMethod::CtrlShiftV);
    let mut mods = if method == PasteMethod::ShiftInsert {
        vec![]
    } else {
        vec![(KEY_LEFTCTRL, CONTROL_MASK)]
    };
    let key = if method == PasteMethod::ShiftInsert {
        KEY_INSERT
    } else {
        KEY_V
    };
    if shift {
        mods.push((KEY_LEFTSHIFT, SHIFT_MASK));
    }
    let mut steps = Vec::new();
    let mut mask = 0;
    for &(key, bit) in &mods {
        mask |= bit;
        steps.push(Step::Key(key, PRESSED));
        steps.push(Step::Modifiers(mask));
    }
    steps.push(Step::Key(key, PRESSED));
    steps.push(Step::Key(key, RELEASED));
    for &(key, bit) in mods.iter().rev() {
        mask &= !bit;
        steps.push(Step::Key(key, RELEASED));
        steps.push(Step::Modifiers(mask));
    }
    steps
}

/// The requests for one edge of a macro key. A modifier also reports the
/// mask it leaves, kept in `mask`.
fn key_steps(
    keys: &KeyTable,
    mask: &mut u32,
    key: &str,
    down: bool,
) -> Result<(Step, Option<Step>)> {
    let code = keys.code(key)?;
    let bit = match key {
        "shift" => SHIFT_MASK,
        "ctrl" => CONTROL_MASK,
        "alt" => ALT_MASK,
        "super" => SUPER_MASK,
        _ => 0,
    };
    let state = if down { PRESSED } else { RELEASED };
    if down {
        *mask |= bit;
    } else {
        *mask &= !bit;
    }
    Ok((
        Step::Key(code, state),
        (bit != 0).then_some(Step::Modifiers(*mask)),
    ))
}

/// Connection state: the seat keymap once `wl_keyboard.keymap` arrived.
#[derive(Default)]
struct State {
    keymap: Option<(OwnedFd, u32)>,
    /// Whether the seat has a keyboard to ask for.
    has_keyboard: bool,
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap { format, fd, size } = event {
            if format == WEnum::Value(KeymapFormat::XkbV1) && size > 0 {
                state.keymap = Some((fd, size));
            }
        }
    }
}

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

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            state.has_keyboard = capabilities.contains(wl_seat::Capability::Keyboard);
        }
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as wayland_client::Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as wayland_client::Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn unavailable(e: impl std::fmt::Display) -> Error {
    Error::Unavailable(format!("virtual keyboard: {e}"))
}

/// Whether the session compositor advertises the virtual keyboard manager.
/// Only reads the global list; no keyboard is created.
#[must_use]
pub fn available() -> bool {
    let Ok(conn) = Connection::connect_to_env() else {
        return false;
    };
    let Ok((globals, _queue)) = registry_queue_init::<State>(&conn) else {
        return false;
    };
    globals.contents().with_list(|list| {
        list.iter()
            .any(|global| global.interface == MANAGER_INTERFACE)
    })
}

/// Write `text` (NUL-terminated, as XKB expects) to an unlinked private
/// file and return it with its size.
fn keymap_file(text: &str) -> std::io::Result<(File, u32)> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let path = dir.join(format!("clipmonger-keymap-{}-{nanos}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let _ = std::fs::remove_file(&path);
    file.write_all(text.as_bytes())?;
    file.write_all(&[0])?;
    file.flush()?;
    let size =
        u32::try_from(text.len() + 1).map_err(|_| std::io::Error::other("keymap too large"))?;
    Ok((file, size))
}

/// The seat's current XKB keymap (fd and size), read from a temporary
/// `wl_keyboard`; `None` when the seat has no keyboard (asking for one is a
/// protocol error) or none arrives within [`KEYMAP_WAIT`].
fn seat_keymap(
    seat: &WlSeat,
    queue: &mut EventQueue<State>,
    state: &mut State,
) -> Option<(OwnedFd, u32)> {
    queue.roundtrip(state).ok()?;
    if !state.has_keyboard {
        return None;
    }
    let keyboard = seat.get_keyboard(&queue.handle(), ());
    let deadline = Instant::now() + KEYMAP_WAIT;
    for _ in 0..KEYMAP_ROUNDTRIPS {
        if state.keymap.is_some() || Instant::now() >= deadline {
            break;
        }
        if queue.roundtrip(state).is_err() {
            break;
        }
    }
    if keyboard.version() >= 3 {
        keyboard.release();
    }
    state.keymap.take()
}

/// The text of a keymap the seat sent.
fn keymap_string(fd: &OwnedFd, size: u32) -> Option<String> {
    let file = File::from(fd.try_clone().ok()?);
    let mut bytes = vec![0; usize::try_from(size).ok()?];
    file.read_exact_at(&mut bytes, 0).ok()?;
    bytes.truncate(bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()));
    String::from_utf8(bytes).ok()
}

/// The keys of the seat's current keymap, else of [`keymap_text`], for a
/// sender that uploads no keymap of its own.
pub(crate) fn seat_key_table() -> Result<KeyTable> {
    let conn = Connection::connect_to_env().map_err(unavailable)?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(unavailable)?;
    let seat: WlSeat = globals
        .bind(&queue.handle(), 1..=5, ())
        .map_err(unavailable)?;
    let text = seat_keymap(&seat, &mut queue, &mut State::default())
        .and_then(|(fd, size)| keymap_string(&fd, size));
    Ok(KeyTable::parse(&text.unwrap_or_else(keymap_text)))
}

/// One virtual keyboard with a keymap uploaded.
pub struct VirtualKeyboard {
    queue: EventQueue<State>,
    keyboard: ZwpVirtualKeyboardV1,
    started: Instant,
    keys: KeyTable,
    /// Modifiers held by macro keys.
    mask: u32,
    warmed: bool,
}

impl VirtualKeyboard {
    /// Connect to the session compositor, create a virtual keyboard on the
    /// first seat and upload the seat's current keymap (else
    /// [`keymap_text`]).
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] without a Wayland connection, without a seat,
    /// when the compositor does not offer `zwp_virtual_keyboard_manager_v1`,
    /// or when it rejects the keyboard (a protocol error ends the
    /// connection).
    pub fn connect() -> Result<Self> {
        let conn = Connection::connect_to_env().map_err(unavailable)?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(unavailable)?;
        let qh = queue.handle();
        let seat: WlSeat = globals.bind(&qh, 1..=5, ()).map_err(unavailable)?;
        let manager: ZwpVirtualKeyboardManagerV1 =
            globals.bind(&qh, 1..=1, ()).map_err(unavailable)?;
        let mut state = State::default();
        let seat_keymap = seat_keymap(&seat, &mut queue, &mut state);
        let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
        let format = u32::from(KeymapFormat::XkbV1);
        let keys = if let Some((fd, size)) = seat_keymap {
            keyboard.keymap(format, fd.as_fd(), size);
            queue.roundtrip(&mut state).map_err(unavailable)?;
            KeyTable::parse(&keymap_string(&fd, size).unwrap_or_default())
        } else {
            let text = keymap_text();
            let (file, size) = keymap_file(&text).map_err(unavailable)?;
            keyboard.keymap(format, file.as_fd(), size);
            queue.roundtrip(&mut state).map_err(unavailable)?;
            KeyTable::parse(&text)
        };
        Ok(Self {
            queue,
            keyboard,
            started: Instant::now(),
            keys,
            mask: 0,
            warmed: false,
        })
    }

    fn send(&self, step: Step) {
        match step {
            Step::Key(key, state) => {
                let time = u32::try_from(self.started.elapsed().as_millis()).unwrap_or(u32::MAX);
                self.keyboard.key(time, key, state);
            }
            Step::Modifiers(mask) => self.keyboard.modifiers(mask, 0, 0, 0),
        }
    }

    /// The first keys from a keyboard the seat has just switched to reach GTK3
    /// (native Wayland) before it has taken the switch in, and it drops them.
    /// A lone Shift tap (no text, no shortcut) makes the switch; what follows
    /// is sent once the client has settled.
    fn warm_up(&mut self) -> Result<()> {
        for state in [PRESSED, RELEASED] {
            self.send(Step::Key(KEY_LEFTSHIFT, state));
        }
        self.keyboard.modifiers(0, 0, 0, 0);
        self.queue
            .roundtrip(&mut State::default())
            .map_err(unavailable)?;
        std::thread::sleep(WARM_UP);
        Ok(())
    }

    /// Press and release the paste chord (`Ctrl+V`, or `Ctrl+Shift+V`),
    /// sending key events and the matching modifier state.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when the compositor connection fails.
    pub fn paste_chord(&mut self, shift: bool) -> Result<()> {
        self.paste_method(if shift {
            PasteMethod::CtrlShiftV
        } else {
            PasteMethod::CtrlV
        })
    }

    /// Send a resolved method, leaving the keyboard untouched for none.
    /// # Errors
    /// Returns an error when the compositor connection fails.
    pub fn paste_method(&mut self, method: PasteMethod) -> Result<()> {
        if method == PasteMethod::None {
            return Ok(());
        }
        self.warm_up()?;
        for step in method_steps(method) {
            self.send(step);
            self.queue.flush().map_err(unavailable)?;
            if matches!(step, Step::Key(..)) {
                std::thread::sleep(KEY_GAP);
            }
        }
        self.queue
            .roundtrip(&mut State::default())
            .map_err(unavailable)?;
        Ok(())
    }
}

/// Macro keys. The focused window gets them, so the caller watches the focus.
impl KeyInjector for VirtualKeyboard {
    fn check(&mut self, key: &str) -> Result<()> {
        self.keys.code(key).map(drop)
    }

    fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
        if !self.warmed {
            self.warm_up()?;
            self.warmed = true;
        }
        let (edge, mods) = key_steps(&self.keys, &mut self.mask, key, down)?;
        self.send(edge);
        if let Some(mods) = mods {
            self.send(mods);
        }
        self.queue
            .roundtrip(&mut State::default())
            .map_err(unavailable)?;
        std::thread::sleep(KEY_GAP);
        Ok(())
    }

    fn modifiers_held(&mut self) -> Result<Option<bool>> {
        Ok(None)
    }
}

impl Drop for VirtualKeyboard {
    fn drop(&mut self) {
        self.keyboard.destroy();
        let _ = self.queue.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_reports_modifier_masks_around_the_keys() {
        use Step::{Key, Modifiers};
        assert_eq!(
            chord_steps(false),
            [
                Key(29, 1),
                Modifiers(4),
                Key(47, 1),
                Key(47, 0),
                Key(29, 0),
                Modifiers(0),
            ]
        );
        assert_eq!(
            chord_steps(true),
            [
                Key(29, 1),
                Modifiers(4),
                Key(42, 1),
                Modifiers(5),
                Key(47, 1),
                Key(47, 0),
                Key(42, 0),
                Modifiers(4),
                Key(29, 0),
                Modifiers(0),
            ]
        );
    }

    #[test]
    fn keymap_file_is_nul_terminated() {
        use std::io::{Read as _, Seek as _};
        let (mut file, size) = keymap_file("xkb_keymap {};").unwrap();
        assert_eq!(size, 15);
        file.rewind().unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"xkb_keymap {};\0");
    }
}

#[cfg(test)]
mod method_tests {
    use super::*;
    use clipmonger_platform::paste_policy::PasteMethod;
    #[test]
    fn configured_method_selects_shift_insert_and_none() {
        assert_eq!(
            method_steps(PasteMethod::ShiftInsert),
            [
                Step::Key(42, 1),
                Step::Modifiers(1),
                Step::Key(110, 1),
                Step::Key(110, 0),
                Step::Key(42, 0),
                Step::Modifiers(0)
            ]
        );
        assert_eq!(method_steps(PasteMethod::None), Vec::<Step>::new());
        assert!(keymap_text().contains("Insert"));
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use clipmonger_platform::chord::parse;
    use clipmonger_platform::keys::{send_strokes, KeyStroke};

    struct Fake {
        keys: KeyTable,
        mask: u32,
        sent: Vec<Step>,
    }

    impl KeyInjector for Fake {
        fn check(&mut self, key: &str) -> Result<()> {
            self.keys.code(key).map(drop)
        }

        fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
            let (edge, mods) = key_steps(&self.keys, &mut self.mask, key, down)?;
            self.sent.push(edge);
            self.sent.extend(mods);
            Ok(())
        }

        fn modifiers_held(&mut self) -> Result<Option<bool>> {
            Ok(None)
        }
    }

    #[test]
    fn modifiers_are_reported_as_masks_around_the_key() {
        use Step::{Key, Modifiers};
        let mut fake = Fake {
            keys: KeyTable::parse(&keymap_text()),
            mask: 0,
            sent: Vec::new(),
        };
        let stroke = KeyStroke::from(&parse("alt+super+ArrowLeft").unwrap());
        assert_eq!(send_strokes(&mut fake, &[stroke], || true).unwrap(), 1);
        assert_eq!(
            fake.sent,
            [
                Key(56, 1),
                Modifiers(8),
                Key(125, 1),
                Modifiers(72),
                Key(105, 1),
                Key(105, 0),
                Key(125, 0),
                Modifiers(8),
                Key(56, 0),
                Modifiers(0),
            ]
        );
    }
}
