//! A writer waits for another connection's write instead of failing at once.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use clipmonger_core::model::{Clip, Rev};
use clipmonger_core::policy::Limits;
use clipmonger_core::store::Store;
use clipmonger_core::CoreError;
use rusqlite::Connection;
use uuid::Uuid;

/// Removed when dropped; declare it before the store, so that it drops last.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn clip() -> Clip {
    let id = Uuid::now_v7();
    Clip {
        id,
        created_ms: 1,
        source_app: None,
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: "x".to_string(),
        search_text: "x".to_string(),
        formats: Vec::new(),
        bytes_total: 1,
        content_hash: id.to_string(),
        rev: Rev {
            wall_ms: 1,
            dev: "dev-test".to_string(),
            ctr: 0,
        },
        last_used_ms: 1,
        origin_dev: "dev-test".to_string(),
        origin: "x11".to_string(),
    }
}

/// Run `write` while a second connection holds the write lock for a while.
fn contended<T>(profile: &Path, write: impl FnOnce() -> Result<T, CoreError>) -> Option<String> {
    let (held, wait) = mpsc::channel();
    let db = profile.join("clipstore.sqlite3");
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let other = Connection::open(db).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            held.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        wait.recv().unwrap();
        write().err().map(|error| error.to_string())
    })
}

#[test]
fn every_writer_waits_for_another_connections_write() {
    let profile = Scratch(std::env::temp_dir().join(format!("cm-contend-{}", Uuid::now_v7())));
    let store = Store::open(&profile.0).unwrap();
    let p = &profile.0;
    let limits = Limits {
        max_items: 1,
        max_images: 0,
        max_store_bytes: u64::MAX,
        max_age_days: 0,
    };
    let text = |body: &str| vec![("text/plain".to_string(), body.as_bytes().to_vec())];
    let first = clip();
    store.insert_clip(&first, &text("first")).unwrap();
    let mut failed = Vec::new();
    let mut note = |name: &'static str, error: Option<String>| {
        if let Some(error) = error {
            failed.push((name, error));
        }
    };

    let second = clip();
    note(
        "insert_clip",
        contended(p, || store.insert_clip(&second, &text("second"))),
    );
    note(
        "set_pinned",
        contended(p, || store.set_pinned(first.id, true)),
    );
    let permanent = store
        .create_permanent("group", "kept", None, "body")
        .unwrap();
    note(
        "create_permanent",
        contended(p, || {
            // A hotkey makes it look for a duplicate before it writes.
            store.create_permanent("group", "other", Some("Ctrl+Alt+K"), "body")
        }),
    );
    note(
        "update_permanent",
        contended(p, || store.update_permanent(&permanent)),
    );
    note(
        "delete_perm_group",
        contended(p, || store.delete_perm_group("group")),
    );
    note(
        "rollback_capture",
        contended(p, || store.rollback_capture(second.id, None, true)),
    );
    // Each of these needs something to delete, or it never writes.
    let fill = |body: &str| {
        for n in 0..3 {
            store
                .insert_clip(&clip(), &text(&format!("{body} {n}")))
                .unwrap();
        }
    };
    fill("trial");
    note(
        "retention_would_remove",
        contended(p, || store.retention_would_remove(&limits)),
    );
    note(
        "enforce_retention",
        contended(p, || store.enforce_retention(&limits)),
    );
    let gone = clip();
    store.insert_clip(&gone, &text("gone")).unwrap();
    store.soft_delete(gone.id).unwrap();
    note("purge_removed", contended(p, || store.purge_removed()));
    fill("clear");
    note("clear_history", contended(p, || store.clear_history()));
    assert_eq!(failed, Vec::<(&str, String)>::new());
}
