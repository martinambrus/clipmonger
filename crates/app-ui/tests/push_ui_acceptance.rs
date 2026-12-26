//! UI side of the daemon push channel: push mapping, the one-UI-per-profile
//! lock, the shared event queue, and the live listener (seg-02 §9).

#[path = "../src/test_dir.rs"]
mod test_dir;
use std::time::Duration;
use test_dir::TestDir;

use clipmonger_app_ui::ipc_bridge::{Bridge, Transport, UiCmd, UiEvent};
use clipmonger_app_ui::lifecycle::{claim_single_instance, InstanceClaim};
use clipmonger_app_ui::push::push_event;
use clipmonger_ipc::proto::methods::{
    ShowPopupEvent, CAPS_CHANGED_TOPIC, HISTORY_CHANGED_TOPIC, SHOW_POPUP_TOPIC,
};
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

fn temp_dir(tag: &str) -> TestDir {
    // A socket path has a short limit, which a long `TMPDIR` alone can exceed.
    let root = if cfg!(unix) {
        std::path::PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let dir = root.join(format!("cm-ui-push-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    TestDir(dir)
}

#[test]
fn show_popup_push_maps_to_a_shell_event() {
    let event = push_event(
        SHOW_POPUP_TOPIC,
        json!({"source": "hotkey", "toggle": false, "target": 42, "gesture": 7}),
    );
    assert_eq!(
        event,
        Some(UiEvent::ShowPopup(ShowPopupEvent {
            source: "hotkey".to_string(),
            toggle: false,
            target: Some(42),
            gesture: Some(7),
            x11_time: None,
            activation_token: None,
            group: None,
            target_rect: None,
            at: None,
        }))
    );
    assert_eq!(
        push_event(HISTORY_CHANGED_TOPIC, json!({})),
        Some(UiEvent::HistoryChanged)
    );
    assert_eq!(
        push_event(CAPS_CHANGED_TOPIC, json!({})),
        Some(UiEvent::CapsChanged)
    );
    assert_eq!(
        push_event("config.changed", json!({})),
        Some(UiEvent::ConfigChanged)
    );
    assert_eq!(push_event("cli.paste", json!({})), None, "other topics");
    assert_eq!(
        push_event(SHOW_POPUP_TOPIC, json!({"source": 5})),
        None,
        "malformed payloads are dropped"
    );
}

#[test]
fn one_ui_per_profile() {
    let profile = temp_dir("lock");
    let InstanceClaim::Primary(Some(lock)) = claim_single_instance(&profile) else {
        panic!("the first UI owns the profile");
    };
    assert!(
        matches!(claim_single_instance(&profile), InstanceClaim::Secondary),
        "a second UI must hand over"
    );
    drop(lock);
    assert!(
        matches!(
            claim_single_instance(&profile),
            InstanceClaim::Primary(Some(_))
        ),
        "the slot frees when the first UI exits"
    );
}

#[test]
fn pushes_share_the_command_event_queue() {
    struct Echo;
    impl Transport for Echo {
        fn call(&mut self, _method: &str, _params: &Value) -> Result<Value, IpcError> {
            Ok(json!({}))
        }
    }
    let (cmds, push, events) = Bridge::spawn_shared(Box::new(Echo));
    push.send(UiEvent::AnotherInstance).expect("push");
    cmds.send(UiCmd::Status).expect("command");
    let first = events.recv_timeout(Duration::from_secs(2)).expect("push");
    let second = events.recv_timeout(Duration::from_secs(2)).expect("reply");
    assert_eq!(first, UiEvent::AnotherInstance);
    assert!(matches!(second, UiEvent::Status(_)), "{second:?}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn listener_delivers_pushes_and_yields_to_another_instance() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};

    use clipmonger_app_ui::push::spawn_listener;
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::server::{EventHub, Handler, ServeOptions, Server, TopicRule};
    const TOKEN: &str = "ui-push-token";
    let dir = temp_dir("live");
    std::fs::create_dir_all(&dir).expect("dir");
    let sock = dir.join("u.sock");
    let hub = EventHub::new(vec![TopicRule {
        topic: SHOW_POPUP_TOPIC.to_string(),
        exclusive: true,
    }]);
    let handler: Handler = Arc::new(|_, _| Ok(json!({})));
    let options = ServeOptions {
        hub: Some(hub.clone()),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, TOKEN.to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);

    let wakes = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();
    let connect_sock = sock.clone();
    let counter = Arc::clone(&wakes);
    spawn_listener(
        move || Client::connect(&connect_sock, TOKEN).ok(),
        || {},
        json!({}),
        tx,
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while hub.subscribers(SHOW_POPUP_TOPIC).is_empty() {
        assert!(std::time::Instant::now() < deadline, "listener subscribes");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        hub.publish(SHOW_POPUP_TOPIC, json!({"source": "request"})),
        1
    );
    let event = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("push arrives");
    assert!(
        matches!(&event, UiEvent::ShowPopup(show) if show.source == "request"),
        "{event:?}"
    );
    // The listener wakes the shell right after sending, so allow it a moment.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while wakes.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "the shell is woken");
        std::thread::sleep(Duration::from_millis(5));
    }

    // A second UI's listener finds the popup taken and reports it.
    let (tx2, rx2) = mpsc::channel();
    let second_sock = sock.clone();
    spawn_listener(
        move || Client::connect(&second_sock, TOKEN).ok(),
        || {},
        json!({}),
        tx2,
        Arc::new(|| {}),
    );
    assert_eq!(
        rx2.recv_timeout(Duration::from_secs(5)).expect("refusal"),
        UiEvent::AnotherInstance
    );
}

// A daemon that was away may have changed the permanent clips unseen, so each
// subscription asks for them again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_asks_for_the_permanents_again() {
    use std::sync::{mpsc, Arc};

    use clipmonger_app_ui::push::spawn_listener;
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::proto::methods::PERMANENTS_CHANGED_TOPIC;
    use clipmonger_ipc::server::{EventHub, Handler, ServeOptions, Server, TopicRule};
    const TOKEN: &str = "ui-push-token";
    let dir = temp_dir("resub");
    std::fs::create_dir_all(&dir).expect("dir");
    let sock = dir.join("u.sock");
    let hub = EventHub::new(
        [
            SHOW_POPUP_TOPIC,
            HISTORY_CHANGED_TOPIC,
            CAPS_CHANGED_TOPIC,
            PERMANENTS_CHANGED_TOPIC,
            clipmonger_ipc::proto::methods::CONFIG_CHANGED_TOPIC,
        ]
        .into_iter()
        .map(|topic| TopicRule {
            topic: topic.to_string(),
            exclusive: topic == SHOW_POPUP_TOPIC,
        })
        .collect(),
    );
    let handler: Handler = Arc::new(|_, _| Ok(json!({})));
    let options = ServeOptions {
        hub: Some(hub.clone()),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, TOKEN.to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);
    let (tx, rx) = mpsc::channel();
    spawn_listener(
        move || Client::connect(&sock, TOKEN).ok(),
        || {},
        json!({}),
        tx,
        Arc::new(|| {}),
    );
    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the subscription asks for the permanents");
    assert_eq!(format!("{event:?}"), "PermanentsChanged");
}

#[test]
fn listener_calls_restart_while_no_daemon_answers() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};

    use clipmonger_app_ui::push::spawn_listener;
    let restarts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&restarts);
    let (tx, _rx) = mpsc::channel();
    spawn_listener(
        || None,
        move || {
            counter.fetch_add(1, Ordering::SeqCst);
        },
        json!({}),
        tx,
        Arc::new(|| {}),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while restarts.load(Ordering::SeqCst) < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "restart is asked again with backoff"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

// The daemon publishes `config.changed` for every `config set`, so a running
// popup reads the configuration again, also after it subscribes anew.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_config_change_outside_the_popup_is_read_again() {
    use std::sync::{mpsc, Arc};

    use clipmonger_app_ui::app::{AppParts, PopupApp};
    use clipmonger_app_ui::push::spawn_listener;
    use clipmonger_app_ui::runner::{App, WindowKind};
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::proto::methods::{CONFIG_CHANGED_TOPIC, PERMANENTS_CHANGED_TOPIC};
    use clipmonger_ipc::server::{EventHub, Handler, ServeOptions, Server, TopicRule};
    const TOKEN: &str = "ui-push-token";
    let dir = temp_dir("config");
    std::fs::create_dir_all(&dir).expect("dir");
    let sock = dir.join("u.sock");
    let hub = EventHub::new(
        [
            SHOW_POPUP_TOPIC,
            HISTORY_CHANGED_TOPIC,
            CAPS_CHANGED_TOPIC,
            PERMANENTS_CHANGED_TOPIC,
            CONFIG_CHANGED_TOPIC,
        ]
        .into_iter()
        .map(|topic| TopicRule {
            topic: topic.to_string(),
            exclusive: topic == SHOW_POPUP_TOPIC,
        })
        .collect(),
    );
    let handler: Handler = Arc::new(|_, _| Ok(json!({})));
    let options = ServeOptions {
        hub: Some(hub.clone()),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, TOKEN.to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);

    let (tx, events) = mpsc::channel();
    let (cmds, sent) = mpsc::channel();
    let mut app = PopupApp::new(AppParts {
        profile: dir.0.clone(),
        cmds,
        events,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: false,
        status_period: Duration::from_secs(3600),
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    let ctx = egui::Context::default();
    let mut read_again = move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                app.logic(ui.ctx(), WindowKind::Popup);
            });
            output.textures_delta.clear();
            if sent.try_iter().any(|cmd| cmd == UiCmd::ConfigGet) {
                return true;
            }
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // The requests of the start.
    assert!(read_again());

    spawn_listener(
        move || Client::connect(&sock, TOKEN).ok(),
        || {},
        json!({}),
        tx,
        Arc::new(|| {}),
    );
    assert!(read_again(), "read again once subscribed");
    assert_eq!(hub.publish(CONFIG_CHANGED_TOPIC, json!({})), 1);
    assert!(read_again(), "read again on config.changed");
}

/// A server that knows `topics`, and a listener subscribed to it.
#[cfg(unix)]
async fn listening(
    name: &str,
    topics: &[&str],
) -> (
    clipmonger_ipc::server::EventHub,
    std::sync::mpsc::Receiver<UiEvent>,
    impl Drop,
) {
    use clipmonger_app_ui::push::spawn_listener;
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::server::{EventHub, Handler, ServeOptions, Server, TopicRule};
    const TOKEN: &str = "ui-push-token";
    let dir = temp_dir(name);
    std::fs::create_dir_all(&dir).expect("dir");
    let sock = dir.join("u.sock");
    let hub = EventHub::new(
        topics
            .iter()
            .map(|topic| TopicRule {
                topic: (*topic).to_string(),
                exclusive: *topic == SHOW_POPUP_TOPIC,
            })
            .collect(),
    );
    let handler: Handler = std::sync::Arc::new(|_, _| Ok(json!({})));
    let options = ServeOptions {
        hub: Some(hub.clone()),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, TOKEN.to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);
    let (tx, rx) = std::sync::mpsc::channel();
    spawn_listener(
        move || Client::connect(&sock, TOKEN).ok(),
        || {},
        json!({}),
        tx,
        std::sync::Arc::new(|| {}),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while hub.subscribers(SHOW_POPUP_TOPIC).is_empty() {
        assert!(std::time::Instant::now() < deadline, "listener subscribes");
        std::thread::sleep(Duration::from_millis(20));
    }
    (hub, rx, dir)
}

/// The topics of a daemon that has macros and no notices.
#[cfg(unix)]
const BEFORE_NOTICES: &[&str] = &[
    SHOW_POPUP_TOPIC,
    HISTORY_CHANGED_TOPIC,
    CAPS_CHANGED_TOPIC,
    clipmonger_ipc::proto::methods::PERMANENTS_CHANGED_TOPIC,
    clipmonger_ipc::proto::methods::CONFIG_CHANGED_TOPIC,
    clipmonger_ipc::proto::methods::MACRO_CONFIRM_TOPIC,
    clipmonger_ipc::proto::methods::MACRO_STATE_TOPIC,
    clipmonger_ipc::proto::methods::UI_OPEN_TOPIC,
];

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_without_notices_keeps_the_macro_topics() {
    use clipmonger_ipc::proto::methods::{MACRO_CONFIRM_TOPIC, MACRO_STATE_TOPIC, UI_OPEN_TOPIC};
    let (hub, _events, _dir) = listening("no-notice", BEFORE_NOTICES).await;
    for topic in [MACRO_CONFIRM_TOPIC, MACRO_STATE_TOPIC, UI_OPEN_TOPIC] {
        assert_eq!(hub.subscribers(topic).len(), 1, "{topic}");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_push_reaches_the_shell() {
    let mut topics = BEFORE_NOTICES.to_vec();
    topics.push("ui.notice");
    let (hub, events, _dir) = listening("notice", &topics).await;
    assert_eq!(hub.publish("ui.notice", json!({"kind": "store"})), 1);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let event = events.recv_timeout(left).expect("the notice arrives");
        if format!("{event:?}").starts_with("Notice(") {
            break;
        }
    }
}
