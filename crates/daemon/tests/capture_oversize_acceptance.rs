//! Task 71: controls traverse the actual lazy-read adapter and real SQLite Store.
//! Source only until the lead runs the authorized positive/negative gates.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clipmonger_core::{Config, Store};
use clipmonger_daemon::{DaemonState, OversizeEntry};
use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{
    Affinity, CaptureEvent, CaptureOrigin, Error, FormatOffer, PayloadMap,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

static NEXT_PROFILE: AtomicU64 = AtomicU64::new(0);

/// A test profile, removed when the test that made it ends.
struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TestDir {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for TestDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

struct Fixture {
    // Declared before `path`, so the store is closed before the folder goes.
    state: DaemonState,
    path: TestDir,
}

impl Fixture {
    fn new(config: Config) -> Self {
        let nonce = NEXT_PROFILE.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("cm-task71-{}-{now}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).expect("fresh owned test directory");
        let state = DaemonState::with_config(Store::open(&path).expect("real store"), config);
        Self {
            path: TestDir(path),
            state,
        }
    }

    fn history(&self) -> Vec<Value> {
        self.state
            .handle("history.list", &json!({}))
            .expect("history list")["clips"]
            .as_array()
            .expect("history array")
            .clone()
    }

    fn scalar(&self, sql: &str) -> i64 {
        Connection::open_with_flags(
            self.path.join("clipstore.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("read-only SQL observer")
        .query_row(sql, [], |row| row.get(0))
        .expect("actual SQL scalar")
    }

    fn assert_empty(&self, privacy_skips: i64) {
        assert_eq!(self.history(), [] as [Value; 0]);
        for table in ["clips", "clip_payloads", "clip_blobs", "clips_fts"] {
            assert_eq!(
                self.scalar(&format!("SELECT COUNT(*) FROM {table}")),
                0,
                "{table}"
            );
        }
        assert_eq!(
            self.scalar("SELECT CAST(v AS INTEGER) FROM meta WHERE k='privacy_skips'"),
            privacy_skips
        );
        assert_eq!(blob_files(&self.path.join("blobs")), 0);
    }

    fn assert_stub(&self, mime: &str) -> Value {
        self.assert_stub_from(mime, &Value::Null)
    }

    /// [`Self::assert_stub`] for a copy whose program is known.
    fn assert_stub_from(&self, mime: &str, source: &Value) -> Value {
        let history = self.history();
        assert_eq!(history.len(), 1, "whole capture has one row");
        let clip = &history[0];
        assert!(clip["preview"].as_str().unwrap().contains("Too large"));
        assert!(clip["preview"].as_str().unwrap().contains(mime));
        assert!(clip["preview"].as_str().unwrap().chars().count() <= 200);
        assert!(clip["search_text"].as_str().unwrap().len() <= 820);
        assert_eq!(
            clip["formats"],
            json!([]),
            "Store derives formats from actual payload rows"
        );
        assert_eq!(clip["bytes_total"], json!(0));
        assert_eq!(&clip["source_app"], source);
        assert_eq!(self.scalar("SELECT COUNT(*) FROM clip_payloads"), 0);
        assert_eq!(self.scalar("SELECT COUNT(*) FROM clip_blobs"), 0);
        assert_eq!(blob_files(&self.path.join("blobs")), 0);
        let id = clip["id"].as_str().unwrap().parse().expect("UUID");
        let store = Store::open(&self.path).expect("second real reader");
        let (stored, payloads) = store
            .get_clip(id)
            .expect("actual payload reader")
            .expect("persisted row");
        assert_eq!(payloads, [] as [(String, Vec<u8>); 0]);
        assert_eq!(stored.formats, [] as [String; 0]);
        let got = self
            .state
            .handle("history.get", &json!({"clip": id.to_string()}))
            .expect("history.get");
        assert_eq!(got["clip"]["bytes_total"], json!(0));
        assert_eq!(got["clip"]["formats"], json!([]));
        clip.clone()
    }
}

fn blob_files(path: &Path) -> usize {
    std::fs::read_dir(path)
        .expect("blob directory")
        .map(|entry| {
            let path = entry.expect("blob entry").path();
            if path.is_dir() {
                blob_files(&path)
            } else {
                1
            }
        })
        .sum()
}

fn config(cap: u64) -> Config {
    let mut config = Config::default();
    config.monitor.max_bytes = cap;
    config
}

enum Read {
    Bytes(Vec<u8>),
    TooLarge,
    AtCap,
    Denied,
    Unavailable,
    Missing,
    Io,
}

struct Transfer {
    script: BTreeMap<String, Read>,
    reads: RefCell<Vec<(String, u64)>>,
}

impl Transfer {
    fn new(script: impl IntoIterator<Item = (&'static str, Read)>) -> Self {
        Self {
            script: script
                .into_iter()
                .map(|(mime, read)| (mime.to_string(), read))
                .collect(),
            reads: RefCell::default(),
        }
    }
}

impl ClipboardTransfer for Transfer {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(self.script.keys().cloned().collect())
    }
    fn read(&self, mime: &str, cap: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        self.reads.borrow_mut().push((mime.to_string(), cap));
        match self.script.get(mime).expect("unexpected production read") {
            Read::Bytes(bytes) => Ok(bytes.clone()),
            Read::AtCap => Err(Error::ReadLimit("bounded class read".into())),
            Read::TooLarge => Err(Error::TooLarge(
                "bounded synthetic native guard".to_string(),
            )),
            Read::Denied => Err(Error::CaptureExcluded),
            Read::Unavailable => Err(Error::CaptureChanged),
            Read::Missing => Err(Error::Unavailable("format unavailable".into())),
            Read::Io => Err(Error::Io(
                "TooLarge text is not a typed oversize".to_string(),
            )),
        }
    }
    fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
        panic!("capture must not write clipboard")
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

fn event(offers: &[(&str, Option<u64>)], sensitive: bool) -> CaptureEvent {
    CaptureEvent {
        ignored_app: false,
        source_apps: Vec::new(),
        native_sequence: None,
        initial: false,
        selection_indicator: None,
        origin: CaptureOrigin::Clipboard,
        sensitive,
        offers: offers
            .iter()
            .map(|(mime, bytes_hint)| FormatOffer {
                mime: (*mime).to_string(),
                bytes_hint: *bytes_hint,
            })
            .collect(),
    }
}

fn capture(fixture: &Fixture, event: &CaptureEvent, transfer: &Transfer) -> bool {
    fixture
        .state
        .capture_event("windows", event, transfer, |_| {
            panic!("unexpected producer error")
        })
        .expect("actual adapter result")
}

#[test]
fn known_too_large_preflights_all_wanted_offers_before_any_read() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([]);
    assert!(capture(
        &fixture,
        &event(&[("text/plain", Some(2)), ("image/png", Some(5))], false),
        &transfer
    ));
    assert!(transfer.reads.borrow().is_empty());
    let clip = fixture.assert_stub("image/png");
    assert!(clip["preview"].as_str().unwrap().contains("5 B"));
}

#[test]
fn stored_metadata_capture_can_be_pinned_and_unpinned() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([]);
    assert!(capture(
        &fixture,
        &event(&[("image/png", Some(5))], false),
        &transfer
    ));
    let original = fixture.assert_stub("image/png");
    let id = original["id"].as_str().unwrap();
    assert_eq!(original["pinned"], json!(false));

    for pinned in [true, false] {
        let result = fixture
            .state
            .handle("history.pin", &json!({"clip": id, "pinned": pinned}))
            .expect("pin update succeeds for a stored metadata capture");
        assert_eq!(result, json!({"pinned": pinned}));
        let mut expected = original.clone();
        expected["pinned"] = json!(pinned);
        assert_eq!(fixture.assert_stub("image/png"), expected);
        assert_eq!(
            fixture
                .state
                .handle("history.get", &json!({"clip": id}))
                .unwrap()["clip"],
            expected
        );
        assert_eq!(fixture.scalar("SELECT COUNT(*) FROM clips"), 1);
        assert_eq!(fixture.scalar("SELECT COUNT(*) FROM clip_payloads"), 0);
        assert_eq!(fixture.scalar("SELECT COUNT(*) FROM clips_fts"), 1);
    }
}

#[test]
fn unknown_typed_guard_whole_mixed_capture_has_one_stub_and_stops_reads() {
    let fixture = Fixture::new(config(16));
    let transfer = Transfer::new([
        ("text/plain", Read::Bytes(b"ok".to_vec())),
        ("text/html", Read::TooLarge),
        ("image/png", Read::Bytes(b"\x89PNG\r\n\x1a\n".to_vec())),
    ]);
    assert!(capture(
        &fixture,
        &event(
            &[
                ("text/plain", None),
                ("text/html", Some(1)),
                ("image/png", None)
            ],
            false
        ),
        &transfer
    ));
    assert_eq!(
        *transfer.reads.borrow(),
        [
            ("text/plain".to_string(), 16),
            ("text/html".to_string(), 16)
        ]
    );
    let clip = fixture.assert_stub("text/html");
    assert!(clip["preview"].as_str().unwrap().contains("size unknown"));
    assert!(!clip["preview"].as_str().unwrap().contains(">16"));
}

#[test]
fn below_equal_above_cap_traverse_actual_adapter_and_payload_reader() {
    for size in [3, 4, 5] {
        let fixture = Fixture::new(config(4));
        let bytes = vec![b'a'; size];
        let transfer = Transfer::new([("text/plain", Read::Bytes(bytes.clone()))]);
        assert!(capture(
            &fixture,
            &event(&[("text/plain", Some(size as u64))], false),
            &transfer
        ));
        if size > 4 {
            assert!(transfer.reads.borrow().is_empty());
            fixture.assert_stub("text/plain");
        } else {
            assert_eq!(*transfer.reads.borrow(), [("text/plain".to_string(), 4)]);
            let id = fixture.history()[0]["id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            let (_, payloads) = Store::open(&fixture.path)
                .unwrap()
                .get_clip(id)
                .unwrap()
                .unwrap();
            assert_eq!(payloads, [("text/plain".to_string(), bytes)]);
            assert_eq!(fixture.scalar("SELECT COUNT(*) FROM clip_payloads"), 1);
        }
    }
}

#[test]
fn backend_success_over_cap_is_also_stubbed_at_shared_boundary() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([("text/plain", Read::Bytes(b"12345".to_vec()))]);
    assert!(capture(
        &fixture,
        &event(&[("text/plain", None)], false),
        &transfer
    ));
    fixture.assert_stub("text/plain");
}

#[test]
fn duplicate_mime_is_read_once_and_produces_one_stub() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([("image/png", Read::TooLarge)]);
    assert!(capture(
        &fixture,
        &event(&[("image/png", None), ("image/png", None)], false),
        &transfer
    ));
    assert_eq!(transfer.reads.borrow().len(), 1);
    let clip = fixture.assert_stub("image/png");
    assert_eq!(
        clip["preview"]
            .as_str()
            .unwrap()
            .matches("image/png")
            .count(),
        1
    );
}

#[test]
fn distinct_stubs_are_retained_without_sleep_or_proc_dependency() {
    let fixture = Fixture::new(config(4));
    for size in [5, 6] {
        assert!(capture(
            &fixture,
            &event(&[("image/png", Some(size))], false),
            &Transfer::new([])
        ));
    }
    let rows = fixture.history();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0]["id"], rows[1]["id"]);
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM clip_payloads"), 0);
}

#[test]
fn sensitive_skips_before_reads_metadata_validation_and_stores_only_counter() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([]);
    let observation = event(&[("private source payload", Some(u64::MAX))], true);
    assert!(!capture(&fixture, &observation, &transfer));
    assert!(transfer.reads.borrow().is_empty());
    fixture.assert_empty(1);
    let result = fixture
        .state
        .handle(
            "capture.report",
            &json!({
                "event": {"sensitive": true, "source_app": "secret", "truncated": [false]},
                "payloads": {"text/plain": "malformed"}
            }),
        )
        .expect("sensitive IPC before decode");
    assert_eq!(result["accepted"], false);
    fixture.assert_empty(2);
}

