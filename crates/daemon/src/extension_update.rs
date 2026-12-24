//! GNOME runs the old code of an updated extension until the next login, and
//! old extensions send too little to keep every privacy setting.
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

/// The build of the GNOME extension this service belongs with: the `build` of
/// its hello and `clipmonger-build` in its metadata.json.
const GNOME_EXTENSION_BUILD: u64 = 4;

const INSTALLED_METADATA: &str =
    "gnome-shell/extensions/clipmonger@extensions.clipmonger.dev/metadata.json";

/// The copy of the extension GNOME would load at the next login.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Installed {
    Current,
    Old,
    /// None found, or one that cannot be read.
    Unknown,
}

pub(super) struct ExtensionBuild {
    /// The connected extension is older than this service.
    old: AtomicBool,
    /// Where GNOME looks for extensions, the user's own folder first.
    data_dirs: Vec<PathBuf>,
}

impl Default for ExtensionBuild {
    fn default() -> Self {
        Self {
            old: AtomicBool::new(false),
            data_dirs: data_dirs(|name| std::env::var_os(name)),
        }
    }
}

impl ExtensionBuild {
    /// Read each time, so that an update installed meanwhile counts.
    fn installed(&self) -> Installed {
        for dir in &self.data_dirs {
            let text = match std::fs::read_to_string(dir.join(INSTALLED_METADATA)) {
                Ok(text) => text,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(_) => return Installed::Unknown,
            };
            // extensions.gnome.org numbers `version` itself, so the build has
            // a key of its own; a copy from before it says `version` only.
            let build = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|metadata| {
                    metadata["clipmonger-build"]
                        .as_u64()
                        .or_else(|| metadata["version"].as_u64())
                });
            return match build {
                Some(build) if build >= GNOME_EXTENSION_BUILD => Installed::Current,
                Some(_) => Installed::Old,
                None => Installed::Unknown,
            };
        }
        Installed::Unknown
    }
}

/// The data folders GNOME looks for extensions in, read with `var`.
fn data_dirs(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let set = |name| var(name).filter(|value| !value.is_empty());
    let user = set("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| Path::new(&home).join(".local/share")));
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    user.into_iter()
        .chain(std::env::split_paths(&system).filter(|dir| !dir.as_os_str().is_empty()))
        .collect()
}

impl super::DaemonState {
    /// The GNOME extension connected; `build` is what its hello said.
    pub fn gnome_extension_hello(&self, build: Option<u64>) {
        let old = build.is_none_or(|build| build < GNOME_EXTENSION_BUILD);
        // First, so that the status read after the caps change has it.
        self.extension_build.old.store(old, Ordering::SeqCst);
        self.set_extension_connected(true);
    }

    /// The last GNOME extension connection closed.
    pub fn gnome_extension_gone(&self) {
        self.extension_build.old.store(false, Ordering::SeqCst);
        self.set_extension_connected(false);
    }

    /// The `status` field: what finishes the update, if the extension is old.
    pub(super) fn extension_update_status(&self) -> Value {
        if !self.extension_build.old.load(Ordering::SeqCst) {
            return Value::Null;
        }
        // Unknown counts as a login: it is the step every case ends with.
        let (action, id) = if self.extension_build.installed() == Installed::Old {
            ("install", "extension.update_install")
        } else {
            ("login", "extension.update_login")
        };
        json!({"action": action, "text": super::texts::shown(id)})
    }

    /// Whether a report with the program names `names` must not be stored: an
    /// old extension names no program outside GTK, so a setting that depends
    /// on the program cannot be kept. Only while a login would end this, so
    /// that nobody loses copies for good. A list of programs to store refuses
    /// such a report by itself.
    pub(super) fn old_extension_hides_the_program(
        &self,
        names: &[&str],
        config: &clipmonger_core::Config,
    ) -> bool {
        self.extension_build.old.load(Ordering::SeqCst)
            && names.iter().all(|name| name.trim().is_empty())
            && (!config.privacy.denylist.is_empty()
                || !config.monitor.ignores.is_empty()
                || !config.privacy.rules.is_empty())
            && self.extension_build.installed() == Installed::Current
    }

    /// The reply to such a report. "Ignore next copy" stays armed, as the
    /// copy it waits for may be one the extension can name.
    pub(super) fn skip_unnamed_report(&self, initial: bool) -> Result<Value, IpcError> {
        self.count_privacy_skip("extension_old", true, initial, false)?;
        Ok(json!({"accepted": false}))
    }
}

#[cfg(test)]
#[path = "extension_update_tests.rs"]
mod tests;
