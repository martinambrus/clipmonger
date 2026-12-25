//! Frontmost application: the Accessibility focus when trusted, else
//! `NSWorkspace.frontmostApplication` (seg-08 §7; no permission needed).
//! Targets are processes: macOS gives no window title without Accessibility
//! or Screen Recording, so the title hash is 0.

use std::time::Duration;

use clipmonger_platform::traits::ForegroundApp;
use clipmonger_platform::types::{Affinity, AppId, Error, PasteTarget, PlatformHandle, Result};

use crate::os;
pub use crate::os::FocusedWindow;

/// A running application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    /// Process id (-1 when the app has none).
    pub pid: i32,
    /// `CFBundleIdentifier`, if bundled.
    pub bundle_id: Option<String>,
    /// Executable basename when reported by the running application.
    pub executable: Option<String>,
    /// Localized name.
    pub name: Option<String>,
}

impl RunningApp {
    /// Identity used as `AppId::exe`: bundle id, else name.
    #[must_use]
    pub fn ident(&self) -> String {
        self.bundle_id
            .clone()
            .or_else(|| self.name.clone())
            .unwrap_or_default()
    }

    /// Whether a denylist entry names this app (case-insensitive substring
    /// of the bundle id or name, as the X11 owner-class check).
    #[must_use]
    pub fn denylisted(&self, denylist: &[String]) -> bool {
        let ids: Vec<&str> = [&self.bundle_id, &self.name]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        let entries: Vec<String> = denylist
            .iter()
            .map(|entry| entry.trim().to_string())
            .collect();
        clipmonger_platform::paste_policy::program_matches(&ids, &entries)
    }
}

/// Paste-target handle for `pid`.
#[must_use]
pub fn handle_for(pid: i32) -> PlatformHandle {
    PlatformHandle::Opaque(format!("pid:{pid}"))
}

