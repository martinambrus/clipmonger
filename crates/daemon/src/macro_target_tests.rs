//! The GNOME and Wayland targets against a pretend extension and compositor.
use std::sync::mpsc;

use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::methods::PASTE_ASSIST_TOPIC;
use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};
use clipmonger_platform::keys::KeyInjector;
use clipmonger_platform::types::{Error, Result as KeyResult};

use super::super::macro_target::wayland::{Desktop, WaylandTarget};
use super::*;

const TOKEN: &str = "macro-token";

type Answer = Box<dyn FnMut(&Value) -> Vec<Value> + Send>;

/// A connected extension answering every request with what `answer` returns.
async fn extension(desk: &Desk, params: Value, mut answer: Answer) -> mpsc::Receiver<Value> {
    *desk.state.macros.factory.lock().unwrap() = None;
    let hub = EventHub::new(vec![TopicRule {
        topic: PASTE_ASSIST_TOPIC.to_string(),
        exclusive: false,
    }]);
    desk.state.attach_event_hub(hub.clone());
    let Desk {
        dir: TestDir(dir), ..
    } = desk;
    let sock = dir.join("p.sock");
    let state = Arc::clone(&desk.state);
    let handler: clipmonger_ipc::server::Handler =
        Arc::new(move |method, params| state.handle(&method, &params));
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, TOKEN.to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);
    let (seen_tx, seen_rx) = mpsc::channel();
    let mut stream = Client::connect(&sock, TOKEN)
        .expect("connect")
        .subscribe(&[PASTE_ASSIST_TOPIC], params)
        .expect("subscribe");
    let replier = Client::connect(&sock, TOKEN).expect("reply connect");
    std::thread::spawn(move || {
        while let Ok((_, params)) = stream.next_event() {
            let _ = seen_tx.send(params.clone());
            for done in answer(&params) {
                let _ = replier.call("paste.assist_done", done);
            }
        }
    });
    seen_rx
}

fn current() -> Value {
    json!({"programs": true, "keys": 1})
}

fn done(request: &Value) -> Value {
    let mut done = json!({"id": request["id"], "ok": true, "injected": true});
    match request["op"].as_str() {
        Some("begin") => {
            done["target"] = json!(7);
            done["programs"] = json!(["gedit"]);
        }
        Some("keys") => done["sent"] = json!(request["strokes"].as_array().unwrap().len()),
        _ => {}
    }
    done
}

/// The requests seen, up to the one that closes the session.
fn session(seen: &mpsc::Receiver<Value>) -> Vec<Value> {
    let mut all: Vec<Value> = Vec::new();
    while all.last().is_none_or(|last| last["op"] != "end") {
        all.push(seen.recv_timeout(Duration::from_secs(5)).expect("request"));
    }
    all
}