#[test]
fn strict_nontext_has_no_row_metadata_blob_or_reads_and_counts_skip() {
    let mut cfg = config(4);
    cfg.privacy.strict = true;
    let fixture = Fixture::new(cfg);
    let transfer = Transfer::new([]);
    assert!(!capture(
        &fixture,
        &event(&[("image/png", Some(5))], false),
        &transfer
    ));
    assert!(!fixture.state.ingest_oversize(
        "windows",
        &[OversizeEntry {
            mime: "image/png".to_string(),
            bytes_hint: Some(5)
        }]
    ));
    assert!(transfer.reads.borrow().is_empty());
    fixture.assert_empty(2);
}

#[test]
fn strict_mixed_capture_filters_nontext_before_size_preflight_and_reads() {
    let mut cfg = config(4);
    cfg.privacy.strict = true;
    let fixture = Fixture::new(cfg);
    let transfer = Transfer::new([("text/plain", Read::Bytes(b"ok".to_vec()))]);
    assert!(capture(
        &fixture,
        &event(&[("image/png", Some(5)), ("text/plain", Some(2))], false),
        &transfer
    ));
    assert_eq!(*transfer.reads.borrow(), [("text/plain".to_string(), 4)]);
    assert_eq!(fixture.history()[0]["preview"], "ok");
    assert_eq!(fixture.history()[0]["formats"], json!(["text/plain"]));
}

