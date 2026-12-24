//! `config.export`, `config.import` and `config.reset`: whole sets of
//! settings, validated as `config.set` validates one and written at once.
//! Replies carry values; logs never do.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use clipmonger_core::settings_transfer::{self as settings, Change, Note};
use clipmonger_core::transfer::import::takes_typing_key;
use clipmonger_core::transfer::record::MAX_SETTINGS_BYTES;
use clipmonger_core::transfer::{atomic, TransferError};
use clipmonger_core::Config;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use super::transfer_jobs::normal_chord;
use super::{apply_config_key, retention_limits, settle_load_problems, wire_size, DaemonState};

/// A longer old or new value is left out of a reply.
const SHOWN_MAX: usize = 200 * 1024;
/// Most bytes of values and list entries one reply holds, so that it fits one
/// line with the rest of it.
pub(super) const SHOWN_TOTAL: usize = 600 * 1024;
/// Most added and removed entries of lists a reply names: nobody reads more.
const ENTRIES_MAX: usize = 2000;

/// What one import or reset would do.
#[derive(Default)]
struct Outcome {
    changes: Vec<Change>,
    ignored: Vec<Note>,
    refused: Vec<Note>,
    env_skipped: Vec<&'static str>,
    kept: Vec<Value>,
    removes_clips: u64,
}

impl Outcome {
    /// The reply, holding at most `bytes_left` of values and entries, and
    /// the settings whose change it cannot show in full. What nobody could
    /// read is not applied.
    fn reply(mut self, mut bytes_left: usize) -> (Value, Vec<&'static str>) {
        let mut entries_left = ENTRIES_MAX;
        let mut unshown = Vec::new();
        let changes: Vec<Value> = self
            .changes
            .iter_mut()
            .map(|change| {
                let Some((mut added, mut removed)) = settings::list_diff(change) else {
                    let old = shorten(&mut change.old, &mut bytes_left);
                    let new = shorten(&mut change.new, &mut bytes_left);
                    if old || new {
                        unshown.push(change.key);
                    }
                    return json!(change);
                };
                let mut hidden = 0;
                for list in [&mut added, &mut removed] {
                    let fits = list
                        .iter()
                        .take(entries_left)
                        .take_while(|entry| {
                            let bytes = wire_size(entry);
                            let fits = bytes <= bytes_left;
                            bytes_left = bytes_left.saturating_sub(bytes);
                            fits
                        })
                        .count();
                    entries_left -= fits;
                    hidden += list.len() - fits;
                    list.truncate(fits);
                }
                if hidden > 0 {
                    unshown.push(change.key);
                }
                json!({
                    "key": change.key,
                    "weakens": change.weakens,
                    "added": added,
                    "removed": removed,
                    "hidden": hidden,
                })
            })
            .collect();
        let reply = json!({
            "changes": changes,
            "unshown": unshown,
            "ignored": self.ignored,
            "refused": self.refused,
            "env_skipped": self.env_skipped,
            "kept": self.kept,
            "removes_clips": self.removes_clips,
        });
        (reply, unshown)
    }
}

/// Replace a value too long for the reply by its size; `true` if it was.
fn shorten(value: &mut Value, bytes_left: &mut usize) -> bool {
    let bytes = wire_size(value);
    if bytes <= SHOWN_MAX.min(*bytes_left) {
        *bytes_left -= bytes;
        return false;
    }
    *value = Value::from(format!("({bytes} bytes, not shown)"));
    true
}

/// Refuse to apply `what` while the change of `key` cannot be read.
fn too_long_to_show(key: &str, what: &str) -> IpcError {
    IpcError::new(
        "too_large",
        format!(
            "{key} is too long to show, so this {what} cannot be applied. \
             Shorten it or set it by hand."
        ),
    )
}

/// What was confirmed is not what would be done any more.
fn settings_changed() -> IpcError {
    IpcError::new(
        "settings_changed",
        "the settings changed since the check, check again".into(),
    )
}

fn failed(message: impl std::fmt::Display) -> IpcError {
    IpcError::new("backend", message.to_string())
}

/// The `path` parameter; relative ones would depend on where the daemon runs.
fn absolute(path: &str) -> Result<&Path, IpcError> {
    let path = Path::new(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(IpcError::new(
            "invalid_params",
            "an absolute path is required".into(),
        ))
    }
}

