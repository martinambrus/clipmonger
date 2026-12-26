use super::*;
use crate::office_split_tests::{configure, report, rows, runtime_log_child, PNG};
use crate::*;

#[test]
fn office_split_rolls_back_picture_if_text_insert_fails() {
    let (dir, state) = tests::fresh_state("office-split-store-failure");
    configure(&state, &["powerpnt"]);
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_text BEFORE INSERT ON clips WHEN NEW.search_text = 'slide' BEGIN SELECT RAISE(ABORT, 'injected text failure'); END;").unwrap();
    assert!(state
        .handle_capture(&report(Some("powerpnt"), b"slide"))
        .is_err());
    assert_eq!(rows(&state), Vec::new());
    db.execute_batch("DROP TRIGGER fail_text;").unwrap();
    state
        .handle_capture(&report(Some("powerpnt"), b"other"))
        .unwrap();
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn office_split_rollback_preserves_existing_dedupe_picture_and_history() {
    let (dir, state) = tests::fresh_state("office-split-dedupe-rollback");
    configure(&state, &["powerpnt"]);
    {
        let store = state.store.read().unwrap();
        let store = store.as_ref().unwrap();
        let payloads = [("image/png".into(), PNG.to_vec())];
        let (result, _) = store_payloads(store, "gnome", false, &payloads, 123);
        let StoreDecision::Stored(id) = result else {
            panic!("picture was not stored");
        };
        let (mut clip, _) = store.get_clip(id).unwrap().unwrap();
        store.soft_delete(id).unwrap();
        clip.id = uuid::Uuid::nil();
        store.insert_clip(&clip, &payloads).unwrap();
    }
    let before = rows(&state);
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_text BEFORE INSERT ON clips WHEN NEW.search_text = 'slide' BEGIN SELECT RAISE(ABORT, 'injected text failure'); END;").unwrap();
    assert!(state
        .handle_capture(&report(Some("powerpnt"), b"slide"))
        .is_err());
    assert_eq!(rows(&state), before);
}

#[test]
fn office_split_rollback_error_preserves_original_text_store_error() {
    if !runtime_log_child(concat!(
        module_path!(),
        "::office_split_rollback_error_preserves_original_text_store_error"
    )) {
        return;
    }
    let (dir, state) = tests::fresh_state("office-split-rollback-failure");
    clipmonger_core::runtime_log::init_global(&dir, clipmonger_core::runtime_log::Role::Daemon)
        .unwrap();
    configure(&state, &["powerpnt"]);
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_text BEFORE INSERT ON clips WHEN NEW.search_text = 'slide' BEGIN SELECT RAISE(ABORT, 'injected text failure'); END;
        CREATE TRIGGER fail_rollback BEFORE DELETE ON clips BEGIN SELECT RAISE(ABORT, 'injected rollback failure'); END;").unwrap();
    let error = state
        .handle_capture(&report(Some("powerpnt"), b"slide"))
        .unwrap_err();
    assert!(
        !error.message.contains("injected rollback failure"),
        "{error:?}"
    );
    assert!(
        error.message.contains("clip_build") || error.message.contains("store"),
        "{error:?}"
    );
    assert_eq!(error.code, "backend");
    assert_eq!(error.message, "capture store failed");
    let log = std::fs::read_to_string(dir.join("logs/daemon.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("capture.office_picture_rollback_failed"))
            .count(),
        1,
        "{log}"
    );
    assert!(!log.contains("injected"), "{log}");
}

#[test]
fn office_split_rollback_without_checkpoint_preserves_dedupe_hit() {
    let (_dir, state) = crate::tests::fresh_state("office-split-checkpoint-race");
    let guard = state.store.read().unwrap();
    let store = guard.as_ref().unwrap();
    let payloads = [("image/png".into(), b"\x89PNG\r\n\x1a\nrendering".to_vec())];
    let first =
        DaemonState::try_store_office_picture(store, "x11", &payloads, None, crate::recency_ms())
            .unwrap();
    let mut moved =
        DaemonState::try_store_office_picture(store, "x11", &payloads, None, crate::recency_ms())
            .unwrap();
    assert_eq!(first.id, moved.id);
    // Model another writer inserting after the checkpoint but before our insert.
    moved.previous = None;
    DaemonState::rollback_office_picture(store, &moved).unwrap();
    assert!(store.get_clip(first.id).unwrap().is_some());
}