#[test]
fn paused_and_disabled_format_paths_create_nothing_and_do_not_read() {
    let mut cfg = config(4);
    cfg.monitor.formats = vec!["text/plain".to_string()];
    let fixture = Fixture::new(cfg);
    let transfer = Transfer::new([]);
    assert!(!capture(
        &fixture,
        &event(&[("image/png", Some(5))], false),
        &transfer
    ));
    assert_eq!(
        fixture
            .state
            .handle(
                "capture.report",
                &json!({"event":{"truncated":["image/png"]}})
            )
            .unwrap()["accepted"],
        false
    );
    fixture
        .state
        .handle("monitor.set", &json!({"state":"Off"}))
        .expect("pause");
    assert!(!capture(
        &fixture,
        &event(&[("text/plain", Some(5))], false),
        &transfer
    ));
    assert!(!fixture.state.ingest_oversize(
        "windows",
        &[OversizeEntry {
            mime: "text/plain".to_string(),
            bytes_hint: Some(5)
        }]
    ));
    assert!(transfer.reads.borrow().is_empty());
    fixture.assert_empty(0);
}

#[test]
fn ordinary_io_error_is_logged_without_becoming_stub() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([("text/plain", Read::Io)]);
    let mut errors = Vec::new();
    assert!(!fixture
        .state
        .capture_event(
            "x11",
            &event(&[("text/plain", None)], false),
            &transfer,
            |line| errors.push(line.to_string())
        )
        .expect("ordinary read error is skipped"));
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("read skipped"));
    fixture.assert_empty(0);
}

#[test]
fn ordinary_capture_and_existing_dedupe_or_merge_remain_unchanged() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([("text/plain", Read::Bytes(b"ok".to_vec()))]);
    let observation = event(&[("text/plain", None)], false);
    assert!(capture(&fixture, &observation, &transfer));
    let second = capture(&fixture, &observation, &transfer);
    assert!(second, "existing Store moves dedupe hit to top");
    assert_eq!(fixture.history().len(), 1);
    assert_eq!(fixture.history()[0]["preview"], "ok");
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM clip_payloads"), 1);
}