/// Read a settings file, refusing anything that is not a small regular file.
fn read_settings(path: &Path) -> Result<String, IpcError> {
    let unreadable = |e: std::io::Error| failed(format!("cannot read the file: {e}"));
    // Opening a pipe would wait for its writer.
    if !std::fs::metadata(path).map_err(unreadable)?.is_file() {
        return Err(failed("not a file"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(unreadable)?
        .take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(failed("the file is too large for settings"));
    }
    String::from_utf8(bytes).map_err(|_| failed("not a settings file"))
}

/// Set one value in `candidate` as `config.set` does; unchanged on refusal.
fn set_value(candidate: &mut Config, key: &str, value: &Value) -> Result<(), String> {
    let mut trial = candidate.clone();
    apply_config_key(&mut trial, key, value).map_err(|reason| {
        // The reply names the key itself.
        match reason.strip_prefix(key).and_then(|r| r.strip_prefix(": ")) {
            Some(rest) => rest.to_string(),
            None => reason,
        }
    })?;
    if key == "privacy.ignore_patterns" {
        clipmonger_core::ignore_patterns::validate_all(&trial.privacy.ignore_patterns)
            .map_err(|e| format!("pattern {}: {}", e.index + 1, e.message))?;
    }
    *candidate = trial;
    Ok(())
}

/// Whether `value` for `key` would bind a typing or clipboard key in every
/// program. A file anyone may have written must not do that unasked.
fn unsafe_hotkey(key: &str, value: &Value) -> bool {
    matches!(
        key,
        "popup.hotkey"
            | "popup.plain_paste_hotkey"
            | "popup.ignore_next_hotkey"
            | "popup.queue_hotkey"
    ) && value
        .as_str()
        .and_then(normal_chord)
        .is_some_and(|chord| takes_typing_key(&chord))
}

/// What applying the settings in `text` to `current` would do, and the file
/// settings it would leave.
fn settings_candidate(current: &Config, text: &str) -> Result<(Config, Outcome), IpcError> {
    let parsed = settings::parse(text).map_err(failed)?;
    let file = current.without_env();
    let overridden = current.env_overridden_keys();
    let mut candidate = file.clone();
    let mut out = Outcome {
        ignored: parsed.ignored,
        refused: parsed.refused,
        ..Outcome::default()
    };
    let mut keys = Vec::new();
    for (key, value) in parsed.entries {
        if overridden.contains(&key) {
            out.env_skipped.push(key);
        } else if settings::value_of(&file, key) != value {
            if unsafe_hotkey(key, &value) {
                out.refused.push(Note::new(key, "unsafe"));
                continue;
            }
            match set_value(&mut candidate, key, &value) {
                Ok(()) => keys.push(key),
                Err(reason) => out.refused.push(Note::new(key, &reason)),
            }
        }
    }
    out.changes = settings::diff(&file, &candidate, &keys);
    Ok((candidate, out))
}

/// The retention caps `file` would have with the environment applied.
fn limits_of(file: &Config) -> clipmonger_core::policy::Limits {
    let mut effective = file.clone();
    effective.apply_env();
    retention_limits(&effective)
}

impl DaemonState {
    fn config_snapshot(&self) -> Result<Config, IpcError> {
        self.config
            .lock()
            .map(|config| config.clone())
            .map_err(|_| IpcError::new("internal", "config state poisoned".into()))
    }

    /// The configuration that applying the settings in `text` would put in
    /// force, and whether that runs retention first.
    pub(super) fn config_after_import(&self, text: &str) -> Result<(Config, bool), IpcError> {
        let current = self.config_snapshot()?;
        let (mut candidate, out) = settings_candidate(&current, text)?;
        if out.changes.is_empty() {
            return Ok((current, false));
        }
        candidate.apply_env();
        let retains = retention_limits(&current) != retention_limits(&candidate);
        Ok((candidate, retains))
    }

    fn config_profile(&self) -> Result<PathBuf, IpcError> {
        let profile = self
            .profile_dir
            .lock()
            .map_or_else(|_| PathBuf::new(), |dir| dir.clone());
        if profile.as_os_str().is_empty() {
            return Err(IpcError::new("unavailable", "no profile dir".into()));
        }
        Ok(profile)
    }

    fn clips_removed_by(&self, limits: &clipmonger_core::policy::Limits) -> Result<u64, IpcError> {
        self.with_store(|store| {
            store
                .retention_would_remove(limits)
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })
    }

    /// Refuse to write a file into the profile folder, over the daemon's own.
    pub(super) fn refuse_in_profile(&self, target: &Path) -> Result<(), IpcError> {
        let folder = target
            .parent()
            .ok_or_else(|| failed("not a file path"))?
            .canonicalize()
            .map_err(|e| failed(format!("cannot write there: {e}")))?;
        let profile = self.config_profile()?.canonicalize().map_err(failed)?;
        if folder.starts_with(&profile) {
            return Err(IpcError::new(
                "refused_path",
                "the file cannot be inside the profile folder".into(),
            ));
        }
        Ok(())
    }

    /// `config.export {path?, overwrite?}`: the file settings as TOML, in the
    /// reply or written to `path`.
    pub(super) fn handle_config_export(&self, params: &Value) -> Result<Value, IpcError> {
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".into()))?;
        let text = settings::export_toml(&self.config_snapshot()?).map_err(failed)?;
        if text.len() as u64 > MAX_SETTINGS_BYTES {
            return Err(failed(TransferError::SettingsTooLarge));
        }
        let Some(path) = params.get("path").and_then(Value::as_str) else {
            return Ok(json!({"toml": text}));
        };
        let target = absolute(path)?;
        self.refuse_in_profile(target)?;
        let overwrite = params.get("overwrite").and_then(Value::as_bool) == Some(true);
        atomic::write_file(target, overwrite, |file| {
            file.write_all(text.as_bytes())?;
            Ok(())
        })
        .map_err(|error| match error {
            TransferError::TargetExists => IpcError::new("target_exists", error.to_string()),
            error => failed(error),
        })?;
        Ok(json!({"path": path}))
    }

    /// `config.import {path, dry_run?, digest?}`; a dry run unless `dry_run`
    /// is `false`, which needs the digest the dry run returned. That names
    /// the file and, after a dot, what the dry run listed.
    pub(super) fn handle_config_import(&self, params: &Value) -> Result<Value, IpcError> {
        let path = params
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| IpcError::new("invalid_params", "path required".into()))?;
        let text = read_settings(absolute(path)?)?;
        self.import_settings_text(
            &text,
            params.get("dry_run").and_then(Value::as_bool) != Some(false),
            params.get("digest").and_then(Value::as_str),
            SHOWN_TOTAL,
        )
    }

    /// Check, and unless `dry_run` apply, the settings in `text`, showing at
    /// most `room` bytes of values.
    pub(super) fn import_settings_text(
        &self,
        text: &str,
        dry_run: bool,
        digest: Option<&str>,
        room: usize,
    ) -> Result<Value, IpcError> {
        let file = settings::digest(text.as_bytes());
        if !dry_run && digest.and_then(|d| d.split('.').next()) != Some(file.as_str()) {
            return Err(IpcError::new(
                "changed",
                "the file changed since it was checked".into(),
            ));
        }
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".into()))?;
        let current = self.config_snapshot()?;
        let (candidate, mut out) = settings_candidate(&current, text)?;
        let limits = limits_of(&candidate);
        if limits != retention_limits(&current) {
            out.removes_clips = self.clips_removed_by(&limits)?;
        }
        let checked = format!(
            "{file}.{}",
            settings::plan_digest(&out.changes, out.removes_clips)
        );
        let changes = out.changes.clone();
        let (mut reply, unshown) = out.reply(room);
        if !dry_run {
            if digest != Some(checked.as_str()) {
                return Err(settings_changed());
            }
            if let Some(key) = unshown.first() {
                return Err(too_long_to_show(key, "file"));
            }
            let retain = self.apply_settings(&current, candidate, &changes)?;
            if retain {
                self.retain_after_config_set();
            }
        }
        reply["digest"] = Value::from(checked);
        Ok(reply)
    }

    /// `config.reset {keys | all, privacy_lists?, dry_run?, digest?}`: defaults
    /// for the chosen settings; a dry run unless `dry_run` is `false`, which
    /// needs the digest the dry run returned. No clip is removed: a history
    /// limit that would remove some is kept.
    pub(super) fn handle_config_reset(&self, params: &Value) -> Result<Value, IpcError> {
        let flag = |name: &str| params.get(name).and_then(Value::as_bool);
        let keys: Option<Vec<String>> = match params.get("keys").and_then(Value::as_array) {
            _ if flag("all") == Some(true) => None,
            Some(keys) => Some(
                keys.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            ),
            None => {
                return Err(IpcError::new(
                    "invalid_params",
                    "keys or all required".into(),
                ))
            }
        };
        let plan = settings::reset_plan(keys.as_deref(), flag("privacy_lists") == Some(true));
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".into()))?;
        let current = self.config_snapshot()?;
        let file = current.without_env();
        let overridden = current.env_overridden_keys();
        let mut candidate = file.clone();
        let mut out = Outcome {
            ignored: plan.ignored,
            ..Outcome::default()
        };
        let defaults = Config::default();
        for key in plan.privacy_kept {
            if settings::value_of(&file, key) != settings::value_of(&defaults, key) {
                out.kept
                    .push(json!({"key": key, "reason": "privacy_list", "removes": 0}));
            }
        }
        let mut reset = Vec::new();
        for (key, target) in plan.targets {
            if overridden.contains(&key) {
                out.env_skipped.push(key);
            } else if settings::value_of(&file, key) != target.clone().unwrap_or(Value::Null) {
                match target {
                    Some(value) => {
                        if let Err(reason) = set_value(&mut candidate, key, &value) {
                            out.refused.push(Note::new(key, &reason));
                            continue;
                        }
                    }
                    None => settings::remove(&mut candidate, key),
                }
                reset.push(key);
            }
        }
        self.keep_history_limits(&file, &mut candidate, &reset, &mut out.kept)?;
        out.changes = settings::diff(&file, &candidate, &reset);
        let checked = settings::plan_digest(&out.changes, out.removes_clips);
        let changes = out.changes.clone();
        let (mut reply, unshown) = out.reply(SHOWN_TOTAL);
        if flag("dry_run") == Some(false) {
            if params.get("digest").and_then(Value::as_str) != Some(checked.as_str()) {
                return Err(settings_changed());
            }
            if let Some(key) = unshown.first() {
                return Err(too_long_to_show(key, "reset"));
            }
            // No retention run: whatever the limits now allow can wait.
            self.apply_settings(&current, candidate, &changes)?;
        }
        reply["digest"] = Value::from(checked);
        Ok(reply)
    }

    /// Put back the history limits in `candidate` whose new values would have
    /// retention delete clips it would not delete with those in `file`.
    fn keep_history_limits(
        &self,
        file: &Config,
        candidate: &mut Config,
        reset: &[&'static str],
        kept: &mut Vec<Value>,
    ) -> Result<(), IpcError> {
        if limits_of(file) == limits_of(candidate) {
            return Ok(());
        }
        let now = self.clips_removed_by(&limits_of(file))?;
        let more = |config: &Config| -> Result<u64, IpcError> {
            Ok(self
                .clips_removed_by(&limits_of(config))?
                .saturating_sub(now))
        };
        let combined = more(candidate)?;
        if combined == 0 {
            return Ok(());
        }
        let mut limits: Vec<&str> = reset
            .iter()
            .copied()
            .filter(|key| settings::HISTORY_LIMITS.contains(key))
            .collect();
        let keep = |candidate: &mut Config, key: &str, removes: u64, kept: &mut Vec<Value>| {
            kept.push(json!({"key": key, "reason": "history_limit", "removes": removes}));
            set_value(candidate, key, &settings::value_of(file, key)).map_err(failed)
        };
        let mut alone = Vec::new();
        for &key in &limits {
            let mut only = file.clone();
            set_value(&mut only, key, &settings::value_of(candidate, key)).map_err(failed)?;
            let removes = more(&only)?;
            if removes > 0 {
                alone.push((key, removes));
            }
        }
        for (key, removes) in alone {
            keep(candidate, key, removes, kept)?;
            limits.retain(|limit| *limit != key);
        }
        // Limits can remove clips together that none removes by itself.
        if more(candidate)? > 0 {
            for key in limits {
                keep(candidate, key, combined, kept)?;
            }
        }
        Ok(())
    }

    /// Write and publish `candidate` as one change. The caller holds
    /// `profile_op`; returns whether the retention caps changed.
    fn apply_settings(
        &self,
        current: &Config,
        mut candidate: Config,
        changes: &[Change],
    ) -> Result<bool, IpcError> {
        if changes.is_empty() {
            return Ok(false);
        }
        let target = self.config_profile()?.join("config.toml");
        self.save_config_candidate(
            &candidate,
            &target,
            "config.import",
            current.autostart.enabled,
        )?;
        for change in changes {
            settle_load_problems(&mut candidate, change.key);
        }
        candidate.apply_env();
        let retention_changed = retention_limits(current) != retention_limits(&candidate);
        self.publish_config(candidate);
        Ok(retention_changed)
    }
}
