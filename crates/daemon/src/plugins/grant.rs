//! The user's choice of a plugin's menu item: it asks the plugin to act, and
//! for an item of a clip allows one paste, soon, into the window it was made
//! for.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::macro_run::lock;
#[cfg(any(macos_backend, all(test, unix)))]
use crate::macro_target::{window_answer, window_kept};
use crate::DaemonState;

#[derive(Debug, Clone)]
pub(super) struct Grant {
    pub(super) clip: uuid::Uuid,
    /// The window to paste into, where windows are named by number.
    pub(super) target: Option<u64>,
    /// Where they are not: the activation count that the window in front must
    /// still have.
    pub(super) focus: Option<u64>,
    /// The window of the target program.
    pub(super) window: Window,
    pub(super) until: Instant,
}

/// The window a program had the focus in, to be looked at again. Nothing is
/// refused where none is known.
#[derive(Clone, Default)]
pub(super) struct Window(Option<Arc<dyn Fn() -> bool + Send + Sync>>);

impl std::fmt::Debug for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Window")
    }
}

impl Window {
    /// The window `focused` names now; it is asked again by [`Self::kept`].
    #[cfg(any(macos_backend, all(test, unix)))]
    pub(super) fn of<W: PartialEq + Send + 'static>(
        focused: impl Fn() -> clipmonger_platform::types::Result<Option<W>> + Send + Sync + 'static,
    ) -> Self {
        let noted = Mutex::new(window_answer(focused()));
        Self(Some(Arc::new(move || {
            lock(&noted)
                .as_ref()
                .is_ok_and(|noted| window_kept(noted.as_ref(), &focused))
        })))
    }

    pub(super) fn kept(&self) -> bool {
        self.0.as_ref().is_none_or(|kept| kept())
    }
}

/// Stands in for the platform's look at a program's window.
#[cfg(test)]
pub(super) type Windows = Arc<dyn Fn(u64) -> Window + Send + Sync>;

/// The window each program has the focus in; a program not listed does not
/// tell.
#[cfg(all(test, unix))]
pub(crate) type Desk = Arc<Mutex<HashMap<u64, u32>>>;

#[cfg(all(test, unix))]
impl DaemonState {
    pub(crate) fn fake_windows(&self) -> Desk {
        let desk = Desk::default();
        let seen = Arc::clone(&desk);
        *lock(&self.plugins.windows) =
            Some(Arc::new(move |pid| {
                let seen = Arc::clone(&seen);
                Window::of(move || {
                    lock(&seen).get(&pid).copied().map(Some).ok_or_else(|| {
                        clipmonger_platform::types::Error::Internal("no answer".into())
                    })
                })
            }));
        desk
    }

    /// Whether a grant for `pid` made now would still find its window.
    pub(crate) fn popup_window_kept(&self, pid: u64) -> bool {
        self.grant_window(pid).kept()
    }
}

/// The window the program `pid` has the focus in now. Only macOS needs it:
/// elsewhere the target or the focus count names the window.
#[cfg_attr(not(any(macos_backend, test)), allow(unused_variables))]
pub(super) fn window_of(state: &DaemonState, pid: u64) -> Window {
    #[cfg(test)]
    if let Some(windows) = lock(&state.plugins.windows).clone() {
        return windows(pid);
    }
    #[cfg(macos_backend)]
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .filter(|_| state.caps.has_backend("macos"))
    {
        use clipmonger_backend_macos::MacForeground;
        return Window::of(move || MacForeground::focused_window(pid));
    }
    Window::default()
}

thread_local! {
    /// The window of the paste running here, if a grant bound one.
    static PASTING: RefCell<Window> = RefCell::default();
}

/// Run `paste`, which [`paste_window_kept`] then answers for. The request of
/// a paste carries nothing of this, so no client can set or lift it.
pub(super) fn while_bound<T>(window: &Window, paste: impl FnOnce() -> T) -> T {
    PASTING.set(window.clone());
    let done = paste();
    PASTING.set(Window::default());
    done
}

/// Whether the paste running on this thread may still press its keys.
#[cfg(any(macos_backend, all(test, unix)))]
pub(crate) fn paste_window_kept() -> bool {
    PASTING.with_borrow(Window::kept)
}

