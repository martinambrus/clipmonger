//! A plugin for the plugin host tests: it does what `script.json` in its own
//! folder says. Every misbehaviour is bounded here, so that a broken host
//! leaves no process, full disk or full memory behind.

use std::fs::OpenOptions;
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

const LIFETIME: Duration = Duration::from_secs(60);
const MAX_LAUNCHES: u64 = 20;
const MAX_LOG: u64 = 1 << 20;
const MAX_LINE: usize = 4 << 20;
const MAX_REQUESTS: u64 = 3000;
const MAX_STDERR: u64 = 1 << 20;

struct Plugin {
    log: PathBuf,
    next: u64,
    invokes: Vec<Value>,
    script: Value,
}

fn sleep_forever() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn beat(path: &Path) -> ! {
    let mut tick = 0_u64;
    loop {
        tick += 1;
        let _ = std::fs::write(path, format!("{}:{tick}", std::process::id()));
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Counts this start in `path`, one byte each.
fn launch(path: &Path) -> u64 {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(b".");
    }
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}

#[allow(unsafe_code)]
fn close_stdin() {
    #[cfg(unix)]
    {
        use std::os::fd::{FromRawFd as _, OwnedFd};
        // SAFETY: descriptor 0 is not read again after this.
        drop(unsafe { OwnedFd::from_raw_fd(0) });
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
        // SAFETY: the standard input handle is not read again after this.
        drop(unsafe { OwnedHandle::from_raw_handle(std::io::stdin().as_raw_handle()) });
    }
}

/// `"$clip"` anywhere in `params` stands for the clip of the invoke.
fn substitute(params: &Value, clip: &Value) -> Value {
    match params {
        Value::String(text) if text == "$clip" => clip.clone(),
        Value::Array(items) => items.iter().map(|item| substitute(item, clip)).collect(),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), substitute(value, clip)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn send(frame: &Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{frame}").and_then(|()| out.flush()).is_err() {
        // The host is gone or no longer reads.
        sleep_forever();
    }
}

impl Plugin {
    fn note(&self, entry: &Value) {
        if std::fs::metadata(&self.log).is_ok_and(|meta| meta.len() >= MAX_LOG) {
            return;
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&self.log) {
            let _ = file.write_all(format!("{entry}\n").as_bytes());
        }
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        if !matches!(std::io::stdin().lock().read_line(&mut line), Ok(n) if n > 0) {
            self.note(&json!({"eof": true}));
            exit(0);
        }
        let frame: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        self.note(&json!({"recv": frame}));
        frame
    }

    fn request(&mut self, method: &str, params: &Value) -> String {
        self.next += 1;
        let id = format!("p{}", self.next);
        send(&json!({"v":"ipc/v1","id":id,"kind":"req","method":method,"params":params}));
        id
    }

    fn call(&mut self, method: &str, params: &Value) {
        let id = self.request(method, params);
        loop {
            let frame = self.read();
            if frame["kind"] == "res" && frame["id"] == id.as_str() {
                self.note(&json!({"reply": {"method": method, "frame": frame}}));
                return;
            }
            if frame["kind"] == "req" {
                self.invokes.push(frame);
            }
        }
    }

    /// Whether the invoke that led here is still to be answered.
    fn run(&mut self, steps: &Value, clip: &Value) -> bool {
        let mut answer = true;
        for step in steps.as_array().cloned().unwrap_or_default() {
            let method = step["method"].as_str().unwrap_or_default().to_string();
            let params = substitute(&step["params"], clip);
            let path = PathBuf::from(step["path"].as_str().unwrap_or_default());
            let count = step["count"].as_u64().unwrap_or(0).min(MAX_REQUESTS);
            match step["op"].as_str().unwrap_or_default() {
                "hello" => self.call("hello", &json!({"min": 1, "max": 1})),
                "call" => self.call(&method, &params),
                "flood" => (0..count).for_each(|_| self.call(&method, &params)),
                // Requests whose replies are never read.
                "blast" => {
                    for _ in 0..count {
                        self.request(&method, &params);
                    }
                }
                "exit" => exit(1),
                "sleep" => sleep_forever(),
                "sleep_ms" => std::thread::sleep(Duration::from_millis(
                    step["ms"].as_u64().unwrap_or(0).min(10_000),
                )),
                "wait_file" => {
                    while !path.exists() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                "endless_line" => {
                    let chunk = vec![b'a'; 64 << 10];
                    let mut out = std::io::stdout().lock();
                    for _ in 0..MAX_LINE / chunk.len() {
                        if out.write_all(&chunk).is_err() {
                            break;
                        }
                    }
                    let _ = out.flush();
                    sleep_forever();
                }
                "close_stdin" => {
                    close_stdin();
                    self.note(&json!({"done": true}));
                    sleep_forever();
                }
                "child" => {
                    // Its output is ours: the host must end it to see our end.
                    let spawned = std::env::current_exe().and_then(|exe| {
                        Command::new(exe)
                            .arg("--child")
                            .arg(&path)
                            .stdin(Stdio::null())
                            .spawn()
                    });
                    self.note(&json!({"child": spawned.is_ok()}));
                }
                "append" => {
                    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
                        let _ = file.write_all(b"x");
                    }
                }
                "stderr" => {
                    let chunk = [b'e'; 1024];
                    let bytes = step["bytes"].as_u64().unwrap_or(0).min(MAX_STDERR);
                    let mut err = std::io::stderr().lock();
                    for _ in 0..bytes / 1024 {
                        if err.write_all(&chunk).is_err() {
                            break;
                        }
                    }
                }
                "no_answer" => answer = false,
                other => self.note(&json!({"unknown_op": other})),
            }
        }
        answer
    }

    fn serve(&mut self) -> ! {
        loop {
            let frame = if self.invokes.is_empty() {
                self.read()
            } else {
                self.invokes.remove(0)
            };
            if frame["kind"] != "req" || frame["method"] != "ui.invoke" {
                continue;
            }
            let item = frame["params"]["item"].as_str().unwrap_or_default();
            let steps = self.script["invoke"][item].clone();
            if self.run(&steps, &frame["params"]["clip"]) {
                send(&json!({"v":"ipc/v1","id":frame["id"],"kind":"res","result":{}}));
            }
        }
    }
}

fn main() {
    std::thread::spawn(|| {
        std::thread::sleep(LIFETIME);
        exit(3);
    });
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "--child") {
        if let Some(path) = args.next() {
            beat(Path::new(&path));
        }
        return;
    }
    let Some(script) = std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::read(exe.with_file_name("script.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        exit(2);
    };
    let path = |key: &str| PathBuf::from(script[key].as_str().unwrap_or_default());
    let launches = launch(&path("counter"));
    if launches > MAX_LAUNCHES {
        sleep_forever();
    }
    let heartbeat = path("heartbeat");
    // Written before any step can end the program: a test then has a beat to watch.
    let _ = std::fs::write(&heartbeat, format!("{}:0", std::process::id()));
    std::thread::spawn(move || beat(&heartbeat));
    let mut plugin = Plugin {
        log: path("log"),
        next: 0,
        invokes: Vec::new(),
        script: script.clone(),
    };
    plugin.note(&json!({"launch": launches}));
    plugin.run(&script["steps"], &Value::Null);
    plugin.note(&json!({"done": true}));
    plugin.serve();
}
