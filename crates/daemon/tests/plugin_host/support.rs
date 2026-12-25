//! A profile with scripted plugins and a daemon served in this process.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use clipmonger_core::Store;
use clipmonger_daemon::{approve_plugin_folder, DaemonState, PluginHost, PluginLimits};
use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::methods::{PLUGINS_CHANGED_TOPIC, PLUGIN_CONFIRM_TOPIC};
use clipmonger_ipc::proto::IpcError;
use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};
use serde_json::{json, Value};

const TOKEN: &str = "plugin-token";
const WAIT: Duration = Duration::from_secs(15);

static COUNTER: AtomicU64 = AtomicU64::new(0);
/// One test at a time: a program copied while another test starts one is
/// "text file busy", and the short limits need a quiet machine.
static SERIAL: Mutex<()> = Mutex::new(());

pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct TestDir(pub PathBuf);

impl TestDir {
    pub fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        // Short: a Unix socket path inside it has a length limit.
        let dir = std::env::temp_dir().join(format!("cmpl-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("p")).expect("profile");
        std::fs::create_dir_all(dir.join("o")).expect("outside folder");
        Self(dir)
    }

    pub fn profile(&self) -> PathBuf {
        self.0.join("p")
    }

    /// A file of the test itself, outside the profile.
    pub fn outside(&self, name: &str) -> PathBuf {
        self.0.join("o").join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn limits() -> PluginLimits {
    PluginLimits {
        hello: Duration::from_secs(1),
        answer: Duration::from_secs(2),
        grant: Duration::from_secs(1),
        tick: Duration::from_millis(100),
        restart_pauses: [Duration::from_millis(50), Duration::from_millis(100)],
        ..PluginLimits::default()
    }
}

fn scripted_program() -> PathBuf {
    let test = std::env::current_exe().expect("test program");
    let target = test.parent().and_then(Path::parent).expect("target folder");
    target
        .join("examples")
        .join(format!("scripted_plugin{}", std::env::consts::EXE_SUFFIX))
}

/// Write the plugin `id` into `folder`.
pub fn write_plugin(dir: &TestDir, folder: &Path, id: &str, caps: &[&str], mut script: Value) {
    std::fs::create_dir_all(folder).expect("plugin folder");
    let caps = serde_json::to_string(caps).expect("capabilities");
    let manifest = format!(
        "id = \"{id}\"\nversion = \"0.1.0\"\nipc_range = {{ min = 1, max = 1 }}\n\
         entrypoint = \"scripted\"\ncapabilities = {caps}\n"
    );
    std::fs::write(folder.join("plugin.toml"), manifest).expect("manifest");
    for (key, ending) in [("log", "log"), ("counter", "count"), ("heartbeat", "beat")] {
        script[key] = json!(dir.outside(&format!("{id}.{ending}")));
    }
    std::fs::write(folder.join("script.json"), script.to_string()).expect("script");
    let program = folder.join(format!("scripted{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(scripted_program(), program)
        .expect("the scripted_plugin example must be built (cargo build -p clipmonger-daemon --example scripted_plugin)");
}

/// A script that says hello and then does `steps`.
pub fn script(steps: Vec<Value>) -> Value {
    let mut all = vec![json!({"op": "hello"})];
    all.extend(steps);
    json!({"steps": all})
}

pub fn call(method: &str, params: Value) -> Value {
    json!({"op": "call", "method": method, "params": params})
}

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The process writing `heartbeat` has ended: the file no longer changes.
pub fn wait_dead(heartbeat: &Path) {
    let mut last = std::fs::read(heartbeat).ok();
    assert!(last.is_some(), "no heartbeat at {}", heartbeat.display());
    let mut since = Instant::now();
    wait_until("the heartbeat to stop", || {
        let now = std::fs::read(heartbeat).ok();
        if now != last {
            last = now;
            since = Instant::now();
        }
        since.elapsed() > Duration::from_millis(700)
    });
}

pub fn launches(dir: &TestDir, id: &str) -> u64 {
    std::fs::metadata(dir.outside(&format!("{id}.count"))).map_or(0, |meta| meta.len())
}

pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let mut word = 0_u32;
        for (i, &byte) in chunk.iter().enumerate() {
            word |= u32::from(byte) << (16 - 8 * i);
        }
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(ALPHABET[((word >> (18 - 6 * i)) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

/// Fields drop in this order: the host, then what holds the store, then the
/// profile.
pub struct Fixture {
    host: Option<PluginHost>,
    events: mpsc::Receiver<(String, Value)>,
    _server: Server,
    _runtime: tokio::runtime::Runtime,
    pub state: Arc<DaemonState>,
    pub dir: TestDir,
    _serial: MutexGuard<'static, ()>,
}

impl Fixture {
    pub fn new() -> Self {
        let serial = serial();
        let dir = TestDir::new();
        let profile = dir.profile();
        let state = Arc::new(DaemonState::new(Store::open(&profile).expect("store")));
        state.set_profile_dir(&profile);
        state.set_config(clipmonger_core::Config::default());
        let topics = [PLUGINS_CHANGED_TOPIC, PLUGIN_CONFIRM_TOPIC];
        let hub = EventHub::new(
            topics
                .iter()
                .map(|topic| TopicRule {
                    topic: (*topic).to_string(),
                    exclusive: false,
                })
                .collect(),
        );
        state.attach_event_hub(hub.clone());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        let served = Arc::clone(&state);
        let handler: clipmonger_ipc::server::Handler =
            Arc::new(move |method, params| served.handle(&method, &params));
        let options = ServeOptions {
            hub: Some(hub),
            ..ServeOptions::default()
        };
        #[cfg(unix)]
        let (endpoint, bound) = {
            let path = dir.0.join("s");
            let started = runtime.block_on(Server::bind_with(
                &path,
                TOKEN.to_string(),
                handler,
                options,
            ));
            (path, started.expect("bind"))
        };
        #[cfg(windows)]
        let (endpoint, bound) = {
            let name = clipmonger_ipc::framing::pipe_name_for(&profile);
            let _inside = runtime.enter();
            let started = Server::bind_pipe_with(&name, TOKEN.to_string(), handler, options);
            (PathBuf::from(name), started.expect("bind"))
        };
        let mut stream = Client::connect(&endpoint, TOKEN)
            .expect("connect")
            .subscribe(&topics, json!({}))
            .expect("subscribe");
        let (sender, events) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(event) = stream.next_event() {
                if sender.send(event).is_err() {
                    break;
                }
            }
        });
        Self {
            host: None,
            events,
            _server: bound,
            _runtime: runtime,
            state,
            dir,
            _serial: serial,
        }
    }

    pub fn folder(&self, id: &str) -> PathBuf {
        self.dir.profile().join("plugins").join(id)
    }

    /// Drop a plugin into the profile, not approved.
    pub fn add(&self, id: &str, caps: &[&str], script: Value) {
        write_plugin(&self.dir, &self.folder(id), id, caps, script);
    }

    pub fn approved(&self, id: &str, caps: &[&str], script: Value) {
        self.add(id, caps, script);
        approve_plugin_folder(&self.dir.profile(), id).expect("approve");
    }

    pub fn start(&mut self) {
        self.start_with(limits());
    }

    pub fn start_with(&mut self, limits: PluginLimits) {
        self.host = Some(PluginHost::start_with(&self.state, limits));
        // Fails at once, and clearly, in a daemon that knows no plugins.
        self.ok("plugin.list", json!({}));
    }

    pub fn stop(&mut self) {
        self.host = None;
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, IpcError> {
        self.state.handle(method, &params)
    }

    pub fn ok(&self, method: &str, params: Value) -> Value {
        match self.call(method, params) {
            Ok(value) => value,
            Err(error) => panic!("{method}: {error}"),
        }
    }

    /// The error of a call that a daemon knowing the method must refuse.
    pub fn refused(&self, method: &str, params: Value) -> IpcError {
        match self.call(method, params) {
            Ok(value) => panic!("{method} must be refused, got {value}"),
            Err(error) => {
                assert_ne!(error.code, "unknown_method", "{method}: {error}");
                error
            }
        }
    }

    /// The entry of `id` in `plugin.list`, or null.
    pub fn plugin(&self, id: &str) -> Value {
        let list = self.ok("plugin.list", json!({}));
        list["plugins"]
            .as_array()
            .and_then(|all| all.iter().find(|one| one["id"] == id))
            .cloned()
            .unwrap_or(Value::Null)
    }

    pub fn wait_state(&self, id: &str, state: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let plugin = self.plugin(id);
            if plugin["state"] == state {
                return plugin;
            }
            assert!(
                Instant::now() < deadline,
                "{id} must be {state}, is {plugin}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn wait_event(&self, topic: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok((got, params)) if got == topic => return params,
                Ok(_) => {}
                Err(error) => panic!("no {topic} event: {error}"),
            }
        }
    }

    pub fn question(&self, id: &str) -> String {
        self.ok("plugin.permissions", json!({"id": id}));
        let asked = self.wait_event(PLUGIN_CONFIRM_TOPIC);
        assert_eq!(asked["id"], id, "{asked}");
        asked["question"].as_str().expect("question").to_string()
    }

    pub fn log(&self, id: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.outside(&format!("{id}.log")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// Wait until the script of `id` has run through.
    pub fn wait_done(&self, id: &str) {
        wait_until(&format!("the script of {id}"), || {
            self.log(id).iter().any(|entry| entry["done"] == true)
        });
    }

    /// The daemon's answers to the calls of `method`, in order.
    pub fn replies(&self, id: &str, method: &str) -> Vec<Value> {
        self.log(id)
            .iter()
            .filter(|entry| entry["reply"]["method"] == method)
            .map(|entry| entry["reply"]["frame"].clone())
            .collect()
    }

    pub fn wait_replies(&self, id: &str, method: &str, count: usize) -> Vec<Value> {
        wait_until(&format!("{count} replies to {method} of {id}"), || {
            self.replies(id, method).len() >= count
        });
        self.replies(id, method)
    }

    /// Frames of one method that the daemon sent on its own.
    pub fn received(&self, id: &str, method: &str) -> Vec<Value> {
        self.log(id)
            .iter()
            .filter(|entry| entry["recv"]["method"] == method)
            .map(|entry| entry["recv"].clone())
            .collect()
    }

    pub fn heartbeat(&self, id: &str) -> PathBuf {
        self.dir.outside(&format!("{id}.beat"))
    }

    pub fn report(&self, event: Value, text: &str) -> Value {
        self.ok(
            "capture.report",
            json!({"event": event, "payloads": {"text/plain": base64(text.as_bytes())}}),
        )
    }

    pub fn clip_id(&self, text: &str) -> String {
        let list = self.ok("history.list", json!({"limit": 500}));
        list["clips"]
            .as_array()
            .and_then(|clips| clips.iter().find(|clip| clip["search_text"] == text))
            .and_then(|clip| clip["id"].as_str())
            .unwrap_or_else(|| panic!("no clip {text:?} in {list}"))
            .to_string()
    }

    /// Store a copy and return its id.
    pub fn capture(&self, text: &str) -> String {
        let got = self.report(json!({"sensitive": false, "origin": "Clipboard"}), text);
        assert_eq!(got["accepted"], true, "{got}");
        self.clip_id(text)
    }

    pub fn assert_healthy(&self) {
        let began = Instant::now();
        self.ok("status", json!({}));
        self.capture(&format!(
            "healthy {}",
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "the daemon took {:?}",
            began.elapsed()
        );
    }

    /// The audit lines of refused plugin requests.
    pub fn denials(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.profile().join("audit.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["kind"] == "plugin" && line["action"] == "denied")
            .collect()
    }
}