impl DaemonState {
    /// A popup opened over the program `target`, if any.
    /// The user may go on to another window of it before choosing anything.
    pub(crate) fn note_popup_window(&self, target: Option<u64>) {
        let noted = target
            .filter(|_| self.plugins_enabled())
            .map(|pid| (pid, window_of(self, pid)));
        *lock(&self.plugins.opened) = noted;
    }

    /// The window a grant for the program `pid` is bound to: the one the
    /// popup was opened over, else the one it has the focus in now.
    pub(super) fn grant_window(&self, pid: u64) -> Window {
        let noted = lock(&self.plugins.opened).take_if(|(noted, _)| *noted == pid);
        noted.map_or_else(|| window_of(self, pid), |(_, window)| window)
    }
}

/// At most one per plugin.
#[derive(Default)]
pub(super) struct Grants(Mutex<HashMap<String, Grant>>);

impl Grants {
    pub(super) fn set(&self, plugin: &str, grant: Option<Grant>) {
        let mut all = lock(&self.0);
        match grant {
            Some(grant) => all.insert(plugin.to_string(), grant),
            None => all.remove(plugin),
        };
    }

    fn clear(&self) {
        lock(&self.0).clear();
    }

    /// The grant of `plugin`, which is used up by this.
    pub(super) fn take(&self, plugin: &str, now: Instant) -> Option<Grant> {
        lock(&self.0)
            .remove(plugin)
            .filter(|grant| now < grant.until)
    }
}

impl DaemonState {
    /// The user went on to something else: no plugin may paste after it.
    pub(crate) fn cancel_paste_grants(&self) {
        self.plugins.grants.clear();
    }
}

/// What a paste on this desktop needs to reach the right window.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Desktop {
    /// The UI names the window by number.
    pub(super) targets: bool,
    /// Only the focus change count tells whether it is still in front.
    pub(super) focus: bool,
}

pub(super) fn desktop(state: &DaemonState) -> Desktop {
    let targets = state.caps.has_backend("windows") || state.caps.has_backend("macos");
    #[cfg(linux_x11)]
    let targets = targets || (crate::x11_session() && state.caps.has_backend("x11"));
    #[cfg(linux_wayland)]
    let focus = crate::kwin::is_kwin_wayland() || crate::wlr::is_wlr_wayland();
    #[cfg(not(linux_wayland))]
    let focus = false;
    Desktop { targets, focus }
}

/// The activation count of the window in front, once a popup has closed.
pub(super) fn front(state: &DaemonState) -> Option<u64> {
    #[cfg(linux_wayland)]
    return crate::macro_target::wayland::settled_front(state).map(|(_, changes)| changes);
    #[cfg(not(linux_wayland))]
    {
        let _ = state;
        None
    }
}

/// The window a grant is bound to, as `(target, focus)`; `None` when it cannot
/// be told, and so no paste is allowed.
pub(super) fn bind(
    desktop: Desktop,
    target: Option<u64>,
    front: impl FnOnce() -> Option<u64>,
) -> Option<(Option<u64>, Option<u64>)> {
    if desktop.targets && target.is_none() {
        return None;
    }
    let focus = if desktop.focus { Some(front()?) } else { None };
    Some((target, focus))
}

/// Whether the window the grant was made for is still in front, as far as the
/// daemon and not the paste has to look.
pub(super) fn still_there(state: &DaemonState, grant: &Grant) -> bool {
    if !grant.window.kept() {
        return false;
    }
    #[cfg(linux_wayland)]
    return state.focus_kept(&serde_json::json!({"focus": grant.focus}));
    // No other desktop makes a grant that needs it.
    #[cfg(not(linux_wayland))]
    {
        let _ = state;
        grant.focus.is_none()
    }
}

#[cfg(all(test, unix))]
mod window_tests {
    use super::Window;
    use clipmonger_platform::types::Error;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn an_initial_permission_error_cannot_become_program_only_focus() {
        let first = AtomicBool::new(true);
        let window = Window::of(move || {
            if first.swap(false, Ordering::SeqCst) {
                Err(Error::Denied("permission".into()))
            } else {
                Ok(Some(7))
            }
        });
        assert!(!window.kept());
    }
}
