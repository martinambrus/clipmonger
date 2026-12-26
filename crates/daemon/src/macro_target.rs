//! The platform half of a macro: the window it types into and the clipboard
//! it writes: X11, the GNOME extension, Wayland compositors that take keys,
//! Windows and macOS. Elsewhere a macro that needs either is refused before it starts.

// Elsewhere nothing implements the trait outside the tests.
#![cfg_attr(
    not(any(
        linux_x11,
        linux_wayland,
        macos_backend,
        all(windows, feature = "backend-windows")
    )),
    allow(dead_code)
)]

use clipmonger_platform::keys::KeyStroke;

use super::DaemonState;

pub(crate) type Payloads = Vec<(String, Vec<u8>)>;

/// Why a macro does not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fail {
    pub(crate) code: &'static str,
    pub(crate) message: &'static str,
}

impl Fail {
    pub(crate) const fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
}

pub(crate) const UNSUPPORTED: Fail = Fail::new(
    "unavailable",
    "Macros cannot type or change the clipboard on this desktop yet.",
);

/// Why a step of a running macro failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepError {
    Focus,
    Failed,
}

pub(crate) type Step<T = ()> = Result<T, StepError>;

/// What a macro needs checked before its first step.
pub(crate) struct Demands<'a> {
    /// The macro types, pastes or copies, so it needs a window.
    pub(crate) input: bool,
    pub(crate) paste: bool,
    /// Keys it presses.
    pub(crate) keys: &'a [KeyStroke],
    pub(crate) copy: bool,
}

pub(crate) trait MacroTarget: Send {
    /// Refuse now what would otherwise fail halfway.
    fn check(&mut self, state: &DaemonState, demands: &Demands<'_>) -> Result<(), Fail>;
    /// Before the first step of a macro that types: the keys that started it
    /// are up and the window is in front.
    fn ready(&mut self, state: &DaemonState) -> Step;
    /// A question of ours was in front since [`Self::check`]: wait until the
    /// window can be typed into again. Called before [`Self::ready`].
    fn returned(&mut self, _state: &DaemonState, _keep_going: &mut dyn FnMut() -> bool) -> Step {
        Ok(())
    }
    /// Whether keys sent now still reach the window. The title is not compared.
    fn focused(&mut self, state: &DaemonState) -> bool;
    /// The program the window belongs to.
    fn program(&self) -> Option<String>;
    /// Keep the clipboard as it is now, once, before the macro changes it.
    fn save(&mut self, state: &DaemonState) -> Step;
    /// Put `payloads` on the clipboard as our own write.
    fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step;
    /// [`Self::write`] followed by the paste chord, while `keep_going` says
    /// so.
    fn paste(
        &mut self,
        state: &DaemonState,
        payloads: &[(String, Vec<u8>)],
        keep_going: &dyn Fn() -> bool,
    ) -> Step;
    /// Wait until the last paste has been read.
    fn settle(&mut self, state: &DaemonState);
    /// Whether [`Self::restore`] does anything here.
    fn restores(&self) -> bool {
        true
    }
    /// Whether [`Self::paste_taken`] can ever say yes here.
    fn tells_reads(&self) -> bool {
        false
    }
    /// Whether the window is known to have the text of the last paste.
    fn paste_taken(&mut self, _state: &DaemonState) -> bool {
        false
    }
    /// Press `strokes` while the window has the focus and `keep_going` says
    /// so; returns how many were sent.
    fn send(
        &mut self,
        state: &DaemonState,
        strokes: &[KeyStroke],
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Step<usize>;
    fn copy_stroke(&self) -> KeyStroke;
    /// The clipboard now holds the copy the macro asked the window for.
    fn copied(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]);
    /// Put `value`, or what [`Self::save`] kept, on the clipboard, unless it
    /// has changed since the macro wrote it or that is a removed clip.
    fn restore(&mut self, state: &DaemonState, value: Option<Payloads>);
    /// The macro has ended.
    fn end(&mut self, _state: &DaemonState) {}
}

#[cfg(any(
    linux_x11,
    linux_wayland,
    macos_backend,
    all(windows, feature = "backend-windows"),
    test
))]
const PASTE_OFF: Fail = Fail::new("paste_off", "Pasting is turned off for this program.");
#[cfg(any(
    linux_x11,
    linux_wayland,
    macos_backend,
    all(windows, feature = "backend-windows"),
    test
))]
const NO_TARGET: Fail = Fail::new("no_target", "There is no window to type into.");
#[cfg(any(
    linux_x11,
    linux_wayland,
    macos_backend,
    all(windows, feature = "backend-windows"),
    test
))]
const BAD_KEY: Fail = Fail::new("bad_key", "This keyboard cannot send one of the keys.");

/// A query that cannot name the window leaves only program focus known.
/// Permission and backend failures must still stop input.
#[cfg(any(macos_backend, test))]
pub(crate) fn window_answer<W>(
    answer: clipmonger_platform::types::Result<Option<W>>,
) -> clipmonger_platform::types::Result<Option<W>> {
    match answer {
        Err(clipmonger_platform::types::Error::Internal(_)) => Ok(None),
        other => other,
    }
}

