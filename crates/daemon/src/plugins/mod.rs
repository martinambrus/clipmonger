//! The plugin host: runs the approved programs of `<profile>/plugins/` and
//! answers the `plugin.*` methods.

mod approval;
mod gate;
mod grant;
mod supervisor;
#[cfg(all(test, unix))]
mod tests;
mod views;

#[cfg(macos_backend)]
pub(crate) use grant::paste_window_kept;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clipmonger_core::plugin::{self, InstallError, Package, Problem};
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use self::approval::Approval;
use self::supervisor::{Run, Supervisor, Unsent};
use crate::macro_run::lock;
use crate::DaemonState;

/// What a plugin may use before the host stops it.
#[derive(Debug, Clone)]
pub struct PluginLimits {
    pub hello: Duration,
    pub answer: Duration,
    pub grant: Duration,
    pub tick: Duration,
    pub restart_pauses: [Duration; 2],
    pub crash_window: Duration,
    pub line_bytes: usize,
    pub requests: u32,
    pub request_window: Duration,
    pub denials: u32,
    pub adds_per_minute: u32,
}

impl Default for PluginLimits {
    fn default() -> Self {
        Self {
            hello: Duration::from_secs(10),
            answer: Duration::from_secs(30),
            grant: Duration::from_secs(5),
            tick: Duration::from_secs(2),
            restart_pauses: [Duration::from_secs(1), Duration::from_secs(5)],
            crash_window: Duration::from_secs(600),
            line_bytes: 1 << 20,
            requests: 500,
            request_window: Duration::from_secs(10),
            denials: 20,
            adds_per_minute: 30,
        }
    }
}

/// The plugins of a daemon.
#[derive(Default)]
pub(crate) struct Plugins {
    /// One change at a time, so that no two cross between the approvals, the
    /// folders and the processes. No plugin's thread takes it.
    change: Mutex<()>,
    live: Mutex<Live>,
    grants: grant::Grants,
    /// The program the popup was opened over, and its window.
    opened: Mutex<Option<(u64, grant::Window)>>,
    #[cfg(test)]
    windows: Mutex<Option<grant::Windows>>,
    listeners: gate::Listeners,
    outputs: supervisor::Outputs,
    #[cfg(test)]
    capture_reads: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    reply_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// Held for a look or a change only, never across file or process work.
#[derive(Default)]
struct Live {
    host: Option<(Weak<DaemonState>, PluginLimits)>,
    running: HashMap<String, Supervised>,
    /// Per plugin: what was asked, and the fingerprint it was asked about.
    questions: HashMap<String, (String, String)>,
}

struct Supervised {
    stop: Arc<AtomicBool>,
    run: Arc<Mutex<Run>>,
    thread: JoinHandle<()>,
}

/// The running host; dropping it stops every plugin.
pub struct PluginHost {
    state: Weak<DaemonState>,
}

impl fmt::Debug for PluginHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PluginHost")
    }
}

impl PluginHost {
    #[must_use]
    pub fn start(state: &Arc<DaemonState>) -> Self {
        Self::start_with(state, PluginLimits::default())
    }

    #[must_use]
    pub fn start_with(state: &Arc<DaemonState>, limits: PluginLimits) -> Self {
        let _change = lock(&state.plugins.change);
        sweep(&state.plugin_folder());
        lock(&state.plugins.live).host = Some((Arc::downgrade(state), limits));
        if state.plugins_enabled() {
            state.launch_approved();
        }
        Self {
            state: Arc::downgrade(state),
        }
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let _change = lock(&state.plugins.change);
        lock(&state.plugins.live).host = None;
        state.stop_plugins();
    }
}

/// Record what a confirmed yes to plugin `id` records, for tests.
///
/// # Errors
///
/// Returns why the approval could not be written.
pub fn approve_plugin_folder(profile: &Path, id: &str) -> std::io::Result<()> {
    let (found, _) = approval::fingerprint(&profile.join("plugins").join(id))
        .map_err(|problem| std::io::Error::other(problem.code()))?;
    approval::approve(profile, id, &found)
}

/// Remove what an install left when the daemon did not live to its end.
fn sweep(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let left = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".incoming-") || name.starts_with(".old-"));
        if left && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn error(code: &str, message: &str) -> IpcError {
    IpcError::new(code, message.to_string())
}

