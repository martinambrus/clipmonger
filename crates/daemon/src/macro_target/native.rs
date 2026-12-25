//! Windows and macOS: both can say which window is in front and take keys for
//! it, so one target serves both over the calls of a [`Desktop`].

use std::time::{Duration, Instant};

use clipmonger_platform::keys::{copy_chord, KeyStroke};
use clipmonger_platform::paste_policy::PasteMethod;
use clipmonger_platform::types::{PasteTarget, PlatformHandle};

use super::{Demands, Fail, MacroTarget, Payloads, Step, StepError, BAD_KEY, NO_TARGET, PASTE_OFF};
use crate::DaemonState;

/// How long a window of ours may take to leave: the popup or the question.
const CLOSING_WAIT: Duration = Duration::from_millis(750);
const RETURN_WAIT: Duration = Duration::from_secs(5);
/// How long the system has to move the focus back by itself.
const RETURN_GRACE: Duration = Duration::from_millis(400);
/// How long the keys that started the macro may stay held.
const RELEASE_WAIT: Duration = Duration::from_secs(5);
const PASTE_RELEASE_WAIT: Duration = Duration::from_millis(750);
const POLL: Duration = Duration::from_millis(25);

/// Why the system drops keys meant for a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))] // Each system has only its own.
pub(crate) enum Blocker {
    Elevated,
    SecureInput,
    Accessibility,
}

impl Blocker {
    fn refusal(self) -> Fail {
        match self {
            Self::Elevated => Fail::new(
                "elevated",
                "The window runs as administrator, and Clipmonger cannot type into it.",
            ),
            Self::SecureInput => Fail::new(
                "secure_input",
                "Secure input is on (a password field or Secure Keyboard Entry), \
                 so keys cannot be sent.",
            ),
            Self::Accessibility => Fail::new(
                "accessibility",
                "Clipmonger needs the Accessibility permission to type. \
                 Allow it in System Settings.",
            ),
        }
    }
}

/// What the target needs of the system.
pub(crate) trait Desktop: Send {
    /// How long a paste takes to be read, beyond what the runner waits.
    fn dwell(&self) -> Duration;
    fn front(&self) -> Option<PasteTarget>;
    /// The window or program that keys sent now would reach.
    fn focus(&self) -> Option<PlatformHandle>;
    /// Remember which window of `target` takes the keys, where
    /// [`Self::focus`] names only the program.
    fn note_window(&mut self, _target: &PasteTarget) {}
    /// Whether that window still takes the keys of the program.
    fn same_window(&self, _target: &PasteTarget) -> bool {
        true
    }
    fn target(&self, window: u64) -> Option<PasteTarget>;
    /// Whether `window` is somewhere to type, not the desktop or a panel.
    fn usable(&self, window: &PasteTarget) -> bool;
    fn blocker(&self, window: &PasteTarget) -> Option<Blocker>;
    fn can_send(&self, window: &PasteTarget, key: &str) -> bool;
    fn activate(&self, window: &PasteTarget);
    fn modifiers_released(&self, wait: Duration) -> bool;
    /// `None` when a key could not be sent.
    fn send(
        &self,
        window: &PasteTarget,
        strokes: &[KeyStroke],
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<usize>;
    fn method(&self, state: &DaemonState, window: &PasteTarget) -> PasteMethod;
    fn save(&mut self, state: &DaemonState) -> bool;
    fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> bool;
    fn paste(
        &mut self,
        state: &DaemonState,
        window: &PasteTarget,
        method: PasteMethod,
        payloads: &[(String, Vec<u8>)],
    ) -> bool;
    fn copied(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]);
    fn restore(&mut self, state: &DaemonState, value: Option<Payloads>);
    /// The run is over: let go of what [`Self::save`] kept.
    fn forget(&mut self) {}
}

fn ours(window: &PasteTarget) -> bool {
    let exe = window.app.exe.to_ascii_lowercase();
    let name = exe.strip_suffix(".exe").unwrap_or(&exe);
    [
        "clipmonger",
        "clipmonger-ui",
        "clipmonger-daemon",
        "com.martinambrus.clipmonger",
    ]
    .contains(&name)
}

/// The window in front, waiting up to `wait` for one of our own, or a panel
/// that had the focus meanwhile, to leave. One that stays is the target after
/// all, as for a hotkey pressed in Settings.
fn window_behind_ours(
    mut front: impl FnMut() -> Option<PasteTarget>,
    usable: impl Fn(&PasteTarget) -> bool,
    wait: Duration,
) -> Option<PasteTarget> {
    let deadline = Instant::now() + wait;
    loop {
        let window = front();
        let other = window
            .as_ref()
            .is_some_and(|window| !ours(window) && usable(window));
        if other || Instant::now() >= deadline {
            return window;
        }
        std::thread::sleep(POLL);
    }
}

/// Whether our question has left the front.
fn returned_to(front: Option<&PasteTarget>, target: &PasteTarget) -> bool {
    front.is_some_and(|window| window.handle == target.handle || !ours(window))
}

/// Whether keys sent now reach `target`.
fn in_front(desktop: &impl Desktop, target: &PasteTarget) -> bool {
    desktop.focus().as_ref() == Some(&target.handle) && desktop.same_window(target)
}

pub(crate) struct NativeTarget<D> {
    desktop: D,
    target: Option<PasteTarget>,
    method: PasteMethod,
    saved: bool,
    pasted_at: Option<Instant>,
}

