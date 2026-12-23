//! Compact rows carry the facts a popup tooltip shows about a clip.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use clipmonger_core::model::{Clip, Rev};
use clipmonger_core::search_matcher::SearchMode;
use clipmonger_core::store::Store;
use serde_json::{json, Value};
use uuid::Uuid;

/// Removed when dropped. Declared before the store, so that it drops after it.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch() -> Scratch {
    let dir = std::env::temp_dir().join(format!("cm-facts-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn add(store: &Store, source: Option<&str>, payloads: &[(&str, &[u8])], preview: &str) -> Uuid {
    let payloads: Vec<(String, Vec<u8>)> = payloads
        .iter()
        .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
        .collect();
    let text = payloads
        .iter()
        .find(|(mime, _)| mime.starts_with("text/plain"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_default();
    let clip = Clip {
        id: Uuid::now_v7(),
        created_ms: 1_000,
        source_app: source.map(str::to_string),
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: preview.to_string(),
        search_text: text,
        formats: Vec::new(),
        bytes_total: payloads.iter().map(|(_, b)| b.len() as u64).sum(),
        content_hash: String::new(),
        rev: Rev {
            wall_ms: 1_000,
            dev: "dev-test".to_string(),
            ctr: 0,
        },
        last_used_ms: 2_000,
        origin_dev: "dev-test".to_string(),
        origin: "x11".to_string(),
    };
    store.insert_clip(&clip, &payloads).unwrap();
    clip.id
}

/// The compact row of `id`, as it travels to the popup.
fn row(store: &Store, id: Uuid) -> Value {
    store
        .prepare_compact_history_index(Duration::from_secs(10), Arc::new(AtomicBool::new(false)))
        .unwrap();
    let token = store
        .begin_compact_scan_mode(1, "", SearchMode::Substring)
        .unwrap();
    let mut found = None;
    loop {
        let chunk = store.step_compact_scan(1, token, 7, 1, 1).unwrap();
        for hit in chunk.rows {
            if hit.id == id.to_string() {
                found = Some(serde_json::to_value(hit).unwrap());
            }
        }
        if chunk.done {
            return found.expect("the clip is listed");
        }
    }
}

#[test]
fn a_text_row_carries_size_time_program_formats_and_counts() {
    let profile = scratch();
    let store = Store::open(&profile.0).unwrap();
    let body = "h\u{e9}llo\r\nworld\n";
    let program = "p".repeat(200);
    let id = add(
        &store,
        Some(&program),
        &[
            ("text/plain;charset=utf-8", body.as_bytes()),
            ("text/plain", body.as_bytes()),
        ],
        body,
    );
    assert_eq!(
        row(&store, id)["facts"],
        json!({
            "bytes": 2 * body.len(), "created_ms": 1_000,
            "source_app": "p".repeat(128), "formats": ["text/plain"],
            "chars": body.chars().count(), "lines": 2
        })
    );
}

#[test]
fn html_counts_its_text_while_files_and_images_do_not() {
    let profile = scratch();
    let store = Store::open(&profile.0).unwrap();
    let html = add(
        &store,
        None,
        &[("text/html", b"<b>one</b>"), ("text/plain", b"one")],
        "one",
    );
    let file = add(
        &store,
        None,
        &[
            ("text/uri-list", b"file:///tmp/a.txt"),
            ("text/plain", b"/tmp/a.txt"),
        ],
        "/tmp/a.txt",
    );
    let image = add(&store, None, &[("image/png", b"not decoded")], "");

    let facts = row(&store, html)["facts"].clone();
    assert_eq!((&facts["chars"], &facts["lines"]), (&json!(3), &json!(1)));
    assert_eq!(facts["formats"].as_array().unwrap().len(), 2);
    assert!(facts.get("source_app").is_none(), "{facts}");

    for (id, format) in [(file, "text/uri-list"), (image, "image/png")] {
        let facts = row(&store, id)["facts"].clone();
        assert!(facts["bytes"].as_u64().unwrap() > 0, "{facts}");
        assert!(facts.get("chars").is_none(), "{facts}");
        assert!(
            facts["formats"]
                .as_array()
                .unwrap()
                .contains(&json!(format)),
            "{facts}"
        );
    }
}

#[test]
fn a_file_clip_without_a_record_counts_what_its_preview_names() {
    let profile = scratch();
    let store = Store::open(&profile.0).unwrap();
    let one = add(&store, None, &[("text/uri-list", b"file:///tmp/a")], "a");
    let several = add(
        &store,
        None,
        &[("text/uri-list", b"file:///tmp/a\nfile:///tmp/b")],
        "a\nb",
    );
    let link = add(
        &store,
        None,
        &[("text/uri-list", b"https://example.org/x")],
        "https://example.org/x",
    );
    assert_eq!(row(&store, one)["facts"]["files"], 1);
    assert_eq!(row(&store, several)["facts"]["files"], 2);
    for id in [one, several] {
        assert!(row(&store, id)["facts"].get("folder").is_none());
    }
    assert!(row(&store, link)["facts"].get("files").is_none());
}

fn records(profile: &std::path::Path) -> i64 {
    rusqlite::Connection::open(profile.join("clipstore.sqlite3"))
        .unwrap()
        .query_row("SELECT count(*) FROM clip_files", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_file_record_is_erased_with_its_clip() {
    let profile = scratch();
    let (deleted, left) = {
        let store = Store::open(&profile.0).unwrap();
        let deleted = add(&store, None, &[("text/uri-list", b"file:///tmp/a")], "a");
        let left = add(&store, None, &[("text/uri-list", b"file:///tmp/b")], "b");
        store.set_clip_files(deleted, 1, true).unwrap();
        store.set_clip_files(left, 1, true).unwrap();
        assert_eq!(row(&store, left)["facts"]["folder"], true);
        store.soft_delete(deleted).unwrap();
        assert_eq!(records(&profile.0), 1);
        // A removed clip takes no record.
        store.set_clip_files(deleted, 1, true).unwrap();
        assert_eq!(records(&profile.0), 1);
        (deleted, left)
    };
    // An older version removes a clip without knowing the table.
    rusqlite::Connection::open(profile.0.join("clipstore.sqlite3"))
        .unwrap()
        .execute_batch("UPDATE clips SET removed=1, preview='', search_text=''")
        .unwrap();
    assert_eq!(records(&profile.0), 1);
    let _store = Store::open(&profile.0).unwrap();
    assert_eq!(records(&profile.0), 0, "{deleted} {left}");
}
