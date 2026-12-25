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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stub_stored_while_retention_fails_is_still_told() {
    let (dir, state) = fresh_state("note-stub-retention");
    let state = Arc::new(state);
    assert!(matches!(
        state.ingest_capture_id("x11", false, &plain("old"), true),
        Ok(IngestOutcome::Stored(_))
    ));
    state.config.lock().unwrap().history.max_items = 1;
    rusqlite::Connection::open(dir.join("clipstore.sqlite3"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER keep_all BEFORE DELETE ON clips \
             BEGIN SELECT RAISE(ABORT,'refused'); END;
             CREATE TRIGGER keep_live BEFORE UPDATE OF removed ON clips \
             BEGIN SELECT RAISE(ABORT,'refused'); END;",
        )
        .unwrap();
    let pushed = listen(&state, &dir, "history.changed").await;
    state.note_skip("blank");
    let entry = OversizeEntry {
        mime: "text/plain".into(),
        bytes_hint: Some(1 << 40),
    };

    assert!(state.ingest_oversize("x11", &[entry]));
    assert_eq!(state.status_reply()["retention_failed"], true);
    assert!(state.status_reply()["last_skip"].is_null());
    assert_eq!(arrived(&pushed), 1);
}

/// A live clipboard that knows which content it holds by its token.
struct Holds(&'static str);

struct Held(
    &'static str,
    clipmonger_platform::types::CaptureEvent,
    String,
);

impl clipmonger_platform::live::LiveClipboard for Holds {
    fn open(
        &self,
        _: std::time::Instant,
    ) -> clipmonger_platform::types::Result<
        Option<Box<dyn clipmonger_platform::live::LiveSelection + '_>>,
    > {
        Ok(Some(Box::new(Held(self.0, copy_event(0), String::new()))))
    }
}

impl clipmonger_platform::live::LiveSelection for Held {
    fn event(&self) -> &clipmonger_platform::types::CaptureEvent {
        &self.1
    }
    fn read(&mut self, _: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        Err(clipmonger_platform::types::Error::Unavailable("no".into()))
    }
    fn recall(&mut self, token: &str) -> bool {
        self.2 = token.to_string();
        true
    }
    fn replace_if_unchanged(
        self: Box<Self>,
        _: clipmonger_platform::live::Replacement<'_>,
    ) -> clipmonger_platform::live::Replaced {
        if self.2 == self.0 {
            clipmonger_platform::live::Replaced::Done
        } else {
            clipmonger_platform::live::Replaced::Changed
        }
    }
}

/// A clipboard with a text and a picture. `excluded` marks the picture as one
/// that must not be read.
struct Cells {
    excluded: bool,
}

impl clipmonger_platform::traits::ClipboardTransfer for Cells {
    const AFFINITY: clipmonger_platform::types::Affinity =
        clipmonger_platform::types::Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(vec!["text/plain".into()])
    }
    fn read(&self, mime: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        use clipmonger_platform::types::Error;
        match mime {
            "text/plain" => Ok(b"hunter2".to_vec()),
            "image/png" if self.excluded => Err(Error::CaptureExcluded),
            _ => Err(Error::Unavailable("not offered".into())),
        }
    }
    fn write(
        &self,
        _: &clipmonger_platform::types::PayloadMap,
    ) -> clipmonger_platform::types::Result<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

fn copy_event(sequence: u32) -> clipmonger_platform::types::CaptureEvent {
    clipmonger_platform::types::CaptureEvent {
        ignored_app: false,
        source_apps: Vec::new(),
        native_sequence: Some(sequence),
        initial: false,
        selection_indicator: None,
        offers: vec![clipmonger_platform::types::FormatOffer {
            mime: "text/plain".into(),
            bytes_hint: None,
        }],
        origin: clipmonger_platform::types::CaptureOrigin::Clipboard,
        sensitive: false,
    }
}

fn emptied(state: &DaemonState) -> bool {
    state.status_reply()["clear_refused"] == true
        && state.handle("clipboard.clear_refused", &json!({})).unwrap()["clipboard"] == "emptied"
}

/// What a clipboard manager does on X11 when the program of a sensitive copy
/// quits: it offers the text again, without the password hint.
#[test]
fn a_sensitive_text_offered_again_can_still_be_cleared() {
    let (_dir, state) = fresh_state("note-reoffer");
    state.set_live_clipboard("x11", Arc::new(Holds("2")));
    let mut secret = copy_event(1);
    secret.sensitive = true;
    let board = Cells { excluded: false };
    assert!(!state.capture_event("x11", &secret, &board, |_| {}).unwrap());
    assert!(!state
        .capture_event("x11", &copy_event(2), &board, |_| {})
        .unwrap());
    assert!(emptied(&state));
}

#[test]
fn a_copy_refused_at_its_office_picture_can_be_cleared() {
    let (_dir, state) = fresh_state("note-office-private");
    state.set_live_clipboard("windows", Arc::new(Holds("7")));
    apply_config_key(
        &mut state.config.lock().unwrap(),
        "monitor.office_picture_split",
        &json!(["excel"]),
    )
    .unwrap();
    let mut copy = copy_event(7);
    copy.source_apps = vec!["excel".into()];
    for mime in ["x-os/Embed Source", "image/png"] {
        copy.offers.push(clipmonger_platform::types::FormatOffer {
            mime: mime.into(),
            bytes_hint: None,
        });
    }
    let board = Cells { excluded: true };
    assert!(!state
        .capture_event("windows", &copy, &board, |_| {})
        .unwrap());
    assert_eq!(state.status_reply()["last_skip"]["reason"], "private");
    assert!(emptied(&state));
}