/// Keep note-time query failures distinct from an unnamed window.
#[cfg(any(macos_backend, test))]
pub(crate) struct NotedWindow<W> {
    window: Option<W>,
    failed: bool,
}

#[cfg(any(macos_backend, test))]
impl<W> Default for NotedWindow<W> {
    fn default() -> Self {
        Self {
            window: None,
            failed: false,
        }
    }
}

#[cfg(any(macos_backend, test))]
impl<W: PartialEq> NotedWindow<W> {
    fn note(&mut self, answer: clipmonger_platform::types::Result<Option<W>>) {
        let answer = window_answer(answer);
        self.failed = answer.is_err();
        self.window = answer.ok().flatten();
    }

    fn kept(
        &self,
        focused: impl FnOnce() -> clipmonger_platform::types::Result<Option<W>>,
    ) -> bool {
        !self.failed && window_kept(self.window.as_ref(), focused)
    }
}

/// Whether the window noted of a program still has its focus.
#[cfg(any(macos_backend, test))]
pub(crate) fn window_kept<W: PartialEq>(
    noted: Option<&W>,
    focused: impl FnOnce() -> clipmonger_platform::types::Result<Option<W>>,
) -> bool {
    let Some(noted) = noted else {
        return true;
    };
    match focused() {
        Err(clipmonger_platform::types::Error::Internal(_)) => true,
        Err(_) => false,
        Ok(now) => now.as_ref() == Some(noted),
    }
}

#[cfg(macos_backend)]
mod macos;
#[cfg(any(macos_backend, all(windows, feature = "backend-windows"), test))]
pub(crate) mod native;
#[cfg(all(windows, feature = "backend-windows"))]
mod windows;

/// Refuse a key of `strokes` that `injector` cannot send.
#[cfg(any(linux_x11, linux_wayland))]
fn check_keys<'a>(
    injector: &mut impl clipmonger_platform::keys::KeyInjector,
    strokes: impl IntoIterator<Item = &'a KeyStroke>,
) -> Result<(), Fail> {
    for stroke in strokes {
        let mods = stroke.mods;
        let names = [
            (mods.ctrl, "ctrl"),
            (mods.alt, "alt"),
            (mods.shift, "shift"),
            (mods.super_key, "super"),
        ];
        let held = names.iter().filter(|(on, _)| *on).map(|(_, name)| *name);
        for name in held.chain([stroke.key.as_str()]) {
            injector.check(name).map_err(|_| BAD_KEY)?;
        }
    }
    Ok(())
}

/// The target of this desktop. `window` is the one the caller picked in; the
/// one in front otherwise. `picked` is set for a popup pick and the clip's own
/// hotkey, whose target the GNOME extension holds.
pub(crate) fn platform_target(
    state: &DaemonState,
    window: Option<u64>,
    picked: bool,
) -> Result<Box<dyn MacroTarget>, Fail> {
    #[cfg(linux_x11)]
    if super::x11_session() && state.caps.has_backend("x11") {
        return Ok(Box::new(x11::X11Target::new(state, window, None)));
    }
    #[cfg(linux_wayland)]
    {
        if state.extension_macro_ops().is_some() {
            return Ok(Box::new(gnome::ExtensionTarget::new(picked)));
        }
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            if state.caps.gnome_session() {
                return Err(gnome::NO_EXTENSION);
            }
            return Ok(Box::new(wayland::WaylandTarget::new(Box::new(
                wayland::Compositor {
                    kwin: crate::kwin::is_kwin_wayland(),
                },
            ))));
        }
    }
    // Only a daemon running the live backend types: a state without it
    // (tests, headless) must never reach a desktop.
    #[cfg(all(windows, feature = "backend-windows"))]
    if state.caps.has_backend("windows") {
        let desktop = windows::Windows::default();
        return Ok(Box::new(native::NativeTarget::new(desktop, window)));
    }
    #[cfg(macos_backend)]
    if state.caps.has_backend("macos") {
        let desktop = macos::Mac::default();
        return Ok(Box::new(native::NativeTarget::new(desktop, window)));
    }
    let _ = (state, window, picked);
    Err(UNSUPPORTED)
}

#[cfg(linux_x11)]
pub(crate) mod x11 {
    use std::time::{Duration, Instant};

    use clipmonger_backend_x11::paste::{wait_keys_released, wait_modifiers_released};
    use clipmonger_backend_x11::{ClipboardSnapshot, X11Foreground, X11Paste, XtestKeys};
    use clipmonger_platform::keys::{copy_chord, send_strokes, KeyStroke};
    use clipmonger_platform::paste_policy::{check_target_window, PasteMethod};
    use clipmonger_platform::types::{ClipRef, Error, PasteTarget, Result};

    use super::{
        check_keys, Demands, Fail, MacroTarget, Payloads, Step, StepError, NO_TARGET, PASTE_OFF,
    };
    use crate::{DaemonState, PermanentX11Engine};