#[test]
fn a_copy_made_again_on_the_same_route_moves_back_to_the_top() {
    let fixture = Fixture::new(config(4));
    let observation = event(&[("text/plain", None)], false);
    for text in ["a", "b", "a"] {
        let transfer = Transfer::new([("text/plain", Read::Bytes(text.as_bytes().to_vec()))]);
        fixture
            .state
            .capture_event("x11", &observation, &transfer, |_| {})
            .expect("capture");
        // History is ordered by the millisecond.
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(fixture.history()[0]["preview"], "a");
}

#[test]
fn gnome_mixed_truncation_precedes_inline_decode_and_preserves_unknown_size() {
    let fixture = Fixture::new(config(4));
    let result = fixture
        .state
        .handle(
            "capture.report",
            &json!({
                "event": {"source_app":"editor", "truncated":["image/png"]},
                "payloads": {"text/plain":"invalid base64 is never decoded"}
            }),
        )
        .expect("oversize IPC");
    assert_eq!(result["accepted"], true);
    let clip = fixture.assert_stub_from("image/png", &json!("editor"));
    assert!(clip["preview"].as_str().unwrap().contains("size unknown"));
}

#[test]
fn gnome_known_size_config_source_filter_and_strict_nontext() {
    let fixture = Fixture::new(config(4));
    assert_eq!(
        fixture
            .state
            .handle(
                "capture.report",
                &json!({"event":{
                    "offers":[{"mime":"text/plain", "bytes_hint":5}], "truncated":["text/plain"]
                }})
            )
            .unwrap()["accepted"],
        true
    );
    assert!(fixture.assert_stub("text/plain")["preview"]
        .as_str()
        .unwrap()
        .contains("5 B"));
    let mut cfg = config(4);
    cfg.privacy.strict = true;
    cfg.privacy.denylist = vec!["secret-app".to_string()];
    let private = Fixture::new(cfg);
    assert_eq!(
        private
            .state
            .handle(
                "capture.report",
                &json!({"event":{
                    "source_app":"Secret-App.desktop", "truncated":["text/plain"]
                }})
            )
            .unwrap()["accepted"],
        false
    );
    private.assert_empty(1);
    assert_eq!(
        private
            .state
            .handle(
                "capture.report",
                &json!({"event":{
                    "source_app":"editor", "truncated":["image/png"]
                }})
            )
            .unwrap()["accepted"],
        false
    );
    private.assert_empty(2);
}

#[test]
fn malformed_or_unbounded_truncated_metadata_is_rejected_without_partial_row() {
    let fixture = Fixture::new(config(4));
    for bad_event in [
        json!({"truncated":"image/png"}),
        json!({"truncated":[1]}),
        json!({"truncated":[format!("{}/é", "a".repeat(63))]}),
        json!({"truncated":vec!["image/png";33]}),
        json!({"source_app":"a".repeat(257), "truncated":["image/png"]}),
        json!({"offers":[{"mime":"image/png", "bytes_hint":-1}], "truncated":["image/png"]}),
        json!({"offers":[{"mime":"image/png", "bytes_hint":1.5}], "truncated":["image/png"]}),
        json!({"offers":[{"mime":"image/png", "bytes_hint":u64::MAX}], "truncated":["image/png"]}),
        json!({"offers":[{"mime":"image/png", "bytes_hint":"huge"}], "truncated":["image/png"]}),
    ] {
        fixture
            .state
            .handle(
                "capture.report",
                &json!({"event":bad_event, "payloads":{"text/plain":"b2s="}}),
            )
            .expect_err("malformed metadata cannot store smaller payload");
        fixture.assert_empty(0);
    }
    assert_eq!(
        fixture
            .state
            .handle(
                "capture.report",
                &json!({"event":{"truncated":["x-private/custom"]}})
            )
            .unwrap()["accepted"],
        false
    );
    fixture.assert_empty(0);
}

#[test]
fn readonly_stub_and_blob_eof_storage_errors_are_truthfully_published() {
    let fixture = Fixture::new(config(4));
    let readonly = DaemonState::with_config(
        Store::open_readonly_recovery(&fixture.path).unwrap(),
        config(4),
    );
    let transfer = Transfer::new([]);
    let error = readonly
        .capture_event(
            "windows",
            &event(&[("image/png", Some(5))], false),
            &transfer,
            |_| panic!("unexpected read"),
        )
        .expect_err("readonly stub must publish storage failure");
    assert!(error.message.contains("read-only"));
    readonly
        .handle(
            "capture.report",
            &json!({"event":{"truncated":["image/png"]}}),
        )
        .expect_err("IPC storage failure");
    for _ in 0..2 {
        readonly.handle("blob.put", &json!({"clip":"test", "mime":"text/plain", "seq":0, "eof":true, "data_b64":"b2s="}))
            .expect_err("blob EOF cannot acknowledge a read-only store");
    }
    fixture.assert_empty(0);
}

#[test]
fn adapter_typed_too_large_replaces_previous_format_with_stub() {
    // The transfer supplies a typed error; this exercises the daemon adapter.
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([
        ("text/plain", Read::Bytes(b"ok".to_vec())),
        ("image/png", Read::TooLarge),
    ]);
    assert!(capture(
        &fixture,
        &event(&[("text/plain", None), ("image/png", None)], false),
        &transfer
    ));
    assert_eq!(
        *transfer.reads.borrow(),
        [("text/plain".to_string(), 4), ("image/png".to_string(), 4)]
    );
    let clip = fixture.assert_stub("image/png");
    assert!(clip["preview"].as_str().unwrap().contains("size unknown"));
}

#[test]
fn adapter_io_error_preserves_previous_format_without_stub() {
    let fixture = Fixture::new(config(4));
    let transfer = Transfer::new([
        ("text/plain", Read::Bytes(b"keep".to_vec())),
        ("image/png", Read::Io),
    ]);
    let mut errors = Vec::new();
    assert!(fixture
        .state
        .capture_event(
            "windows",
            &event(&[("text/plain", None), ("image/png", None)], false),
            &transfer,
            |line| errors.push(line.to_string())
        )
        .expect("actual adapter result"));
    assert_eq!(fixture.history().len(), 1);
    assert_eq!(fixture.history()[0]["preview"], "keep");
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM clip_payloads"), 1);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("read skipped"));
    assert!(errors[0].contains("image/png"));
    assert_eq!(
        *transfer.reads.borrow(),
        [("text/plain".to_string(), 4), ("image/png".to_string(), 4)]
    );
}

#[test]
fn generic_blob_over_cap_keeps_existing_error_contract_and_never_creates_stub() {
    let fixture = Fixture::new(config(4));
    assert_eq!(fixture.state.handle("blob.put", &json!({"clip":"test", "mime":"text/plain", "seq":0, "eof":false, "data_b64":"YWJjZA=="})).unwrap()["ok"], true);
    let over = fixture
        .state
        .handle(
            "blob.put",
            &json!({"clip":"test", "mime":"text/plain", "seq":1, "eof":true, "data_b64":"ZQ=="}),
        )
        .expect_err("over-cap assembly error");
    assert!(over.message.contains("exceeds max_bytes"));
    let next = fixture
        .state
        .handle(
            "blob.put",
            &json!({"clip":"test", "mime":"text/plain", "seq":1, "eof":true, "data_b64":"ZQ=="}),
        )
        .expect_err("aborted assembly cannot be reused");
    assert!(next.message.contains("non-contiguous"));
    fixture.assert_empty(0);
}

#[test]
fn gnome_strict_mixed_capture_keeps_only_plain_text() {
    let mut cfg = config(4);
    cfg.privacy.strict = true;
    let fixture = Fixture::new(cfg);
    assert_eq!(fixture.state.handle("capture.report", &json!({
        "event":{"truncated":["image/png"], "offers":[{"mime":"text/plain", "bytes_hint":2}]},
        "payloads":{"text/plain":"b2s="}
    })).unwrap()["accepted"], true);
    assert_eq!(fixture.history()[0]["preview"], "ok");
    assert_eq!(fixture.history()[0]["formats"], json!(["text/plain"]));
}

#[test]
fn windows_min_len_counts_utf8_bytes_and_reloads() {
    let mut cfg = config(1024);
    cfg.monitor.min_len = 3;
    let fixture = Fixture::new(cfg.clone());
    let transfer = Transfer::new([("text/plain", Read::Bytes("é".as_bytes().to_vec()))]);
    assert!(!capture(
        &fixture,
        &event(&[("text/plain", None)], false),
        &transfer
    ));
    fixture.assert_empty(0);
    cfg.monitor.min_len = 2;
    fixture.state.set_config(cfg);
    assert!(capture(
        &fixture,
        &event(&[("text/plain", None)], false),
        &transfer
    ));
}

#[test]
fn scroll_lock_edges_follow_live_setting_and_status() {
    let fixture = Fixture::new(config(1024));
    let mut edge = clipmonger_daemon::capture::ScrollLockEdge::new(false);
    let mut poll = |down| {
        if edge.observe(fixture.state.scroll_lock_toggle_enabled(), down) {
            fixture.state.toggle_monitor_from_scroll_lock().unwrap();
        }
        fixture.state.handle("status", &json!({})).unwrap()["monitoring_paused"]
            .as_bool()
            .unwrap()
    };
    assert!(!poll(true));
    assert!(!poll(false));
    let mut cfg = config(1024);
    cfg.monitor.scroll_lock_toggle = true;
    fixture.state.set_config(cfg);
    assert!(poll(true));
    assert!(poll(true));
    assert!(poll(false));
    assert!(!poll(true));
}

#[test]
fn windows_min_len_preserves_nontext_and_oversize() {
    let mut cfg = config(4);
    cfg.monitor.min_len = 10;
    let fixture = Fixture::new(cfg);
    let transfer = Transfer::new([("text/uri-list", Read::Bytes(b"a".to_vec()))]);
    assert!(capture(
        &fixture,
        &event(&[("text/uri-list", None)], false),
        &transfer
    ));
    let other = Fixture::new({
        let mut cfg = config(4);
        cfg.monitor.min_len = 10;
        cfg
    });
    assert!(capture(
        &other,
        &event(&[("text/plain", Some(5))], false),
        &Transfer::new([])
    ));
    other.assert_stub("text/plain");
}

#[test]
fn windows_capture_discards_prior_formats_when_owner_or_sequence_changes() {
    for (second, skipped) in [(Read::Denied, 1), (Read::Unavailable, 0)] {
        let fixture = Fixture::new(config(1024));
        let transfer = Transfer::new([
            ("text/plain", Read::Bytes(b"safe".to_vec())),
            ("text/html", second),
        ]);
        let mut observed = event(&[("text/plain", None), ("text/html", None)], false);
        observed.native_sequence = Some(7);
        assert!(!capture(&fixture, &observed, &transfer));
        assert_eq!(transfer.reads.borrow().len(), 2);
        fixture.assert_empty(skipped);
    }
}

#[test]
fn windows_capture_keeps_prior_format_on_ordinary_unavailable() {
    let fixture = Fixture::new(config(1024));
    let transfer = Transfer::new([
        ("text/plain", Read::Bytes(b"safe".to_vec())),
        ("text/html", Read::Missing),
    ]);
    let mut observed = event(&[("text/plain", None), ("text/html", None)], false);
    observed.native_sequence = Some(7);
    assert!(fixture
        .state
        .capture_event("windows", &observed, &transfer, |_| {})
        .unwrap());
    assert_eq!(fixture.history().len(), 1);
}

#[test]
fn windows_capture_exclusions_combine_live_config_lists() {
    let fixture = Fixture::new(config(1024));
    assert_eq!(
        fixture.state.windows_capture_exclusions().unwrap(),
        Vec::<String>::new()
    );
    let mut cfg = config(1024);
    cfg.monitor.ignores = vec!["ignored.exe".into()];
    cfg.privacy.denylist = vec!["secret.exe".into()];
    fixture.state.set_config(cfg);
    assert_eq!(
        fixture.state.windows_capture_exclusions().unwrap(),
        ["ignored.exe", "secret.exe"]
    );
}

fn assert_short_plain_with_rich_is_skipped(rich_mime: &'static str) {
    let mut cfg = config(1024);
    cfg.monitor.min_len = 3;
    let fixture = Fixture::new(cfg);
    let transfer = Transfer::new([
        ("text/plain", Read::Bytes("é".as_bytes().to_vec())),
        (rich_mime, Read::Bytes(b"rich representation".to_vec())),
    ]);
    assert!(!capture(
        &fixture,
        &event(&[("text/plain", None), (rich_mime, None)], false),
        &transfer
    ));
    fixture.assert_empty(0);
}

#[test]
fn windows_min_len_drops_short_plain_with_html() {
    assert_short_plain_with_rich_is_skipped("text/html");
}

#[test]
fn windows_min_len_drops_short_plain_with_rtf() {
    assert_short_plain_with_rich_is_skipped("text/rtf");
}

#[test]
fn windows_min_len_keeps_rich_with_boundary_plain_or_nontext() {
    let mut cfg = config(1024);
    cfg.monitor.min_len = 3;
    for plain in [b"abc".as_slice(), b"abcd".as_slice()] {
        let fixture = Fixture::new(cfg.clone());
        let transfer = Transfer::new([
            ("text/plain", Read::Bytes(plain.to_vec())),
            ("text/html", Read::Bytes(b"<b>abc</b>".to_vec())),
        ]);
        assert!(capture(
            &fixture,
            &event(&[("text/plain", None), ("text/html", None)], false),
            &transfer
        ));
        let history = fixture.history();
        let formats = history[0]["formats"].as_array().unwrap();
        assert!(formats.contains(&json!("text/plain")));
        assert!(formats.contains(&json!("text/html")));
    }

    for nontext in ["image/png", "text/uri-list"] {
        let fixture = Fixture::new(cfg.clone());
        let transfer = Transfer::new([
            ("text/plain", Read::Bytes(b"a".to_vec())),
            ("text/html", Read::Bytes(b"<b>a</b>".to_vec())),
            (nontext, Read::Bytes(b"content".to_vec())),
        ]);
        assert!(capture(
            &fixture,
            &event(
                &[("text/plain", None), ("text/html", None), (nontext, None)],
                false
            ),
            &transfer
        ));
        let history = fixture.history();
        let formats = history[0]["formats"].as_array().unwrap();
        assert!(formats.contains(&json!(nontext)));
        assert!(formats.contains(&json!("text/plain")));
        assert!(formats.contains(&json!("text/html")));
    }

    for rich in ["text/html", "text/rtf"] {
        let fixture = Fixture::new(cfg.clone());
        let transfer = Transfer::new([(rich, Read::Bytes(b"markup".to_vec()))]);
        assert!(capture(&fixture, &event(&[(rich, None)], false), &transfer));
        assert_eq!(fixture.history()[0]["formats"], json!([rich]));
    }
}

#[test]
fn format_limits_drop_html_before_stub_and_report_all_dropped() {
    for hint in [None, Some(12)] {
        let cfg: Config = serde_json::from_value(json!({
            "monitor": {"max_bytes": 8, "format_limits": {"html": 4, "text": 4}}
        }))
        .unwrap();
        let fixture = Fixture::new(cfg);
        let transfer = Transfer::new([
            ("text/plain", Read::Bytes(b"ok".to_vec())),
            ("text/html", Read::Bytes(b"<p>large</p>".to_vec())),
        ]);
        assert!(capture(
            &fixture,
            &event(&[("text/plain", Some(2)), ("text/html", hint)], false),
            &transfer
        ));
        assert_eq!(fixture.history()[0]["formats"], json!(["text/plain"]));
        if hint.is_some() {
            assert_eq!(transfer.reads.borrow().len(), 1, "oversize HTML never read");
        }
        let transfer = Transfer::new([("text/html", Read::Bytes(b"<p>large</p>".to_vec()))]);
        assert!(!capture(
            &fixture,
            &event(&[("text/html", hint)], false),
            &transfer
        ));
        assert_eq!(fixture.history().len(), 1);
        assert_eq!(
            fixture.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
            "format_limit"
        );
    }
}

#[test]
fn format_limits_shared_ingest_and_gnome_reports() {
    let cfg: Config = serde_json::from_value(json!({
        "monitor": {"max_bytes": 8, "format_limits": {"html": 4, "text": 4}}
    }))
    .unwrap();
    let fixture = Fixture::new(cfg);
    assert!(fixture.state.ingest_capture(
        "macos",
        false,
        &[
            ("text/plain".into(), b"ok".to_vec()),
            ("text/html".into(), b"<p>large</p>".to_vec())
        ]
    ));
    assert_eq!(fixture.history()[0]["formats"], json!(["text/plain"]));
    let report = json!({"event": {"offers": [
        {"mime": "text/plain", "bytes_hint": 3}, {"mime": "text/html", "bytes_hint": 12}],
        "truncated": ["text/html"]}, "payloads": {"text/plain": "bmV3"}});
    assert_eq!(
        fixture.state.handle("capture.report", &report).unwrap()["accepted"],
        true
    );
    assert_eq!(fixture.history()[0]["formats"], json!(["text/plain"]));
    let report = json!({"event": {"offers": [{"mime": "text/html", "bytes_hint": 12}], "truncated": ["text/html"]}});
    assert_eq!(
        fixture.state.handle("capture.report", &report).unwrap()["accepted"],
        false
    );
    assert_eq!(
        fixture.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
        "format_limit"
    );
}

#[test]
fn format_limits_gnome_without_hints_and_disabled_limit() {
    let cfg: Config = serde_json::from_value(json!({
        "monitor": {"max_bytes": 8, "format_limits": {"html": 4, "text": 0}}
    }))
    .unwrap();
    let fixture = Fixture::new(cfg);
    let report = json!({"payloads": {"text/html": "PGI+bGFyZ2U8L2I+"}});
    assert_eq!(
        fixture.state.handle("capture.report", &report).unwrap()["accepted"],
        false
    );
    assert_eq!(fixture.history(), [] as [Value; 0]);
    assert_eq!(
        fixture.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
        "format_limit"
    );
    let transfer = Transfer::new([("text/plain", Read::Bytes(b"over whole cap".to_vec()))]);
    assert!(capture(
        &fixture,
        &event(&[("text/plain", None)], false),
        &transfer
    ));
    fixture.assert_stub("text/plain");
}

#[test]
fn format_limits_read_cap_never_exceeds_whole_cap() {
    let cfg: Config = serde_json::from_value(json!({
        "monitor": {"max_bytes": 8, "format_limits": {"html": 4, "text": 12}}
    }))
    .unwrap();
    let fixture = Fixture::new(cfg);
    let transfer = Transfer::new([
        ("text/plain", Read::Bytes(b"ok".to_vec())),
        ("text/html", Read::AtCap),
    ]);
    assert!(capture(
        &fixture,
        &event(&[("text/plain", None), ("text/html", None)], false),
        &transfer
    ));
    assert_eq!(
        *transfer.reads.borrow(),
        vec![("text/plain".into(), 8), ("text/html".into(), 4)]
    );
    assert_eq!(fixture.history()[0]["formats"], json!(["text/plain"]));
    let transfer = Transfer::new([("text/plain", Read::Bytes(b"123456789".to_vec()))]);
    assert!(capture(
        &fixture,
        &event(&[("text/plain", None)], false),
        &transfer
    ));
    assert!(fixture.history()[0]["preview"]
        .as_str()
        .unwrap()
        .contains("Too large"));
}

#[test]
fn format_limits_set_by_key_persists_table_and_zero_picture_default() {
    let fixture = Fixture::new(Config::default());
    fixture.state.set_profile_dir(&fixture.path);
    fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"monitor.format_limits", "value":"html=4, image=0"}),
        )
        .unwrap();
    let config = fixture.state.handle("config.get", &json!({})).unwrap();
    assert_eq!(
        config["config"]["monitor"]["format_limits"],
        json!({"html":4,"image":0})
    );
    assert_eq!(config["config"]["history"]["max_images"], 0);
    for value in ["typo=4", "html=-1", "html=1, html=2"] {
        assert!(fixture
            .state
            .handle(
                "config.set",
                &json!({"key":"monitor.format_limits", "value":value})
            )
            .is_err());
    }
}

