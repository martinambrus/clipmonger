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
fn owner_exit_libreoffice_plain_fallback_clears_skip_and_stub() {
    let (_dir, state) = tests::fresh_state("owner-exit-libreoffice");
    seed(&state, &rich(), 123);
    let before = rows(&state);
    state.note_skip("app");
    state.remember_stub(StubSeen::new("gnome", &[], None, 123));
    assert!(!state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "office selection")]
    ));
    assert_eq!(rows(&state), before);
    assert!(state.last_skip.lock().unwrap().is_none());
    assert!(state.last_stub.lock().unwrap().is_none());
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
fn owner_exit_same_text_with_office_companion_stores_picture() {
    let (_dir, state) = tests::fresh_state("owner-exit-companion");
    office_split_tests::configure(&state, &["soffice"]);
    seed(&state, &rich(), 123);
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
    assert!(matches!(outcome, IngestOutcome::Stored(_)));
    let clips = rows(&state);
    assert_eq!(clips.len(), 3);
    assert_eq!(clips[0].formats, ["text/plain"]);
    assert_eq!(clips[1].formats, ["image/png"]);
}

#[test]
fn owner_exit_subset_preserves_armed_ignore_next() {
    let (_dir, state) = tests::fresh_state("owner-exit-ignore-next");
    seed(&state, &rich(), 123);
    let before = rows(&state);
    state
        .skip_next_copy
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(!state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "office selection")]
    ));
    assert_eq!(rows(&state), before);
    assert!(state
        .skip_next_copy
        .load(std::sync::atomic::Ordering::SeqCst));
    assert!(state.last_skip.lock().unwrap().is_none());
    assert!(!state.ingest_capture("gnome", false, &[text("text/plain", "next real copy")]));
    assert!(!state
        .skip_next_copy
        .load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(state.last_skip.lock().unwrap().unwrap().0, "skip_next");
}

fn privacy_skips(dir: &std::path::Path) -> i64 {
    rusqlite::Connection::open(dir.join("clipstore.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT CAST(v AS INTEGER) FROM meta WHERE k='privacy_skips'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn owner_exit_pattern_subset_records_skip_and_refuses_plain_paste() {
    let (dir, state) = tests::fresh_state("owner-exit-pattern");
    assert!(state.ingest_capture("gnome", false, &rich()));
    let before = rows(&state);
    state.config.lock().unwrap().privacy.ignore_patterns = vec!["^office selection$".into()];
    state.note_skip("app");
    let outcome = state
        .ingest_capture_id(
            "gnome",
            false,
            &[text("text/plain;charset=utf-8", "office selection")],
            true,
        )
        .unwrap();
    assert!(matches!(outcome, IngestOutcome::Skipped("pattern")));
    assert_eq!(rows(&state), before);
    assert_eq!(state.last_skip.lock().unwrap().unwrap().0, "pattern");
    assert_eq!(
        state.plain_paste_payloads().unwrap_err().code,
        "unavailable"
    );
    assert_eq!(privacy_skips(&dir), 1);
}

#[test]
fn owner_exit_pattern_subset_spends_ignore_next_once_before_pattern_skip() {
    let (dir, state) = tests::fresh_state("owner-exit-pattern-ignore-next");
    assert!(state.ingest_capture("gnome", false, &rich()));
    let before = rows(&state);
    state.config.lock().unwrap().privacy.ignore_patterns = vec!["^office selection$".into()];
    state
        .skip_next_copy
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let incoming = [text("text/plain;charset=utf-8", "office selection")];
    let outcome = state
        .ingest_capture_id("gnome", false, &incoming, true)
        .unwrap();
    assert!(matches!(outcome, IngestOutcome::Skipped("skip_next")));
    assert!(!state
        .skip_next_copy
        .load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(state.last_skip.lock().unwrap().unwrap().0, "skip_next");
    assert_eq!(
        state.plain_paste_payloads().unwrap_err().code,
        "unavailable"
    );
    assert_eq!(privacy_skips(&dir), 0);
    let outcome = state
        .ingest_capture_id("gnome", false, &incoming, true)
        .unwrap();
    assert!(matches!(outcome, IngestOutcome::Skipped("pattern")));
    assert_eq!(state.last_skip.lock().unwrap().unwrap().0, "pattern");
    assert_eq!(privacy_skips(&dir), 1);
    assert!(state.ingest_capture("gnome", false, &[text("text/plain", "next real copy")]));
    assert_eq!(rows(&state).len(), before.len() + 1);
    assert!(state.last_skip.lock().unwrap().is_none());
}

#[test]
fn owner_exit_identical_newest_recopy_refreshes_last_used_and_clears_skip() {
    let (_dir, state) = tests::fresh_state("owner-exit-identical");
    let id = seed(&state, &rich(), 123);
    state.note_skip("app");
    state.remember_stub(StubSeen::new("gnome", &[], None, 123));
    assert!(state.ingest_capture("gnome", false, &rich()));
    let clips = rows(&state);
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].id, id);
    assert!(clips[0].last_used_ms > 123);
    assert!(state.last_skip.lock().unwrap().is_none());
    assert!(state.last_stub.lock().unwrap().is_none());
}

fn corrupt_newest_blob(name: &str) -> (std::path::PathBuf, DaemonState) {
    let (dir, state) = tests::fresh_state(name);
    let mut payloads = rich();
    payloads[1].1 = vec![b'x'; 300_000];
    let id = seed(&state, &payloads, 123);
    // Remove only this temp profile's blobs, leaving its metadata readable.
    std::fs::remove_dir_all(dir.join("blobs")).unwrap();
    std::fs::create_dir_all(dir.join("blobs")).unwrap();
    assert!(state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .get_clip(id)
        .is_err());
    (dir, state)
}

#[test]
fn owner_exit_unreadable_newest_does_not_lose_the_copy() {
    let (_dir, state) = corrupt_newest_blob("owner-exit-corrupt-capture");
    assert!(state
        .ingest_capture_checked("gnome", false, &[text("text/plain", "office selection")])
        .unwrap());
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].formats, ["text/plain"]);
}

