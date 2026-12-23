//! The popup opening on the permanent group the service names, the one last
//! used with the program in front (`AutoSwitch`).

use super::PopupApp;

/// What `AutoSwitch` changed, so that another program does not inherit it.
#[derive(Debug, Default)]
pub(super) struct AutoGroup {
    /// The group opened and what was open before it.
    opened: Option<(String, Option<String>)>,
    /// The group to open once the permanent groups arrive.
    wanted: Option<String>,
}

impl PopupApp {
    /// The permanent group on screen.
    fn current_group(&self) -> Option<String> {
        if self.sets_layout {
            let group = self.sets.groups().get(self.sets.open_group()?)?;
            return Some(group.name.clone());
        }
        let config = self.config.lock().ok()?;
        config
            .perm_vm
            .group_names()
            .into_iter()
            .nth(config.perm_source?)
    }

    /// Put `name` on screen with its first clip selected; `None` shows no
    /// group. `false` when the group is not loaded.
    fn show_group(&mut self, name: Option<&str>) -> bool {
        if self.sets_layout {
            let shown = self.sets.show_group(name);
            self.sets_reveal |= shown;
            return shown;
        }
        let Ok(mut config) = self.config.lock() else {
            return false;
        };
        let Some(name) = name else {
            config.perm_source = None;
            return true;
        };
        let Some(index) = config
            .perm_vm
            .group_names()
            .iter()
            .position(|group| group == name)
        else {
            return false;
        };
        config.perm_vm.select_group(index);
        config.perm_source = Some(index);
        true
    }

    /// The popup opened; `group` is what the service named for the program
    /// in front, if anything.
    pub(super) fn auto_switch(&mut self, group: Option<String>) {
        // Undo our own switch, unless the user has changed the group since.
        if let Some((opened, before)) = self.auto_group.opened.take() {
            if self.current_group().as_ref() == Some(&opened) {
                self.show_group(before.as_deref());
            }
        }
        self.auto_group.wanted = group;
        self.open_wanted_group();
    }

    /// Open the named group if it is loaded. It stays wanted until
    /// [`Self::groups_arrived`], as what is loaded may be out of date.
    fn open_wanted_group(&mut self) {
        let Some(name) = self.auto_group.wanted.clone() else {
            return;
        };
        let before = match self.auto_group.opened.take() {
            Some((_, before)) => before,
            None => self.current_group(),
        };
        self.sync_sets();
        if self.show_group(Some(&name)) {
            self.auto_group.opened = Some((name, before));
        }
    }

    /// The groups asked for on opening are here.
    pub(super) fn groups_arrived(&mut self) {
        self.open_wanted_group();
        self.auto_group.wanted = None;
    }
}
