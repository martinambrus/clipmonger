//! Which macro scripts are on, and where they run.

use std::path::{Path, PathBuf};

use clipmonger_core::model::PermanentClip;
use clipmonger_scripthost::Connection;

use super::macro_approval as approval;
use super::macro_run::lock;
use super::{DaemonState, IpcError};

fn unwritable() -> IpcError {
    IpcError::new(
        "unavailable",
        "The list of scripts that are on could not be written.".to_string(),
    )
}

/// Callers that also change the database hold the store's read guard from
/// before that change, so that no restore falls between the two.
impl DaemonState {
    fn script_hash(&self, clip: &PermanentClip) -> Option<String> {
        let machine = self.machine().unwrap_or_default();
        clip.script()
            .map(|script| approval::script_hash(&machine, clip.id, script))
    }

    /// Whether the user allowed this very script to run here.
    pub(super) fn script_is_on(&self, clip: &PermanentClip) -> bool {
        self.script_hash(clip).is_some_and(|hash| {
            let _file = lock(&self.macros.scripts);
            approval::script_on(&self.profile_path(), clip.id, &hash)
        })
    }

    /// Turn the script of `clip` on or off, as its `js_on` says.
    pub(super) fn set_script_on(&self, clip: &PermanentClip) -> Result<(), IpcError> {
        let hash = self.script_hash(clip).filter(|_| clip.js_on);
        let _file = lock(&self.macros.scripts);
        approval::set_script(&self.profile_path(), clip.id, hash.as_deref())
            .map_err(|_| unwritable())
    }

    /// Turn every script off.
    pub(super) fn forget_scripts(&self) -> Result<(), IpcError> {
        let _file = lock(&self.macros.scripts);
        approval::forget_scripts(&self.profile_path()).map_err(|_| unwritable())
    }

    /// Run scripts in a `__script-host` of `exe`, for a caller that is not the
    /// service's own program.
    #[doc(hidden)]
    pub fn set_script_host(&self, exe: &Path) {
        *lock(&self.macros.host) = Some(exe.to_path_buf());
    }

    pub(super) fn script_host(&self) -> std::io::Result<Connection> {
        let set = lock(&self.macros.host).clone();
        // A test binary cannot be a host.
        #[cfg(test)]
        if set.is_none() {
            return Connection::in_thread();
        }
        // On Linux the link still starts this program after an upgrade
        // replaced its file.
        let exe = match set {
            Some(exe) => exe,
            None if cfg!(target_os = "linux") => PathBuf::from("/proc/self/exe"),
            None => std::env::current_exe()?,
        };
        Connection::spawn(clipmonger_scripthost::host_command(&exe))
    }
}