/// Process id named by a target handle (`pid:<n>`).
#[must_use]
pub fn pid_of(target: &PasteTarget) -> Option<i32> {
    match &target.handle {
        PlatformHandle::Opaque(text) => text.strip_prefix("pid:")?.parse().ok(),
        _ => None,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Lookups [`resolve_live`] makes before it gives up on a live process.
const RESOLVE_TRIES: u32 = 4;
/// Pause between those lookups.
const RESOLVE_PAUSE: std::time::Duration = std::time::Duration::from_millis(40);

/// `pid` as a running application. `NSRunningApplication` can miss a live
/// app for a moment when asked off the main thread (seen in the daemon on
/// macOS 13: `TextEdit` in front and focused, yet no app for its pid), which
/// failed popup pastes with "paste target dead". A miss counts only once
/// the process is really gone (`alive`); while it lives the lookup is asked
/// again on the main thread (`lookup_main`, `None` there when it cannot
/// run) and after a short `pause`, up to [`RESOLVE_TRIES`] times.
fn resolve_live(
    pid: i32,
    lookup: impl Fn(i32) -> Option<RunningApp>,
    lookup_main: impl Fn(i32) -> Option<RunningApp>,
    alive: impl Fn(i32) -> bool,
    pause: impl Fn(),
) -> Option<RunningApp> {
    for attempt in 0..RESOLVE_TRIES {
        if let Some(app) = lookup(pid) {
            return Some(app);
        }
        if !alive(pid) {
            return None;
        }
        if let Some(app) = lookup_main(pid) {
            return Some(app);
        }
        if attempt + 1 < RESOLVE_TRIES {
            pause();
        }
    }
    None
}

/// [`os::app_for_pid`] on the main thread, when the `AppKit` loop serves it
/// and this is another thread.
fn app_for_pid_on_main(pid: i32) -> Option<RunningApp> {
    if crate::main_loop::is_main_thread() || !crate::main_loop::is_running() {
        return None;
    }
    crate::main_loop::on_main(move || os::app_for_pid(pid))
}

/// The program in front, from the first source that can tell.
// The outer `None`: nobody was asked. The inner: nothing is in front.
#[allow(clippy::option_option)]
fn first_front<T>(
    focused: impl FnOnce() -> Option<T>,
    on_main: impl FnOnce() -> Option<Option<T>>,
    here: impl FnOnce() -> Option<T>,
) -> Option<T> {
    focused().or_else(|| on_main().unwrap_or_else(here))
}

/// How long to wait for the main thread to say which program is in front.
/// Bounded, so that a main thread waiting for the asking thread to end (the
/// monitor's drop) is not waited for in turn.
const MAIN_WAIT: Duration = Duration::from_millis(500);

/// [`os::frontmost`] on the main thread, when the `AppKit` loop serves it and
/// this is another thread. `None` when the main thread was not asked or did
/// not answer.
#[allow(clippy::option_option)]
fn frontmost_on_main() -> Option<Option<RunningApp>> {
    if crate::main_loop::is_main_thread() || !crate::main_loop::is_running() {
        return None;
    }
    crate::main_loop::on_main_within(MAIN_WAIT, os::frontmost)
}

fn target_of(app: &RunningApp) -> PasteTarget {
    PasteTarget {
        app: AppId {
            exe: app.ident(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: handle_for(app.pid),
        captured_ms: now_ms(),
    }
}

/// Frontmost-application query.
pub struct MacForeground {
    _private: (),
}

impl MacForeground {
    /// Bundle id and application name available for a captured process.
    #[must_use]
    pub fn identities_for_target(&self, target: &PasteTarget) -> Vec<String> {
        let mut ids = vec![target.app.exe.clone()];
        if let Some(app) = pid_of(target).and_then(os::app_for_pid) {
            ids.extend(
                [app.bundle_id, app.name, app.executable]
                    .into_iter()
                    .flatten(),
            );
        }
        ids
    }

    /// Bind to the workspace.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] off macOS or without a user session.
    pub fn new() -> Result<Self> {
        os::change_count()?;
        Ok(Self { _private: () })
    }

    /// `(x, y, width, height)` in points of the window of `pid` that has the
    /// keyboard: `None` without Accessibility trust, or when it is minimised.
    #[must_use]
    pub fn window_rect(pid: i32) -> Option<(i32, i32, i32, i32)> {
        crate::window_rect::rect(os::ax_window_frame(pid))
    }

    /// Pid of the frontmost application by `NSWorkspace`, asked on the main
    /// thread: another thread can be told a program that is long gone.
    #[must_use]
    pub fn frontmost_pid() -> Option<i32> {
        first_front(|| None, frontmost_on_main, os::frontmost)
            .map(|app| app.pid)
            .filter(|pid| *pid > 0)
    }

    /// Pid of the application with the keyboard focus, asked live through
    /// Accessibility when trusted (`NSWorkspace` can lag behind an activation
    /// on macOS 10.15), else [`Self::frontmost_pid`].
    #[must_use]
    pub fn focused_pid() -> Option<i32> {
        os::ax_focused_app_pid().or_else(Self::frontmost_pid)
    }

    /// The window of the application `pid` that takes its keys, if it
    /// has one.
    ///
    /// # Errors
    ///
    /// When the application does not say.
    pub fn focused_window(pid: i32) -> Result<Option<FocusedWindow>> {
        os::ax_focused_window(pid)
    }

    /// The frontmost application: the one with the keyboard focus, asked live
    /// through Accessibility when trusted, else `NSWorkspace`'s. A thread
    /// other than the main one can be told a program that is long gone by
    /// `NSWorkspace`, so the main thread is asked.
    #[must_use]
    pub fn frontmost_app() -> Option<RunningApp> {
        first_front(
            || os::ax_focused_app_pid().and_then(os::app_for_pid),
            frontmost_on_main,
            os::frontmost,
        )
    }

    /// Capture the frontmost application as a paste target.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when no application is frontmost.
    pub fn capture_target(&self) -> Result<PasteTarget> {
        Self::frontmost_app()
            .filter(|app| app.pid > 0)
            .map(|app| target_of(&app))
            .ok_or_else(|| Error::Unavailable("no frontmost application".to_string()))
    }

    /// The paste target for a running `pid` as it is now.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when the process is gone.
    pub fn target_for_pid(&self, pid: i32) -> Result<PasteTarget> {
        resolve_live(
            pid,
            os::app_for_pid,
            app_for_pid_on_main,
            os::process_exists,
            || std::thread::sleep(RESOLVE_PAUSE),
        )
        .map(|app| target_of(&app))
        .ok_or_else(|| Error::Unavailable("paste target dead".to_string()))
    }

    /// Bring `pid` to the front (`activateWithOptions:`).
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when the process is gone or refuses.
    pub fn activate(&self, pid: i32) -> Result<()> {
        if os::activate(pid) {
            Ok(())
        } else {
            Err(Error::Unavailable(format!("cannot activate pid {pid}")))
        }
    }
}

impl ForegroundApp for MacForeground {
    const AFFINITY: Affinity = Affinity::Worker;

    fn active(&self) -> Option<AppId> {
        Self::frontmost_app().map(|app| AppId {
            exe: app.ident(),
            title_hash: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_focus_is_the_program_in_front() {
        let front = first_front(
            || Some("focused"),
            || panic!("the main thread was asked"),
            || panic!("the workspace was asked here"),
        );
        assert_eq!(front, Some("focused"));
    }

    #[test]
    fn without_a_live_focus_the_main_thread_is_asked() {
        let front = first_front(
            || None,
            || Some(Some("main")),
            || panic!("the workspace was asked here"),
        );
        assert_eq!(front, Some("main"));
        // Its answer stands, also when it is that nothing is in front.
        let front = first_front(
            || None::<&str>,
            || Some(None),
            || panic!("the workspace was asked here"),
        );
        assert_eq!(front, None);
    }

    // Pins today's behaviour.
    #[test]
    fn without_a_main_thread_to_ask_the_workspace_is_asked_here() {
        let front = first_front(|| None, || None, || Some("here"));
        assert_eq!(front, Some("here"));
    }

    #[test]
    fn pid_handles_roundtrip() {
        let app = RunningApp {
            pid: 4242,
            executable: None,
            bundle_id: Some("com.apple.TextEdit".into()),
            name: Some("TextEdit".into()),
        };
        let target = target_of(&app);
        assert_eq!(target.app.exe, "com.apple.TextEdit");
        assert_eq!(pid_of(&target), Some(4242));
        let mut other = target.clone();
        other.handle = PlatformHandle::X11Window(1);
        assert_eq!(pid_of(&other), None);
        other.handle = PlatformHandle::Opaque("pid:x".into());
        assert_eq!(pid_of(&other), None);
    }

    #[test]
    fn a_live_app_missed_by_the_lookup_is_asked_again_not_called_dead() {
        use std::cell::Cell;
        let app = || RunningApp {
            pid: 357,
            executable: None,
            bundle_id: Some("com.apple.TextEdit".into()),
            name: Some("TextEdit".into()),
        };
        // Found at once.
        assert_eq!(
            resolve_live(357, |_| Some(app()), |_| None, |_| true, || {}),
            Some(app())
        );
        // Missed off the main thread, found on it.
        assert_eq!(
            resolve_live(357, |_| None, |_| Some(app()), |_| true, || {}),
            Some(app())
        );
        // Missed twice, then found after a pause.
        let calls = Cell::new(0);
        let flaky = |_| {
            calls.set(calls.get() + 1);
            (calls.get() > 2).then(app)
        };
        let pauses = Cell::new(0);
        assert_eq!(
            resolve_live(
                357,
                flaky,
                |_| None,
                |_| true,
                || pauses.set(pauses.get() + 1)
            ),
            Some(app())
        );
        assert_eq!(pauses.get(), 2);
        // A process that is gone is dead at once, without retries.
        let pauses = Cell::new(0);
        assert_eq!(
            resolve_live(
                357,
                |_| None,
                |_| None,
                |_| false,
                || pauses.set(pauses.get() + 1)
            ),
            None
        );
        assert_eq!(pauses.get(), 0);
        // A live process the lookup never finds: bounded retries, then none.
        let pauses = Cell::new(0);
        assert_eq!(
            resolve_live(
                357,
                |_| None,
                |_| None,
                |_| true,
                || pauses.set(pauses.get() + 1)
            ),
            None
        );
        assert_eq!(pauses.get(), RESOLVE_TRIES - 1);
    }

    #[test]
    fn denylist_matches_bundle_id_or_name_case_insensitively() {
        let app = RunningApp {
            pid: 1,
            executable: None,
            bundle_id: Some("com.agilebits.onepassword7".into()),
            name: Some("1Password 7".into()),
        };
        assert!(app.denylisted(&["1password".into()]));
        assert!(app.denylisted(&["COM.AGILEBITS".into()]));
        assert!(!app.denylisted(&["keepass".into(), String::new()]));
        let bare = RunningApp {
            pid: 1,
            executable: None,
            bundle_id: None,
            name: None,
        };
        assert!(!bare.denylisted(&["x".into()]));
        assert_eq!(bare.ident(), "");
    }
}