fn check_text_companions(office: bool, gnome: bool, hint: Option<u64>) {
    let mut cfg = Config::default();
    cfg.monitor.format_limits.insert("text".into(), 4);
    let fixture = Fixture::new(cfg);
    let mut offers = vec![
        ("text/plain", hint),
        ("text/html", None),
        ("text/rtf", None),
        ("image/png", None),
    ];
    if office {
        offers.push(("x-os/Embed Source", None));
    }
    let stored = if gnome {
        let report = json!({"payloads": {"text/plain":"dG9vIGxhcmdl", "text/html":"PGI+dGV4dDwvYj4=", "text/rtf":"e1xccnRmMSB0ZXh0fQ==", "image/png":"iVBORw0KGgpyZW5kZXJpbmc="}, "event":{"offers":offers.iter().map(|(mime, hint)| json!({"mime":mime,"bytes_hint":hint})).collect::<Vec<_>>()}});
        fixture.state.handle("capture.report", &report).unwrap()["accepted"]
            .as_bool()
            .unwrap()
    } else {
        let transfer = Transfer::new([
            ("text/plain", Read::Bytes(b"too large".to_vec())),
            ("text/html", Read::Bytes(b"<b>text</b>".to_vec())),
            ("text/rtf", Read::Bytes(b"{\rtf1 text}".to_vec())),
            (
                "image/png",
                Read::Bytes(b"\x89PNG\r\n\x1a\nrendering".to_vec()),
            ),
        ]);
        let stored = capture(&fixture, &event(&offers, false), &transfer);
        if office {
            assert!(
                !transfer
                    .reads
                    .borrow()
                    .iter()
                    .any(|(mime, _)| mime == "image/png"),
                "selection rendering must not be read"
            );
        }
        stored
    };
    assert_eq!(
        stored, !office,
        "office={office}, gnome={gnome}, hint={hint:?}"
    );
    if office {
        assert_eq!(
            fixture.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
            "format_limit"
        );
        fixture.assert_empty(0);
    } else {
        assert_eq!(fixture.history()[0]["formats"], json!(["image/png"]));
    }
}