impl<D: Desktop> NativeTarget<D> {
    pub(crate) fn new(desktop: D, window: Option<u64>) -> Self {
        let target = match window {
            Some(window) => desktop.target(window),
            None => window_behind_ours(
                || desktop.front(),
                |window| desktop.usable(window),
                CLOSING_WAIT,
            ),
        };
        Self {
            desktop,
            target,
            method: PasteMethod::CtrlV,
            saved: false,
            pasted_at: None,
        }
    }
}

impl<D: Desktop> MacroTarget for NativeTarget<D> {
    fn check(&mut self, state: &DaemonState, demands: &Demands<'_>) -> Result<(), Fail> {
        if !demands.input {
            return Ok(());
        }
        let target = self
            .target
            .as_ref()
            .filter(|target| self.desktop.usable(target))
            .ok_or(NO_TARGET)?;
        if let Some(blocker) = self.desktop.blocker(target) {
            return Err(blocker.refusal());
        }
        self.method = self.desktop.method(state, target);
        if (demands.paste || demands.copy) && self.method == PasteMethod::None {
            return Err(PASTE_OFF);
        }
        self.desktop.note_window(target);
        let copy = demands.copy.then(|| copy_chord(self.method));
        for stroke in demands.keys.iter().chain(&copy) {
            let mods = stroke.mods;
            let held = [
                (mods.ctrl, "ctrl"),
                (mods.alt, "alt"),
                (mods.shift, "shift"),
                (mods.super_key, "super"),
            ];
            let held = held.iter().filter(|(on, _)| *on).map(|(_, name)| *name);
            for key in held.chain([stroke.key.as_str()]) {
                if !self.desktop.can_send(target, key) {
                    return Err(BAD_KEY);
                }
            }
        }
        Ok(())
    }

    // Closing the question takes a moment, and the focus may not come back by
    // itself. `ready` has the last word.
    fn returned(&mut self, _: &DaemonState, keep_going: &mut dyn FnMut() -> bool) -> Step {
        let Some(target) = self.target.as_ref() else {
            return Ok(());
        };
        let asked = Instant::now();
        while keep_going()
            && asked.elapsed() < RETURN_WAIT
            && !returned_to(self.desktop.front().as_ref(), target)
        {
            if asked.elapsed() >= RETURN_GRACE {
                self.desktop.activate(target);
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    fn ready(&mut self, state: &DaemonState) -> Step {
        if !self.desktop.modifiers_released(RELEASE_WAIT) {
            return Err(StepError::Failed);
        }
        if !self.focused(state) {
            let target = self.target.as_ref().ok_or(StepError::Failed)?;
            self.desktop.activate(target);
        }
        self.focused(state).then_some(()).ok_or(StepError::Focus)
    }

    fn focused(&mut self, _: &DaemonState) -> bool {
        self.target
            .as_ref()
            .is_some_and(|target| in_front(&self.desktop, target))
    }

    fn program(&self) -> Option<String> {
        self.target.as_ref().map(|target| target.app.exe.clone())
    }

    fn save(&mut self, state: &DaemonState) -> Step {
        if !self.saved {
            if !self.desktop.save(state) {
                return Err(StepError::Failed);
            }
            self.saved = true;
        }
        Ok(())
    }

    fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step {
        self.save(state)?;
        self.desktop
            .write(state, payloads)
            .then_some(())
            .ok_or(StepError::Failed)
    }

    fn paste(
        &mut self,
        state: &DaemonState,
        payloads: &[(String, Vec<u8>)],
        keep_going: &dyn Fn() -> bool,
    ) -> Step {
        self.save(state)?;
        if !self.desktop.modifiers_released(PASTE_RELEASE_WAIT) {
            return Err(StepError::Failed);
        }
        if !keep_going() {
            return Err(StepError::Failed);
        }
        if !self.focused(state) {
            return Err(StepError::Focus);
        }
        let target = self.target.as_ref().ok_or(StepError::Failed)?;
        let pasted = self.desktop.paste(state, target, self.method, payloads);
        self.pasted_at = Some(Instant::now());
        if pasted {
            Ok(())
        } else if self.focused(state) {
            Err(StepError::Failed)
        } else {
            Err(StepError::Focus)
        }
    }

    fn settle(&mut self, _: &DaemonState) {
        if let Some(at) = self.pasted_at {
            std::thread::sleep(self.desktop.dwell().saturating_sub(at.elapsed()));
        }
    }

    fn send(
        &mut self,
        state: &DaemonState,
        strokes: &[KeyStroke],
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Step<usize> {
        let target = self.target.as_ref().ok_or(StepError::Failed)?;
        let sent = self.desktop.send(target, strokes, &mut || {
            keep_going() && in_front(&self.desktop, target)
        });
        match sent {
            Some(sent) => Ok(sent),
            None if self.focused(state) => Err(StepError::Failed),
            None => Err(StepError::Focus),
        }
    }

    fn end(&mut self, _: &DaemonState) {
        self.desktop.forget();
    }

    fn copy_stroke(&self) -> KeyStroke {
        copy_chord(self.method)
    }

    fn copied(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) {
        self.desktop.copied(state, payloads);
    }

    fn restore(&mut self, state: &DaemonState, value: Option<Payloads>) {
        if !self.saved {
            return;
        }
        self.settle(state);
        self.desktop.restore(state, value);
        self.saved = false;
    }
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
