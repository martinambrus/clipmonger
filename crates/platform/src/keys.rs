//! Keys a macro presses into its paste target. A key left down, or a key that
//! lands in another window, does real damage, so every backend sends through
//! the one loop here: all keys are checked before the first press, the caller
//! is asked before every stroke, and whatever was pressed is released on every
//! way out.

use std::time::{Duration, Instant};

use crate::chord::Chord;
use crate::paste_policy::PasteMethod;
use crate::types::{Error, Result};

/// Most strokes one call sends.
pub const MAX_STROKES: usize = 200;
/// Longest one call may take, waits included.
pub const SEND_LIMIT: Duration = Duration::from_secs(10);
/// How long the user's own modifiers may stay held before a stroke.
pub const MODIFIER_WAIT: Duration = Duration::from_secs(2);
/// Pause between two strokes.
pub const KEY_GAP: Duration = Duration::from_millis(12);
const POLL: Duration = Duration::from_millis(10);

/// Modifiers held while a key is pressed.
#[allow(clippy::struct_excessive_bools)] // one per modifier key, any combination
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

/// One key press with its modifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStroke {
    /// Key name as [`crate::chord::parse`] spells it (`a`, `Tab`, `ArrowUp`).
    pub key: String,
    pub mods: Mods,
}

impl From<&Chord> for KeyStroke {
    fn from(chord: &Chord) -> Self {
        let has = |name: &str| chord.mods.iter().any(|held| held == name);
        Self {
            key: chord.key.clone(),
            mods: Mods {
                ctrl: has("ctrl"),
                alt: has("alt"),
                shift: has("shift"),
                super_key: has("super"),
            },
        }
    }
}

/// A backend's way of pressing keys. `key` is a canonical key name or one of
/// `ctrl`, `alt`, `shift`, `super`.
pub trait KeyInjector {
    /// Check that `key` can be sent, before anything is pressed.
    ///
    /// # Errors
    /// Returns why the key cannot be sent.
    fn check(&mut self, key: &str) -> Result<()>;

    /// Press (`down`) or release one key.
    ///
    /// # Errors
    /// Returns an error when the event cannot be sent.
    fn set_key(&mut self, key: &str, down: bool) -> Result<()>;

    /// Whether the user holds a modifier; `None` where that cannot be seen.
    ///
    /// # Errors
    /// Returns an error when the keyboard state cannot be queried.
    fn modifiers_held(&mut self) -> Result<Option<bool>>;
}

/// Why a sequence failed, and how many strokes had been sent by then.
#[derive(Debug, thiserror::Error)]
#[error("key sequence failed after {sent} strokes: {error}")]
pub struct SendError {
    pub sent: usize,
    pub error: Error,
}

/// Send `strokes` in order and return how many were sent. `keep_going` says
/// whether the target still has the focus and nothing asked to stop; fewer
/// strokes than given means it said no.
///
/// # Errors
/// Nothing is pressed when there are more than [`MAX_STROKES`] or a key cannot
/// be sent. Also fails when modifiers stay held, [`SEND_LIMIT`] passes or an
/// event cannot be sent.
pub fn send_strokes(
    injector: &mut impl KeyInjector,
    strokes: &[KeyStroke],
    keep_going: impl FnMut() -> bool,
) -> std::result::Result<usize, SendError> {
    send_within(injector, strokes, keep_going, SEND_LIMIT)
}

fn send_within<I: KeyInjector>(
    injector: &mut I,
    strokes: &[KeyStroke],
    mut keep_going: impl FnMut() -> bool,
    limit: Duration,
) -> std::result::Result<usize, SendError> {
    let deadline = Instant::now() + limit;
    let refuse = |error| SendError { sent: 0, error };
    if strokes.len() > MAX_STROKES {
        return Err(refuse(Error::Unsupported(format!(
            "more than {MAX_STROKES} key strokes"
        ))));
    }
    for stroke in strokes {
        for name in names(stroke) {
            injector.check(name).map_err(refuse)?;
        }
    }
    for (sent, stroke) in strokes.iter().enumerate() {
        let fail = |error| SendError { sent, error };
        if sent > 0 {
            std::thread::sleep(KEY_GAP);
        }
        let held_until = Instant::now() + MODIFIER_WAIT;
        while injector.modifiers_held().map_err(fail)? == Some(true) {
            if !keep_going() {
                return Ok(sent);
            }
            if Instant::now() >= held_until.min(deadline) {
                return Err(fail(Error::Denied("modifiers remained held".into())));
            }
            std::thread::sleep(POLL);
        }
        if Instant::now() >= deadline {
            return Err(fail(Error::Denied("key sequence took too long".into())));
        }
        if !keep_going() {
            return Ok(sent);
        }
        press(injector, stroke).map_err(fail)?;
    }
    Ok(strokes.len())
}

