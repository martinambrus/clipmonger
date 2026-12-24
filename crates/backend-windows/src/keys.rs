//! Macro keys over `SendInput`: canonical names to virtual keys (pure), and
//! the sender for one target window.
//!
//! Windows drops input sent to an elevated window without an error, and the
//! elevated helper only types text and the paste chord, so both that and a
//! target that is not in front are refused before the first press.

use clipmonger_platform::types::{Error, Result};

use crate::foreground::Integrity;

/// `KEYEVENTF_EXTENDEDKEY`.
const EXTENDED: u32 = 1;
/// `KEYEVENTF_KEYUP`.
const KEY_UP: u32 = 2;

/// One virtual key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualKey {
    /// `VK_*` code.
    pub code: u16,
    /// Whether the key is on the extended part of the keyboard. Without the
    /// flag the arrows and their neighbours are the numeric pad's, and Num
    /// Lock cancels a held Shift.
    pub extended: bool,
}

/// The virtual key of a canonical key name or modifier. Letter and digit keys
/// are the layout's own; punctuation is asked of `scan`
/// (`VkKeyScanExW` of the target's layout), as its keys differ by layout.
///
/// # Errors
///
/// [`Error::Unsupported`] for unknown names and punctuation the layout only
/// has with a modifier or not at all.
pub fn virtual_key(key: &str, scan: impl FnOnce(char) -> i16) -> Result<VirtualKey> {
    let bad = || Error::Unsupported(format!("unsupported key '{key}'"));
    let plain = |code| {
        Ok(VirtualKey {
            code,
            extended: false,
        })
    };
    let extended = |code| {
        Ok(VirtualKey {
            code,
            extended: true,
        })
    };
    if let &[letter @ b'a'..=b'z'] = key.as_bytes() {
        return plain(u16::from(letter.to_ascii_uppercase()));
    }
    if let Some(digit) = key.strip_prefix("Digit") {
        return match digit.as_bytes() {
            &[d @ b'0'..=b'9'] => plain(u16::from(d)),
            _ => Err(bad()),
        };
    }
    if let Some(n) = key.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
        // VK_F1..VK_F24.
        return match n {
            1..=24 => plain(0x70 + n - 1),
            _ => Err(bad()),
        };
    }
    let punctuation = match key {
        "ctrl" => return plain(0x11),
        "alt" => return plain(0x12),
        "shift" => return plain(0x10),
        "super" => return extended(0x5b),
        "Backspace" => return plain(0x08),
        "Tab" => return plain(0x09),
        "Enter" => return plain(0x0d),
        "Escape" => return plain(0x1b),
        "Space" => return plain(0x20),
        "PageUp" => return extended(0x21),
        "PageDown" => return extended(0x22),
        "End" => return extended(0x23),
        "Home" => return extended(0x24),
        "ArrowLeft" => return extended(0x25),
        "ArrowUp" => return extended(0x26),
        "ArrowRight" => return extended(0x27),
        "ArrowDown" => return extended(0x28),
        "Insert" => return extended(0x2d),
        "Delete" => return extended(0x2e),
        "Comma" => ',',
        "Period" => '.',
        "Slash" => '/',
        "Semicolon" => ';',
        "Quote" => '\'',
        "Backquote" => '`',
        "Backslash" => '\\',
        "Minus" => '-',
        "Equal" => '=',
        "BracketLeft" => '[',
        "BracketRight" => ']',
        _ => return Err(bad()),
    };
    // -1 also has a high byte, so it is refused with the shifted characters.
    match scan(punctuation).to_le_bytes() {
        [code, 0] => plain(u16::from(code)),
        _ => Err(Error::Unsupported(format!(
            "no key for '{key}' on this keyboard"
        ))),
    }
}

/// The `(virtual key, flags)` of one edge.
#[cfg_attr(not(windows), allow(dead_code))]
fn key_event(key: VirtualKey, down: bool) -> (u16, u32) {
    let mut flags = if key.extended { EXTENDED } else { 0 };
    if !down {
        flags |= KEY_UP;
    }
    (key.code, flags)
}

