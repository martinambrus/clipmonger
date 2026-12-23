//! A captured file list records what it names, looking only at local entries.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use clipmonger_core::search_matcher::SearchMode;
use clipmonger_core::store::Store;
use serde_json::{json, Value};

use super::test_dir::TestDir;
use super::{store_payloads, StoreDecision};

fn profile() -> TestDir {
    let dir = std::env::temp_dir().join(format!("cm-clip-facts-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    TestDir(dir)
}

fn uri(path: &Path) -> String {
    let path = path.to_str().unwrap().replace('\\', "/");
    format!("file:///{}", path.trim_start_matches('/'))
}

/// Capture `list` and return the facts its compact row carries.
fn captured(store: &Store, list: &str) -> Value {
    let payloads = [("text/uri-list".to_string(), list.as_bytes().to_vec())];
    let (StoreDecision::Stored(id) | StoreDecision::MovedToTop(id)) =
        store_payloads(store, "test", false, &payloads, 1).0
    else {
        panic!("clip not stored");
    };
    store
        .prepare_compact_history_index(Duration::from_secs(10), Arc::new(AtomicBool::new(false)))
        .unwrap();
    let token = store
        .begin_compact_scan_mode(1, "", SearchMode::Substring)
        .unwrap();
    let mut found = None;
    loop {
        let chunk = store.step_compact_scan(1, token, 4096, 32, 50).unwrap();
        for hit in chunk.rows {
            if hit.id == id.to_string() {
                found = Some(serde_json::to_value(hit).unwrap());
            }
        }
        if chunk.done {
            return found.expect("listed")["facts"].clone();
        }
    }
}

fn shape(facts: &Value) -> (Value, Value) {
    (facts["files"].clone(), facts["folder"].clone())
}

#[test]
fn capture_records_one_file_one_folder_and_several() {
    let files = profile();
    let folder = files.0.join("a folder");
    std::fs::create_dir(&folder).unwrap();
    let file = files.0.join("a.txt");
    std::fs::write(&file, b"x").unwrap();
    let dir = profile();
    let store = Store::open(&dir.0).unwrap();

    let one_file = captured(&store, &format!("{}\r\n", uri(&file)));
    assert_eq!(shape(&one_file), (json!(1), Value::Null), "{one_file}");
    let spaced = uri(&folder).replace(' ', "%20");
    let one_folder = captured(&store, &format!("# comment\r\n{spaced}/\r\n"));
    assert_eq!(shape(&one_folder), (json!(1), json!(true)), "{one_folder}");
    let several = captured(&store, &format!("{}\n{spaced}\n", uri(&file)));
    assert_eq!(shape(&several), (json!(2), Value::Null), "{several}");
    // A copy of the same list again looks again.
    std::fs::remove_dir(&folder).unwrap();
    let gone = captured(&store, &format!("# comment\r\n{spaced}/\r\n"));
    assert_eq!(shape(&gone), (json!(1), Value::Null), "{gone}");
}

#[cfg(unix)]
#[test]
fn capture_never_looks_at_another_host_or_a_network_path() {
    let files = profile();
    let folder = files.0.to_str().unwrap().to_string();
    let dir = profile();
    let store = Store::open(&dir.0).unwrap();
    // Each names a folder that exists here, so a look would have found it.
    for list in [
        format!("file://otherhost{folder}"),
        format!("file:///{folder}"),
        format!("file://localhost/{folder}"),
        format!("/{folder}"),
    ] {
        let facts = captured(&store, &list);
        assert_eq!(shape(&facts), (json!(1), Value::Null), "{list}: {facts}");
    }
    let local = captured(&store, &format!("file://localhost{folder}"));
    assert_eq!(shape(&local), (json!(1), json!(true)), "{local}");
}

#[test]
fn links_are_not_counted_as_files() {
    let dir = profile();
    let store = Store::open(&dir.0).unwrap();
    let facts = captured(&store, "https://example.org/page");
    assert_eq!(shape(&facts), (Value::Null, Value::Null), "{facts}");
}
