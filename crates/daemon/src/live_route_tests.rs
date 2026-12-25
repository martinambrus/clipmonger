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
    /// Text a password manager marked, readable without a token.
    hinted: Option<&'static str>,
    /// The text is offered again without the mark.
    unmarked: bool,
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
        let mut held = event(None);
        let board = self.0.lock().unwrap();
        held.sensitive = board.hinted.is_some() && !board.unmarked;
        drop(board);
        Ok(Some(Box::new(Held {
            board: Arc::clone(&self.0),
            token: String::new(),
            event: held,
        })))
    }
}

impl LiveSelection for Held {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }
    fn read(&mut self, _: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        self.board
            .lock()
            .unwrap()
            .hinted
            .map(|text| text.as_bytes().to_vec())
            .ok_or_else(|| Error::Unavailable("not readable".into()))
    }
    fn recall(&mut self, token: &str) -> bool {
        self.token = token.to_string();
        true
    }
    fn replace_if_unchanged(self: Box<Self>, _: Replacement<'_>) -> Replaced {
        let mut board = self.board.lock().unwrap();
        if board.hinted.is_none() && board.token != self.token {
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
        hinted: None,
        unmarked: false,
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

/// A copy refused as private.
fn private_copy(state: &DaemonState, origin: &str, sequence: Option<u32>, ignored_app: bool) {
    let mut copy = event(sequence);
    copy.sensitive = true;
    copy.ignored_app = ignored_app;
    assert!(!state.capture_event(origin, &copy, &Text, |_| {}).unwrap());
}

fn offered(state: &DaemonState) -> bool {
    state.status_reply()["clear_refused"] == true
}

fn clear_refused(state: &DaemonState) -> String {
    let reply = state.handle("clipboard.clear_refused", &json!({})).unwrap();
    reply["clipboard"].as_str().unwrap().to_string()
}

#[test]
fn a_refused_copy_can_be_cleared_once() {
    for (origin, ignored_app) in [("windows", false), ("macos", true)] {
        let (_dir, state) = fresh_state("refused-clear");
        let board = board(&state, origin, "9");
        assert!(!offered(&state));
        private_copy(&state, origin, Some(9), ignored_app);
        assert!(offered(&state), "{origin}");
        assert_eq!(clear_refused(&state), "emptied", "{origin}");
        assert_eq!(board.lock().unwrap().emptied, 1);
        assert!(!offered(&state));
    }
}

#[test]
fn a_newer_copy_withdraws_the_offer() {
    let (_dir, state) = fresh_state("refused-newer");
    let board = board(&state, "windows", "9");
    private_copy(&state, "windows", Some(9), false);
    assert!(state
        .capture_event("windows", &event(Some(10)), &Text, |_| {})
        .unwrap());
    assert!(!offered(&state));
    assert_eq!(clear_refused(&state), "changed");
    assert_eq!(board.lock().unwrap().emptied, 0);
}

#[test]
fn a_clipboard_that_moved_on_is_left_alone() {
    let (_dir, state) = fresh_state("refused-moved");
    let board = board(&state, "windows", "12");
    private_copy(&state, "windows", Some(9), false);
    assert_eq!(clear_refused(&state), "changed");
    assert_eq!(board.lock().unwrap().emptied, 0);
    assert!(!offered(&state));
}

#[test]
fn without_a_token_only_the_marked_refused_text_is_cleared() {
    for (held, expected) in [(Some("copied"), "emptied"), (Some("other"), "changed")] {
        let (_dir, state) = fresh_state("refused-hint");
        let board = board(&state, "wayland", "");
        board.lock().unwrap().hinted = held;
        private_copy(&state, "wayland", None, false);
        assert!(offered(&state));
        assert_eq!(clear_refused(&state), expected, "{held:?}");
    }
    // A denylisted program's copy carries no hint to check.
    let (_dir, state) = fresh_state("refused-hintless");
    let _board = board(&state, "wayland", "");
    private_copy(&state, "wayland", None, true);
    assert!(!offered(&state));
}

/// A clipboard holding a picture, with no text to read.
struct Picture;

impl ClipboardTransfer for Picture {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(vec!["image/png".into()])
    }
    fn read(&self, _: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        Err(Error::Unavailable("no text".into()))
    }
    fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

// Pins today's behaviour: the earlier refused text is not on the clipboard.
#[test]
fn a_refused_picture_offers_nothing_to_clear_without_a_token() {
    let (_dir, state) = fresh_state("refused-picture-offer");
    let _board = board(&state, "wayland", "");
    private_copy(&state, "wayland", None, false);
    state.set_refused(None);
    let mut picture = event(None);
    picture.sensitive = true;
    picture.offers[0].mime = "image/png".into();
    assert!(!state
        .capture_event("wayland", &picture, &Picture, |_| {})
        .unwrap());
    assert!(!offered(&state));
}

/// The password manager quits and the desktop's keeper offers its copy again,
/// now without the mark.
#[test]
fn a_secret_offered_again_without_its_mark_can_still_be_cleared() {
    for (held, expected) in [("copied", "emptied"), ("other", "changed")] {
        let (_dir, state) = fresh_state("refused-again");
        let board = board(&state, "wayland", "");
        board.lock().unwrap().hinted = Some(held);
        private_copy(&state, "wayland", None, false);
        board.lock().unwrap().unmarked = true;
        assert!(!state
            .capture_event("wayland", &event(None), &Text, |_| {})
            .unwrap());
        assert_eq!(clear_refused(&state), expected, "{held}");
    }
}

/// Deleted and then copied again within the merge window: the user wants it back.
#[cfg(linux_wayland)]
#[test]
fn a_clip_copied_again_right_after_its_removal_is_stored() {
    for removal in ["delete", "several", "clear", "edit"] {
        let (_dir, state) = fresh_state(&format!("recopy-{removal}"));
        let copy = [("text/plain".to_string(), b"again".to_vec())];
        assert!(state.ingest_capture("gnome", false, &copy));
        let (method, params) = match removal {
            "delete" => ("history.delete", json!({"clip": newest(&state)})),
            "several" => ("history.delete", json!({"clips": [newest(&state)]})),
            "clear" => ("history.clear", json!({})),
            _ => (
                "history.update",
                json!({"clip": newest(&state), "text": "edited"}),
            ),
        };
        state.handle(method, &params).unwrap();
        // The other bridge's late report must not bring the clip back.
        assert!(
            !state.ingest_capture("wayland", false, &copy),
            "{removal}: late report"
        );
        assert!(
            state.ingest_capture("gnome", false, &copy),
            "{removal}: copied again"
        );
    }
}

/// The Wayland paste puts the earlier mouse selection back after its dwell.
#[cfg(linux_wayland)]
#[test]
fn a_primary_restore_does_not_bring_a_removed_clip_back() {
    let (_dir, state) = fresh_state("primary-restore");
    let mut config = clipmonger_core::Config::default();
    config.popup.restore_clipboard = true;
    state.set_config(config);
    assert!(state.ingest_capture("gnome", false, &[("text/plain".into(), b"secret".to_vec())]));
    let payloads = |text: &str| vec![("text/plain;charset=utf-8".to_string(), text.into())];
    let mut written = false;
    let mut writes = Vec::new();
    let mut write = |text: &'static str| {
        state
            .primary_paste_write(&mut written, &payloads(text), || {
                writes.push(text);
                Ok::<(), ()>(())
            })
            .unwrap();
    };
    write("pasted");
    state
        .handle("history.delete", &json!({"clip": newest(&state)}))
        .unwrap();
    write("secret");
    assert_eq!(writes, ["pasted"]);
}

/// Windows cuts copies below `monitor.min_len`; our own short write is not
/// one, or "paste as plain text" would be refused after it.
#[cfg(any(linux_x11, linux_wayland, macos_backend))]
#[test]
fn our_own_short_write_is_not_noted_as_a_short_copy() {
    let (_dir, state) = fresh_state("own-short-write");
    state.config.lock().unwrap().monitor.min_len = 20;
    let written = [("text/plain".to_string(), b"copied".to_vec())];
    state
        .self_write_with(&written, None, "windows", || Ok::<_, ()>(()))
        .unwrap();
    assert!(!state
        .capture_event("windows", &event(Some(3)), &Text, |_| {})
        .unwrap());
    assert!(state.status_reply()["last_skip"].is_null());
    // The same text copied again is a short copy.
    assert!(!state
        .capture_event("windows", &event(Some(4)), &Text, |_| {})
        .unwrap());
    assert_eq!(state.status_reply()["last_skip"]["reason"], "short");
}
