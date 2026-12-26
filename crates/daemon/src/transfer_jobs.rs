//! `transfer.*`: export and import, run one at a time on a thread of their
//! own, so that a client can watch and cancel them. Replies name clips by
//! count only; logs never carry content.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread::JoinHandle;

use clipmonger_core::ignore_patterns::IgnorePatterns;
use clipmonger_core::settings_transfer;
use clipmonger_core::transfer::export::{self, ExportOptions, Format, Permanents};
use clipmonger_core::transfer::import::{self, Counts, Policy, Refusal, Summary};
use clipmonger_core::transfer::source::FileSource;
use clipmonger_core::transfer::TransferError;
use clipmonger_core::Config;
use clipmonger_ipc::proto::IpcError;
use clipmonger_platform::capture_rules::decide;
use clipmonger_platform::chord;
use clipmonger_platform::paste_policy::{desktop_program_matches, program_matches};
use serde_json::{json, Value};

use super::config_transfer::SHOWN_TOTAL;
use super::{excluded_programs, retention_limits, wanted_capture_mime, DaemonState};

/// Bytes of an import summary and its settings changes together, within one
/// line of a reply.
const REPLY_ROOM: usize = 900 * 1024;
/// Most group names a reply lists.
const GROUPS_SHOWN: usize = 100;
/// Most results kept of jobs that a later one replaced before anyone read
/// them. Another client's job must not turn the end of yours into "no such
/// job".
const UNREAD_KEPT: usize = 4;

#[cfg(test)]
type Hook = Box<dyn FnMut(u64, u64) + Send>;

/// The transfer job a daemon runs or last ran, and the unread ones before it.
#[derive(Default)]
pub(super) struct Jobs {
    /// The state a job thread works on, set by [`TransferJobs::start`].
    owner: OnceLock<Weak<DaemonState>>,
    slot: Mutex<Slot>,
    /// Called on every progress report of the next job.
    #[cfg(test)]
    pub(super) hook: Mutex<Option<Hook>>,
}

#[derive(Default)]
struct Slot {
    last_id: u64,
    /// The daemon is stopping.
    closed: bool,
    job: Option<Job>,
    /// Ended jobs, oldest first, whose results nobody has read yet.
    unread: VecDeque<(u64, Arc<Control>)>,
}

