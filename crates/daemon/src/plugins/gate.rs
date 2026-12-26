//! What a plugin may ask for. A method missing from the table, or whose
//! permission the plugin lacks, is denied.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use clipmonger_core::plugin::Permission;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use super::supervisor::{Supervisor, Talk, POLL};
use super::{grant, views};
use crate::macro_run::lock;
use crate::DaemonState;

#[cfg(test)]
#[path = "replay_tests.rs"]
mod replay_tests;

/// Each method and the permission it needs.
const METHODS: [(&str, Option<Permission>); 9] = [
    ("status", None),
    ("caps.get", None),
    ("history.list", Some(Permission::ClipsRead)),
    ("history.get", Some(Permission::ClipsRead)),
    ("history.add", Some(Permission::ClipsWrite)),
    ("paste.execute", Some(Permission::PasteExecute)),
    ("events.subscribe", Some(Permission::EventsCapture)),
    ("ui.contribute", Some(Permission::UiContribute)),
    ("config.get", Some(Permission::ConfigRead)),
];
const TOPIC: &str = "clip.captured";
const EVENT_QUEUE: usize = 64;
const CAPTURE_QUEUE: usize = crate::history_lock::HELD_COPIES + EVENT_QUEUE;
const MAX_ADD: usize = 256 << 10;
const MAX_CONFIG: usize = 64 << 10;
const ADD_WINDOW: Duration = Duration::from_secs(60);

/// The name of `method` where it is one a plugin may know.
pub(super) fn known(method: &str) -> &'static str {
    METHODS
        .iter()
        .find(|(name, _)| *name == method)
        .map_or("other", |(name, _)| name)
}

fn allows(method: &str, has: &[Permission]) -> bool {
    METHODS
        .iter()
        .find(|(name, _)| *name == method)
        .is_some_and(|(_, needs)| needs.is_none_or(|needs| has.contains(&needs)))
}

type CaptureQueue = Mutex<VecDeque<uuid::Uuid>>;

/// Who is told of captures. Each run owns its queue; an ended run leaves
/// only a weak reference until the next capture or explicit removal.
#[derive(Default)]
pub(super) struct Listeners(Mutex<HashMap<String, Weak<CaptureQueue>>>);

/// Only ids wait here. Held and live captures share the same bounded queue
/// so later live copies cannot pass a replay.
pub(crate) struct CaptureEvents(Arc<CaptureQueue>);

impl CaptureEvents {
    pub(crate) fn try_recv(&self) -> Result<uuid::Uuid, mpsc::TryRecvError> {
        lock(&self.0).pop_front().ok_or(mpsc::TryRecvError::Empty)
    }

