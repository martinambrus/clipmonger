//! `AutoSwitch`: the popup opens on the permanent group last pasted from into
//! the program in front. What was pasted where is held in memory, so that a
//! press never waits for the database, and saved in the profile.

use clipmonger_core::model::PermanentKind;
use serde_json::Value;

use crate::DaemonState;

/// Programs remembered; the one used longest ago makes room.
const LIMIT: usize = 200;

/// `(program, group)`, the most recently used program first.
#[derive(Debug, Default)]
pub(crate) struct AutoSwitch(Vec<(String, String)>);

impl AutoSwitch {
    pub(crate) fn new(entries: Vec<(String, String)>) -> Self {
        Self(entries)
    }

    fn group(&self, program: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(known, _)| known == program)
            .map(|(_, group)| group.as_str())
    }

    /// Whether this changes anything.
    fn remember(&mut self, program: String, group: String) -> bool {
        if self
            .0
            .first()
            .is_some_and(|(p, g)| *p == program && *g == group)
        {
            return false;
        }
        self.0.retain(|(known, _)| *known != program);
        self.0.insert(0, (program, group));
        self.0.truncate(LIMIT);
        true
    }
}

impl DaemonState {
    pub(crate) fn auto_switch_on(&self) -> bool {
        self.config
            .lock()
            .is_ok_and(|config| config.popup.auto_switch)
    }

    /// Read the saved memory again (after a restore).
    pub(crate) fn load_auto_switch(&self) {
        let entries = self
            .store_read()
            .ok()
            .and_then(|store| store.as_ref().map(clipmonger_core::Store::auto_switch))
            .unwrap_or_default();
        if let Ok(mut memory) = self.autoswitch.lock() {
            *memory = AutoSwitch::new(entries);
        }
    }

    /// Save the memory. A profile that cannot be written keeps it until the
    /// service stops.
    fn save_auto_switch(&self) {
        // One writer at a time, so an older list cannot land last. The list
        // itself is not held while writing: a press reads it.
        let Ok(_writing) = self.autoswitch_write.lock() else {
            return;
        };
        let Ok(entries) = self.autoswitch.lock().map(|memory| memory.0.clone()) else {
            return;
        };
        if let Ok(store) = self.store_read() {
            if let Some(store) = store.as_ref() {
                let _ = store.set_auto_switch(&entries);
            }
        }
    }

    pub(crate) fn forget_auto_switch(&self) {
        if let Ok(mut memory) = self.autoswitch.lock() {
            memory.0.clear();
        }
        self.save_auto_switch();
    }

    /// The group is gone (the store has dropped its saved entries).
    pub(crate) fn forget_auto_switch_group(&self, group: &str) {
        if let Ok(mut memory) = self.autoswitch.lock() {
            memory.0.retain(|(_, known)| known != group.trim());
        }
    }

    /// The group to open the popup on for `program`.
    pub(crate) fn auto_switch_group(&self, program: Option<&str>) -> Option<String> {
        let program = program?;
        if !self.auto_switch_on() {
            return None;
        }
        let memory = self.autoswitch.lock().ok()?;
        memory.group(program).map(str::to_string)
    }

    /// Remember the group of permanent clip `id` after `delivered`, for the
    /// program it was pasted into.
    pub(crate) fn note_group_paste(&self, id: uuid::Uuid, delivered: &Value, params: &Value) {
        self.note_group_paste_with(id, delivered, params, |target| {
            self.program_in_front(target)
        });
    }