struct Job {
    id: u64,
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Control {
    cancel: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    /// Set last: the job no longer holds anything.
    end: Mutex<Option<Result<Value, IpcError>>>,
    /// A client has been told how the job ended.
    read: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Jobs {
    /// Cancel the running job, wait for it, and drop every result: they quote
    /// the history. The caller holds no lock a job takes.
    pub(super) fn cancel_and_forget(&self) {
        let worker = lock(&self.slot).job.as_mut().and_then(|job| {
            job.control.cancel.store(true, Ordering::Relaxed);
            job.worker.take()
        });
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        let mut slot = lock(&self.slot);
        if slot.job.as_ref().is_some_and(|job| job.worker.is_none()) {
            slot.job = None;
        }
        slot.unread.clear();
    }

    pub(super) fn running(&self) -> bool {
        lock(&self.slot)
            .job
            .as_ref()
            .is_some_and(|job| lock(&job.control.end).is_none())
    }
}

/// Lets the daemon run transfer jobs; dropping it cancels and joins the one
/// that runs.
pub struct TransferJobs {
    state: Weak<DaemonState>,
}

impl TransferJobs {
    #[must_use]
    pub fn start(state: &Arc<DaemonState>) -> Self {
        let weak = Arc::downgrade(state);
        let _ = state.transfer.owner.set(weak.clone());
        Self { state: weak }
    }
}

impl Drop for TransferJobs {
    fn drop(&mut self) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let worker = {
            let mut slot = lock(&state.transfer.slot);
            slot.closed = true;
            slot.job.as_mut().and_then(|job| {
                job.control.cancel.store(true, Ordering::Relaxed);
                job.worker.take()
            })
        };
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

/// What one job does.
enum Work {
    Export {
        target: PathBuf,
        options: ExportOptions,
    },
    Plan {
        path: PathBuf,
        settings: bool,
    },
    Apply {
        path: PathBuf,
        digest: String,
        settings: bool,
        /// What the plan listed about the settings.
        settings_digest: Option<String>,
    },
}

fn invalid(message: &str) -> IpcError {
    IpcError::new("invalid_params", message.to_string())
}

#[allow(clippy::needless_pass_by_value)] // passed to `map_err`
fn transfer_error(error: TransferError) -> IpcError {
    let code = match &error {
        TransferError::TargetExists => "target_exists",
        TransferError::Cancelled => "cancelled",
        TransferError::SettingsNeedZip => "invalid_params",
        TransferError::SettingsTooLarge => "too_large",
        TransferError::UnknownGroup(_) => "unknown_group",
        TransferError::NotAnExport => "not_an_export",
        TransferError::IsBackup => "is_backup",
        TransferError::NewerFormat => "newer_format",
        TransferError::SeveralDatabases(_) => "several_databases",
        TransferError::BadFile(_) => "bad_file",
        TransferError::Changed => "changed",
        TransferError::BlobLock => "blob_lock",
        TransferError::Core(core) => core.code(),
    };
    IpcError::new(code, error.to_string())
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, IpcError> {
    params
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(&format!("{name} required")))
}

/// The `path` parameter; a relative one would depend on where the daemon runs.
fn path_param(params: &Value) -> Result<PathBuf, IpcError> {
    let path = PathBuf::from(text(params, "path")?);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(invalid("an absolute path is required"))
    }
}

fn flag(params: &Value, name: &str) -> bool {
    params.get(name).and_then(Value::as_bool) == Some(true)
}

/// Above this many added hotkeys their names are cut, so that the whole list
/// still fits one reply line.
const FULL_NAMES_UP_TO: usize = 200;
const SHORT_NAME_CHARS: usize = 32;

/// A chord in one spelling, whatever order its modifiers were written in.
pub(super) fn normal_chord(raw: &str) -> Option<String> {
    let mut chord = chord::parse(raw).ok()?;
    chord.mods.sort();
    Some(chord.to_string())
}

/// What capture would refuse of a record from the program `app`.
struct Admission {
    excluded: Vec<String>,
    rules: Vec<clipmonger_core::config::ProgramRule>,
    patterns: Vec<IgnorePatterns>,
}

impl Admission {
    fn new(config: &Config) -> Self {
        let rules = config.privacy.program_rules();
        let patterns = rules
            .iter()
            .filter(|rule| !rule.ignore_patterns.is_empty())
            .map(|rule| IgnorePatterns::compile(&rule.ignore_patterns))
            .collect();
        Self {
            excluded: excluded_programs(config),
            rules,
            patterns,
        }
    }

    fn admit(
        &self,
        app: Option<&str>,
        payloads: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<(), &'static str> {
        let ids: Vec<&str> = app.filter(|app| !app.is_empty()).into_iter().collect();
        // The platforms match their ids differently and the file does not say
        // which one wrote it.
        if program_matches(&ids, &self.excluded) || desktop_program_matches(&ids, &self.excluded) {
            return Err("excluded_app");
        }
        // No program is an unknown one, which only `*` rules match.
        let decision = decide(&self.rules, false, &[ids]);
        if decision.refusal.is_some() {
            return Err("program_rule");
        }
        if decision.patterns.iter().any(|list| {
            self.patterns
                .iter()
                .any(|p| p.compiled_from(list) && p.matches(payloads))
        }) {
            return Err("rule_pattern");
        }
        let had = !payloads.is_empty();
        payloads.retain(|(mime, _)| !decision.skips(mime));
        if had && payloads.is_empty() {
            return Err("program_rule");
        }
        Ok(())
    }
}

/// The settings by which staging decides what of a record is kept.
#[derive(PartialEq)]
struct Filters {
    formats: Vec<String>,
    max_bytes: u64,
    format_limits: std::collections::BTreeMap<String, u64>,
    strict: bool,
    patterns: Vec<String>,
    excluded: Vec<String>,
    rules: Vec<clipmonger_core::config::ProgramRule>,
}

impl Filters {
    fn of(config: &Config) -> Self {
        Self {
            formats: config.monitor.formats.clone(),
            max_bytes: config.monitor.max_bytes,
            format_limits: config.monitor.format_limits.clone(),
            strict: config.privacy.strict,
            patterns: config.privacy.ignore_patterns.clone(),
            excluded: excluded_programs(config),
            rules: config.privacy.program_rules(),
        }
    }
}

fn refusals(refused: &std::collections::BTreeMap<Refusal, u64>) -> Value {
    let mut out = serde_json::Map::new();
    for (why, count) in refused {
        let name = match why {
            Refusal::NotAllowed => "not_allowed".to_string(),
            Refusal::IgnorePattern => "ignore_pattern".to_string(),
            Refusal::Rule(reason) => (*reason).to_string(),
            Refusal::HistoryLimit => "history_limit".to_string(),
            Refusal::OverCap(cap) => format!("over_cap_{}", format!("{cap:?}").to_lowercase()),
            Refusal::Invalid => "invalid".to_string(),
        };
        out.insert(name, Value::from(*count));
    }
    Value::Object(out)
}

fn counts(counts: &Counts) -> Value {
    json!({
        "new": counts.new,
        "duplicate": counts.duplicate,
        "deleted": counts.deleted,
        "refused": refusals(&counts.refused),
    })
}

/// Every added hotkey. The chords differ from each other, so there are at
/// most a few thousand.
fn added_hotkeys(summary: &Summary) -> Value {
    let added = &summary.hotkeys_added;
    let chars = if added.len() > FULL_NAMES_UP_TO {
        SHORT_NAME_CHARS
    } else {
        usize::MAX
    };
    let cut = |name: &str| name.chars().take(chars).collect::<String>();
    let items: Vec<Value> = added
        .iter()
        .map(|a| {
            // Spaces mean nothing in a chord and could pad the line.
            let hotkey: String = a.hotkey.split_whitespace().collect();
            json!({"group": cut(&a.group), "name": cut(&a.name), "hotkey": hotkey})
        })
        .collect();
    json!({"items": items, "count": added.len()})
}

fn summary_reply(summary: &Summary) -> Value {
    let renamed: Vec<Value> = summary
        .renamed
        .items
        .iter()
        .map(|r| json!({"group": r.group, "from": r.from, "to": r.to}))
        .collect();
    let dropped: Vec<Value> = summary
        .hotkeys_dropped
        .items
        .iter()
        .map(|d| {
            let why = match d.why {
                import::HotkeyProblem::Invalid => "invalid",
                import::HotkeyProblem::InUse => "in_use",
                import::HotkeyProblem::Unsafe => "unsafe",
            };
            json!({"group": d.group, "name": d.name, "hotkey": d.hotkey, "why": why})
        })
        .collect();
    json!({
        "history": counts(&summary.history),
        "permanents": counts(&summary.permanents),
        "lines_refused": refusals(&summary.lines_refused),
        "renamed": {"items": renamed, "count": summary.renamed.count},
        "hotkeys_added": added_hotkeys(summary),
        "hotkeys_dropped": {"items": dropped, "count": summary.hotkeys_dropped.count},
        "new_groups": {"items": summary.new_groups.items, "count": summary.new_groups.count},
        "unknown_fields": summary.unknown_fields,
        "unknown_types": summary.unknown_types,
        "messages": summary.messages,
        "digest": summary.digest,
    })
}

/// What `summary` leaves of a reply for the values of the settings changes.
fn settings_room(summary: &Summary) -> usize {
    SHOWN_TOTAL.min(REPLY_ROOM.saturating_sub(summary_reply(summary).to_string().len()))
}

impl DaemonState {
    /// Run `with` under the policy the settings give an import right now.
    fn with_import_policy<T>(
        &self,
        with: impl FnOnce(&Policy<'_>, &Config) -> T,
    ) -> Result<T, IpcError> {
        let config = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".into()))?
            .clone();
        Ok(Self::with_policy_of(&config, with))
    }

    /// Run `with` under the policy `config` gives an import.
    fn with_policy_of<T>(config: &Config, with: impl FnOnce(&Policy<'_>, &Config) -> T) -> T {
        let admission = Admission::new(config);
        let reserved: Vec<String> = Self::reserved_hotkeys_of(config)
            .into_iter()
            .map(|(_, chord)| chord)
            .chain(Some(config.popup.hotkey.clone()).filter(|chord| !chord.is_empty()))
            .collect();
        let wants = |mime: &str| wanted_capture_mime(mime, config);
        let admit = |app: Option<&str>, payloads: &mut Vec<(String, Vec<u8>)>| {
            admission.admit(app, payloads)
        };
        let policy = Policy {
            limits: retention_limits(config),
            monitor: &config.monitor,
            ignore_patterns: &config.privacy.ignore_patterns,
            wants: &wants,
            admit: &admit,
            chord: &normal_chord,
            reserved_chords: &reserved,
            drop_source: config.privacy.strict,
        };
        with(&policy, config)
    }

    pub(super) fn handle_transfer(&self, method: &str, params: &Value) -> Result<Value, IpcError> {
        match method {
            "transfer.export" => self.start_export(params),
            "transfer.plan" => {
                let work = Work::Plan {
                    path: path_param(params)?,
                    settings: flag(params, "settings"),
                };
                self.start_job(|| Ok(work))
            }
            "transfer.apply" => {
                // It replaces what a running macro refers to.
                self.macros.cancel_and_wait();
                let work = Work::Apply {
                    path: path_param(params)?,
                    digest: text(params, "digest")?.to_string(),
                    settings: flag(params, "settings"),
                    settings_digest: params
                        .get("settings_digest")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                };
                self.start_job(|| Ok(work))
            }
            "transfer.status" => self.job_status(params),
            "transfer.cancel" => self.cancel_job(params),
            other => Err(IpcError::new(
                "unknown_method",
                format!("unknown method: {other}"),
            )),
        }
    }

    fn start_export(&self, params: &Value) -> Result<Value, IpcError> {
        let target = path_param(params)?;
        let permanents = match params.get("permanents") {
            None | Some(Value::Null | Value::Bool(false)) => Permanents::None,
            Some(Value::Bool(true)) => Permanents::All,
            Some(Value::Array(names)) => Permanents::Groups(
                names
                    .iter()
                    .map(|name| name.as_str().map(str::to_string))
                    .collect::<Option<_>>()
                    .ok_or_else(|| invalid("group names must be text"))?,
            ),
            Some(_) => return Err(invalid("permanents must be true, false or group names")),
        };
        let format = match params.get("format").and_then(Value::as_str) {
            None | Some("zip") => Format::Zip,
            Some("jsonl") => Format::Jsonl,
            Some(_) => return Err(invalid("format must be zip or jsonl")),
        };
        let history = flag(params, "history");
        let settings = flag(params, "settings");
        if !history && !settings && permanents == Permanents::None {
            return Err(invalid("nothing chosen to export"));
        }
        let mut options = ExportOptions {
            history,
            permanents,
            settings: None,
            sources: flag(params, "sources"),
            format,
            overwrite: flag(params, "overwrite"),
        };
        self.start_job(|| {
            self.refuse_in_profile(&target)?;
            if settings {
                let config = self
                    .config
                    .lock()
                    .map_err(|_| IpcError::new("internal", "config state poisoned".into()))?
                    .clone();
                options.settings = Some(
                    settings_transfer::export_toml(&config)
                        .map_err(|e| IpcError::new("backend", e.to_string()))?,
                );
            }
            Ok(Work::Export { target, options })
        })
    }

    /// Start the job `prepare` returns, unless one is running. `prepare`
    /// runs under `profile_op`, which is what `backup.restore` checks under.
    fn start_job(
        &self,
        prepare: impl FnOnce() -> Result<Work, IpcError>,
    ) -> Result<Value, IpcError> {
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".into()))?;
        let unavailable = || IpcError::new("unavailable", "transfers are not available".into());
        let state = self
            .transfer
            .owner
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(unavailable)?;
        if self.history_locked() {
            return Err(crate::history_lock::locked_error());
        }
        if self.transfer.running() {
            return Err(busy());
        }
        let work = prepare()?;
        let mut slot = lock(&self.transfer.slot);
        if slot.closed {
            return Err(unavailable());
        }
        if let Some(last) = slot.job.take() {
            if let Some(worker) = last.worker {
                let _ = worker.join();
            }
            if !last.control.read.load(Ordering::Relaxed) {
                slot.unread.push_back((last.id, last.control));
                if slot.unread.len() > UNREAD_KEPT {
                    slot.unread.pop_front();
                }
            }
        }
        slot.last_id += 1;
        let id = slot.last_id;
        let control = Arc::new(Control::default());
        let shared = Arc::clone(&control);
        #[cfg(test)]
        let hook = lock(&self.transfer.hook).take();
        let worker = std::thread::Builder::new()
            .name("transfer".into())
            .spawn(move || {
                #[cfg(test)]
                let mut hook = hook;
                let mut progress = |done: u64, total: u64| {
                    shared.done.store(done, Ordering::Relaxed);
                    shared.total.store(total, Ordering::Relaxed);
                    #[cfg(test)]
                    if let Some(hook) = hook.as_mut() {
                        hook(done, total);
                    }
                    !shared.cancel.load(Ordering::Relaxed)
                };
                // A panic must end the job, not leave it running for ever.
                let end = catch_unwind(AssertUnwindSafe(|| state.run_job(work, &mut progress)))
                    .unwrap_or_else(|_| {
                        Err(IpcError::new("internal", "the transfer failed".into()))
                    });
                if let Err(error) = &end {
                    super::daemon_runtime_emit(
                        clipmonger_core::runtime_log::Severity::Warn,
                        "transfer.ended",
                        &[("code", &error.code)],
                    );
                }
                *lock(&shared.end) = Some(end);
            })
            .map_err(|e| IpcError::new("internal", format!("cannot start the job: {e}")))?;
        slot.job = Some(Job {
            id,
            control,
            worker: Some(worker),
        });
        Ok(json!({"job": id}))
    }

    /// The job `params` names, with its number.
    fn job_control(&self, params: &Value) -> Result<(u64, Arc<Control>), IpcError> {
        let id = params
            .get("job")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("job required"))?;
        let slot = lock(&self.transfer.slot);
        slot.job
            .as_ref()
            .map(|job| (job.id, &job.control))
            .into_iter()
            .chain(slot.unread.iter().map(|(id, control)| (*id, control)))
            .find(|(other, _)| *other == id)
            .map(|(id, control)| (id, Arc::clone(control)))
            .ok_or_else(|| IpcError::new("not_found", "no such job".into()))
    }

    fn job_status(&self, params: &Value) -> Result<Value, IpcError> {
        let (id, control) = self.job_control(params)?;
        let end = lock(&control.end).clone();
        if end.is_some() {
            control.read.store(true, Ordering::Relaxed);
            lock(&self.transfer.slot)
                .unread
                .retain(|(other, _)| *other != id);
        }
        let (state, result, error) = match end {
            None => ("running", Value::Null, Value::Null),
            Some(Ok(result)) => ("done", result, Value::Null),
            Some(Err(error)) => {
                let state = if error.code == "cancelled" {
                    "cancelled"
                } else {
                    "failed"
                };
                let error = json!({"code": error.code, "message": error.message});
                (state, Value::Null, error)
            }
        };
        Ok(json!({
            "state": state,
            "done": control.done.load(Ordering::Relaxed),
            "total": control.total.load(Ordering::Relaxed),
            "result": result,
            "error": error,
        }))
    }

    fn cancel_job(&self, params: &Value) -> Result<Value, IpcError> {
        let (_, control) = self.job_control(params)?;
        let running = lock(&control.end).is_none();
        control.cancel.store(true, Ordering::Relaxed);
        Ok(json!({"cancelled": running}))
    }

    fn run_job(
        &self,
        work: Work,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Value, IpcError> {
        match work {
            Work::Export { target, options } => self.run_export(&target, &options, progress),
            Work::Plan { path, settings } => {
                self.run_plan(&FileSource::new(&path), settings, progress)
            }
            Work::Apply {
                path,
                digest,
                settings,
                settings_digest,
            } => self.run_apply(
                &FileSource::new(&path),
                &digest,
                settings,
                settings_digest.as_deref(),
                progress,
            ),
        }
    }

    fn run_export(
        &self,
        target: &std::path::Path,
        options: &ExportOptions,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Value, IpcError> {
        let done = self.with_store(|store| {
            export::export(store, target, options, progress).map_err(transfer_error)
        })?;
        let shown = &done.groups[..done.groups.len().min(GROUPS_SHOWN)];
        Ok(json!({
            "history": done.history,
            "permanents": done.permanents,
            "groups": {"items": shown, "count": done.groups.len()},
            "settings": done.settings,
            "skipped": {
                "deleted": done.skipped.deleted,
                "unreadable": done.skipped.unreadable,
                "without_content": done.skipped.without_content,
                "over_limit": done.skipped.over_limit,
                "not_paste": done.skipped.not_paste,
                "changed": done.skipped.changed,
            },
        }))
    }

    /// The summary of importing `source` as things are now.
    fn plan_now(
        &self,
        source: &FileSource,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(Summary, bool), IpcError> {
        self.with_store(|store| {
            self.with_import_policy(|policy, config| {
                import::plan(store, source, policy, progress)
                    .map(|summary| (summary, config.privacy.only_listed_programs))
            })?
            .map_err(transfer_error)
        })
    }

    fn run_plan(
        &self,
        source: &FileSource,
        settings: bool,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Value, IpcError> {
        let (mut summary, mut only_listed) = self.plan_now(source, progress)?;
        let mut checked = None;
        if let Some(text) = &summary.settings {
            let room = settings_room(&summary);
            checked = Some(self.import_settings_text(text, true, None, room));
            // The apply puts the settings in force before the clips, so the
            // file is read again under what they would be.
            if let (true, Some(Ok(_))) = (settings, &checked) {
                let (config, retains) = self.config_after_import(text)?;
                let after = self.with_store(|store| {
                    Self::with_policy_of(&config, |policy, _| {
                        if retains {
                            import::plan_after_retention(store, source, policy, progress)
                        } else {
                            import::plan(store, source, policy, progress)
                        }
                    })
                    .map_err(transfer_error)
                })?;
                if after.digest != summary.digest {
                    return Err(transfer_error(TransferError::Changed));
                }
                summary = after;
                only_listed = config.privacy.only_listed_programs;
            }
        }
        let mut reply = summary_reply(&summary);
        // Imports come from no program, so the list cannot be applied to them.
        reply["only_listed_programs_not_applied"] = Value::from(only_listed);
        match checked {
            Some(Ok(settings)) => reply["settings"] = settings,
            Some(Err(error)) => reply["settings_error"] = error_value(&error),
            None => {}
        }
        Ok(reply)
    }

    /// Apply the settings `source` holds, once it is seen to be the file
    /// `digest` names and they still change what the plan's `listed` says.
    /// Returns the reply about them, if it holds any.
    fn apply_file_settings(
        &self,
        source: &FileSource,
        digest: &str,
        listed: Option<&str>,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Option<Value>, IpcError> {
        let (summary, _) = self.plan_now(source, progress)?;
        let room = settings_room(&summary);
        if summary.digest != digest {
            return Err(transfer_error(TransferError::Changed));
        }
        let Some(text) = summary.settings else {
            return Ok(None);
        };
        // The last chance to cancel with nothing changed.
        let read = summary.history.new + summary.permanents.new;
        if !progress(read, 0) {
            return Err(transfer_error(TransferError::Cancelled));
        }
        self.import_settings_text(&text, false, listed, room)
            .map(Some)
            .map_err(|mut error| {
                error.message = format!(
                    "nothing was imported; the settings could not be applied: {}",
                    error.message
                );
                error
            })
    }

    fn run_apply(
        &self,
        source: &FileSource,
        digest: &str,
        settings: bool,
        listed: Option<&str>,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Value, IpcError> {
        // Imported macros never come with a yes.
        self.forget_approvals()?;
        // Before the clips: they are admitted and kept by these settings.
        // Outside the ingest lock, which applying them must not hold.
        let applied = if settings {
            self.apply_file_settings(source, digest, listed, progress)?
        } else {
            None
        };
        let summary = self
            .with_store(|store| {
                let (staged, filters) = self.with_import_policy(|policy, config| {
                    import::stage(store, source, digest, policy, progress)
                        .map(|staged| (staged, Filters::of(config)))
                        .map_err(transfer_error)
                })??;
                // Captures wait for the commit, which merges again with what
                // the store holds by now but filters nothing a second time.
                let _ingest = self.lock_capture_ingest();
                // Every change of the settings holds this: none is answered
                // while clips it would keep out are still being written.
                // The store is already read-locked here, against the usual
                // order. That is safe because its only writer, a restore,
                // is refused under this lock while a job runs.
                let _op = self
                    .profile_op
                    .lock()
                    .map_err(|_| IpcError::new("internal", "profile op poisoned".into()))?;
                self.with_import_policy(|policy, config| {
                    if Filters::of(config) != filters {
                        return Err(IpcError::new(
                            "privacy_changed",
                            "the privacy settings changed during the import; \
                             it can be started again"
                                .into(),
                        ));
                    }
                    self.forget_approvals()?;
                    staged.commit(policy, progress).map_err(transfer_error)
                })?
            })
            .map_err(|mut error| {
                // The settings stay in force, so the user has to know.
                if applied.is_some() {
                    error.message = format!(
                        "the settings were applied, but no clips were imported: {}",
                        error.message
                    );
                }
                error
            })?;
        // One given while the job ran is not for what it added.
        let _ = self.forget_approvals();
        if summary.history.new > 0 {
            self.notify_history_changed();
        }
        if summary.permanents.new > 0 || summary.new_groups.count > 0 {
            self.notify_permanents_changed();
        }
        let mut reply = summary_reply(&summary);
        if let Some(applied) = applied {
            reply["settings"] = applied;
        }
        Ok(reply)
    }
}

fn error_value(error: &IpcError) -> Value {
    json!({"code": error.code, "message": error.message})
}

pub(super) fn busy() -> IpcError {
    let mut error = IpcError::new("busy", "an export or import is running".into());
    error.retryable = true;
    error
}
