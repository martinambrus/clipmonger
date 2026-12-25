//! `ui.notice`: what is published when saving or capture keeps failing.
use super::tests::fresh_state;
use super::*;
#[cfg(unix)]
use clipmonger_ipc::client::Client;
#[cfg(unix)]
use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};
#[cfg(unix)]
use clipmonger_platform::fakes::FakeMonitor;
#[cfg(unix)]
use clipmonger_platform::types::Error;
use serde_json::json;
#[cfg(unix)]
use std::sync::mpsc::Receiver;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

/// What a subscriber of `ui.notice` receives.
#[cfg(unix)]
async fn notices(state: &Arc<DaemonState>, dir: &std::path::Path) -> Receiver<Value> {
    let hub = EventHub::new(vec![TopicRule {
        topic: "ui.notice".to_string(),
        exclusive: false,
    }]);
    state.attach_event_hub(hub.clone());
    let sock = dir.join("n.sock");
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let handler: clipmonger_ipc::server::Handler = Arc::new(|_, _| Ok(json!({})));
    let server = Server::bind_with(&sock, "notice".to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);
    let mut stream = Client::connect(&sock, "notice")
        .expect("connect")
        .subscribe(&["ui.notice"], json!({}))
        .expect("subscribe");
    let (events, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((_, params)) = stream.next_event() {
            if events.send(params).is_err() {
                return;
            }
        }
    });
    received
}

#[cfg(unix)]
fn arrived(received: &Receiver<Value>) -> Vec<Value> {
    std::iter::from_fn(|| received.recv_timeout(Duration::from_millis(300)).ok()).collect()
}

#[cfg(unix)]
fn refuse_writes(dir: &std::path::Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_clip BEFORE INSERT ON clips \
         BEGIN SELECT RAISE(FAIL, 'test store failure'); END;",
    )
    .unwrap();
    db
}