fn invalid(problem: Problem) -> IpcError {
    error("invalid", problem.code())
}

fn unwritten(_: std::io::Error) -> IpcError {
    error("unavailable", "The plugin approvals could not be written.")
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, IpcError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| error("invalid_params", &format!("{key} required")))
}

/// The id in `params`, which is safe to use as a name.
fn id_of(params: &Value) -> Result<&str, IpcError> {
    let id = text(params, "id")?;
    if plugin::valid_id(id) {
        Ok(id)
    } else {
        Err(error("invalid_params", "not a plugin id"))
    }
}

/// The plugin's texts in the language of `locale`, else English.
fn texts(folder: &Path, package: &Package, locale: Option<&str>) -> HashMap<String, String> {
    let primary = locale.and_then(|tag| tag.split(['-', '_']).next());
    let tags: Vec<&str> = [locale, primary, Some("en")]
        .into_iter()
        .flatten()
        .collect();
    plugin::messages(folder, package, &tags)
}

/// The plugin's name in those texts, else its id.
fn name_of(package: &Package, texts: &HashMap<String, String>) -> String {
    let id = &package.manifest.id;
    texts.get(&format!("{id}.name")).unwrap_or(id).clone()
}

fn permissions(package: &Package) -> Vec<&'static str> {
    let asked = &package.manifest.permissions;
    asked.iter().map(|permission| permission.name()).collect()
}

/// The id that the manifest in `source` gives, read ahead of an install.
fn source_id(source: &Path) -> Option<String> {
    let manifest = source.join("plugin.toml");
    if !std::fs::symlink_metadata(&manifest).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(manifest).ok()?;
    std::io::Read::read_to_end(&mut std::io::Read::take(file, 1 << 17), &mut bytes).ok()?;
    plugin::parse_manifest(&bytes).ok().map(|found| found.id)
}

impl DaemonState {
    pub(crate) fn forget_plugin_history(&self) {
        self.plugins.outputs.forget_history();
    }

    fn plugin_folder(&self) -> PathBuf {
        self.profile_path().join("plugins")
    }

    fn plugins_enabled(&self) -> bool {
        self.config
            .lock()
            .is_ok_and(|config| config.plugins.enabled)
    }

    fn plugin_audit(&self, action: &str, id: &str) {
        crate::append_audit(
            &self.profile_path(),
            json!({"kind": "plugin", "action": action, "plugin": id}),
        );
    }

