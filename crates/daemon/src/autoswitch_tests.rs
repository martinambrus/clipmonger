//! `AutoSwitch`: the popup opens on the permanent group last pasted from
//! into the program in front. Driven over IPC with a stand-in for the GNOME
//! extension, which names the program in front.

use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::methods::{PASTE_ASSIST_TOPIC, SHOW_POPUP_TOPIC};
use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};
use serde_json::{json, Value};

use crate::test_dir::TestDir;
use crate::DaemonState;

const TOKEN: &str = "autoswitch-token";
/// Longer than the daemon's press debounce.
const BETWEEN_PRESSES: Duration = Duration::from_millis(350);

struct Rig {
    state: Arc<DaemonState>,
    /// The program the stand-in extension reports as the paste target.
    front: Arc<Mutex<String>>,
    /// Whether the stand-in extension reports the keys as sent.
    injects: Arc<Mutex<bool>>,
    shows: mpsc::Receiver<Value>,
}

fn folder(tag: &str) -> TestDir {
    let dir = std::env::temp_dir().join(format!("cm-auto-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    TestDir(dir)
}

/// A served daemon on the profile in `dir`, with a UI and an extension
/// subscribed. `extension` is what the extension subscribes with.
async fn rig_with(dir: &TestDir, socket: &str, extension: Value) -> Rig {
    let store = clipmonger_core::Store::open(&dir.0).expect("store");
    let state = Arc::new(DaemonState::new(store));
    state.set_profile_dir(&dir.0);
    let rule = |topic: &str, exclusive| TopicRule {
        topic: topic.to_string(),
        exclusive,
    };
    let hub = EventHub::new(vec![
        rule(SHOW_POPUP_TOPIC, true),
        rule(PASTE_ASSIST_TOPIC, false),
    ]);
    state.attach_event_hub(hub.clone());
    state.set_ui_launcher(Arc::new(|| true));
    let sock = dir.0.join(socket);
    let handler_state = Arc::clone(&state);
    let handler: clipmonger_ipc::server::Handler =
        Arc::new(move |method, params| handler_state.handle(&method, &params));
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, TOKEN.to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);

    let mut ui = Client::connect(&sock, TOKEN)
        .expect("connect")
        .subscribe(&[SHOW_POPUP_TOPIC], json!({}))
        .expect("subscribe");
    let (tx, shows) = mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((_, params)) = ui.next_event() {
            if tx.send(params).is_err() {
                break;
            }
        }
    });

    let mut assists = Client::connect(&sock, TOKEN)
        .expect("connect")
        .subscribe(&[PASTE_ASSIST_TOPIC], extension)
        .expect("subscribe");
    let front = Arc::new(Mutex::new(String::new()));
    let injects = Arc::new(Mutex::new(true));
    let (answering, program, injected) =
        (Arc::clone(&state), Arc::clone(&front), Arc::clone(&injects));
    std::thread::spawn(move || {
        while let Ok((_, params)) = assists.next_event() {
            let done = json!({
                "id": params["id"], "ok": true,
                "injected": *injected.lock().unwrap(),
                "programs": [program.lock().unwrap().clone()],
            });
            let _ = answering.handle("paste.assist_done", &done);
        }
    });
    Rig {
        state,
        front,
        injects,
        shows,
    }
}

async fn rig(dir: &TestDir) -> Rig {
    let rig = rig_with(dir, "a.sock", json!({"programs": true})).await;
    rig.auto_switch(true);
    rig
}

#[allow(clippy::needless_pass_by_value)] // Callers pass `json!` literals.
impl Rig {
    fn call(&self, method: &str, params: Value) -> Value {
        self.state
            .handle(method, &params)
            .unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }

    fn auto_switch(&self, on: bool) {
        self.call(
            "config.set",
            json!({"key": "popup.auto_switch", "value": on}),
        );
    }

    /// A permanent clip in `group`.
    fn clip(&self, group: &str) -> String {
        let text = format!("text of {group}");
        let payloads = [("text/plain;charset=utf-8".to_string(), text.into_bytes())];
        let crate::IngestOutcome::Stored(id) = self
            .state
            .ingest_capture_id("test", false, &payloads, false)
            .expect("ingest")
        else {
            panic!("stored clip")
        };
        self.call(
            "permanent.from_clip",
            json!({"clip": id.to_string(), "group": group, "name": group}),
        );
        let list = self.call("permanent.list", json!({}));
        list["permanents"]
            .as_array()
            .expect("permanents")
            .iter()
            .find(|clip| clip["group"] == group)
            .expect("the new permanent clip")["id"]
            .as_str()
            .expect("id")
            .to_string()
    }

