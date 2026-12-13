use super::*;
use crate::office_split_tests::{rows, PNG};

fn text(mime: &str, value: &str) -> (String, Vec<u8>) {
    (mime.into(), value.as_bytes().to_vec())
}

fn rich() -> Vec<(String, Vec<u8>)> {
    vec![
        text("text/plain", "office selection"),
        text("text/html", "<b>office selection</b>"),
        text("text/rtf", "{\\rtf1 office selection}"),
    ]
}

fn seed(state: &DaemonState, payloads: &[(String, Vec<u8>)], at: i64) -> uuid::Uuid {
    let guard = state.store_read().unwrap();
    let (decision, _) = store_payloads(guard.as_ref().unwrap(), "gnome", false, payloads, at);
    let StoreDecision::Stored(id) = decision else {
        panic!("expected a new seed row: {decision:?}");
    };
    id
}

#[test]
fn owner_exit_libreoffice_plain_fallback_leaves_history_and_skip_unchanged() {
    let (_dir, state) = tests::fresh_state("owner-exit-libreoffice");
    seed(&state, &rich(), 123);
    let before = rows(&state);
    state.note_skip("app");
    let skip = *state.last_skip.lock().unwrap();
    assert!(!state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "office selection")]
    ));
    assert_eq!(rows(&state), before);
    assert_eq!(*state.last_skip.lock().unwrap(), skip);
}

#[test]
fn owner_exit_different_text_is_a_new_copy() {
    let (_dir, state) = tests::fresh_state("owner-exit-different");
    let old = seed(&state, &rich(), 123);
    assert!(state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "new selection")]
    ));
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_ne!(clips[0].id, old);
    assert_eq!(clips[0].search_text, "new selection");
}

#[test]
fn owner_exit_older_subset_keeps_existing_new_row_behavior() {
    let (_dir, state) = tests::fresh_state("owner-exit-older");
    let old = seed(&state, &rich(), 123);
    let newest = seed(&state, &[text("text/plain", "later copy")], 124);
    assert!(state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "office selection")]
    ));
    let clips = rows(&state);
    assert_eq!(clips.len(), 3);
    assert_ne!(clips[0].id, old);
    assert_ne!(clips[0].id, newest);
    assert_eq!(clips[1].id, newest);
}

#[test]
fn owner_exit_explicit_add_keeps_existing_insert_and_dedupe_behavior() {
    let (_dir, state) = tests::fresh_state("owner-exit-add");
    let rich_id = seed(&state, &rich(), 123);
    let add = || {
        let upload = new_id();
        let mime = "text/plain;charset=utf-8";
        let bytes = b"office selection";
        state.handle("blob.put", &serde_json::json!({"clip":upload,"mime":mime,"seq":0,"eof":true,"data_b64":encode_thumbnail_png(bytes)})).unwrap();
        state
            .handle(
                "history.add",
                &serde_json::json!({"upload":upload,"mime":mime,"bytes":bytes.len()}),
            )
            .unwrap()
    };
    let first = add();
    let second = add();
    assert_eq!(first["id"], second["id"]);
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_ne!(clips[0].id, rich_id);
    assert_eq!(clips[0].origin, "clipmonger-cli");
}

#[test]
fn owner_exit_image_subset_leaves_mixed_clip_unchanged() {
    let (_dir, state) = tests::fresh_state("owner-exit-image");
    let image = ("image/png".into(), PNG.to_vec());
    seed(
        &state,
        &[text("text/plain", "picture caption"), image.clone()],
        123,
    );
    let before = rows(&state);
    assert!(!state.ingest_capture("gnome", false, &[image]));
    assert_eq!(rows(&state), before);
}

#[test]
fn owner_exit_plain_aliases_match_bytes_without_decoding() {
    for mime in [
        "text/plain",
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "STRING",
        "TEXT",
    ] {
        let (_dir, state) = tests::fresh_state(&format!("owner-exit-alias-{mime}"));
        seed(&state, &rich(), 123);
        let before = rows(&state);
        assert!(!state.ingest_capture("gnome", false, &[text(mime, "office selection")]));
        assert_eq!(rows(&state), before);
    }
}

#[test]
fn owner_exit_every_payload_must_match() {
    let (_dir, state) = tests::fresh_state("owner-exit-all-payloads");
    seed(&state, &rich(), 123);
    assert!(state.ingest_capture(
        "gnome",
        false,
        &[
            text("text/plain;charset=utf-8", "office selection"),
            text("text/html", "<i>office selection</i>"),
        ]
    ));
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn owner_exit_removed_newest_does_not_hide_a_new_copy() {
    let (_dir, state) = tests::fresh_state("owner-exit-removed");
    seed(&state, &[text("text/plain", "older selection")], 122);
    let id = seed(&state, &rich(), 123);
    state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .soft_delete(id)
        .unwrap();
    assert!(state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "office selection")]
    ));
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn owner_exit_duplicate_is_checked_before_office_companion_write() {
    let (_dir, state) = tests::fresh_state("owner-exit-companion");
    office_split_tests::configure(&state, &["soffice"]);
    seed(&state, &rich(), 123);
    let before = rows(&state);
    let outcome = state
        .ingest_capture_with(
            "gnome",
            false,
            &[text("text/plain", "office selection")],
            true,
            CaptureExtras {
                source_app: Some("soffice"),
                picture: OfficePicture {
                    payloads: vec![("image/png".into(), PNG.to_vec())],
                },
                ..CaptureExtras::default()
            },
        )
        .unwrap();
    assert!(matches!(outcome, IngestOutcome::Skipped(_)));
    assert_eq!(rows(&state), before);
}
