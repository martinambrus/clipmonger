//! Preserve an unclean config before any Settings write can replace it.
use std::{
    fs,
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use clipmonger_core::{
    config::ConfigLoadProblem,
    config_stage::ConfigStage,
    runtime_log::{core_class, core_code, global_emit, Role, Severity},
    Config,
};
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use super::DaemonState;

const PRESERVE_FAILED: &str =
    "config: could not preserve the original file; the configuration was not changed";

pub(super) enum ConfigBackup {
    Pending,
    Done(Option<String>),
}

impl DaemonState {
    pub(super) fn config_load_status(&self) -> Value {
        let Ok(config) = self.config.lock().map(|config| config.clone()) else {
            return Value::Null;
        };
        let (backup, pending) =
            self.config_backup
                .lock()
                .map_or((None, true), |backup| match &*backup {
                    ConfigBackup::Pending => (None, true),
                    ConfigBackup::Done(name) => (name.clone(), false),
                });
        let save_blocked = self.config_save_blocked(pending && !config.load_problems.is_empty());
        json!({
            "config": config,
            "load_problems": config.load_problems,
            "broken_backup": backup,
            "save_blocked": save_blocked,
            "warned_newer_version": config.warned_newer_version,
        })
    }

    fn config_save_blocked(&self, preserve_original: bool) -> Option<&'static str> {
        let profile = self.profile_dir.lock().ok()?.clone();
        if profile.as_os_str().is_empty() {
            return None;
        }
        let target = profile.join("config.toml");
        let meta = fs::symlink_metadata(&target).ok()?;
        if meta.file_type().is_symlink() {
            return Some("link");
        }
        if !meta.file_type().is_file() || (preserve_original && fs::File::open(&target).is_err()) {
            return Some("unreadable");
        }
        if ConfigStage::check_target(&target).is_err() {
            return Some("read_only");
        }
        None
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
                let error = clipmonger_core::CoreError::Io(error);
                let _ = global_emit(
                    Role::Daemon,
                    Severity::Warn,
                    "config.backup_failed",
                    &[("class", core_class(&error)), ("code", &core_code(&error))],
                );
                IpcError::new("backend", PRESERVE_FAILED.into())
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
        ConfigStage::check_target(target)
            .map_err(|error| IpcError::new("backend", format!("config.set: {error}")))?;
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

// Backup creation accepts valid TOML even when its regex set exceeds runtime limits.
pub(super) fn restore_rejects_problem(problem: &ConfigLoadProblem) -> bool {
    match (problem.key.as_str(), problem.reason.as_str()) {
        ("privacy.ignore_patterns", "combined pattern set exceeds limits") => false,
        (key, "too many patterns") if key.starts_with("privacy.ignore_patterns[") => false,
        _ => true,
    }
}

fn backup_original(target: &Path) -> std::io::Result<Option<String>> {
    let original = match fs::read(target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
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
                // The backup file must sync even when directory sync is unsupported.
                let written = file
                    .write_all(&original)
                    .and_then(|()| file.sync_all())
                    .and_then(|()| clipmonger_core::store::fsync_dir(parent));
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
