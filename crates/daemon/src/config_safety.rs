//! Preserve an unclean config before any Settings write can replace it.
use std::{
    fs,
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use clipmonger_core::Config;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use super::DaemonState;
use clipmonger_core::config_stage::ConfigStage;

pub(super) enum ConfigBackup {
    Pending,
    Done(Option<String>),
}

impl DaemonState {
    pub(super) fn config_load_status(&self) -> Value {
        self.config.lock().map_or(Value::Null, |config| {
            let backup = if config.load_problems.is_empty() {
                None
            } else {
                self.config_backup
                    .lock()
                    .ok()
                    .and_then(|backup| match &*backup {
                        ConfigBackup::Pending => None,
                        ConfigBackup::Done(name) => name.clone(),
                    })
            };
            json!({
                "config": &*config,
                "load_problems": config.load_problems,
                "broken_backup": backup,
                "warned_newer_version": config.warned_newer_version,
            })
        })
    }

    pub(super) fn preserve_invalid_config(
        &self,
        config: &Config,
        target: &Path,
    ) -> Result<(), IpcError> {
        if config.load_problems.is_empty() {
            return Ok(());
        }
        let mut backup = self
            .config_backup
            .lock()
            .map_err(|_| IpcError::new("internal", "config backup state poisoned".into()))?;
        if matches!(*backup, ConfigBackup::Pending) {
            let name = backup_original(target).map_err(|error| {
                use clipmonger_core::runtime_log::{global_emit, core_class, core_code, Role, Severity};
                let error = clipmonger_core::CoreError::Io(error);
                let _ = global_emit(Role::Daemon, Severity::Warn, "config.backup_failed",
                    &[("class", core_class(&error)), ("code", &core_code(&error))]);
                IpcError::new(
                    "backend",
                    "config: could not preserve the original file; the configuration was not changed"
                        .into(),
                )
            })?;
            // Remember completion even when the file was removed or the later save fails.
            *backup = ConfigBackup::Done(name);
        }
        Ok(())
    }

    pub(super) fn save_config_candidate(
        &self,
        candidate: &Config,
        target: &Path,
        key: &str,
        old_enabled: bool,
    ) -> Result<(), IpcError> {
        if key != "autostart.enabled" && candidate.autostart.enabled != old_enabled {
            return Err(IpcError::new(
                "backend",
                "config.set: invalid autostart change".into(),
            ));
        }
        // Links can point outside the managed profile, including during restore.
        if target.is_symlink() {
            return Err(IpcError::new(
                "backend",
                clipmonger_core::config_stage::CONFIG_LINK_MESSAGE.into(),
            ));
        }
        self.preserve_invalid_config(candidate, target)?;
        if key != "autostart.enabled" {
            return candidate
                .save(target)
                .map_err(|e| IpcError::new("backend", format!("config.set: {e}")));
        }
        let text = candidate
            .to_toml()
            .map_err(|_| IpcError::new("backend", "config.set: serialization failed".into()))?;
        let stage = ConfigStage::create(target, text.as_bytes()).map_err(|error| {
            IpcError::new("backend", format!("config.set: staging failed: {error}"))
        })?;
        if let Err(error) = self.apply_autostart_sync(candidate.autostart.enabled) {
            return Err(IpcError::new(
                super::runtime_platform_class(&error),
                "config.set: autostart was not applied; OS state may have changed".into(),
            ));
        }
        if stage.commit().is_err() {
            let _ = self.apply_autostart_sync(old_enabled);
            return Err(IpcError::new(
                "backend",
                "config.set: commit failed; OS state may differ".into(),
            ));
        }
        Ok(())
    }
}

fn backup_original(target: &Path) -> std::io::Result<Option<String>> {
    let original = match fs::read(target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_secs();
    loop {
        let name = format!("config.toml.broken-{seconds}");
        let path = target.with_file_name(&name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                let written = file.write_all(&original).and_then(|()| file.sync_all());
                drop(file);
                if let Err(error) = written {
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(Some(name));
            }
            // A prior backup is never replaced, even within the same second.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                seconds = seconds
                    .checked_add(1)
                    .ok_or_else(|| std::io::Error::other("backup names exhausted"))?;
            }
            Err(error) => return Err(error),
        }
    }
}