/// The keys of a stroke in the order they go down.
fn names(stroke: &KeyStroke) -> impl Iterator<Item = &str> {
    let Mods {
        ctrl,
        alt,
        shift,
        super_key,
    } = stroke.mods;
    [
        (ctrl, "ctrl"),
        (alt, "alt"),
        (shift, "shift"),
        (super_key, "super"),
    ]
    .into_iter()
    .filter_map(|(held, name)| held.then_some(name))
    .chain(std::iter::once(stroke.key.as_str()))
}

/// Keys that are down. Dropping it releases them, also during a panic.
struct Down<'a, I: KeyInjector> {
    injector: &'a mut I,
    keys: Vec<&'a str>,
}

impl<I: KeyInjector> Down<'_, I> {
    /// Release every key, last pressed first, and return the first failure.
    fn release(&mut self) -> Result<()> {
        let mut outcome = Ok(());
        while let Some(key) = self.keys.pop() {
            outcome = outcome.and(self.injector.set_key(key, false));
        }
        outcome
    }
}

impl<I: KeyInjector> Drop for Down<'_, I> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn press<'a, I: KeyInjector>(injector: &'a mut I, stroke: &'a KeyStroke) -> Result<()> {
    let mut down = Down {
        injector,
        keys: Vec::new(),
    };
    for name in names(stroke) {
        // Noted first: a press that reports failure may still have arrived.
        down.keys.push(name);
        down.injector.set_key(name, true)?;
    }
    down.release()
}

/// The chord that copies in a target that pastes with `method`. In a terminal
/// Ctrl+C interrupts the program, so it follows the paste chord.
#[must_use]
pub fn copy_chord(method: PasteMethod) -> KeyStroke {
    copy_chord_for(method, cfg!(target_os = "macos"))
}

