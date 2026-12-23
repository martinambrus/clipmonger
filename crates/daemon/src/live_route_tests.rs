//! The clipboard step on routes that name a content by a token, against a
//! clipboard held in memory.
use super::tests::fresh_state;
use super::*;
use clipmonger_platform::live::{LiveClipboard, LiveSelection, Replaced, Replacement};
use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{
    Affinity, CaptureEvent, CaptureOrigin, Error, FormatOffer, PayloadMap,
};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// What the clipboard holds. Reading it through the live route fails, so
/// only a token can name it.
#[derive(Default)]
struct Board {
    token: String,
    emptied: usize,
}

struct Fake(Arc<Mutex<Board>>);

struct Held {
    board: Arc<Mutex<Board>>,
    token: String,
    event: CaptureEvent,
}

impl LiveClipboard for Fake {
    fn open(
        &self,
        _: Instant,
    ) -> clipmonger_platform::types::Result<Option<Box<dyn LiveSelection + '_>>> {
        Ok(Some(Box::new(Held {
            board: Arc::clone(&self.0),
            token: String::new(),
            event: event(None),
        })))
    }
}

impl LiveSelection for Held {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }
    fn read(&mut self, _: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        Err(Error::Unavailable("not readable".into()))
    }
    fn recall(&mut self, token: &str) -> bool {
        self.token = token.to_string();
        true
    }
    fn replace_if_unchanged(self: Box<Self>, _: Replacement<'_>) -> Replaced {
        let mut board = self.board.lock().unwrap();
        if board.token != self.token {
            return Replaced::Changed;
        }
        board.emptied += 1;
        Replaced::Done
    }
}

struct Text;

impl ClipboardTransfer for Text {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(vec!["text/plain".into()])
    }
    fn read(&self, _: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        Ok(b"copied".to_vec())
    }
    fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

fn event(sequence: Option<u32>) -> CaptureEvent {
    CaptureEvent {
        ignored_app: false,
        source_apps: Vec::new(),
        native_sequence: sequence,
        initial: false,
        selection_indicator: None,
        offers: vec![FormatOffer {
            mime: "text/plain".into(),
            bytes_hint: None,
        }],
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
    }
}

fn board(state: &DaemonState, origin: &'static str, token: &str) -> Arc<Mutex<Board>> {
    let board = Arc::new(Mutex::new(Board {
        token: token.to_string(),
        emptied: 0,
    }));
    state.set_live_clipboard(origin, Arc::new(Fake(Arc::clone(&board))));
    board
}

fn newest(state: &DaemonState) -> String {
    let listed = state.handle("history.list", &json!({})).unwrap();
    listed["clips"][0]["id"].as_str().unwrap().to_string()
}

#[test]
fn a_copy_is_recognised_by_its_sequence_number() {
    for origin in ["windows", "macos"] {
        let (_dir, state) = fresh_state("live-sequence");
        let board = board(&state, origin, "7");
        assert!(state
            .capture_event(origin, &event(Some(7)), &Text, |_| {})
            .unwrap());
        let reply = state
            .handle("history.delete", &json!({"clip": newest(&state)}))
            .unwrap();
        assert_eq!(reply["clipboard"], "emptied", "{origin}");
        assert_eq!(board.lock().unwrap().emptied, 1, "{origin}");
    }
}

/// Pins the behaviour the Windows monitor relies on after an emptied
/// clipboard: its event without formats is neither a clip nor a skip.
#[test]
fn an_event_without_formats_is_not_a_copy_or_a_skip() {
    let (_dir, state) = fresh_state("live-empty-event");
    let mut empty = event(Some(8));
    empty.offers.clear();
    assert!(!state
        .capture_event("windows", &empty, &Text, |_| {})
        .unwrap());
    assert!(state.status_reply()["last_skip"].is_null());
    let listed = state.handle("history.list", &json!({})).unwrap();
    assert_eq!(listed["clips"], json!([]));
}
