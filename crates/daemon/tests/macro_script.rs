//! A macro's script in its own process: stopping or losing that process ends
//! the macro and nothing else.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipmonger_core::Store;
use clipmonger_daemon::{DaemonState, MacroRunner};
use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::methods::MACRO_STATE_TOPIC;
use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};
use serde_json::{json, Value};

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The script hosts this process has running.
fn hosts() -> Vec<String> {
    let own = std::process::id().to_string();
    let child = |pid: &str| {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let mut fields = stat.rsplit_once(") ")?.1.split(' ');
        let alive = !matches!(fields.next()?, "Z" | "X");
        let ours = fields.next()? == own;
        let line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let host = line.split(|b| *b == 0).any(|arg| arg == b"__script-host");
        Some(alive && ours && host)
    };
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
        .filter(|pid| child(pid) == Some(true))
        .collect()
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The next state of a macro, as `state code`.
fn next(events: &Receiver<Value>) -> String {
    let event = events
        .recv_timeout(Duration::from_secs(20))
        .expect("no macro state");
    let state = event["state"].as_str().unwrap();
    event["code"]
        .as_str()
        .map_or_else(|| state.to_string(), |code| format!("{state} {code}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endless_or_crashed_script_ends_the_macro_and_the_service_goes_on() {
    let dir = TestDir(
        std::env::temp_dir().join(format!("clipmonger-macro-script-{}", std::process::id())),
    );
    let state = Arc::new(DaemonState::new(Store::open(&dir.0).unwrap()));
    state.set_profile_dir(&dir.0);
    state.set_script_host(Path::new(env!("CARGO_BIN_EXE_clipmonger-daemon")));
    state.set_ui_launcher(Arc::new(|| true));
    let _runner = MacroRunner::start(&state);

    let hub = EventHub::new(vec![TopicRule {
        topic: MACRO_STATE_TOPIC.to_string(),
        exclusive: false,
    }]);
    state.attach_event_hub(hub.clone());
    let sock = dir.0.join("u.sock");
    let answering = Arc::clone(&state);
    let handler: clipmonger_ipc::server::Handler =
        Arc::new(move |method, params| answering.handle(&method, &params));
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, "token".to_string(), handler, options)
        .await
        .expect("bind");
    let mut stream = Client::connect(&sock, "token")
        .unwrap()
        .subscribe(&[MACRO_STATE_TOPIC], json!({}))
        .unwrap();
    let (sender, events) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((_, event)) = stream.next_event() {
            if sender.send(event).is_err() {
                break;
            }
        }
    });

    let exec = |name: &str, js: &str| {
        let made = state
            .handle(
                "permanent.create",
                &json!({"group": "Work", "name": name, "body": "", "kind": "Macro",
                        "js": js, "js_on": true}),
            )
            .unwrap();
        let reply = state
            .handle("permanent.exec", &json!({"id": made["permanent"]["id"]}))
            .unwrap();
        assert_eq!(reply["started"], true, "{reply}");
        assert_eq!(next(&events), "running");
    };

    exec("stopped", "for (;;) {}");
    eventually("no host process", || !hosts().is_empty());
    state.handle("history.list", &json!({})).unwrap();
    assert_eq!(
        state.handle("macro.stop", &json!({})).unwrap()["stopped"],
        true
    );
    assert_eq!(next(&events), "stopped cancelled");
    eventually("the host outlived the stop", || hosts().is_empty());

    exec("crashed", "for (;;) {}");
    eventually("no host process", || !hosts().is_empty());
    let killed = std::process::Command::new("kill")
        .arg("-9")
        .args(hosts())
        .status()
        .unwrap();
    assert!(killed.success());
    assert_eq!(next(&events), "failed script_crashed");

    exec("after", "1 + 1");
    assert_eq!(next(&events), "done");
    eventually("a host is left", || hosts().is_empty());
    std::mem::forget(server);
}