#[test]
fn owner_exit_format_prefilter_does_not_load_unrelated_payloads() {
    let (_dir, state) = corrupt_newest_blob("owner-exit-corrupt-prefilter");
    let incoming = vec![("image/png".into(), PNG.to_vec())];
    let guard = state.store_read().unwrap();
    let mut superset = rich();
    superset.extend(incoming.clone());
    for payloads in [&incoming, &rich(), &superset] {
        assert!(!newest_capture_contains(guard.as_ref().unwrap(), payloads).unwrap());
    }
    drop(guard);
    assert!(state
        .ingest_capture_checked("gnome", false, &incoming)
        .unwrap());
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn owner_exit_older_exact_clip_still_moves_to_top() {
    let (_dir, state) = tests::fresh_state("owner-exit-older-exact");
    let old = seed(&state, &rich(), 123);
    let other = seed(&state, &[text("text/plain", "later copy")], 124);
    assert!(state.ingest_capture("gnome", false, &rich()));
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].id, old);
    assert!(clips[0].last_used_ms > 124);
    assert_eq!(clips[1].id, other);
}

#[test]
fn owner_exit_bumped_clip_is_the_newest_compared() {
    let (_dir, state) = tests::fresh_state("owner-exit-bumped");
    let old = seed(&state, &rich(), 123);
    seed(&state, &[text("text/plain", "later copy")], 124);
    state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .bump_clip(old, 125)
        .unwrap();
    let before = rows(&state);
    assert!(!state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "office selection")]
    ));
    assert_eq!(rows(&state), before);
}

#[test]
fn owner_exit_text_alias_differing_bytes_are_stored() {
    let (_dir, state) = tests::fresh_state("owner-exit-alias-bytes");
    let mut payloads = rich();
    payloads[0] = text("text/plain", "caf\u{e9}");
    seed(&state, &payloads, 123);
    assert!(state.ingest_capture("gnome", false, &[("STRING".into(), b"caf\xe9".to_vec())]));
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn owner_exit_gnome_report_plain_fallback_clears_skip() {
    let (_dir, state) = tests::fresh_state("owner-exit-gnome-report");
    let report = |payloads: Vec<(String, Vec<u8>)>| {
        let offers: Vec<_> = payloads
            .iter()
            .map(|(mime, _)| serde_json::json!({"mime": mime}))
            .collect();
        let encoded: serde_json::Map<String, Value> = payloads
            .into_iter()
            .map(|(mime, bytes)| (mime, Value::String(encode_thumbnail_png(&bytes))))
            .collect();
        serde_json::json!({"event": {"origin":"clipboard", "source_app":"soffice.desktop", "offers":offers, "sensitive":false, "initial":false}, "payloads":encoded})
    };
    assert_eq!(
        state.handle_capture(&report(rich())).unwrap()["accepted"],
        true
    );
    let before = rows(&state);
    state.note_skip("app");
    assert_eq!(
        state
            .handle_capture(&report(vec![text(
                "text/plain;charset=utf-8",
                "office selection\0"
            )]))
            .unwrap()["accepted"],
        false
    );
    assert_eq!(rows(&state), before);
    assert!(state.last_skip.lock().unwrap().is_none());
}

#[test]
fn owner_exit_fresh_state_names_are_single_path_components() {
    let (dir, _state) = tests::fresh_state("owner-exit-text/plain;charset=utf-8");
    assert_eq!(dir.parent().unwrap(), std::env::temp_dir());
    assert!(!dir.file_name().unwrap().to_string_lossy().contains(';'));
}

#[test]
fn owner_exit_read_errors_log_once_without_clip_data() {
    if !office_split_tests::runtime_log_child(concat!(
        module_path!(),
        "::owner_exit_read_errors_log_once_without_clip_data"
    )) {
        return;
    }
    let (dir, state) = corrupt_newest_blob("owner-exit-corrupt-log");
    clipmonger_core::runtime_log::init_global(&dir, clipmonger_core::runtime_log::Role::Daemon)
        .unwrap();
    // Ignore next keeps the damaged row newest across two failed comparisons.
    for _ in 0..2 {
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!state
            .ingest_capture_checked("gnome", false, &[text("text/plain", "office selection")])
            .unwrap());
    }
    assert!(state
        .ingest_capture_checked("gnome", false, &[text("text/plain", "office selection")])
        .unwrap());
    let log = std::fs::read_to_string(dir.join("logs/daemon.log")).unwrap();
    let events: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["event"] == "capture.newest_compare_failed")
        .collect();
    assert_eq!(events.len(), 1, "{log}");
    assert_eq!(
        events[0].as_object().unwrap().len(),
        3,
        "only timestamp, severity and event"
    );
    assert!(!log.contains("office selection"), "{log}");
    assert!(!log.contains("text/plain"), "{log}");
    assert!(!log.contains(&dir.to_string_lossy().to_string()), "{log}");
}