#[test]
fn format_limits_native_text_companions() {
    for hint in [None, Some(9)] {
        check_text_companions(false, false, hint);
    }
}
#[test]
fn format_limits_native_office_rendering() {
    for hint in [None, Some(9)] {
        check_text_companions(true, false, hint);
    }
}
#[test]
fn format_limits_gnome_text_companions() {
    for hint in [None, Some(9)] {
        check_text_companions(false, true, hint);
    }
}
#[test]
fn format_limits_gnome_office_rendering() {
    for hint in [None, Some(9)] {
        check_text_companions(true, true, hint);
    }
}

#[test]
fn format_limits_native_guard_still_creates_stub() {
    let mut cfg = config(100);
    cfg.monitor.format_limits.insert("image".into(), 4);
    let fixture = Fixture::new(cfg);
    let transfer = Transfer::new([("image/png", Read::TooLarge)]);
    assert!(capture(
        &fixture,
        &event(&[("image/png", None)], false),
        &transfer
    ));
    fixture.assert_stub("image/png");
}

#[test]
fn format_limits_refusal_preserves_ignore_next_on_every_entry_path() {
    for path in 0..4 {
        let mut cfg = Config::default();
        cfg.monitor.format_limits.insert("html".into(), 4);
        let fixture = Fixture::new(cfg);
        fixture
            .state
            .handle("monitor.set", &json!({"skip_next":true}))
            .unwrap();
        match path {
            0 => assert!(!fixture.state.ingest_capture(
                "macos",
                false,
                &[("text/html".into(), b"<b>long</b>".to_vec())]
            )),
            1 => assert!(!fixture.state.ingest_oversize(
                "macos",
                &[OversizeEntry {
                    mime: "text/html".into(),
                    bytes_hint: Some(12)
                }]
            )),
            2 => {
                let transfer = Transfer::new([("text/html", Read::Bytes(b"<b>long</b>".to_vec()))]);
                assert!(!capture(
                    &fixture,
                    &event(&[("text/html", None)], false),
                    &transfer
                ));
            }
            _ => assert_eq!(
                fixture
                    .state
                    .handle(
                        "capture.report",
                        &json!({"event":{"offers":[{"mime":"text/html","bytes_hint":12}]}})
                    )
                    .unwrap()["accepted"],
                false
            ),
        }
        let status = fixture.state.handle("status", &json!({})).unwrap();
        assert_eq!(status["last_skip"]["reason"], "format_limit", "path={path}");
        assert!(!fixture.state.ingest_capture(
            "macos",
            false,
            &[("text/plain".into(), b"next valid copy".to_vec())]
        ));
        assert_eq!(
            fixture.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
            "skip_next"
        );
    }
}