    fn paste(&self, program: &str, id: &str) {
        program.clone_into(&mut self.front.lock().unwrap());
        self.call("permanent.exec", json!({"id": id}));
    }

    /// The group the popup is told to open for a press over `program`.
    fn press(&self, program: Option<&str>) -> Option<String> {
        std::thread::sleep(BETWEEN_PRESSES);
        let programs: Vec<&str> = program.into_iter().collect();
        self.call("hotkey.fired", json!({"id": 1, "programs": programs}));
        let show = self
            .shows
            .recv_timeout(Duration::from_secs(2))
            .expect("a show push");
        show["group"].as_str().map(str::to_string)
    }
}

/// The popup names the window it was opened over `target_hwnd`; by the time
/// the paste is noted another one may be in front.
#[tokio::test(flavor = "multi_thread")]
async fn a_paste_is_remembered_for_the_window_the_popup_names() {
    let dir = folder("named");
    let rig = rig(&dir).await;
    let work = rig.clip("Work");
    for (params, program) in [
        (json!({"target_hwnd": 42}), "editor"),
        (json!({"target": 42}), "editor"),
        (json!({}), "browser"),
    ] {
        rig.state
            .note_group_paste_with(
                work.parse().unwrap(),
                &json!({}),
                &params,
                |target| match target {
                    Some(42) => Some("editor".to_string()),
                    _ => Some("browser".to_string()),
                },
            );
        assert_eq!(
            rig.press(Some(program)).as_deref(),
            Some("Work"),
            "{params}"
        );
        rig.auto_switch(false);
        rig.auto_switch(true);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paste_is_remembered_for_the_program_it_went_into() {
    let dir = folder("remember");
    let rig = rig(&dir).await;
    let work = rig.clip("Work");
    let home = rig.clip("Home");
    rig.paste("editor", &work);
    assert_eq!(rig.press(Some("editor")).as_deref(), Some("Work"));
    assert_eq!(rig.press(Some("terminal")), None);
    assert_eq!(rig.press(None), None, "an unknown program");
    rig.paste("editor", &home);
    assert_eq!(rig.press(Some("editor")).as_deref(), Some("Home"));
    rig.auto_switch(false);
    assert_eq!(rig.press(Some("editor")), None, "the setting is off");
    rig.paste("editor", &work);
    rig.auto_switch(true);
    assert_eq!(
        rig.press(Some("editor")),
        None,
        "turning it off forgets, and nothing is recorded while off"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_that_was_only_copied_is_not_remembered() {
    let dir = folder("copied");
    let rig = rig(&dir).await;
    let work = rig.clip("Work");
    "editor".clone_into(&mut rig.front.lock().unwrap());
    rig.call(
        "permanent.exec",
        json!({"id": work, "deliver": "clipboard"}),
    );
    assert_eq!(rig.press(Some("editor")), None);
    *rig.injects.lock().unwrap() = false;
    rig.paste("editor", &work);
    assert_eq!(rig.press(Some("editor")), None, "the keys were not sent");
}

#[tokio::test(flavor = "multi_thread")]
async fn macros_are_remembered_and_hidden_groups_are_not() {
    let dir = folder("kinds");
    let rig = rig(&dir).await;
    rig.call(
        "permanent.group_create",
        json!({"name": "_System", "system": true}),
    );
    let made = |group: &str| {
        let made = rig.call(
            "permanent.create",
            json!({"group": group, "name": "m", "body": "[KEYS]", "kind": "Macro"}),
        );
        made["permanent"]["id"].as_str().unwrap().parse().unwrap()
    };
    let (work, hidden) = (made("Work"), made("_System"));
    rig.state.remember_group_paste(work, "editor".into());
    rig.state.remember_group_paste(hidden, "editor".into());
    assert_eq!(rig.press(Some("editor")).as_deref(), Some("Work"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_group_is_forgotten() {
    let dir = folder("deleted");
    let rig = rig(&dir).await;
    let work = rig.clip("Work");
    rig.paste("editor", &work);
    let refused = rig.call("permanent.group_delete", json!({"name": "Work"}));
    assert_eq!(refused["deleted"], false);
    assert_eq!(rig.press(Some("editor")).as_deref(), Some("Work"));
    rig.call("permanent.delete", json!({"id": work}));
    let gone = rig.call("permanent.group_delete", json!({"name": "Work"}));
    assert_eq!(gone["deleted"], true);
    assert_eq!(rig.press(Some("editor")), None);
    rig.clip("Work");
    assert_eq!(
        rig.press(Some("editor")),
        None,
        "a new group of the same name starts over"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_oldest_program_is_dropped_beyond_the_limit() {
    let dir = folder("limit");
    let rig = rig(&dir).await;
    let work = rig.clip("Work");
    for n in 0..200 {
        rig.paste(&format!("program{n}"), &work);
    }
    // Used again, so it is no longer the oldest.
    rig.paste("program0", &work);
    rig.paste("program200", &work);
    assert_eq!(rig.press(Some("program1")), None);
    for kept in ["program0", "program2", "program200"] {
        assert_eq!(rig.press(Some(kept)).as_deref(), Some("Work"), "{kept}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_memory_survives_a_restart_and_clearing_the_history() {
    let dir = folder("restart");
    let first = rig(&dir).await;
    let work = first.clip("Work");
    first.paste("editor", &work);
    first.call("history.clear", json!({}));
    assert_eq!(first.press(Some("editor")).as_deref(), Some("Work"));
    // The same profile served again, as after a restart of the service.
    let second = rig_with(&dir, "b.sock", json!({"programs": true})).await;
    second.auto_switch(true);
    assert_eq!(second.press(Some("editor")).as_deref(), Some("Work"));
}

#[tokio::test(flavor = "multi_thread")]
async fn status_says_whether_the_program_in_front_is_known() {
    let dir = folder("status");
    let new = rig_with(&dir, "new.sock", json!({"programs": true})).await;
    assert_eq!(new.call("status", json!({}))["target_program"], true);
    let old = rig_with(&dir, "old.sock", json!({})).await;
    assert_eq!(old.call("status", json!({}))["target_program"], false);
}

#[cfg(linux_x11)]
#[tokio::test(flavor = "multi_thread")]
async fn an_x11_clip_hotkey_is_remembered_for_its_target() {
    use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle};
    let dir = folder("x11-hotkey");
    let rig = rig(&dir).await;
    let work = rig.clip("Work");
    let chord = "ctrl+alt+w";
    let mut list = rig.call("permanent.list", json!({}));
    let mut permanent = list["permanents"][0].take();
    permanent["hotkey"] = chord.into();
    rig.call("permanent.update", json!({"permanent": permanent}));
    rig.state.press_x11_with(
        work.parse().unwrap(),
        chord,
        || {
            Ok(PasteTarget {
                app: AppId {
                    exe: "editor".into(),
                    title_hash: 0,
                },
                window_title_hash: 0,
                handle: PlatformHandle::X11Window(7),
                captured_ms: 0,
            })
        },
        &mut || true,
        || Ok(()),
        |_| true,
        |_, _, _| Ok(()),
    );
    assert_eq!(rig.press(Some("editor")).as_deref(), Some("Work"));
}

/// `KWin`, Sway, Hyprland and COSMIC: no extension, the focus tracker says
/// which program is in front.
#[tokio::test(flavor = "multi_thread")]
async fn a_tracked_focus_names_the_program_in_front() {
    let dir = folder("tracked");
    let rig = rig_with(&dir, "tracked.sock", json!({})).await;
    rig.auto_switch(true);
    assert_eq!(rig.call("status", json!({}))["target_program"], false);
    rig.state.window_activated(vec!["org.kde.kate".to_string()]);
    assert_eq!(rig.call("status", json!({}))["target_program"], true);
    let work = rig.clip("Work");
    // The stand-in names no program, so the tracker is what is left.
    rig.paste("", &work);
    assert_eq!(rig.press(None).as_deref(), Some("Work"));
    rig.state
        .window_activated(vec!["org.kde.konsole".to_string()]);
    assert_eq!(rig.press(None), None);
}