    /// Start a supervisor for `id`, unless one runs or no plugin may.
    fn launch_plugin(&self, id: &str) {
        if !self.plugins_enabled() {
            return;
        }
        let profile = self.profile_path();
        let mut live = lock(&self.plugins.live);
        let Some((state, limits)) = live.host.clone() else {
            return;
        };
        if live
            .running
            .get(id)
            .is_some_and(|one| !one.thread.is_finished())
        {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let run = Arc::new(Mutex::new(Run::starting()));
        let supervisor = Supervisor {
            state,
            profile,
            id: id.to_string(),
            limits,
            stop: Arc::clone(&stop),
            run: Arc::clone(&run),
            adds: Mutex::default(),
        };
        let thread = std::thread::Builder::new()
            .name("plugin".into())
            .spawn(move || supervisor.run());
        if let Ok(thread) = thread {
            live.running
                .insert(id.to_string(), Supervised { stop, run, thread });
        }
    }

    fn launch_approved(&self) {
        let profile = self.profile_path();
        for id in plugin::discover(&self.plugin_folder()) {
            if matches!(approval::get(&profile, &id), Approval::Fingerprint(_)) {
                self.launch_plugin(&id);
            }
        }
    }

    /// Whether `id` is on its way: not one that was stopped for what it did.
    fn plugin_is_up(&self, id: &str) -> bool {
        lock(&self.plugins.live).running.get(id).is_some_and(|one| {
            matches!(lock(&one.run).state, "starting" | "running" | "restarting")
        })
    }

    /// Stop the plugin `id` and everything it started before returning.
    fn stop_plugin(&self, id: &str) {
        let one = lock(&self.plugins.live).running.remove(id);
        if let Some(one) = one {
            one.stop.store(true, Ordering::SeqCst);
            let _ = one.thread.join();
        }
    }

    fn stop_plugins(&self) {
        let all: Vec<Supervised> = lock(&self.plugins.live)
            .running
            .drain()
            .map(|(_, one)| one)
            .collect();
        for one in &all {
            one.stop.store(true, Ordering::SeqCst);
        }
        for one in all {
            let _ = one.thread.join();
        }
    }

    /// `plugins.enabled` changed.
    pub(crate) fn plugins_switched(&self) {
        let _change = lock(&self.plugins.change);
        if self.plugins_enabled() {
            self.launch_approved();
        } else {
            self.stop_plugins();
        }
        self.notify_plugins_changed();
    }

    /// Stop every plugin and drop every approval: what comes next is not what
    /// the user saw.
    pub(crate) fn forget_plugins(&self) -> Result<(), IpcError> {
        let _change = lock(&self.plugins.change);
        lock(&self.plugins.live).questions.clear();
        self.stop_plugins();
        let forgotten = approval::forget_all(&self.profile_path()).map_err(unwritten);
        self.notify_plugins_changed();
        forgotten
    }

    pub(crate) fn handle_plugin(&self, method: &str, params: &Value) -> Result<Value, IpcError> {
        if method == "plugin.list" {
            return Ok(self.list_plugins(params.get("locale").and_then(Value::as_str)));
        }
        if method == "plugin.invoke" {
            return self.invoke_plugin(params);
        }
        if !matches!(
            method,
            "plugin.permissions"
                | "plugin.enable"
                | "plugin.disable"
                | "plugin.install"
                | "plugin.remove"
        ) {
            return Err(error(
                "unknown_method",
                &format!("unknown method: {method}"),
            ));
        }
        if self.profile_path().as_os_str().is_empty() {
            return Err(error("unavailable", "no profile dir configured"));
        }
        let _change = lock(&self.plugins.change);
        let reply = match method {
            "plugin.permissions" => return self.ask_for_plugin(params),
            "plugin.enable" => self.enable_plugin(params),
            "plugin.disable" => self.disable_plugin(params),
            "plugin.install" => self.install_plugin(params),
            _ => self.remove_plugin(params),
        };
        self.notify_plugins_changed();
        reply
    }

    fn list_plugins(&self, locale: Option<&str>) -> Value {
        let profile = self.profile_path();
        let folder = self.plugin_folder();
        let enabled = self.plugins_enabled();
        let found = if profile.as_os_str().is_empty() {
            Vec::new()
        } else {
            plugin::discover(&folder)
        };
        let plugins: Vec<Value> = found
            .into_iter()
            .map(|id| {
                let path = folder.join(&id);
                let approval = approval::get(&profile, &id);
                let inspected = plugin::inspect(&path);
                let (status, items) = lock(&self.plugins.live)
                    .running
                    .get(&id)
                    .map(|one| {
                        let run = lock(&one.run);
                        (Some((run.state, run.problem)), run.items.clone())
                    })
                    .unwrap_or_default();
                let (state, problem) = match (approval, &inspected) {
                    (Approval::Revoked, _) => ("changed", None),
                    (_, Err(problem)) => ("invalid", Some(problem.code())),
                    (Approval::No, _) => ("not_enabled", None),
                    _ if !enabled => ("off", None),
                    _ => status.unwrap_or(("stopped", None)),
                };
                let mut entry = json!({"id": id, "name": id, "version": "", "state": state,
                                       "permissions": [], "items": []});
                if let Ok(package) = &inspected {
                    let texts = texts(&path, package, locale);
                    entry["name"] = name_of(package, &texts).into();
                    if state == "running" {
                        entry["items"] = views::items(&id, &items, &texts);
                    }
                    entry["version"] = package.manifest.version.clone().into();
                    entry["permissions"] = permissions(package).into();
                }
                if let Some(problem) = problem {
                    entry["problem"] = problem.into();
                }
                entry
            })
            .collect();
        json!({"enabled": enabled, "plugins": plugins})
    }

    /// `plugin.permissions`: put the question to the UI.
    fn ask_for_plugin(&self, params: &Value) -> Result<Value, IpcError> {
        let id = id_of(params)?;
        let folder = self.plugin_folder().join(id);
        let (found, package) = approval::fingerprint(&folder).map_err(invalid)?;
        let random = clipmonger_core::entropy::random_u64;
        let (Ok(high), Ok(low)) = (random(), random()) else {
            return Err(error("unavailable", "no random bytes"));
        };
        let question = format!("{high:016x}{low:016x}");
        lock(&self.plugins.live)
            .questions
            .insert(id.to_string(), (question.clone(), found));
        let locale = params.get("locale").and_then(Value::as_str);
        self.publish_plugin_question(json!({
            "question": question,
            "id": id,
            "name": name_of(&package, &texts(&folder, &package, locale)),
            "version": package.manifest.version,
            "permissions": permissions(&package),
        }));
        Ok(json!({"ok": true}))
    }

    /// `plugin.enable`: with `question`, the user's yes; without, a restart of
    /// what was approved and has not changed.
    fn enable_plugin(&self, params: &Value) -> Result<Value, IpcError> {
        let id = id_of(params)?;
        let profile = self.profile_path();
        let folder = self.plugin_folder().join(id);
        if let Some(answered) = params.get("question").and_then(Value::as_str) {
            let asked = {
                let mut live = lock(&self.plugins.live);
                match live.questions.get(id) {
                    Some((question, _)) if question == answered => live.questions.remove(id),
                    _ => None,
                }
            };
            let Some((_, asked)) = asked else {
                return Err(error("unknown_confirm", "There is no such question."));
            };
            let (found, _) = approval::fingerprint(&folder).map_err(invalid)?;
            if found != asked {
                return Err(error("changed", "The plugin changed since the question."));
            }
            self.stop_plugin(id);
            approval::approve(&profile, id, &found).map_err(unwritten)?;
            self.plugin_audit("enabled", id);
        } else {
            let unchanged = match approval::get(&profile, id) {
                Approval::Fingerprint(approved) => {
                    let same = approval::fingerprint(&folder).is_ok_and(|(f, _)| f == approved);
                    if !same {
                        self.stop_plugin(id);
                        approval::revoke(&profile, id);
                        self.plugin_audit("changed", id);
                    }
                    same
                }
                _ => false,
            };
            if !unchanged {
                return Err(error(
                    "confirm_required",
                    "The user must allow this plugin.",
                ));
            }
        }
        self.launch_plugin(id);
        Ok(json!({"ok": true}))
    }

    /// `plugin.invoke`: the user chose a menu item of a plugin.
    fn invoke_plugin(&self, params: &Value) -> Result<Value, IpcError> {
        let id = text(params, "plugin")?;
        let item = text(params, "item")?;
        let target = crate::requested_target(params)?;
        let not_running = || error("unavailable", "The plugin or its item is not there.");
        let (run, answer, grant_for) = {
            let live = lock(&self.plugins.live);
            let one = live.running.get(id).ok_or_else(not_running)?;
            let (_, limits) = live.host.as_ref().ok_or_else(not_running)?;
            (Arc::clone(&one.run), limits.answer, limits.grant)
        };
        let (place, baseline) = {
            let run = lock(&run);
            let found = run.items.iter().find(|one| one.id == item);
            (found.ok_or_else(not_running)?.place, run.baseline.clone())
        };
        let folder = self.plugin_folder().join(id);
        if plugin::snapshot(&folder).ok() != baseline {
            self.plugin_changed(id, &run);
            return Err(error("changed", "The plugin changed and was stopped."));
        }
        let clip = match (place, params.get("clip").and_then(Value::as_str)) {
            (views::Place::Tray, None) => None,
            (views::Place::Clip, Some(clip)) => {
                let clip = self.find_clip(clip)?.filter(|clip| {
                    self.with_store(|store| {
                        store
                            .is_live_clip(*clip)
                            .map_err(|_| error("unavailable", "The history cannot be read."))
                    }) == Ok(true)
                });
                Some(clip.ok_or_else(|| error("not_found", "There is no such clip."))?)
            }
            _ => return Err(error("invalid_params", "clip does not suit the item")),
        };
        let bound = clip.and_then(|clip| {
            let desktop = grant::desktop(self);
            let (target, focus) = grant::bind(desktop, target, || grant::front(self))?;
            let window = target.map(|pid| self.grant_window(pid)).unwrap_or_default();
            Some((clip, target, focus, window))
        });
        let mut invoke = json!({"item": item});
        if let Some(clip) = clip {
            invoke["clip"] = json!(clip);
        }
        let sent = lock(&run).invoke(invoke, answer, |sent| {
            let grant = bound
                .clone()
                .filter(|_| sent)
                .map(|(clip, target, focus, window)| grant::Grant {
                    clip,
                    target,
                    focus,
                    window,
                    until: Instant::now() + grant_for,
                });
            self.plugins.grants.set(id, grant);
        });
        match sent {
            Ok(()) => Ok(json!({"ok": true})),
            Err(Unsent::NotRunning) => Err(not_running()),
            Err(Unsent::Busy) => Err(error("busy", "The plugin has not answered yet.")),
        }
    }

    /// Stop a plugin whose folder is not what `run` was started from.
    fn plugin_changed(&self, id: &str, run: &Arc<Mutex<Run>>) {
        let _change = lock(&self.plugins.change);
        // A change in progress may have been the reason, and has dealt with it.
        let same = lock(&self.plugins.live)
            .running
            .get(id)
            .is_some_and(|one| Arc::ptr_eq(&one.run, run));
        if !same {
            return;
        }
        self.stop_plugin(id);
        approval::revoke(&self.profile_path(), id);
        self.plugin_audit("changed", id);
        self.notify_plugins_changed();
    }

    fn disable_plugin(&self, params: &Value) -> Result<Value, IpcError> {
        let id = id_of(params)?;
        lock(&self.plugins.live).questions.remove(id);
        self.stop_plugin(id);
        approval::forget(&self.profile_path(), id).map_err(unwritten)?;
        self.plugin_audit("disabled", id);
        Ok(json!({"ok": true}))
    }

    fn install_plugin(&self, params: &Value) -> Result<Value, IpcError> {
        let source = Path::new(text(params, "path")?);
        if !source.is_absolute() {
            return Err(error("invalid_params", "path must be absolute"));
        }
        let replace = params.get("replace").and_then(Value::as_bool) == Some(true);
        let folder = self.plugin_folder();
        // Windows replaces no program that runs.
        let stopped = replace
            .then(|| source_id(source))
            .flatten()
            .filter(|id| self.plugin_is_up(id));
        if let Some(id) = &stopped {
            self.stop_plugin(id);
        }
        let installed = plugin::install(source, &folder, replace);
        let id = match installed {
            Ok(id) => id,
            Err(failed) => {
                // What was there stays, and runs as before.
                if let Some(id) = &stopped {
                    self.launch_plugin(id);
                }
                return Err(match failed {
                    InstallError::Exists => error("exists", "A plugin with this id is installed."),
                    InstallError::Invalid(problem) => invalid(problem),
                    InstallError::Io(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                        error("invalid", "inside_plugins")
                    }
                    InstallError::Io(_) => error("unavailable", "The plugin could not be copied."),
                });
            }
        };
        lock(&self.plugins.live).questions.remove(&id);
        self.stop_plugin(&id);
        approval::forget(&self.profile_path(), &id).map_err(unwritten)?;
        self.plugin_audit("installed", &id);
        Ok(json!({"id": id}))
    }

    fn remove_plugin(&self, params: &Value) -> Result<Value, IpcError> {
        let id = text(params, "id")?;
        if !plugin::valid_id(id) {
            // Never a plugin, so nothing of it runs, is approved or logs.
            return self.remove_folder(id);
        }
        lock(&self.plugins.live).questions.remove(id);
        self.stop_plugin(id);
        approval::forget(&self.profile_path(), id).map_err(unwritten)?;
        // First, so that a failure leaves the plugin there to be removed again.
        match std::fs::remove_file(supervisor::log_path(&self.profile_path(), id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(error("unavailable", "The plugin could not be removed."));
            }
            _ => {}
        }
        let removed = self.remove_folder(id)?;
        self.plugin_audit("removed", id);
        Ok(removed)
    }

    fn remove_folder(&self, name: &str) -> Result<Value, IpcError> {
        plugin::remove(&self.plugin_folder(), name).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => error("not_found", "There is no such plugin."),
            std::io::ErrorKind::InvalidInput => error("invalid_params", "not a plugin id"),
            _ => error("unavailable", "The plugin could not be removed."),
        })?;
        Ok(json!({"ok": true}))
    }
}