#[cfg(unix)]
fn copy(state: &DaemonState, text: &str) -> bool {
    state.ingest_capture(
        "test",
        false,
        &[("text/plain".to_string(), text.as_bytes().to_vec())],
    )
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_refuses_writes_publishes_one_notice() {
    let (dir, state) = fresh_state("notice-store");
    let state = Arc::new(state);
    let received = notices(&state, &dir).await;
    let _db = refuse_writes(&dir);
    for text in ["a", "b"] {
        assert!(!copy(&state, text));
    }
    assert_eq!(
        arrived(&received),
        Vec::<Value>::new(),
        "two are not enough"
    );
    for text in ["c", "d", "e", "f"] {
        assert!(!copy(&state, text));
    }
    assert_eq!(arrived(&received), [json!({"kind": "store"})]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_copy_starts_the_count_again() {
    let (dir, state) = fresh_state("notice-store-reset");
    let state = Arc::new(state);
    let received = notices(&state, &dir).await;
    let db = refuse_writes(&dir);
    assert!(!copy(&state, "a"));
    assert!(!copy(&state, "b"));
    db.execute_batch("DROP TRIGGER refuse_clip").unwrap();
    assert!(copy(&state, "c"));
    let _db = refuse_writes(&dir);
    assert!(!copy(&state, "d"));
    assert!(!copy(&state, "e"));
    assert_eq!(arrived(&received), Vec::<Value>::new());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn no_notice_is_published_with_the_setting_off() {
    let (dir, state) = fresh_state("notice-off");
    let state = Arc::new(state);
    state.set_profile_dir(&dir);
    state
        .handle(
            "config.set",
            &json!({"key": "ui.native_notices", "value": false}),
        )
        .unwrap();
    let received = notices(&state, &dir).await;
    let _db = refuse_writes(&dir);
    for text in ["a", "b", "c", "d"] {
        assert!(!copy(&state, text));
    }
    assert_eq!(arrived(&received), Vec::<Value>::new());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_nobody_received_is_due_again_at_once() {
    use crate::failure_notice::Kind;
    for native in [false, true] {
        let (dir, state) = fresh_state("notice-unheard");
        let state = Arc::new(state);
        let start = std::time::Instant::now();
        // No UI is there yet.
        state.failure_notice_on(Kind::Store, start, native);
        let received = notices(&state, &dir).await;
        state.failure_notice_on(Kind::Store, start + Duration::from_secs(1), native);
        // The daemon's own notification reached the user, so the hour runs.
        let expected = if native {
            Vec::new()
        } else {
            vec![json!({"kind": "store"})]
        };
        assert_eq!(arrived(&received), expected, "native {native}");
        // Once it was received the hour runs either way.
        state.failure_notice_on(Kind::Store, start + Duration::from_secs(2), native);
        assert_eq!(arrived(&received), Vec::<Value>::new());
    }
}

#[test]
fn config_set_takes_only_a_yes_or_no_for_native_notices() {
    let (dir, state) = fresh_state("notice-type");
    state.set_profile_dir(&dir);
    let set =
        |key: &str, value: Value| state.handle("config.set", &json!({"key": key, "value": value}));
    assert!(set("ui.native_notices", json!("no")).is_err());
    assert!(set("ui", json!({"native_notices": 0})).is_err());
    assert!(set("ui.native_notices", json!(false)).is_ok());
}

/// Run a monitor through `script`, until it has polled well `good` times.
#[cfg(unix)]
fn monitor_run(state: &DaemonState, script: Vec<bool>, good: usize) {
    let results = script
        .into_iter()
        .map(|ok| {
            if ok {
                Ok(Vec::new())
            } else {
                Err(Error::Io("poll failed".to_string()))
            }
        })
        .collect();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut seen = 0;
    crate::capture::run_backend(
        Some(FakeMonitor::with_results(results)),
        Duration::ZERO,
        &stop,
        state,
        "x11",
        || panic!("transient errors keep the monitor"),
        |_| {
            seen += 1;
            if seen == good {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        },
        |_| {},
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_monitor_that_stops_working_is_noticed_once() {
    let (dir, state) = fresh_state("notice-monitor");
    let state = Arc::new(state);
    let received = notices(&state, &dir).await;
    let mut script = vec![true];
    script.extend([false; 10]);
    script.push(true);
    monitor_run(&state, script, 2);
    assert_eq!(arrived(&received), [json!({"kind": "capture"})]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_monitor_that_never_worked_stays_silent() {
    let (dir, state) = fresh_state("notice-never");
    let state = Arc::new(state);
    let received = notices(&state, &dir).await;
    let mut script = vec![false; 11];
    script.push(true);
    monitor_run(&state, script, 1);
    assert_eq!(arrived(&received), Vec::<Value>::new());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_x11_monitor_is_silent_while_wayland_records() {
    use clipmonger_platform::types::{BackendCaps, Level, PasteCaps, PasteStrategy};
    let (dir, state) = fresh_state("notice-covered");
    let state = Arc::new(state);
    let received = notices(&state, &dir).await;
    state.register_backend(
        "wayland",
        BackendCaps {
            monitor: Level::Full,
            transfer: Level::Full,
            hotkey: Level::Full,
            paste: PasteCaps {
                level: Level::Full,
                strategy: PasteStrategy::ClipboardRestore,
                reason: String::new(),
            },
            tray: Level::Unavailable,
            autostart: false,
            primary_selection: true,
            notes: Vec::new(),
        },
    );
    let mut script = vec![true];
    script.extend([false; 10]);
    script.push(true);
    monitor_run(&state, script.clone(), 2);
    assert_eq!(arrived(&received), Vec::<Value>::new());
    // Without it the X11 monitor is the only one.
    state.set_monitor_available("wayland", false);
    monitor_run(&state, script, 2);
    assert_eq!(arrived(&received), [json!({"kind": "capture"})]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_connected_extension_silences_the_capture_notice_only() {
    use crate::failure_notice::Kind;
    let (dir, state) = fresh_state("notice-extension");
    let state = Arc::new(state);
    let received = notices(&state, &dir).await;
    state.set_extension_connected(true);
    state.failure_notice(Kind::Capture, std::time::Instant::now());
    assert_eq!(arrived(&received), Vec::<Value>::new());
    state.failure_notice(Kind::Store, std::time::Instant::now());
    state.set_extension_connected(false);
    // The suppressed notice did not use up the hour.
    state.failure_notice(Kind::Capture, std::time::Instant::now());
    assert_eq!(
        arrived(&received),
        [json!({"kind": "store"}), json!({"kind": "capture"})]
    );
}

// Made outside a runtime, so that no hint reaches a desktop.
#[cfg(any(linux_wayland, linux_x11))]
#[test]
fn paste_hints_follow_the_setting() {
    let (dir, state) = fresh_state("notice-hints");
    state.set_profile_dir(&dir);
    assert!(state.manual_paste_hint());
    #[cfg(linux_wayland)]
    assert!(state.press_ctrl_v_hint());
    state
        .handle(
            "config.set",
            &json!({"key": "ui.native_notices", "value": false}),
        )
        .unwrap();
    assert!(!state.manual_paste_hint());
    #[cfg(linux_wayland)]
    assert!(!state.press_ctrl_v_hint());
}
