//! Preserve an unclean config before any Settings write can replace it.
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use clipmonger_core::{
    config::{ConfigLoadProblem, FileFallback, MonitorConfig},
    config_stage::ConfigStage,
    runtime_log::{core_class, core_code, global_emit, Role, Severity},
    Config,
};
use clipmonger_ipc::proto::IpcError;
use clipmonger_platform::types::Level;
use serde_json::{json, Value};

use super::DaemonState;

const CONFIG_FILE: &str = "config.toml";
const LAST_GOOD_FILE: &str = "config.toml.last-good";

const PRESERVE_FAILED: &str =
    "config: could not preserve the original file; the configuration was not changed";

/// The capture settings as the workers read them at start; none before that.
pub(super) type CaptureStarted = std::sync::Mutex<Option<MonitorConfig>>;

pub(super) enum ConfigBackup {
    Pending,
    Done(Option<String>),
}

/// A config.toml a poll could end a fallback with.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum ConfigSeen {
    Removed,
    Readable(Vec<u8>),
}

impl DaemonState {
    /// Remember what the capture workers are about to start with: they read
    /// these settings only once.
    pub fn note_capture_start(&self) {
        let started = self.config.lock().map(|config| config.monitor.clone());
        if let (Ok(started), Ok(mut slot)) = (started, self.capture_started.lock()) {
            *slot = Some(started);
        }
    }