#[test]
fn format_limits_unwanted_gnome_offer_does_not_set_skip_label() {
    let mut cfg = Config::default();
    cfg.monitor.formats = vec!["text/plain".into()];
    cfg.monitor.format_limits.insert("html".into(), 4);
    let fixture = Fixture::new(cfg);
    assert_eq!(
        fixture
            .state
            .handle(
                "capture.report",
                &json!({"event":{"offers":[{"mime":"text/html","bytes_hint":12}]}})
            )
            .unwrap()["accepted"],
        false
    );
    assert!(fixture.state.handle("status", &json!({})).unwrap()["last_skip"].is_null());
}

#[test]
fn ingest_capture_keeps_test_helper_oversize_payload_behavior() {
    let fixture = Fixture::new(config(4));
    assert!(fixture.state.ingest_capture(
        "macos",
        false,
        &[("text/plain".into(), b"oversized fixture".to_vec())]
    ));
    assert_eq!(fixture.history()[0]["formats"], json!(["text/plain"]));
}

#[test]
fn lowering_picture_cap_via_config_set_trims_immediately() {
    let fixture = Fixture::new(Config::default());
    fixture.state.set_profile_dir(&fixture.path);
    for suffix in [1, 2, 3] {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.push(suffix);
        assert!(fixture
            .state
            .ingest_capture("macos", false, &[("image/png".into(), png)]));
    }
    assert_eq!(fixture.history().len(), 3);
    fixture
        .state
        .handle("config.set", &json!({"key":"history.max_images","value":1}))
        .unwrap();
    assert_eq!(fixture.history().len(), 1);
}