fn copy_chord_for(method: PasteMethod, mac: bool) -> KeyStroke {
    let mut mods = Mods::default();
    let mut key = "c";
    if mac {
        mods.super_key = true;
    } else {
        mods.ctrl = true;
        match method {
            PasteMethod::CtrlShiftV => mods.shift = true,
            PasteMethod::ShiftInsert => key = "Insert",
            PasteMethod::CtrlV | PasteMethod::Type | PasteMethod::None => {}
        }
    }
    KeyStroke {
        key: key.to_string(),
        mods,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chord::parse;
    use crate::paste_policy::{check_target, check_target_window};
    use crate::types::{AppId, PasteTarget, PlatformHandle};

    #[derive(Default)]
    struct Fake {
        events: Vec<(String, bool)>,
        unknown: Option<&'static str>,
        fail_press: Option<&'static str>,
        panic_press: Option<&'static str>,
        /// Queries that still report a held modifier.
        held: usize,
    }

    impl KeyInjector for Fake {
        fn check(&mut self, key: &str) -> Result<()> {
            if self.unknown == Some(key) {
                return Err(Error::Unsupported(key.into()));
            }
            Ok(())
        }

        fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
            assert!(!(down && self.panic_press == Some(key)), "press panicked");
            self.events.push((key.into(), down));
            if down && self.fail_press == Some(key) {
                return Err(Error::Io("press failed".into()));
            }
            Ok(())
        }

        fn modifiers_held(&mut self) -> Result<Option<bool>> {
            let held = self.held > 0;
            self.held = self.held.saturating_sub(1);
            Ok(Some(held))
        }
    }

    impl Fake {
        fn log(&self) -> String {
            let events: Vec<String> = self
                .events
                .iter()
                .map(|(key, down)| format!("{}{key}", if *down { '+' } else { '-' }))
                .collect();
            events.join(" ")
        }
    }

    fn strokes(chords: &[&str]) -> Vec<KeyStroke> {
        chords
            .iter()
            .map(|chord| KeyStroke::from(&parse(chord).unwrap()))
            .collect()
    }

    #[test]
    fn modifiers_go_down_around_their_key() {
        let mut fake = Fake::default();
        let sent = send_strokes(&mut fake, &strokes(&["a", "ctrl+shift+Tab"]), || true);
        assert_eq!(sent.unwrap(), 2);
        assert_eq!(fake.log(), "+a -a +ctrl +shift +Tab -Tab -shift -ctrl");
    }

    #[test]
    fn a_key_that_cannot_be_sent_refuses_before_any_press() {
        for unknown in ["F5", "super"] {
            let mut fake = Fake {
                unknown: Some(unknown),
                ..Fake::default()
            };
            let error = send_strokes(&mut fake, &strokes(&["a", "super+F5"]), || true).unwrap_err();
            assert_eq!(error.sent, 0);
            assert_eq!(fake.log(), "");
        }
    }

    #[test]
    fn a_failed_press_releases_what_went_down() {
        let mut fake = Fake {
            fail_press: Some("b"),
            ..Fake::default()
        };
        let error = send_strokes(&mut fake, &strokes(&["a", "ctrl+b", "c"]), || true).unwrap_err();
        assert_eq!(error.sent, 1);
        assert_eq!(fake.log(), "+a -a +ctrl +b -b -ctrl");
    }

    #[test]
    fn a_panic_releases_what_went_down() {
        let mut fake = Fake {
            panic_press: Some("b"),
            ..Fake::default()
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            send_strokes(&mut fake, &strokes(&["ctrl+shift+b"]), || true)
        }));
        assert!(outcome.is_err());
        assert_eq!(fake.log(), "+ctrl +shift -b -shift -ctrl");
    }

    #[test]
    fn a_stop_halfway_sends_nothing_more() {
        let mut fake = Fake::default();
        let mut asked = 0;
        let sent = send_strokes(&mut fake, &strokes(&["a", "b", "c", "d"]), || {
            asked += 1;
            asked <= 2
        });
        assert_eq!(sent.unwrap(), 2);
        assert_eq!(asked, 3);
        assert_eq!(fake.log(), "+a -a +b -b");
    }

    #[test]
    fn more_than_the_cap_is_refused_whole() {
        let mut fake = Fake::default();
        let many = vec![strokes(&["a"]).remove(0); MAX_STROKES + 1];
        assert!(send_strokes(&mut fake, &many, || true).is_err());
        assert_eq!(fake.log(), "");
        // Short sleeps take several times as long on a busy Mac.
        let limit = Duration::from_secs(120);
        let sent = send_within(&mut fake, &many[..MAX_STROKES], || true, limit);
        assert_eq!(sent.unwrap(), MAX_STROKES);
    }

    #[test]
    fn held_modifiers_are_waited_for() {
        let mut fake = Fake {
            held: 3,
            ..Fake::default()
        };
        assert_eq!(
            send_strokes(&mut fake, &strokes(&["a"]), || true).unwrap(),
            1
        );
        assert_eq!((fake.held, fake.log().as_str()), (0, "+a -a"));
    }

    #[test]
    fn modifiers_held_too_long_press_nothing() {
        let mut fake = Fake {
            held: usize::MAX,
            ..Fake::default()
        };
        let started = Instant::now();
        let error = send_strokes(&mut fake, &strokes(&["a"]), || true).unwrap_err();
        assert!(started.elapsed() >= MODIFIER_WAIT);
        assert!(matches!(error.error, Error::Denied(_)));
        assert_eq!(fake.log(), "");
    }

    #[test]
    fn a_stop_ends_the_wait_for_modifiers() {
        let mut fake = Fake {
            held: usize::MAX,
            ..Fake::default()
        };
        assert_eq!(
            send_strokes(&mut fake, &strokes(&["a"]), || false).unwrap(),
            0
        );
        assert_eq!(fake.log(), "");
    }

    #[test]
    fn the_time_limit_stops_the_sequence() {
        let mut fake = Fake::default();
        let limit = Duration::from_millis(30);
        let error = send_within(&mut fake, &strokes(&["a"; 20]), || true, limit).unwrap_err();
        assert!((1..20).contains(&error.sent), "{}", error.sent);
        assert_eq!(fake.events.len(), 2 * error.sent);
    }

    #[test]
    fn the_copy_chord_follows_the_paste_method() {
        let chord = |text| KeyStroke::from(&parse(text).unwrap());
        for (method, expected) in [
            (PasteMethod::CtrlV, "ctrl+c"),
            (PasteMethod::Type, "ctrl+c"),
            (PasteMethod::None, "ctrl+c"),
            (PasteMethod::CtrlShiftV, "ctrl+shift+c"),
            (PasteMethod::ShiftInsert, "ctrl+Insert"),
        ] {
            assert_eq!(copy_chord_for(method, false), chord(expected));
            assert_eq!(copy_chord_for(method, true), chord("cmd+c"));
        }
    }

    #[test]
    fn a_new_title_is_still_the_same_window() {
        let captured = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 1,
            handle: PlatformHandle::X11Window(7),
            captured_ms: 0,
        };
        let renamed = PasteTarget {
            window_title_hash: 2,
            ..captured.clone()
        };
        assert!(check_target(&captured, Some(&renamed)).is_err());
        assert!(check_target_window(&captured, Some(&renamed)).is_ok());
        let other_window = PasteTarget {
            handle: PlatformHandle::X11Window(8),
            ..renamed.clone()
        };
        let mut other_app = renamed;
        other_app.app.exe = "terminal".into();
        assert!(check_target_window(&captured, Some(&other_window)).is_err());
        assert!(check_target_window(&captured, Some(&other_app)).is_err());
        assert!(check_target_window(&captured, None).is_err());
    }
}