    pub(crate) struct X11Target {
        display: Option<String>,
        target: Option<PasteTarget>,
        method: PasteMethod,
        snapshot: Option<ClipboardSnapshot>,
    }

    impl X11Target {
        pub(crate) fn new(
            state: &DaemonState,
            window: Option<u64>,
            display: Option<String>,
        ) -> Self {
            let target = X11Foreground::connect(display.as_deref())
                .ok()
                .and_then(|foreground| match window {
                    Some(window) => foreground.target_for_window(window).ok(),
                    None => window_behind_ours(
                        || foreground.capture_target().ok(),
                        crate::X11_TARGET_SETTLE,
                    ),
                });
            let method = target
                .as_ref()
                .map_or(PasteMethod::CtrlV, |t| state.x11_paste_method(t));
            Self {
                display,
                target,
                method,
                snapshot: None,
            }
        }

        /// Run `step` on the engine that keeps serving the clipboard after the
        /// macro has ended.
        fn engine<T>(
            &self,
            state: &DaemonState,
            step: impl FnOnce(&mut X11Paste) -> Result<T>,
        ) -> Result<T> {
            let unavailable = || Error::Unavailable("X11 clipboard engine unavailable".into());
            let mut cache = state
                .permanent_x11_engine
                .lock()
                .map_err(|_| unavailable())?;
            if let Some(existing) = cache.engine.as_mut() {
                if !existing.serving_health()? {
                    existing.close_dead_serving()?;
                    cache.engine.take();
                }
            }
            if cache.engine.is_none() {
                let engine: Box<dyn PermanentX11Engine> =
                    Box::new(X11Paste::connect(self.display.as_deref())?);
                cache.engine = Some(engine);
            }
            let engine = cache
                .engine
                .as_deref_mut()
                .and_then(PermanentX11Engine::x11);
            step(engine.ok_or_else(unavailable)?)
        }
    }

    fn failed<T>(result: Result<T>) -> Step<T> {
        result.map_err(|_| StepError::Failed)
    }

    /// How long our question may stay in front after it was answered.
    const RETURN_WAIT: Duration = Duration::from_secs(5);

    fn ours(window: &PasteTarget) -> bool {
        ["clipmonger", "clipmonger-ui"]
            .iter()
            .any(|own| window.app.exe.eq_ignore_ascii_case(own))
    }