#[test]
fn class_read_limit_at_whole_cap_and_native_guard_have_distinct_outcomes() {
    for (class_cap, expected_cap, dropped) in [(4, 4, true), (8, 8, true), (12, 8, false)] {
        let mut cfg = config(8);
        cfg.monitor.format_limits.insert("html".into(), class_cap);
        let fixture = Fixture::new(cfg);
        let transfer = Transfer::new([("text/html", Read::AtCap)]);
        assert_eq!(
            capture(&fixture, &event(&[("text/html", None)], false), &transfer),
            !dropped
        );
        assert_eq!(
            *transfer.reads.borrow(),
            vec![("text/html".into(), expected_cap)]
        );
        if dropped {
            fixture.assert_empty(0);
            assert_eq!(
                fixture.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
                "format_limit"
            );
        } else {
            fixture.assert_stub("text/html");
        }
    }
}

#[test]
fn limited_text_precedes_rich_companion_stub_decisions() {
    for hint in [None, Some(12)] {
        let mut cfg = config(8);
        cfg.monitor.format_limits.insert("text".into(), 4);
        let fixture = Fixture::new(cfg.clone());
        let transfer = Transfer::new([
            ("text/plain", Read::Bytes(b"too large".to_vec())),
            ("text/html", Read::Bytes(b"<b>large</b>".to_vec())),
        ]);
        assert!(!capture(
            &fixture,
            &event(&[("text/html", hint), ("text/plain", None)], false),
            &transfer
        ));
        assert_eq!(*transfer.reads.borrow(), vec![("text/plain".into(), 4)]);
        fixture.assert_empty(0);
        let gnome = Fixture::new(cfg);
        let report = json!({"payloads":{"text/plain":"dG9vIGxhcmdl", "text/html":"PGI+bGFyZ2U8L2I+"}, "event":{"offers":[{"mime":"text/plain"},{"mime":"text/html","bytes_hint":hint}],"truncated":["text/html"]}});
        assert_eq!(
            gnome.state.handle("capture.report", &report).unwrap()["accepted"],
            false
        );
        gnome.assert_empty(0);
        assert_eq!(
            gnome.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
            "format_limit"
        );
    }
}

#[test]
fn format_limits_gnome_blob_text_drops_office_selection_picture_without_hints() {
    let mut cfg = config(100);
    cfg.monitor.format_limits.insert("text".into(), 4);
    let fixture = Fixture::new(cfg);
    fixture.state.handle("blob.put", &json!({"clip":"limited-office", "mime":"text/plain", "seq":0, "eof":true, "data_b64":"dG9vIGxhcmdl"})).unwrap();
    let report = json!({"event":{"clip":"limited-office", "offers":[{"mime":"text/plain","blob":true},{"mime":"x-os/Embed Source"},{"mime":"image/png"},{"mime":"text/html"}]}, "payloads":{"image/png":"iVBORw0KGgpyZW5kZXJpbmc=", "text/html":"PGI+dGV4dDwvYj4="}});
    assert_eq!(
        fixture.state.handle("capture.report", &report).unwrap()["accepted"],
        false
    );
    fixture.assert_empty(0);
    assert_eq!(
        fixture.state.handle("status", &json!({})).unwrap()["last_skip"]["reason"],
        "format_limit"
    );
}

#[test]
fn format_limits_object_dotted_and_section_edits_share_validation() {
    let fixture = Fixture::new(Config::default());
    fixture.state.set_profile_dir(&fixture.path);
    fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"monitor.format_limits","value":"html=4"}),
        )
        .unwrap();
    for (plain, edits) in [
        (
            "typo=4",
            vec![
                ("monitor.format_limits", json!({"typo":4})),
                ("monitor.format_limits.typo", json!(4)),
                ("monitor", json!({"format_limits":{"typo":4}})),
            ],
        ),
        (
            "html=-1",
            vec![
                ("monitor.format_limits", json!({"html":-1})),
                ("monitor.format_limits.html", json!(-1)),
                ("monitor", json!({"format_limits":{"html":-1}})),
                ("monitor.format_limits.html", json!({"nested":4})),
            ],
        ),
    ] {
        let expected = fixture
            .state
            .handle(
                "config.set",
                &json!({"key":"monitor.format_limits","value":plain}),
            )
            .unwrap_err();
        for (key, value) in edits {
            let before = fixture.state.handle("config.get", &json!({})).unwrap();
            let bytes = std::fs::read(fixture.path.join("config.toml")).unwrap();
            let error = fixture
                .state
                .handle("config.set", &json!({"key":key,"value":value}))
                .unwrap_err();
            assert_eq!(error.message, expected.message, "{key}");
            assert_eq!(
                fixture.state.handle("config.get", &json!({})).unwrap(),
                before
            );
            assert_eq!(
                std::fs::read(fixture.path.join("config.toml")).unwrap(),
                bytes
            );
        }
    }
    for (key, value) in [
        ("monitor.format_limits", json!({"html":8,"image":0})),
        ("monitor.format_limits.html", json!(16)),
        ("monitor", json!({"format_limits":{"html":32}})),
    ] {
        fixture
            .state
            .handle("config.set", &json!({"key":key,"value":value}))
            .unwrap();
    }
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"monitor.format_limits"}))
            .unwrap()["config"],
        json!({"html":32})
    );
}

#[test]
fn format_limits_child_edit_keeps_unknown_file_classes_ignored() {
    let fixture = Fixture::new(Config::default());
    fixture.state.set_profile_dir(&fixture.path);
    let path = fixture.path.join("config.toml");
    std::fs::write(&path, b"[monitor.format_limits]\nfuture=4\nhtml=8\n").unwrap();
    fixture.state.set_config(Config::load(&path).unwrap());
    fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"monitor.format_limits.html","value":16}),
        )
        .unwrap();
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"monitor.format_limits"}))
            .unwrap()["config"],
        json!({"future":4,"html":16})
    );
}