    /// [`Self::note_group_paste`] with the lookup of a window's program.
    pub(crate) fn note_group_paste_with(
        &self,
        id: uuid::Uuid,
        delivered: &Value,
        params: &Value,
        program_of: impl FnOnce(Option<u64>) -> Option<String>,
    ) {
        // A clip that was only put on the clipboard went into no program.
        if !self.auto_switch_on()
            || params.get("deliver").and_then(Value::as_str) == Some("clipboard")
            || delivered.get("toast").is_some()
            || delivered.get("copied").is_some()
        {
            return;
        }
        // The GNOME extension names the program it pasted into.
        let program = delivered
            .get("program")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let target = crate::requested_target(params).ok().flatten();
                program_of(target)
            });
        if let Some(program) = program {
            self.remember_group_paste(id, program);
        }
    }

    pub(crate) fn remember_group_paste(&self, id: uuid::Uuid, program: String) {
        if program.is_empty() || !self.auto_switch_on() {
            return;
        }
        let group = self.store_read().ok().and_then(|store| {
            let store = store.as_ref()?;
            let clip = store.get_permanent(id).ok()??;
            // A hotkey-only group is never shown, so it is not one to switch to.
            let hidden = store
                .list_perm_groups()
                .ok()?
                .iter()
                .any(|g| g.system && g.name == clip.group);
            (clip.kind != PermanentKind::System && !hidden && !clip.group.is_empty())
                .then_some(clip.group)
        });
        let Some(group) = group else {
            return;
        };
        let changed = self
            .autoswitch
            .lock()
            .is_ok_and(|mut memory| memory.remember(program, group));
        if changed {
            self.save_auto_switch();
        }
    }

    /// The program of the window a popup press goes to. `captured` is what
    /// the X11 capture of the press read, `extension` what the GNOME
    /// extension reported; elsewhere the target itself or the Wayland focus
    /// tracker is asked. A Wayland session never trusts `XWayland`, which
    /// would name a window that need not be in front.
    #[allow(unused_variables, clippy::needless_pass_by_value)]
    pub(crate) fn program_of_press(
        &self,
        target: Option<u64>,
        captured: Option<String>,
        extension: Option<String>,
    ) -> Option<String> {
        #[cfg(all(windows, feature = "backend-windows"))]
        return target.and_then(|hwnd| self.program_of_window(hwnd));
        #[cfg(macos_backend)]
        return target.and_then(|pid| self.program_of_window(pid));
        #[cfg(not(any(all(windows, feature = "backend-windows"), macos_backend)))]
        {
            #[cfg(linux_x11)]
            if crate::x11_session() && self.caps.has_backend("x11") {
                return captured;
            }
            #[cfg(linux_wayland)]
            let extension = extension.or_else(|| self.tracked_program());
            extension
        }
    }

    /// The program of `target`, or else of the window in front, where the
    /// service can ask.
    #[allow(unused_variables, clippy::unused_self)]
    fn program_in_front(&self, target: Option<u64>) -> Option<String> {
        #[cfg(all(windows, feature = "backend-windows"))]
        {
            let target = target.or_else(|| {
                clipmonger_backend_windows::foreground_window_id().map(i64::cast_unsigned)
            })?;
            self.program_of_window(target)
        }
        #[cfg(macos_backend)]
        {
            let target = target.or_else(|| {
                let pid = clipmonger_backend_macos::MacForeground::focused_pid()?;
                u64::try_from(pid).ok()
            })?;
            self.program_of_window(target)
        }
        #[cfg(not(any(all(windows, feature = "backend-windows"), macos_backend)))]
        {
            #[cfg(linux_x11)]
            if crate::x11_session() && self.caps.has_backend("x11") {
                let foreground = clipmonger_backend_x11::X11Foreground::connect(None).ok()?;
                let target = match target {
                    Some(window) => foreground.target_for_window(window),
                    None => foreground.capture_target(),
                };
                return Some(target.ok()?.app.exe);
            }
            #[cfg(linux_wayland)]
            return self.tracked_program();
            #[cfg(not(linux_wayland))]
            None
        }
    }

    /// The window in front as the `KWin` script or the toplevel tracker saw
    /// it (Wayland other than GNOME, which has neither).
    #[cfg(linux_wayland)]
    fn tracked_program(&self) -> Option<String> {
        let focus = self.focus.lock().ok()?;
        focus
            .target
            .as_ref()?
            .iter()
            .find(|id| !id.is_empty())
            .cloned()
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    #[allow(clippy::unused_self)]
    fn program_of_window(&self, hwnd: u64) -> Option<String> {
        let target =
            clipmonger_backend_windows::foreground::target_for_hwnd(hwnd.cast_signed()).ok()?;
        Some(target.app.exe).filter(|exe| !exe.is_empty())
    }

    #[cfg(macos_backend)]
    #[allow(clippy::unused_self)]
    fn program_of_window(&self, pid: u64) -> Option<String> {
        let target = clipmonger_backend_macos::MacForeground::new()
            .ok()?
            .target_for_pid(i32::try_from(pid).ok()?)
            .ok()?;
        Some(target.app.exe).filter(|exe| !exe.is_empty())
    }

    /// Whether the popup learns which program it was opened over.
    pub(crate) fn target_program_known(&self) -> bool {
        #[cfg(all(windows, feature = "backend-windows"))]
        if self.caps.has_backend("windows") {
            return true;
        }
        #[cfg(linux_x11)]
        if self.x11_session && self.caps.has_backend("x11") {
            return true;
        }
        #[cfg(macos_backend)]
        if self.caps.has_backend("macos") {
            return true;
        }
        #[cfg(linux_wayland)]
        return self.extension_names_programs()
            || self.focus.lock().is_ok_and(|focus| focus.tracking);
        #[cfg(not(linux_wayland))]
        false
    }
}