#[test]
fn owner_exit_deferred_office_picture_is_kept_with_equal_text() {
    let (_dir, state) = tests::fresh_state("owner-exit-deferred-picture");
    office_split_tests::configure(&state, &["soffice"]);
    seed(&state, &rich(), 123);
    let outcome = state
        .ingest_capture_with(
            "x11",
            false,
            &[text("text/plain", "office selection")],
            true,
            CaptureExtras {
                source_app: Some("soffice"),
                deferred: Some(Box::new(|| {
                    Ok(OfficePicture {
                        payloads: vec![("image/png".into(), PNG.to_vec())],
                    })
                })),
                ..CaptureExtras::default()
            },
        )
        .unwrap();
    assert!(matches!(outcome, IngestOutcome::Stored(_)));
    let clips = rows(&state);
    assert_eq!(clips.len(), 3);
    assert_eq!(clips[0].formats, ["text/plain"]);
    assert_eq!(clips[1].formats, ["image/png"]);
}

#[test]
fn owner_exit_initial_subset_clears_skip_without_consuming_ignore_next() {
    let (_dir, state) = tests::fresh_state("owner-exit-initial-subset");
    seed(&state, &rich(), 123);
    let before = rows(&state);
    state.note_skip("app");
    state
        .skip_next_copy
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let outcome = state
        .ingest_capture_with(
            "gnome",
            false,
            &[text("text/plain;charset=utf-8", "office selection")],
            true,
            CaptureExtras {
                initial: true,
                ..CaptureExtras::default()
            },
        )
        .unwrap();
    assert!(matches!(
        outcome,
        IngestOutcome::Skipped("duplicate monitor observation")
    ));
    assert_eq!(rows(&state), before);
    assert!(state.last_skip.lock().unwrap().is_none());
    assert!(state
        .skip_next_copy
        .load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn owner_exit_initial_exact_match_keeps_startup_matching() {
    let (_dir, state) = tests::fresh_state("owner-exit-initial-exact");
    seed(&state, &rich(), 123);
    seed(&state, &[text("text/plain", "later copy")], 124);
    let before = rows(&state);
    state.note_skip("app");
    let skip = *state.last_skip.lock().unwrap();
    let outcome = state
        .ingest_capture_with(
            "gnome",
            false,
            &rich(),
            true,
            CaptureExtras {
                initial: true,
                ..CaptureExtras::default()
            },
        )
        .unwrap();
    assert!(matches!(
        outcome,
        IngestOutcome::Skipped("initial observation")
    ));
    assert_eq!(rows(&state), before);
    assert_eq!(*state.last_skip.lock().unwrap(), skip);
}

#[test]
fn owner_exit_pinned_older_clip_does_not_override_newest() {
    let (dir, state) = tests::fresh_state("owner-exit-pinned");
    let old = seed(&state, &rich(), 123);
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute("UPDATE clips SET pinned=1 WHERE id=?1", [old.to_string()])
        .unwrap();
    let newer = seed(&state, &[text("text/plain", "later copy")], 124);
    assert!(rows(&state)[1].pinned);
    assert!(state.ingest_capture(
        "gnome",
        false,
        &[text("text/plain;charset=utf-8", "office selection")]
    ));
    let clips = rows(&state);
    assert_eq!(clips.len(), 3);
    assert_eq!(clips[1].id, newer);
    assert_eq!(clips[2].id, old);
}