fn ops(requests: &[Value]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request["op"].as_str().unwrap_or("clip"))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn gnome_types_into_the_window_it_began_with() {
    let desk = Desk::new("target-gnome", &["kept"]);
    let seen = extension(&desk, current(), Box::new(|r| vec![done(r)])).await;
    assert_eq!(desk.run("a[TAB=2]"), ["running", "done"]);
    let requests = session(&seen);
    assert_eq!(ops(&requests), ["begin", "paste", "keys", "end"]);
    assert_eq!(requests[0]["picked"], false);
    assert_eq!(requests[1]["target"], 7);
    assert_eq!(requests[1]["inject"], true);
    assert_eq!(
        requests[2]["strokes"],
        json!([{"key": "Tab", "mods": []}, {"key": "Tab", "mods": []}])
    );

    // The clip's own hotkey reaches the target the extension took.
    let id = desk.create("[ENTER]");
    desk.state.macros.states.lock().unwrap().clear();
    desk.state
        .handle("permanent.exec", &json!({"id": id, "picked": true}))
        .unwrap();
    assert_eq!(desk.wait(), ["running", "done"]);
    assert_eq!(session(&seen)[0]["picked"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn gnome_waits_for_the_window_after_asking_about_a_program() {
    let desk = Desk::new("target-gnome-ask", &["kept"]);
    desk.state.set_profile_dir(&desk.dir.0);
    desk.state.macros.seams.lock().unwrap().asked =
        Some(Arc::new(|state: &DaemonState, question: Value| {
            let answer = json!({"id": question["id"], "run": true});
            state.handle("macro.confirm_answer", &answer).unwrap();
        }));
    let mut begins = 0;
    let answer: Answer = Box::new(move |request| {
        let mut reply = done(request);
        if request["op"] == "begin" {
            begins += 1;
            // The question is still closing, then another window.
            match begins {
                2 => {
                    reply = json!({"id": request["id"], "ok": false,
                                    "reason": "refused_window"});
                }
                3 => reply["target"] = json!(9),
                _ => {}
            }
        }
        vec![reply]
    });
    let seen = extension(&desk, current(), answer).await;
    assert_eq!(desk.run("[RUN]true[ENDRUN][TAB]"), ["running", "done"]);
    let requests = session(&seen);
    assert_eq!(
        ops(&requests),
        ["begin", "begin", "begin", "begin", "keys", "end"]
    );
    assert_eq!(requests[4]["target"], 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn gnome_stops_when_the_extension_reports_another_window() {
    let desk = Desk::new("target-gnome-focus", &["kept"]);
    let answer: Answer = Box::new(|request| {
        let mut reply = done(request);
        if request["op"] == "keys" {
            reply = json!({"id": request["id"], "ok": false, "injected": false,
                           "sent": 0, "reason": "focus"});
        }
        vec![reply]
    });
    let seen = extension(&desk, current(), answer).await;
    assert_eq!(desk.run("[TAB]b"), ["running", "failed focus_changed"]);
    assert_eq!(ops(&session(&seen)), ["begin", "keys", "end"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn gnome_forwards_a_stop_to_the_running_keys() {
    let desk = Desk::new("target-gnome-stop", &["kept"]);
    let mut keys = Value::Null;
    let answer: Answer = Box::new(move |request| match request["op"].as_str() {
        Some("keys") => {
            keys = request["id"].clone();
            Vec::new()
        }
        Some("stop") => vec![json!({"id": keys, "ok": false, "injected": false,
                                    "sent": 0, "reason": "stopped"})],
        _ => vec![done(request)],
    });
    let seen = extension(&desk, current(), answer).await;
    let id = desk.create("[TAB]b");
    desk.state
        .handle("permanent.exec", &json!({ "id": id }))
        .unwrap();
    let mut requests = Vec::new();
    for _ in 0..2 {
        requests.push(seen.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    assert_eq!(ops(&requests), ["begin", "keys"]);
    desk.state.handle("macro.stop", &json!({})).unwrap();
    assert_eq!(desk.wait(), ["running", "stopped cancelled"]);
    let requests = session(&seen);
    assert_eq!(ops(&requests), ["stop", "end"]);
    assert_eq!(requests[0]["target"], 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn gnome_forwards_a_stop_to_a_waiting_paste() {
    let desk = Desk::new("target-gnome-stop-paste", &["kept"]);
    let mut paste = Value::Null;
    let answer: Answer = Box::new(move |request| match request["op"].as_str() {
        Some("paste") => {
            paste = request["id"].clone();
            Vec::new()
        }
        Some("stop") => vec![json!({"id": paste, "ok": false, "injected": false,
                                    "reason": "stopped"})],
        _ => vec![done(request)],
    });
    let seen = extension(&desk, current(), answer).await;
    let id = desk.create("held back");
    desk.state
        .handle("permanent.exec", &json!({ "id": id }))
        .unwrap();
    let mut requests = Vec::new();
    for _ in 0..2 {
        requests.push(seen.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    assert_eq!(ops(&requests), ["begin", "paste"]);
    desk.state.handle("macro.stop", &json!({})).unwrap();
    assert_eq!(desk.wait(), ["running", "stopped cancelled"]);
    let requests = session(&seen);
    assert_eq!(ops(&requests), ["stop", "end"]);
    assert_eq!(requests[0]["target"], 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_extension_without_the_macro_ops_is_sent_nothing() {
    let desk = Desk::new("target-gnome-old", &["kept"]);
    let seen = extension(
        &desk,
        json!({"programs": true}),
        Box::new(|r| vec![done(r)]),
    )
    .await;
    for body in ["[TAB]", "a", "[COPYWAIT]"] {
        let error = desk.exec(body).unwrap_err();
        assert_eq!(error.code, "extension_outdated", "{body}");
    }
    assert!(seen.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(desk.history(), ["kept"]);
}

/// A compositor with a keyboard that logs.
#[derive(Clone, Default)]
struct Fakes {
    log: Arc<Mutex<Vec<String>>>,
    no_keyboard: bool,
    unknown: Option<&'static str>,
}

struct Keyboard {
    fakes: Fakes,
    state: Arc<DaemonState>,
}

impl KeyInjector for Keyboard {
    fn check(&mut self, key: &str) -> KeyResult<()> {
        if self.fakes.unknown == Some(key) {
            return Err(Error::Unsupported(key.into()));
        }
        Ok(())
    }

    fn set_key(&mut self, key: &str, down: bool) -> KeyResult<()> {
        if down {
            self.fakes.log.lock().unwrap().push(format!("key {key}"));
            // The key that opens another window.
            if key == "Enter" {
                self.state.window_activated(vec!["other".into()]);
            }
        }
        Ok(())
    }

    fn modifiers_held(&mut self) -> KeyResult<Option<bool>> {
        Ok(None)
    }
}

struct Pretend {
    fakes: Fakes,
    state: Arc<DaemonState>,
}

impl Desktop for Pretend {
    fn keys(&mut self) -> KeyResult<Box<dyn KeyInjector>> {
        if self.fakes.no_keyboard {
            return Err(Error::Unavailable("no keyboard".into()));
        }
        Ok(Box::new(Keyboard {
            fakes: self.fakes.clone(),
            state: Arc::clone(&self.state),
        }))
    }

    fn modifiers_released(&mut self) -> bool {
        true
    }

    fn writable(&mut self, _: &DaemonState) -> bool {
        true
    }

    fn write(&mut self, _: &DaemonState, payloads: &[(String, Vec<u8>)]) -> bool {
        let entry = format!("write {}", text_of(payloads));
        self.fakes.log.lock().unwrap().push(entry);
        true
    }

    fn paste(
        &mut self,
        _: &DaemonState,
        payloads: &[(String, Vec<u8>)],
        still: &dyn Fn() -> bool,
    ) -> bool {
        let pressed = still();
        if pressed {
            let entry = format!("paste {}", text_of(payloads));
            self.fakes.log.lock().unwrap().push(entry);
        }
        pressed
    }
}

fn compositor(desk: &Desk, fakes: &Fakes) {
    let fakes = fakes.clone();
    let state = Arc::downgrade(&desk.state);
    *desk.state.macros.factory.lock().unwrap() = Some(Arc::new(move |_, _| {
        Ok(Box::new(WaylandTarget::new(Box::new(Pretend {
            fakes: fakes.clone(),
            state: state.upgrade().expect("state"),
        }))) as Box<dyn MacroTarget>)
    }));
}

fn front(desk: &Desk, app: &str) {
    desk.state.window_activated(vec![app.to_string()]);
}

#[test]
fn without_a_keyboard_neither_clipboard_nor_window_is_touched() {
    let desk = Desk::new("target-nokeys", &["kept"]);
    front(&desk, "gedit");
    for (fakes, code) in [
        (
            Fakes {
                no_keyboard: true,
                ..Fakes::default()
            },
            "unavailable",
        ),
        (
            Fakes {
                unknown: Some("Tab"),
                ..Fakes::default()
            },
            "bad_key",
        ),
    ] {
        compositor(&desk, &fakes);
        let error = desk.exec("a[CLIPBOARDUPPER][TAB]").unwrap_err();
        assert_eq!(error.code, code);
        assert!(fakes.log.lock().unwrap().is_empty());
    }
}

#[test]
fn a_panel_or_an_unknown_window_is_no_target() {
    let desk = Desk::new("target-panel", &["kept"]);
    let fakes = Fakes::default();
    compositor(&desk, &fakes);
    // Nothing reported yet.
    assert_eq!(desk.exec("a").unwrap_err().code, "unavailable");
    for app in ["plasmashell", ""] {
        front(&desk, app);
        assert_eq!(desk.exec("a").unwrap_err().code, "no_target", "{app}");
    }
    front(&desk, "clipmonger");
    assert_eq!(desk.exec("a").unwrap_err().code, "no_target");
    assert!(fakes.log.lock().unwrap().is_empty());
}

#[test]
fn wayland_types_after_a_question_that_is_slow_to_close() {
    let desk = Desk::new("target-wayland-ask", &["kept"]);
    desk.state.set_profile_dir(&desk.dir.0);
    let fakes = Fakes::default();
    compositor(&desk, &fakes);
    front(&desk, "gedit");
    let state = Arc::downgrade(&desk.state);
    let closing = Arc::new(Mutex::new(None));
    let started = Arc::clone(&closing);
    desk.state.macros.seams.lock().unwrap().asked =
        Some(Arc::new(move |daemon: &DaemonState, question: Value| {
            // The question is in front until well after its answer.
            daemon.window_activated(vec!["clipmonger".into()]);
            let answer = json!({"id": question["id"], "run": true});
            daemon.handle("macro.confirm_answer", &answer).unwrap();
            let state = state.clone();
            *started.lock().unwrap() = Some(std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(900));
                if let Some(state) = state.upgrade() {
                    state.window_activated(vec!["gedit".into()]);
                }
            }));
        }));
    assert_eq!(desk.run("[RUN]true[ENDRUN][TAB]"), ["running", "done"]);
    assert_eq!(*fakes.log.lock().unwrap(), ["key Tab"]);
    closing.lock().unwrap().take().unwrap().join().unwrap();
}

#[test]
fn wayland_stops_at_the_first_window_change() {
    let desk = Desk::new("target-wayland", &["kept"]);
    let fakes = Fakes::default();
    compositor(&desk, &fakes);
    front(&desk, "gedit");
    assert_eq!(
        desk.run("a[TAB][ENTER][TAB]b"),
        ["running", "failed focus_changed"]
    );
    assert_eq!(
        *fakes.log.lock().unwrap(),
        ["paste a", "key Tab", "key Enter"]
    );
}
