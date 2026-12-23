//! The note about the last copy that was not stored, the offer to clear the
//! clipboard, and who is told when they change.
use super::tests::fresh_state;
use super::*;
use serde_json::json;

fn plain(text: &str) -> Vec<(String, Vec<u8>)> {
    vec![("text/plain".to_string(), text.as_bytes().to_vec())]
}

#[test]
fn a_stored_selection_leaves_the_clipboards_note_and_offer() {
    let (_dir, state) = fresh_state("note-selection");
    let select = |text: &str| {
        let extras = CaptureExtras {
            primary: true,
            ..CaptureExtras::default()
        };
        let outcome = state.ingest_capture_with("x11", false, &plain(text), true, extras);
        assert!(matches!(outcome.unwrap(), IngestOutcome::Stored(_)));
    };
    let kept = |after: &str| {
        let status = state.status_reply();
        assert_eq!(status["last_skip"]["reason"], "pattern", "{after}");
        assert_eq!(status["clear_refused"], true, "{after}");
    };
    state.note_skip("pattern");
    state.note_refused_report(&json!({"token": "t"}));
    select("selected");
    kept("a selection");

    // A selection too large to keep is stored as a stub.
    let observation = OversizeObservation {
        initial: false,
        primary: true,
        copy: None,
        program: None,
    };
    let entry = OversizeEntry {
        mime: "text/plain".into(),
        bytes_hint: Some(1 << 40),
    };
    let outcome = state.ingest_oversize_observation("x11", &[entry], observation);
    assert!(outcome.unwrap(), "the stub is stored");
    kept("a selection stub");

    // Its own note does not outlive a stored selection.
    state.clear_skip();
    state.note_skip_of("blank", true);
    select("another selection");
    assert!(state.status_reply()["last_skip"].is_null());
}

use std::sync::Arc;

/// What a subscriber of one change topic receives.
#[cfg(unix)]
async fn listen(
    state: &Arc<DaemonState>,
    dir: &std::path::Path,
    topic: &'static str,
) -> std::sync::mpsc::Receiver<Value> {
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};

    let hub = EventHub::new(vec![TopicRule {
        topic: topic.to_string(),
        exclusive: false,
    }]);
    state.attach_event_hub(hub.clone());
    let sock = dir.join("p.sock");
    let handler_state = Arc::clone(state);
    let handler: clipmonger_ipc::server::Handler =
        Arc::new(move |method, params| handler_state.handle(&method, &params));
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, "note-token".to_string(), handler, options)
        .await
        .expect("bind");
    std::mem::forget(server);
    let mut stream = Client::connect(&sock, "note-token")
        .expect("connect")
        .subscribe(&[topic], json!({}))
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

/// How many events arrive until none has for a while.
#[cfg(unix)]
fn arrived(received: &std::sync::mpsc::Receiver<Value>) -> usize {
    std::iter::from_fn(|| {
        received
            .recv_timeout(std::time::Duration::from_millis(300))
            .ok()
    })
    .count()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_note_is_pushed_once() {
    let (dir, state) = fresh_state("note-push");
    let state = Arc::new(state);
    let pushed = listen(&state, &dir, "caps.changed").await;
    let after = |what: &str, expected: usize| assert_eq!(arrived(&pushed), expected, "{what}");

    state.note_skip("app");
    after("a first note", 1);
    state.note_skip("app");
    after("the same reason again", 0);
    state.note_skip("blank");
    after("another reason", 1);
    state.clear_skip();
    after("no note", 1);
    state.clear_skip();
    after("still no note", 0);
    state.note_skip_of("pattern", true);
    after("a note about a selection", 1);
    state.clear_skip();
    after("cleared", 1);

    // A refusal with a "Clear clipboard" offer: the reason and the button
    // arrive together, and the same refusal again changes neither.
    let report = json!({"event": {"sensitive": true}, "token": "gnome:1"});
    state.handle("capture.report", &report).unwrap();
    after("a refused copy", 1);
    state.handle("capture.report", &report).unwrap();
    after("the same refusal again", 0);
    state.note_skip("blank");
    after("a new reason that drops the button", 1);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn deleting_clips_pushes_which_ones_are_gone() {
    let (dir, state) = fresh_state("note-delete-push");
    let state = Arc::new(state);
    let ids: Vec<uuid::Uuid> = ["one", "two", "three"]
        .iter()
        .map(
            |text| match state.ingest_capture_id("x11", false, &plain(text), true) {
                Ok(IngestOutcome::Stored(id)) => id,
                _ => panic!("stored"),
            },
        )
        .collect();
    let pushed = listen(&state, &dir, "history.changed").await;
    let next = || pushed.recv_timeout(std::time::Duration::from_secs(2));

    state
        .handle("history.delete", &json!({"clip": ids[0]}))
        .unwrap();
    assert_eq!(next().unwrap(), json!({"deleted": [ids[0]]}));
    state
        .handle("history.delete", &json!({"clip": ids[0]}))
        .unwrap();
    assert_eq!(arrived(&pushed), 0, "nothing was deleted");
    state
        .handle("history.delete", &json!({"clips": [ids[0], ids[1]]}))
        .unwrap();
    assert_eq!(next().unwrap(), json!({"deleted": [ids[1]]}));
    assert_eq!(arrived(&pushed), 0);
}
