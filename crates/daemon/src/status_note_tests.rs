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
