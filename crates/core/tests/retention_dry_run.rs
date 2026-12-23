//! `Store::retention_would_remove` counts what retention then deletes, and
//! deletes nothing itself.

use std::path::PathBuf;

use clipmonger_core::model::{Clip, Rev};
use clipmonger_core::policy::Limits;
use clipmonger_core::store::Store;
use uuid::Uuid;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const UNLIMITED: Limits = Limits {
    max_items: u64::MAX,
    max_images: 0,
    max_store_bytes: u64::MAX,
    max_age_days: 0,
};

fn add(store: &Store, at: i64, mime: &str, bytes: &[u8], pinned: bool) {
    let id = Uuid::now_v7();
    let payloads = vec![(mime.to_string(), bytes.to_vec())];
    let clip = Clip {
        id,
        created_ms: at,
        source_app: None,
        source_os: "linux".into(),
        pinned,
        removed: false,
        preview: "p".into(),
        search_text: "s".into(),
        formats: vec![mime.to_string()],
        bytes_total: bytes.len() as u64,
        content_hash: format!("hash-{}", id.as_simple()),
        rev: Rev {
            wall_ms: at,
            dev: "d".into(),
            ctr: 0,
        },
        last_used_ms: at,
        origin_dev: "d".into(),
        origin: "test".into(),
    };
    store.insert_clip(&clip, &payloads).unwrap();
}

#[test]
fn the_dry_run_counts_what_retention_removes_and_keeps_everything() {
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let day = 86_400_000;
    for (tag, limits, expected) in [
        ("none", UNLIMITED, 0),
        (
            "items",
            Limits {
                max_items: 2,
                ..UNLIMITED
            },
            4,
        ),
        (
            "images",
            Limits {
                max_items: 3,
                max_images: 1,
                ..UNLIMITED
            },
            2,
        ),
        (
            "age",
            Limits {
                max_age_days: 5,
                ..UNLIMITED
            },
            2,
        ),
        (
            "bytes",
            Limits {
                max_store_bytes: 25,
                ..UNLIMITED
            },
            5,
        ),
    ] {
        let dir =
            TestDir(std::env::temp_dir().join(format!("cm-dry-run-{tag}-{}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        let store = Store::open(&dir.0).unwrap();
        add(&store, now - 20 * day, "text/plain", b"old pinned", true);
        add(&store, now - 10 * day, "text/plain", b"old text 1", false);
        add(&store, now - 9 * day, "text/plain", b"old text 2", false);
        for n in 0..2 {
            add(
                &store,
                now - 4000 + n,
                "text/plain",
                format!("new text {n}").as_bytes(),
                false,
            );
        }
        for n in 0..2 {
            add(
                &store,
                now - 2000 + n,
                "image/png",
                format!("picture {n}").as_bytes(),
                false,
            );
        }
        let count = || store.list_history(100, 0, false).unwrap().len();
        assert_eq!(count(), 7);
        assert_eq!(
            store.retention_would_remove(&limits).unwrap(),
            expected,
            "{tag}"
        );
        assert_eq!(count(), 7, "{tag}: the trial run deleted clips");
        assert_eq!(store.enforce_retention(&limits).unwrap(), expected, "{tag}");
        assert_eq!(count() as u64, 7 - expected, "{tag}");
    }
}
