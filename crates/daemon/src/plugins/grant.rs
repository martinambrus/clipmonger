//! The user's choice of a plugin's menu item: it asks the plugin to act, and
//! for an item of a clip allows one paste, soon, into the window it was made
//! for.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use crate::macro_run::lock;
use crate::DaemonState;

#[derive(Debug, Clone, Copy)]
pub(super) struct Grant {
    pub(super) clip: uuid::Uuid,
    /// The window to paste into, where windows are named by number.
    pub(super) target: Option<u64>,
    /// Where they are not: the activation count that the window in front must
    /// still have.
    pub(super) focus: Option<u64>,
    pub(super) until: Instant,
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
    let Some(since) = grant.focus else {
        return true;
    };
    #[cfg(linux_wayland)]
    return state
        .focus
        .lock()
        .is_ok_and(|focus| !focus.own_active && focus.changes == since);
    // No other desktop makes such a grant.
    #[cfg(not(linux_wayland))]
    {
        let _ = (state, since);
        false
    }
}