    #[cfg(test)]
    pub(crate) fn try_iter(&self) -> impl Iterator<Item = uuid::Uuid> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }

    #[cfg(test)]
    pub(crate) fn recv_timeout(&self, timeout: Duration) -> Result<uuid::Uuid, RecvTimeoutError> {
        let started = Instant::now();
        loop {
            if let Ok(id) = self.try_recv() {
                return Ok(id);
            }
            if started.elapsed() >= timeout {
                return Err(RecvTimeoutError::Timeout);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Listeners {
    pub(super) fn remove(&self, plugin: &str) {
        lock(&self.0).remove(plugin);
    }

    fn subscribe(&self, plugin: &str) -> CaptureEvents {
        let events = CaptureEvents(Arc::new(Mutex::new(VecDeque::new())));
        lock(&self.0).insert(plugin.into(), Arc::downgrade(&events.0));
        events
    }

    fn captured(&self, captured: &[uuid::Uuid]) {
        lock(&self.0).retain(|plugin, listener| {
            let Some(queue) = listener.upgrade() else {
                return false;
            };
            let mut queue = lock(&queue);
            let mut dropped = 0;
            for id in captured {
                if queue.len() == CAPTURE_QUEUE {
                    queue.pop_front();
                    dropped += 1;
                }
                queue.push_back(*id);
            }
            if dropped != 0 {
                eprintln!("daemon: plugin {plugin} capture queue dropped {dropped} pending ids");
            }
            true
        });
    }
}

#[cfg(all(test, unix))]
impl Listeners {
    pub(super) fn len(&self) -> usize {
        lock(&self.0).len()
    }
}

impl DaemonState {
    #[cfg(test)]
    pub(crate) fn plugin_captures_for_test(&self) -> CaptureEvents {
        self.plugins.listeners.subscribe("capture-test")
    }

    /// A copy was stored. Never waits for a plugin to read.
    pub(crate) fn plugin_captured(&self, id: uuid::Uuid) {
        self.plugins.listeners.captured(&[id]);
    }

    /// Queue the whole held batch before later live copies. The capture
    /// ingest lock serializes storing and announcing both kinds of copy.
    pub(crate) fn plugin_held_captured(&self, captured: &[uuid::Uuid]) {
        self.plugins.listeners.captured(captured);
    }
}

fn error(code: &str, message: &str) -> IpcError {
    IpcError::new(code, message.to_string())
}

fn denied() -> IpcError {
    error("denied", "not permitted")
}

fn invalid() -> IpcError {
    error("invalid_params", "invalid parameters")
}

fn unavailable() -> IpcError {
    error("unavailable", "not available now")
}

fn number(params: &Value, key: &str, default: u64) -> Result<u64, IpcError> {
    params
        .get(key)
        .map_or(Some(default), Value::as_u64)
        .ok_or_else(invalid)
}

fn clip_id(params: &Value) -> Result<uuid::Uuid, IpcError> {
    params
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .ok_or_else(invalid)
}

impl Supervisor {
    pub(super) fn request(
        &self,
        talk: &mut Talk,
        method: &str,
        params: Value,
    ) -> Result<Value, IpcError> {
        if !allows(method, &talk.permissions) {
            return Err(denied());
        }
        let daemon = self.state.upgrade().ok_or_else(unavailable)?;
        match method {
            "status" => Ok(json!({"version": crate::DAEMON_VERSION,
                                  "monitoring_paused": daemon.paused()})),
            "caps.get" => Ok(caps(&daemon)),
            "history.list" => list(&daemon, &params),
            "history.get" => get(&daemon, &params),
            "history.add" => self.add(&daemon, talk, &params),
            "paste.execute" => self.paste(&daemon, talk, &params),
            "events.subscribe" => subscribe(&daemon, &self.id, talk, &params),
            "ui.contribute" => {
                let items = views::contributed(params).ok_or_else(invalid)?;
                lock(&self.run).items = items;
                daemon.notify_plugins_changed();
                Ok(json!({}))
            }
            "config.get" => self.config(&daemon),
            _ => Err(denied()),
        }
    }

    /// Run `work` on a thread of its own: it may wait for a change of settings
    /// or a restore, and either may be waiting for this thread to end.
    fn aside(
        &self,
        daemon: Arc<DaemonState>,
        work: impl FnOnce(&DaemonState) -> Result<Value, IpcError> + Send + 'static,
    ) -> Result<Value, IpcError> {
        let (sender, done) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("plugin-request".into())
            .spawn(move || {
                let _ = sender.send(work(&daemon));
            })
            .map_err(|_| unavailable())?;
        loop {
            match done.recv_timeout(POLL) {
                Ok(outcome) => return outcome,
                Err(RecvTimeoutError::Timeout) if !self.stop.load(Ordering::SeqCst) => {}
                Err(_) => return Err(unavailable()),
            }
        }
    }

    fn add(
        &self,
        daemon: &Arc<DaemonState>,
        talk: &Talk,
        params: &Value,
    ) -> Result<Value, IpcError> {
        let text = params
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| (1..=MAX_ADD).contains(&text.len()))
            .ok_or_else(invalid)?
            .as_bytes()
            .to_vec();
        {
            let mut adds = lock(&self.adds);
            adds.retain(|at| at.elapsed() < ADD_WINDOW);
            if adds.len() >= self.limits.adds_per_minute as usize {
                return Err(error("busy", "too many clips added"));
            }
            adds.push(Instant::now());
        }
        let told = talk.permissions.contains(&Permission::ClipsRead);
        let stopped = Arc::clone(&self.stop);
        self.aside(Arc::clone(daemon), move |daemon| {
            // Why it was refused can say what a private copy held.
            let id = daemon
                .add_input(
                    "clipmonger-plugin",
                    "text/plain",
                    text.len() as u64,
                    Some(text),
                    true,
                    Some(&stopped),
                )
                .map_err(|_| error("refused", "the clip was not added"))?;
            Ok(if told { json!({"id": id}) } else { json!({}) })
        })
    }

    fn paste(
        &self,
        daemon: &Arc<DaemonState>,
        talk: &Talk,
        params: &Value,
    ) -> Result<Value, IpcError> {
        let grant = daemon
            .plugins
            .grants
            .take(&self.id, Instant::now())
            .ok_or_else(denied)?;
        let clip = clip_id(params)?;
        if clip != grant.clip && !talk.permissions.contains(&Permission::ClipsRead) {
            return Err(denied());
        }
        let failed = || error("failed", "the clip was not pasted");
        if !grant::still_there(daemon, &grant) {
            return Err(failed());
        }
        let mut paste = json!({"clip": clip, "picked_ms": crate::now_ms()});
        if let Some(target) = grant.target {
            paste["target"] = target.into();
            paste["target_hwnd"] = target.into();
        }
        if let Some(focus) = grant.focus {
            // Looked at again right before the keys are pressed.
            paste["focus"] = focus.into();
        }
        let window = grant.window;
        self.aside(Arc::clone(daemon), move |daemon| {
            // Not an argument of the request, which any client can write.
            grant::while_bound(&window, || daemon.handle_paste_execute(&paste))
                .map(|_| json!({}))
                .map_err(|_| failed())
        })
    }

    fn config(&self, daemon: &DaemonState) -> Result<Value, IpcError> {
        let table = daemon.config.lock().ok().and_then(|config| {
            let table = config.plugins.tables.get(&self.id)?;
            serde_json::to_value(table).ok()
        });
        let table = table.filter(Value::is_object).unwrap_or_else(|| json!({}));
        if serde_json::to_vec(&table).map_or(true, |json| json.len() > MAX_CONFIG) {
            return Err(error("too_large", "the configuration is too large"));
        }
        Ok(json!({"config": table}))
    }
}

fn caps(daemon: &DaemonState) -> Value {
    let level = daemon.caps_snapshot()["paste"]["level"].take();
    let known = ["full", "degraded"].into_iter().find(|one| level == *one);
    json!({"paste": known.unwrap_or("unavailable")})
}

fn list(daemon: &DaemonState, params: &Value) -> Result<Value, IpcError> {
    let limit = number(params, "limit", 20)?;
    let offset = number(params, "offset", 0)?;
    if !(1..=50).contains(&limit) {
        return Err(invalid());
    }
    let clips = daemon
        .with_store(|store| {
            store
                .list_history(limit, offset, false)
                .map_err(|_| unavailable())
        })
        .map_err(|_| unavailable())?;
    Ok(json!({"clips": clips.iter().map(views::listed).collect::<Vec<_>>()}))
}

fn get(daemon: &DaemonState, params: &Value) -> Result<Value, IpcError> {
    let id = clip_id(params)?;
    let found = daemon
        .with_store(|store| store.get_clip_text(id).map_err(|_| unavailable()))
        .map_err(|_| unavailable())?;
    let (clip, payloads) = found
        .filter(|(clip, _)| !clip.removed)
        .ok_or_else(|| error("not_found", "there is no such clip"))?;
    Ok(json!({"clip": views::fetched(&clip, &payloads)}))
}

fn subscribe(
    daemon: &DaemonState,
    plugin: &str,
    talk: &mut Talk,
    params: &Value,
) -> Result<Value, IpcError> {
    let topics = params
        .get("topics")
        .and_then(Value::as_array)
        .filter(|topics| !topics.is_empty() && topics.iter().all(Value::is_string))
        .ok_or_else(invalid)?;
    if topics.iter().any(|topic| topic != TOPIC) {
        return Err(denied());
    }
    if talk.events.is_none() {
        talk.events = Some(daemon.plugins.listeners.subscribe(plugin));
    }
    Ok(json!({"ok": true}))
}
