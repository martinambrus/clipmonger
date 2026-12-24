//! The platform half of a macro: the window it types into and the clipboard
//! it writes. X11 only so far; elsewhere a macro that needs either is refused
//! before it starts.

// Without X11 nothing implements the trait outside the tests.
#![cfg_attr(not(linux_x11), allow(dead_code))]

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
    /// Whether keys sent now still reach the window. The title is not compared.
    fn focused(&mut self, state: &DaemonState) -> bool;
    /// The program the window belongs to.
    fn program(&self) -> Option<String>;
    /// Keep the clipboard as it is now, once, before the macro changes it.
    fn save(&mut self, state: &DaemonState) -> Step;
    /// Put `payloads` on the clipboard as our own write.
    fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step;
    /// [`Self::write`] followed by the paste chord.
    fn paste(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step;
    /// Wait until the last paste has been read.
    fn settle(&mut self, state: &DaemonState);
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
}

/// The target of this desktop. `window` is the one the caller picked in; the
/// one in front otherwise.
pub(crate) fn platform_target(
    state: &DaemonState,
    window: Option<u64>,
) -> Result<Box<dyn MacroTarget>, Fail> {
    #[cfg(linux_x11)]
    if super::x11_session() && state.caps.has_backend("x11") {
        return Ok(Box::new(x11::X11Target::new(state, window, None)));
    }
    let _ = (state, window);
    Err(UNSUPPORTED)
}

#[cfg(linux_x11)]
pub(crate) mod x11 {
    use std::time::Duration;

    use clipmonger_backend_x11::paste::{wait_keys_released, wait_modifiers_released};
    use clipmonger_backend_x11::{ClipboardSnapshot, X11Foreground, X11Paste, XtestKeys};
    use clipmonger_platform::keys::{copy_chord, send_strokes, KeyInjector as _, KeyStroke};
    use clipmonger_platform::paste_policy::{check_target_window, PasteMethod};
    use clipmonger_platform::types::{ClipRef, Error, PasteTarget, Result};

    use super::{Demands, Fail, MacroTarget, Payloads, Step, StepError};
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
                .and_then(|foreground| match window {
                    Some(window) => foreground.target_for_window(window),
                    None => foreground.capture_target(),
                })
                .ok();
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
                return Err(Fail::new("no_target", "There is no window to type into."));
            }
            if (demands.paste || demands.copy) && self.method == PasteMethod::None {
                return Err(Fail::new(
                    "paste_off",
                    "Pasting is turned off for this program.",
                ));
            }
            let mut injector = XtestKeys::connect(self.display.as_deref())
                .map_err(|_| Fail::new("unavailable", "Keys cannot be sent on this X server."))?;
            let copy = demands.copy.then(|| self.copy_stroke());
            for stroke in demands.keys.iter().chain(&copy) {
                let mods = stroke.mods;
                let names = [
                    (mods.ctrl, "ctrl"),
                    (mods.alt, "alt"),
                    (mods.shift, "shift"),
                    (mods.super_key, "super"),
                ];
                let held = names.iter().filter(|(on, _)| *on).map(|(_, name)| *name);
                for name in held.chain([stroke.key.as_str()]) {
                    injector.check(name).map_err(|_| {
                        Fail::new("bad_key", "This keyboard cannot send one of the keys.")
                    })?;
                }
            }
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

        fn paste(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step {
            self.save(state)?;
            failed(wait_modifiers_released(
                self.display.as_deref(),
                Duration::from_millis(750),
            ))?;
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
                engine.restore_clipboard(snapshot, &mut |_, payload, write| {
                    state.restore_write(payload, || state.x11_self_write(payload, write))
                })
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle};

        use super::{window_to_paste_into, StepError};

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