    /// Wait for the question that was in front to close, until the window
    /// manager names the macro's window or one that is not ours.
    fn wait_for_return(
        target: &PasteTarget,
        mut front: impl FnMut() -> Option<PasteTarget>,
        keep_going: &mut dyn FnMut() -> bool,
        wait: Duration,
    ) {
        let deadline = Instant::now() + wait;
        while keep_going()
            && Instant::now() < deadline
            && !front().is_some_and(|window| window.handle == target.handle || !ours(&window))
        {
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// The window in front, waiting up to `wait` for one of our own to leave:
    /// the popup that started the macro may still be closing. One that stays
    /// is the target after all, as for a hotkey pressed in Settings.
    fn window_behind_ours(
        mut front: impl FnMut() -> Option<PasteTarget>,
        wait: Duration,
    ) -> Option<PasteTarget> {
        let deadline = Instant::now() + wait;
        loop {
            let window = front();
            let other = window.as_ref().is_some_and(|window| !ours(window));
            if other || Instant::now() >= deadline {
                return window;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// The window a paste goes into, with the title it has now, which the
    /// macro's own typing changes. It is looked up just before the paste, so
    /// the window in front must still be the one the macro types into.
    fn window_to_paste_into(
        original: PasteTarget,
        current: Option<PasteTarget>,
    ) -> Step<PasteTarget> {
        let Some(current) = current else {
            return Ok(original);
        };
        check_target_window(&original, Some(&current)).map_err(|_| StepError::Focus)?;
        Ok(current)
    }

    impl MacroTarget for X11Target {
        fn check(
            &mut self,
            state: &DaemonState,
            demands: &Demands<'_>,
        ) -> std::result::Result<(), Fail> {
            const NO_X11: Fail = Fail::new("unavailable", "The X server cannot be reached.");
            self.engine(state, |_| Ok(())).map_err(|_| NO_X11)?;
            if !demands.input {
                return Ok(());
            }
            if self.target.is_none() {
                return Err(NO_TARGET);
            }
            if (demands.paste || demands.copy) && self.method == PasteMethod::None {
                return Err(PASTE_OFF);
            }
            let mut injector = XtestKeys::connect(self.display.as_deref())
                .map_err(|_| Fail::new("unavailable", "Keys cannot be sent on this X server."))?;
            let copy = demands.copy.then(|| self.copy_stroke());
            check_keys(&mut injector, demands.keys.iter().chain(&copy))
        }

        // Closing the question takes a moment. `ready` then brings the window
        // forward, should the window manager not have.
        fn returned(&mut self, _: &DaemonState, keep_going: &mut dyn FnMut() -> bool) -> Step {
            let (Some(target), Ok(foreground)) = (
                self.target.as_ref(),
                X11Foreground::connect(self.display.as_deref()),
            ) else {
                return Ok(());
            };
            let front = || foreground.capture_target().ok();
            wait_for_return(target, front, keep_going, RETURN_WAIT);
            Ok(())
        }

        fn ready(&mut self, state: &DaemonState) -> Step {
            // The hotkey's own key counts: typed input goes to the grab until
            // it is up.
            failed(wait_keys_released(
                self.display.as_deref(),
                Duration::from_secs(5),
            ))?;
            let target = self.target.as_ref().ok_or(StepError::Failed)?;
            self.engine(state, |engine| engine.revalidate_target(target))
                .map_err(|_| StepError::Focus)
        }

        fn focused(&mut self, state: &DaemonState) -> bool {
            let Some(target) = self.target.as_ref() else {
                return false;
            };
            let same = X11Foreground::connect(self.display.as_deref())
                .and_then(|foreground| foreground.capture_target())
                // Without a window manager only the input focus is known.
                .map_or(true, |current| {
                    check_target_window(target, Some(&current)).is_ok()
                });
            same && self
                .engine(state, |engine| Ok(engine.has_focus(target)))
                .unwrap_or(false)
        }

        fn program(&self) -> Option<String> {
            self.target.as_ref().map(|target| target.app.exe.clone())
        }

        fn save(&mut self, state: &DaemonState) -> Step {
            if self.snapshot.is_none() {
                let native = state.captured_native_formats();
                let snapshot = self.engine(state, |engine| {
                    engine.set_unrestored(native);
                    Ok(engine.snapshot_clipboard())
                });
                self.snapshot = Some(failed(snapshot)?);
            }
            Ok(())
        }

        fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step {
            self.save(state)?;
            let mut snapshot = self.snapshot.take().ok_or(StepError::Failed)?;
            let written = self.engine(state, |engine| {
                engine.copy_payloads(payloads, &mut |_, payload, write| {
                    state.x11_self_write(payload, write)
                })?;
                engine.expect_clipboard(&mut snapshot, payloads);
                Ok(())
            });
            self.snapshot = Some(snapshot);
            failed(written)
        }

        fn paste(
            &mut self,
            state: &DaemonState,
            payloads: &[(String, Vec<u8>)],
            keep_going: &dyn Fn() -> bool,
        ) -> Step {
            self.save(state)?;
            failed(wait_modifiers_released(
                self.display.as_deref(),
                Duration::from_millis(750),
            ))?;
            if !keep_going() {
                return Err(StepError::Failed);
            }
            if !self.focused(state) {
                return Err(StepError::Focus);
            }
            let original = self.target.clone().ok_or(StepError::Failed)?;
            let current = X11Foreground::connect(self.display.as_deref())
                .and_then(|foreground| foreground.capture_target())
                .ok();
            let target = window_to_paste_into(original, current)?;
            let method = self.method;
            let mut snapshot = self.snapshot.take().ok_or(StepError::Failed)?;
            let pasted = self.engine(state, |engine| {
                engine.set_method(method);
                engine.set_select_back(None);
                let mut primary_window = None;
                engine.paste_payloads_restoring(
                    &target,
                    &ClipRef(uuid::Uuid::nil()),
                    payloads,
                    false,
                    &mut |primary, payload, write| {
                        state.x11_hooked_write(primary, &mut primary_window, payload, write)
                    },
                )?;
                engine.expect_clipboard(&mut snapshot, payloads);
                Ok(())
            });
            self.snapshot = Some(snapshot);
            failed(pasted)
        }

        fn settle(&mut self, state: &DaemonState) {
            let _ = self.engine(state, |engine| {
                engine.wait_for_paste();
                Ok(())
            });
        }

        fn tells_reads(&self) -> bool {
            true
        }

        fn paste_taken(&mut self, state: &DaemonState) -> bool {
            self.engine(state, |engine| Ok(engine.paste_was_read()))
                .unwrap_or(false)
        }

        fn send(
            &mut self,
            state: &DaemonState,
            strokes: &[KeyStroke],
            keep_going: &mut dyn FnMut() -> bool,
        ) -> Step<usize> {
            let mut injector = failed(XtestKeys::connect(self.display.as_deref()))?;
            send_strokes(&mut injector, strokes, || {
                keep_going() && self.focused(state)
            })
            .map_err(|_| StepError::Failed)
        }

        fn end(&mut self, _: &DaemonState) {
            self.snapshot = None;
        }

        fn copy_stroke(&self) -> KeyStroke {
            copy_chord(self.method)
        }

        fn copied(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) {
            let Some(mut snapshot) = self.snapshot.take() else {
                return;
            };
            let _ = self.engine(state, |engine| {
                engine.expect_clipboard(&mut snapshot, payloads);
                Ok(())
            });
            self.snapshot = Some(snapshot);
        }

        fn restore(&mut self, state: &DaemonState, value: Option<Payloads>) {
            let Some(mut snapshot) = self.snapshot.take() else {
                return;
            };
            if let Some(value) = value {
                snapshot.put_back(value);
            }
            let _ = self.engine(state, |engine| {
                let writer = engine.restore_writer();
                let restored =
                    engine.restore_clipboard(snapshot, &mut |primary, payload, write| {
                        state.restore_write(payload, !primary, || {
                            state.x11_self_write(payload, write)
                        })
                    });
                // Also after a failure part way.
                state.restore_written_by(writer);
                restored
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use std::time::Duration;

        use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle};

        use super::{wait_for_return, window_behind_ours, window_to_paste_into, StepError};

        fn window(handle: u64, title_hash: u64) -> PasteTarget {
            PasteTarget {
                app: AppId {
                    exe: "editor".into(),
                    title_hash,
                },
                window_title_hash: title_hash,
                handle: PlatformHandle::X11Window(handle),
                captured_ms: 0,
            }
        }

        #[test]
        fn a_popup_still_closing_is_not_the_macros_window() {
            let ours = |handle| {
                let mut ours = window(handle, 1);
                ours.app.exe = "clipmonger".into();
                ours
            };
            let mut seen = [Some(ours(1)), None, Some(window(2, 1))].into_iter();
            let found = window_behind_ours(|| seen.next().flatten(), Duration::from_secs(5));
            assert_eq!(found.map(|w| w.handle), Some(PlatformHandle::X11Window(2)));
            let kept = window_behind_ours(|| Some(ours(3)), Duration::from_millis(50));
            assert_eq!(kept.map(|w| w.handle), Some(PlatformHandle::X11Window(3)));
        }

        #[test]
        fn typing_waits_until_the_question_has_closed() {
            let mut question = window(9, 1);
            question.app.exe = "clipmonger-ui".into();
            let answers = [
                Some(question.clone()),
                None,
                Some(question),
                Some(window(1, 1)),
            ];
            let mut seen = answers.into_iter();
            let mut looked = 0;
            wait_for_return(
                &window(1, 1),
                || {
                    looked += 1;
                    seen.next().flatten()
                },
                &mut || true,
                Duration::from_secs(5),
            );
            assert_eq!(looked, 4);
            // Stop ends the wait at once.
            let never = || -> Option<PasteTarget> { panic!("looked after a stop") };
            wait_for_return(&window(1, 1), never, &mut || false, Duration::from_secs(5));
        }

        #[test]
        fn a_paste_never_goes_into_a_window_that_came_to_the_front() {
            assert_eq!(
                window_to_paste_into(window(1, 1), Some(window(2, 1))).map(|t| t.handle),
                Err(StepError::Focus)
            );
            // The same window under a new title is still the one.
            let now = window_to_paste_into(window(1, 1), Some(window(1, 2)));
            assert_eq!(now.map(|t| t.window_title_hash), Ok(2));
            let unknown = window_to_paste_into(window(1, 1), None);
            assert_eq!(unknown.map(|t| t.handle), Ok(PlatformHandle::X11Window(1)));
        }
    }
}

#[cfg(linux_wayland)]
pub(crate) mod gnome {
    //! GNOME Wayland: the extension holds the window, watches its focus and
    //! presses the keys (gnome-ext/src/keys.ts).

    use std::time::{Duration, Instant};

    use clipmonger_platform::keys::{copy_chord, KeyStroke, SEND_LIMIT};
    use clipmonger_platform::paste_policy::PasteMethod;
    use serde_json::{json, Value};

    use super::{
        Demands, Fail, MacroTarget, Payloads, Step, StepError, BAD_KEY, NO_TARGET, PASTE_OFF,
    };
    use crate::DaemonState;

    /// How long an op that presses no keys may take.
    const ANSWER_WAIT: Duration = Duration::from_secs(3);
    /// How long the window may take to be in front again after a question.
    const RETURN_WAIT: Duration = Duration::from_secs(5);
    const RETURN_POLL: Duration = Duration::from_millis(100);

    pub(crate) const NO_EXTENSION: Fail = Fail::new(
        "unavailable",
        "Macros need the Clipmonger GNOME extension on this desktop.",
    );
    const OLD_EXTENSION: Fail = Fail::new(
        "extension_outdated",
        "Update the Clipmonger GNOME extension to run this macro.",
    );
    const NO_ANSWER: Fail = Fail::new("unavailable", "The GNOME extension did not answer.");
    const OTHER_WINDOW: Fail = Fail::new(
        "no_target",
        "Another window came to the front before the macro started.",
    );

    /// The keys keys.ts has a keyval for.
    fn extension_sends(key: &str) -> bool {
        const NAMED: [&str; 26] = [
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
        ];
        let digit = key
            .strip_prefix("Digit")
            .is_some_and(|d| d.len() == 1 && d.bytes().all(|b| b.is_ascii_digit()));
        let function = key
            .strip_prefix('F')
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=12).contains(&n));
        let letter = key.len() == 1 && key.bytes().all(|b| b.is_ascii_lowercase());
        digit || function || letter || NAMED.contains(&key)
    }

    fn wire(stroke: &KeyStroke) -> Value {
        let mods = stroke.mods;
        let held: Vec<&str> = [
            (mods.ctrl, "ctrl"),
            (mods.alt, "alt"),
            (mods.shift, "shift"),
            (mods.super_key, "super"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        json!({"key": stroke.key, "mods": held})
    }

    pub(crate) struct ExtensionTarget {
        picked: bool,
        /// The session window, as `begin` named it.
        window: Option<u64>,
        program: Option<String>,
        method: PasteMethod,
    }

    impl ExtensionTarget {
        pub(crate) fn new(picked: bool) -> Self {
            Self {
                picked,
                window: None,
                program: None,
                method: PasteMethod::CtrlV,
            }
        }

        fn begin(&mut self, state: &DaemonState) -> Result<(), Fail> {
            let done = state
                .macro_op(
                    json!({"op": "begin", "picked": self.picked}),
                    ANSWER_WAIT,
                    &mut || true,
                )
                .ok_or(NO_ANSWER)?;
            if done["ok"] != true {
                return Err(match done["reason"].as_str() {
                    Some("focus") => OTHER_WINDOW,
                    Some("no_window" | "refused_window") => NO_TARGET,
                    _ => NO_ANSWER,
                });
            }
            self.window = Some(done["target"].as_u64().ok_or(NO_ANSWER)?);
            let programs: Vec<&str> = done["programs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            self.method = state.resolved_paste_method(&programs, false);
            self.program = programs
                .first()
                .filter(|id| !id.is_empty())
                .map(ToString::to_string);
            Ok(())
        }
    }

    impl MacroTarget for ExtensionTarget {
        fn check(&mut self, state: &DaemonState, demands: &Demands<'_>) -> Result<(), Fail> {
            let takes_keys = state.extension_macro_ops().ok_or(NO_EXTENSION)?;
            if !demands.input {
                return Ok(());
            }
            // An older extension cannot keep a paste in one window either.
            if !takes_keys {
                return Err(OLD_EXTENSION);
            }
            if !demands
                .keys
                .iter()
                .all(|stroke| extension_sends(&stroke.key))
            {
                return Err(BAD_KEY);
            }
            self.begin(state)?;
            if (demands.paste || demands.copy) && self.method == PasteMethod::None {
                return Err(PASTE_OFF);
            }
            Ok(())
        }

        // The extension waits for held modifiers before each key and paste.
        fn ready(&mut self, _: &DaemonState) -> Step {
            Ok(())
        }

        // The session began before the question. A new one must name the same
        // window, which also means that our own has gone.
        fn returned(&mut self, state: &DaemonState, keep_going: &mut dyn FnMut() -> bool) -> Step {
            let Some(window) = self.window else {
                return Ok(());
            };
            self.picked = false;
            let deadline = Instant::now() + RETURN_WAIT;
            while keep_going() {
                let began = self.begin(state).is_ok();
                if began && self.window == Some(window) {
                    return Ok(());
                }
                self.window = Some(window);
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(RETURN_POLL);
            }
            Err(StepError::Focus)
        }

        // The extension looks before every key and paste.
        fn focused(&mut self, _: &DaemonState) -> bool {
            true
        }

        fn program(&self) -> Option<String> {
            self.program.clone()
        }

        fn save(&mut self, _: &DaemonState) -> Step {
            Ok(())
        }

        fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step {
            state
                .copy_via_extension(payloads)
                .and_then(Result::ok)
                .map(|_| state.wrote_by_extension(payloads))
                .ok_or(StepError::Failed)
        }

        fn paste(
            &mut self,
            state: &DaemonState,
            payloads: &[(String, Vec<u8>)],
            keep_going: &dyn Fn() -> bool,
        ) -> Step {
            let window = self.window.ok_or(StepError::Failed)?;
            let done = state
                .macro_paste_via_extension(payloads, window, &mut || keep_going())
                .ok_or(StepError::Failed)?;
            // A token says it was written, also when the paste then failed.
            if done["ok"] == true || done["token"].is_string() {
                state.wrote_by_extension(payloads);
            }
            match done["reason"].as_str() {
                _ if done["ok"] == true && done["injected"] == true => Ok(()),
                Some("focus") => Err(StepError::Focus),
                _ => Err(StepError::Failed),
            }
        }

        fn settle(&mut self, _: &DaemonState) {}

        fn send(
            &mut self,
            state: &DaemonState,
            strokes: &[KeyStroke],
            keep_going: &mut dyn FnMut() -> bool,
        ) -> Step<usize> {
            let window = self.window.ok_or(StepError::Failed)?;
            if !keep_going() {
                return Ok(0);
            }
            let strokes_sent: Vec<Value> = strokes.iter().map(wire).collect();
            let done = state
                .macro_op(
                    json!({"op": "keys", "target": window, "strokes": strokes_sent}),
                    SEND_LIMIT + ANSWER_WAIT,
                    keep_going,
                )
                .ok_or(StepError::Failed)?;
            let sent = done["sent"]
                .as_u64()
                .and_then(|sent| usize::try_from(sent).ok())
                .unwrap_or(0);
            match done["reason"].as_str() {
                _ if done["ok"] == true => Ok(sent),
                Some("focus") => Err(StepError::Focus),
                Some("stopped") => Ok(sent),
                _ => Err(StepError::Failed),
            }
        }

        fn copy_stroke(&self) -> KeyStroke {
            copy_chord(self.method)
        }

        fn copied(&mut self, _: &DaemonState, _: &[(String, Vec<u8>)]) {}

        // Wayland never puts the clipboard back.
        fn restores(&self) -> bool {
            false
        }

        fn restore(&mut self, _: &DaemonState, _: Option<Payloads>) {}

        fn end(&mut self, state: &DaemonState) {
            if let Some(window) = self.window.take() {
                state.tell_macro("end", &Value::from(window));
            }
        }
    }
}

#[cfg(linux_wayland)]
pub(crate) mod wayland {
    //! `KWin` and wlroots-family compositors: keys through fake input or a
    //! virtual keyboard. No window has an identity, so the target is the
    //! program in front, for as long as no other window is activated.

    use std::time::{Duration, Instant};

    use clipmonger_platform::keys::{copy_chord, send_strokes, KeyInjector, KeyStroke};
    use clipmonger_platform::paste_policy::PasteMethod;
    use clipmonger_platform::types::Result;

    use super::{
        check_keys, Demands, Fail, MacroTarget, Payloads, Step, StepError, NO_TARGET, PASTE_OFF,
    };
    use crate::DaemonState;

    const NO_KEYS: Fail = Fail::new("unavailable", "Keys cannot be sent on this desktop.");
    const NO_CLIPBOARD: Fail = Fail::new(
        "unavailable",
        "The clipboard cannot be written on this desktop.",
    );
    const NO_TRACKING: Fail = Fail::new(
        "unavailable",
        "Clipmonger cannot see which window is in front on this desktop.",
    );
    /// How long our question may stay in front after it was answered.
    const RETURN_WAIT: Duration = Duration::from_secs(5);
    /// Panels and the desktop, where a compositor lists them as windows.
    const SHELL_IDS: [&str; 2] = ["plasmashell", "org.kde.plasmashell"];

    /// What the target needs of the compositor.
    pub(crate) trait Desktop: Send {
        fn keys(&mut self) -> Result<Box<dyn KeyInjector>>;
        /// `false` when the keys that started the macro stay held.
        fn modifiers_released(&mut self) -> bool;
        fn writable(&mut self, state: &DaemonState) -> bool;
        fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> bool;
        /// Write and press the paste chord, unless `still` says no.
        fn paste(
            &mut self,
            state: &DaemonState,
            payloads: &[(String, Vec<u8>)],
            still: &dyn Fn() -> bool,
        ) -> bool;
    }

    pub(crate) struct Compositor {
        pub(crate) kwin: bool,
    }

    impl Desktop for Compositor {
        fn keys(&mut self) -> Result<Box<dyn KeyInjector>> {
            Ok(if self.kwin {
                Box::new(clipmonger_backend_wayland::fake_input::FakeInput::connect()?)
            } else {
                Box::new(clipmonger_backend_wayland::virtual_keyboard::VirtualKeyboard::connect()?)
            })
        }

        fn modifiers_released(&mut self) -> bool {
            crate::wait_portal_modifiers()
        }

        fn writable(&mut self, state: &DaemonState) -> bool {
            state.caps.has_backend("wayland")
                && clipmonger_backend_wayland::probe_current().protocol
                    != clipmonger_backend_wayland::probe::Protocol::None
        }

        fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> bool {
            state.copy_payloads(payloads).is_ok()
        }

        fn paste(
            &mut self,
            state: &DaemonState,
            payloads: &[(String, Vec<u8>)],
            still: &dyn Fn() -> bool,
        ) -> bool {
            state
                .paste_wayland_macro(payloads, still)
                .is_ok_and(|injected| injected)
        }
    }

    struct Injector(Box<dyn KeyInjector>);

    impl KeyInjector for Injector {
        fn check(&mut self, key: &str) -> Result<()> {
            self.0.check(key)
        }

        fn set_key(&mut self, key: &str, down: bool) -> Result<()> {
            self.0.set_key(key, down)
        }

        fn modifiers_held(&mut self) -> Result<Option<bool>> {
            self.0.modifiers_held()
        }
    }

    /// The window in front, unless it is ours, a panel or the desktop.
    fn front(state: &DaemonState) -> Option<(Vec<String>, u64)> {
        let focus = state.focus.lock().ok()?;
        let ids = &focus.active;
        let usable = !focus.own_active
            && ids.iter().any(|id| !id.is_empty())
            && !ids.iter().any(|id| SHELL_IDS.contains(&id.as_str()));
        usable.then(|| (ids.clone(), focus.changes))
    }

    /// [`front`] once a popup that started the macro has closed.
    pub(crate) fn settled_front(state: &DaemonState) -> Option<(Vec<String>, u64)> {
        crate::kwin::wait_focus_left(&state.focus).ok()?;
        front(state)
    }

    pub(crate) struct WaylandTarget {
        desktop: Box<dyn Desktop>,
        /// The program's identities when the macro was started.
        ids: Vec<String>,
        /// The activation count the window in front must still have.
        since: Option<u64>,
        method: PasteMethod,
    }

    impl WaylandTarget {
        pub(crate) fn new(desktop: Box<dyn Desktop>) -> Self {
            Self {
                desktop,
                ids: Vec::new(),
                since: None,
                method: PasteMethod::CtrlV,
            }
        }
    }

    fn unmoved(state: &DaemonState, since: Option<u64>) -> bool {
        front(state).is_some_and(|(_, changes)| since == Some(changes))
    }

    impl MacroTarget for WaylandTarget {
        fn check(
            &mut self,
            state: &DaemonState,
            demands: &Demands<'_>,
        ) -> std::result::Result<(), Fail> {
            if !self.desktop.writable(state) {
                return Err(NO_CLIPBOARD);
            }
            if !demands.input {
                return Ok(());
            }
            if !state.focus.lock().is_ok_and(|focus| focus.tracking) {
                return Err(NO_TRACKING);
            }
            let mut injector = Injector(self.desktop.keys().map_err(|_| NO_KEYS)?);
            let (ids, _) = settled_front(state).ok_or(NO_TARGET)?;
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            self.method = state.resolved_paste_method(&refs, false);
            self.ids = ids;
            if (demands.paste || demands.copy) && self.method == PasteMethod::None {
                return Err(PASTE_OFF);
            }
            let copy = demands.copy.then(|| self.copy_stroke());
            check_keys(&mut injector, demands.keys.iter().chain(&copy))
        }

        // Closing the question can take longer than `ready` waits for a popup.
        fn returned(&mut self, state: &DaemonState, keep_going: &mut dyn FnMut() -> bool) -> Step {
            let deadline = Instant::now() + RETURN_WAIT;
            while keep_going()
                && Instant::now() < deadline
                && front(state).is_none_or(|(ids, _)| ids != self.ids)
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(())
        }

        fn ready(&mut self, state: &DaemonState) -> Step {
            if !self.desktop.modifiers_released() {
                return Err(StepError::Failed);
            }
            let (ids, changes) = settled_front(state).ok_or(StepError::Focus)?;
            if ids != self.ids {
                return Err(StepError::Focus);
            }
            self.since = Some(changes);
            Ok(())
        }

        fn focused(&mut self, state: &DaemonState) -> bool {
            unmoved(state, self.since)
        }

        fn program(&self) -> Option<String> {
            self.ids.iter().find(|id| !id.is_empty()).cloned()
        }

        fn save(&mut self, _: &DaemonState) -> Step {
            Ok(())
        }

        fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step {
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
            let since = self.since;
            if !unmoved(state, since) {
                return Err(StepError::Focus);
            }
            if self
                .desktop
                .paste(state, payloads, &|| keep_going() && unmoved(state, since))
            {
                Ok(())
            } else if unmoved(state, since) {
                Err(StepError::Failed)
            } else {
                Err(StepError::Focus)
            }
        }

        fn settle(&mut self, _: &DaemonState) {}

        fn send(
            &mut self,
            state: &DaemonState,
            strokes: &[KeyStroke],
            keep_going: &mut dyn FnMut() -> bool,
        ) -> Step<usize> {
            let mut injector = Injector(self.desktop.keys().map_err(|_| StepError::Failed)?);
            let since = self.since;
            send_strokes(&mut injector, strokes, || {
                keep_going() && unmoved(state, since)
            })
            .map_err(|_| StepError::Failed)
        }

        fn copy_stroke(&self) -> KeyStroke {
            copy_chord(self.method)
        }

        fn copied(&mut self, _: &DaemonState, _: &[(String, Vec<u8>)]) {}

        // Wayland never puts the clipboard back.
        fn restores(&self) -> bool {
            false
        }

        fn restore(&mut self, _: &DaemonState, _: Option<Payloads>) {}
    }
}

#[cfg(all(test, unix))]
mod window_tests {
    use super::window_kept;
    use clipmonger_platform::types::Error;

    #[test]
    fn window_queries_refuse_permission_errors_and_keep_unanswered_queries() {
        assert!(window_kept::<i32>(None, || panic!(
            "an unnamed window must not be queried"
        )));
        assert!(!window_kept(Some(&7), || Err::<Option<i32>, _>(
            Error::Denied("permission".into())
        )));
        assert!(window_kept(Some(&7), || Err::<Option<i32>, _>(
            Error::Internal("no answer".into())
        )));
        assert!(window_kept(Some(&7), || Ok::<_, Error>(Some(7))));
        assert!(!window_kept(Some(&7), || Ok::<_, Error>(Some(8))));
        assert!(!window_kept(Some(&7), || Ok::<_, Error>(None)));
    }
}