    /// The settings that differ from what capture started with and that a
    /// worker here reads, so that only a restart applies them.
    pub(super) fn restart_needed(&self) -> Vec<&'static str> {
        let Some(started) = self.capture_started.lock().ok().and_then(|s| s.clone()) else {
            return Vec::new();
        };
        let Ok(now) = self.config.lock().map(|config| config.monitor.clone()) else {
            return Vec::new();
        };
        // Off where a Wayland route captures instead.
        let x11 = self.caps.has_backend("x11") && !self.xwayland_mirror("x11");
        // Without data-control the GNOME extension captures: it reads no
        // primary selection and takes a new poll interval at once.
        let wayland = self.caps.backend("wayland");
        let data_control = wayland
            .as_ref()
            .is_some_and(|caps| caps.transfer != Level::Unavailable);
        let primary = x11
            || wayland.is_some_and(|caps| {
                caps.notes
                    .iter()
                    .any(|note| note == "primary-selection available")
            });
        let polled = x11
            || data_control
            || self.caps.has_backend("windows")
            || self.caps.has_backend("macos");
        [
            ("monitor.poll_ms", polled && now.poll_ms != started.poll_ms),
            (
                "monitor.capture_primary",
                primary && now.capture_primary != started.capture_primary,
            ),
            (
                "monitor.primary_debounce_ms",
                primary && now.primary_debounce_ms != started.primary_debounce_ms,
            ),
        ]
        .into_iter()
        .filter_map(|(key, needed)| needed.then_some(key))
        .collect()
    }

    /// The settings a daemon runs on for `profile`: config.toml, or while
    /// that cannot be read the last readable copy of it, so that the privacy
    /// settings never get weaker by accident.
    #[must_use]
    pub fn load_profile_config(profile: &Path) -> Config {
        let file = profile.join(CONFIG_FILE);
        let kept = last_good(&profile.join(LAST_GOOD_FILE));
        let problem = match Config::load(&file) {
            Ok(config) => {
                if let Some(problem) = file_problem(&config) {
                    problem.clone()
                } else if is_dangling_link(&file) {
                    // `Config::load` takes it for a missing file.
                    unusable("unreadable")
                } else if kept.is_some() && fs::read(&file).is_ok_and(|bytes| is_blank(&bytes)) {
                    // What a crash or a full disk leaves of real settings.
                    unusable("empty file")
                } else {
                    return config;
                }
            }
            Err(error) => {
                let _ = global_emit(
                    Role::Daemon,
                    Severity::Warn,
                    "startup.config_failed",
                    &[("class", core_class(&error))],
                );
                unusable("unreadable")
            }
        };
        let (mut config, fallback) = if let Some(kept) = kept {
            (kept, FileFallback::LastGood)
        } else {
            let mut config = Config::default();
            config.apply_env();
            (config, FileFallback::Nothing)
        };
        config.load_problems.push(problem);
        config.file_fallback = Some(fallback);
        config
    }

    /// Copy a readable config.toml aside for [`Self::load_profile_config`].
    pub(super) fn keep_last_good_config(&self) {
        let Some(profile) = self.config_profile() else {
            return;
        };
        let Ok(bytes) = fs::read(profile.join(CONFIG_FILE)) else {
            return;
        };
        let target = profile.join(LAST_GOOD_FILE);
        if !holds_settings(&bytes) || fs::read(&target).is_ok_and(|kept| kept == bytes) {
            return;
        }
        if let Err(error) = ConfigStage::create(&target, &bytes).and_then(ConfigStage::commit) {
            let error = clipmonger_core::CoreError::Io(error);
            let _ = global_emit(
                Role::Daemon,
                Severity::Warn,
                "config.last_good_failed",
                &[("class", core_class(&error)), ("code", &core_code(&error))],
            );
        }
    }

    /// Leave a fallback once config.toml holds settings again or is gone. Acts only
    /// when two polls in a row see the same, so that a file still being
    /// written is not taken. Returns the autostart wish of settings it
    /// published.
    pub fn poll_config_file(&self) -> Option<bool> {
        self.file_fallback()?;
        let profile = self.config_profile()?;
        let file = profile.join(CONFIG_FILE);
        // `None` is a file that cannot be used yet.
        let look = || match fs::read(&file) {
            // A blank file may be an editor between truncating and writing.
            Ok(bytes) if holds_settings(&bytes) => Some(ConfigSeen::Readable(bytes)),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound && !is_dangling_link(&file) =>
            {
                Some(ConfigSeen::Removed)
            }
            _ => None,
        };
        let seen = look();
        let previous = std::mem::replace(&mut *self.config_poll.lock().ok()?, seen.clone());
        if seen.is_none() || seen != previous {
            return None;
        }
        let _op = self.profile_op.lock().ok()?;
        // A config.set may have ended the fallback while we waited.
        self.file_fallback()?;
        let config = Self::load_profile_config(&profile);
        if config.file_fallback.is_some() || look() != seen {
            return None;
        }
        if !config.load_problems.is_empty() {
            // The new file needs its own original copy before any edit.
            *self.config_backup.lock().ok()? = ConfigBackup::Pending;
        }
        let autostart = config.autostart.enabled;
        self.publish_config(config);
        // The user's limits are known again; a failure is logged and retried hourly.
        let _ = self.enforce_retention_locked("config_recovered");
        Some(autostart)
    }

    pub(super) fn file_fallback(&self) -> Option<FileFallback> {
        self.config.lock().ok()?.file_fallback
    }

    pub(super) fn config_profile(&self) -> Option<PathBuf> {
        let profile = self.profile_dir.lock().ok()?.clone();
        (!profile.as_os_str().is_empty()).then_some(profile)
    }

    fn config_path_text(&self) -> Option<String> {
        self.config_profile()
            .map(|profile| profile.join(CONFIG_FILE).display().to_string())
    }

    /// The `settings_file` field of `status`: null unless falling back.
    pub(super) fn settings_file_status(&self) -> Value {
        match (self.file_fallback(), self.config_path_text()) {
            (Some(fallback), Some(path)) => json!({"path": path, "using": fallback.as_str()}),
            _ => Value::Null,
        }
    }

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
            "file_fallback": config.file_fallback.map(FileFallback::as_str),
            "config_path": self.config_path_text(),
            "restart_needed": self.restart_needed(),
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
        if !meta.file_type().is_file() {
            return Some("invalid");
        }
        if preserve_original && fs::File::open(&target).is_err() {
            return Some("unreadable");
        }
        if let Err(error) = ConfigStage::check_target(&target) {
            return Some(if error.kind() == std::io::ErrorKind::PermissionDenied {
                "read_only"
            } else {
                "unwritable"
            });
        }
        None
    }

    fn remember_kept_config(&self, bytes: Option<Vec<u8>>) {
        if let Ok(mut kept) = self.config_kept.lock() {
            *kept = bytes;
        }
    }

    /// Whether saving over `target` would lose settings that cannot be used
    /// and are not kept yet. A file that may not be read cannot be judged, and
    /// does not block a save of clean settings.
    fn broken_on_disk(&self, target: &Path) -> bool {
        let Ok(bytes) = fs::read(target) else {
            return false;
        };
        let kept = self.config_kept.lock();
        if is_blank(&bytes) || kept.is_ok_and(|kept| kept.as_ref() == Some(&bytes)) {
            return false;
        }
        Config::load(target).map_or(true, |config| !config.load_problems.is_empty())
    }

    pub(super) fn preserve_invalid_config(
        &self,
        config: &Config,
        target: &Path,
    ) -> Result<(), IpcError> {
        let mut backup = self
            .config_backup
            .lock()
            .map_err(|_| IpcError::new("internal", "config backup state poisoned".into()))?;
        let first = matches!(*backup, ConfigBackup::Pending) && !config.load_problems.is_empty();
        // The file may have been broken since it was last read.
        if first || self.broken_on_disk(target) {
            let (name, original) = backup_original(target).map_err(|error| {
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
            self.remember_kept_config(original);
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
        let mut effective = candidate.clone();
        effective.apply_env();
        if key != "autostart.enabled" && effective.autostart.enabled != old_enabled {
            return Err(IpcError::new(
                "backend",
                "config.set: invalid autostart change".into(),
            ));
        }
        ConfigStage::check_target(target)
            .map_err(|error| IpcError::new("backend", format!("config.set: {error}")))?;
        self.preserve_invalid_config(candidate, target)?;
        if key != "autostart.enabled" {
            candidate
                .save(target)
                .map_err(|e| IpcError::new("backend", format!("config.set: {e}")))?;
            self.remember_kept_config(fs::read(target).ok());
            return Ok(());
        }
        let text = candidate
            .to_toml()
            .map_err(|_| IpcError::new("backend", "config.set: serialization failed".into()))?;
        let stage = ConfigStage::create(target, text.as_bytes()).map_err(|error| {
            IpcError::new("backend", format!("config.set: staging failed: {error}"))
        })?;
        if let Err(error) = self.apply_autostart_sync(effective.autostart.enabled) {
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
        self.remember_kept_config(fs::read(target).ok());
        Ok(())
    }
}

fn file_problem(config: &Config) -> Option<&ConfigLoadProblem> {
    config
        .load_problems
        .iter()
        .find(|problem| problem.key == CONFIG_FILE)
}

fn unusable(reason: &str) -> ConfigLoadProblem {
    ConfigLoadProblem {
        key: CONFIG_FILE.into(),
        reason: reason.into(),
    }
}

fn is_blank(bytes: &[u8]) -> bool {
    // An editor saving "with BOM" leaves the mark in an emptied file.
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    text.trim_ascii().is_empty()
}

/// A blank file parses as a table but says nothing about the user's wishes.
fn holds_settings(bytes: &[u8]) -> bool {
    !is_blank(bytes) && Config::is_toml_table(bytes)
}

fn is_dangling_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
        && fs::metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn last_good(path: &Path) -> Option<Config> {
    // `Config::load` takes a missing file for clean defaults.
    if !fs::read(path).is_ok_and(|bytes| holds_settings(&bytes)) {
        return None;
    }
    Config::load(path)
        .ok()
        .filter(|config| file_problem(config).is_none())
}

/// The name of the copy and what it holds; neither when there is no file.
fn backup_original(target: &Path) -> std::io::Result<(Option<String>, Option<Vec<u8>>)> {
    let original = match fs::read(target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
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
                return Ok((Some(name), Some(original)));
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