/// Refuse a target that keys sent now would not reach.
///
/// # Errors
///
/// [`Error::Denied`] when the target is not in front, or runs elevated and we
/// do not.
pub fn check_reachable(in_front: bool, target: Integrity, own: Integrity) -> Result<()> {
    if !in_front {
        return Err(Error::Denied(
            "cannot send keys: the window is not in front".to_string(),
        ));
    }
    if target == Integrity::High && own != Integrity::High {
        return Err(Error::Denied(
            "cannot send keys to a program running as administrator".to_string(),
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub use sender::WinKeys;

#[cfg(windows)]
mod sender {
    use std::time::Duration;

    use clipmonger_platform::keys::KeyInjector;
    use clipmonger_platform::types::{Error, PasteTarget, PlatformHandle, Result};

    use super::{check_reachable, key_event, virtual_key, VirtualKey};
    use crate::foreground::{current_process_integrity, target_integrity};
    use crate::sys;

    /// Keys for one target window.
    pub struct WinKeys {
        hwnd: i64,
    }

    impl WinKeys {
        /// Keys for `target`.
        ///
        /// # Errors
        ///
        /// [`Error::Unsupported`] when `target` is not a window.
        pub fn new(target: &PasteTarget) -> Result<Self> {
            match target.handle {
                PlatformHandle::WinHwnd(hwnd) => Ok(Self { hwnd }),
                _ => Err(Error::Unsupported("not a window target".to_string())),
            }
        }

        /// Whether the target's layout has `key`, asked before it is in front.
        #[must_use]
        pub fn can_send(&self, key: &str) -> bool {
            self.key(key).is_ok()
        }

        fn key(&self, key: &str) -> Result<VirtualKey> {
            virtual_key(key, |ch| sys::key_for_char(ch, self.hwnd))
        }
    }

    impl KeyInjector for WinKeys {
        fn check(&mut self, key: &str) -> Result<()> {
            let in_front = sys::foreground_hwnd().is_some_and(|hwnd| hwnd as i64 == self.hwnd);
            check_reachable(
                in_front,
                target_integrity(&PlatformHandle::WinHwnd(self.hwnd)),
                current_process_integrity(),
            )?;
            self.key(key).map(drop)
        }

        fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
            sys::send_key_events(&[key_event(self.key(key)?, down)]).map_err(Error::Io)
        }

        fn modifiers_held(&mut self) -> Result<Option<bool>> {
            match sys::wait_modifiers_released(Duration::ZERO) {
                Ok(()) => Ok(Some(false)),
                Err(Error::Denied(_)) => Ok(Some(true)),
                Err(error) => Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipmonger_platform::chord::parse;
    use clipmonger_platform::keys::{send_strokes, KeyInjector, KeyStroke};

    /// The US layout's answers.
    fn us(ch: char) -> i16 {
        match ch {
            ';' => 0xba,
            '=' => 0xbb,
            ',' => 0xbc,
            '-' => 0xbd,
            '.' => 0xbe,
            '/' => 0xbf,
            '`' => 0xc0,
            '[' => 0xdb,
            '\\' => 0xdc,
            ']' => 0xdd,
            '\'' => 0xde,
            _ => -1,
        }
    }

    fn every_key() -> Vec<String> {
        let mut keys: Vec<String> = ('a'..='z').map(String::from).collect();
        keys.extend((0..10).map(|n| format!("Digit{n}")));
        keys.extend((1..=24).map(|n| format!("F{n}")));
        keys.extend(
            [
                "Space",
                "Tab",
                "Enter",
                "Escape",
                "Backspace",
                "Delete",
                "Insert",
                "Home",
                "End",
                "PageUp",
                "PageDown",
                "ArrowUp",
                "ArrowDown",
                "ArrowLeft",
                "ArrowRight",
                "Comma",
                "Period",
                "Slash",
                "Semicolon",
                "Quote",
                "Backquote",
                "Backslash",
                "Minus",
                "Equal",
                "BracketLeft",
                "BracketRight",
            ]
            .map(String::from),
        );
        keys
    }

    #[test]
    fn every_canonical_key_has_a_virtual_key() {
        let mut seen = std::collections::HashSet::new();
        for key in every_key() {
            assert_eq!(parse(&key).unwrap().key, key, "not canonical");
            let found = virtual_key(&key, us).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert!(seen.insert(found.code), "{key} shares a code");
        }
        for modifier in ["ctrl", "alt", "shift", "super"] {
            assert!(virtual_key(modifier, us).is_ok(), "{modifier}");
        }
        for unknown in ["F25", "F0", "Digit", "A", "hyper"] {
            assert!(virtual_key(unknown, us).is_err(), "{unknown}");
        }
    }

    #[test]
    fn navigation_keys_are_the_extended_ones() {
        let extended: Vec<String> = every_key()
            .into_iter()
            .filter(|key| virtual_key(key, us).unwrap().extended)
            .collect();
        assert_eq!(
            extended,
            [
                "Delete",
                "Insert",
                "Home",
                "End",
                "PageUp",
                "PageDown",
                "ArrowUp",
                "ArrowDown",
                "ArrowLeft",
                "ArrowRight"
            ]
        );
    }

    #[test]
    fn punctuation_follows_the_layout_and_is_refused_when_shifted() {
        assert_eq!(virtual_key("Period", |_| 0xbc).unwrap().code, 0xbc);
        assert!(virtual_key("Period", |_| 0x01be).is_err());
        assert!(virtual_key("Period", |_| -1).is_err());
    }

    struct Fake {
        target: Integrity,
        in_front: bool,
        sent: Vec<(u16, u32)>,
    }

    impl KeyInjector for Fake {
        fn check(&mut self, key: &str) -> Result<()> {
            check_reachable(self.in_front, self.target, Integrity::Medium)?;
            virtual_key(key, us).map(drop)
        }

        fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
            self.sent.push(key_event(virtual_key(key, us)?, down));
            Ok(())
        }

        fn modifiers_held(&mut self) -> Result<Option<bool>> {
            Ok(Some(false))
        }
    }

    #[test]
    fn unreachable_targets_are_refused_before_any_press() {
        let stroke = [KeyStroke::from(&parse("ctrl+Home").unwrap())];
        for (in_front, target) in [(false, Integrity::Medium), (true, Integrity::High)] {
            let mut fake = Fake {
                target,
                in_front,
                sent: Vec::new(),
            };
            let error = send_strokes(&mut fake, &stroke, || true).unwrap_err();
            assert!(matches!(error.error, Error::Denied(_)));
            assert_eq!(fake.sent, []);
        }
        let mut fake = Fake {
            target: Integrity::Unknown,
            in_front: true,
            sent: Vec::new(),
        };
        assert_eq!(send_strokes(&mut fake, &stroke, || true).unwrap(), 1);
        assert_eq!(fake.sent, [(0x11, 0), (0x24, 1), (0x24, 3), (0x11, 2)]);
    }
}
