use super::*;
use clipmonger_platform::fakes::FakeTransfer;
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
use serde_json::json;

fn event(mime: &str, bytes: u64) -> CaptureEvent {
    CaptureEvent {
        source_apps: vec![],
        native_sequence: None,
        initial: false,
        selection_indicator: None,
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
        offers: vec![FormatOffer {
            mime: mime.into(),
            bytes_hint: Some(bytes),
        }],
    }
}

#[test]
fn privacy_blank_and_limit_refusals_preserve_ignore_next_on_both_routes() {
    for report in [false, true] {
        for reason in ["private", "strict", "pattern", "blank", "format_limit"] {
            let (_dir, state) = tests::fresh_state(&format!("t21-ignore-{report}-{reason}"));
            let (mime, bytes) = if reason == "strict" {
                ("image/png", b"picture".as_slice())
            } else if reason == "blank" {
                ("text/plain", b"  \n".as_slice())
            } else {
                ("text/plain", b"secret".as_slice())
            };
            {
                let mut cfg = state.config.lock().unwrap();
                cfg.privacy.strict = reason == "strict";
                if reason == "pattern" {
                    cfg.privacy.ignore_patterns = vec!["secret".into()];
                }
                if reason == "format_limit" {
                    cfg.monitor.format_limits.insert("text".into(), 2);
                }
            }
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let mut observed = event(mime, bytes.len() as u64);
            observed.sensitive = reason == "private";
            if report {
                assert_eq!(state.handle("capture.report", &json!({"event": {
                    "sensitive": observed.sensitive, "offers": [{"mime":mime,"bytes_hint":bytes.len()}]
                }, "payloads": {mime: encode_thumbnail_png(bytes)}})).unwrap()["accepted"], false);
            } else {
                let transfer = FakeTransfer::new(
                    vec![mime.into()],
                    [(mime.into(), bytes.to_vec())].into_iter().collect(),
                    None,
                );
                assert!(!state
                    .capture_event("x11", &observed, &transfer, |_| {})
                    .unwrap());
            }
            assert!(state.skip_next_armed(), "{report}: {reason}");
            assert_eq!(state.status_reply()["last_skip"]["reason"], reason);
            state.config.lock().unwrap().monitor.format_limits.clear();
            state.config.lock().unwrap().privacy.ignore_patterns.clear();
            assert!(!state.ingest_capture(
                "test",
                false,
                &[("text/plain".into(), b"next ordinary copy".to_vec())]
            ));
            assert!(!state.skip_next_armed());
        }
    }
}

#[test]
fn oversize_recopies_bump_the_existing_stub_across_restart() {
    let (dir, state) = tests::fresh_state("t21-stub-dedupe");
    let entries = [OversizeEntry {
        mime: "image/png".into(),
        bytes_hint: Some(100),
    }];
    state.config.lock().unwrap().monitor.max_bytes = 8;
    let first = state
        .ingest_oversize_id("x11", &entries, 100, || Ok(42), true)
        .unwrap();
    let IngestOutcome::Stored(first) = first else {
        panic!("expected stub")
    };
    let cfg = state.config.lock().unwrap().clone();
    drop(state);
    let state = DaemonState::with_config(Store::open(&dir).unwrap(), cfg);
    let second = state
        .ingest_oversize_id("x11", &entries, 5000, || Ok(43), true)
        .unwrap();
    let IngestOutcome::Stored(second) = second else {
        panic!("expected recopy")
    };
    assert_eq!(first, second);
    let rows = state.handle("history.list", &json!({})).unwrap();
    assert_eq!(rows["clips"].as_array().unwrap().len(), 1);
    assert_eq!(rows["clips"][0]["last_used_ms"], 5000);
}

#[test]
fn oversize_report_retry_after_retention_failure_never_adds_a_second_stub() {
    let (dir, state) = tests::fresh_state("t21-stub-retry");
    assert!(state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"older row".to_vec())]
    ));
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.monitor.max_bytes = 8;
        cfg.history.max_items = 1;
    }
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_trim BEFORE DELETE ON clips BEGIN SELECT RAISE(FAIL, 'test retention failure'); END;").unwrap();
    let params = json!({"report_key":"lost-reply", "event": {"offers":[{"mime":"image/png","bytes_hint":100}]}});
    assert!(state.handle("capture.report", &params).is_err());
    assert!(state.handle("capture.report", &params).is_err());
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM clips WHERE bytes_total=0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    db.execute_batch("DROP TRIGGER refuse_trim").unwrap();
    assert_eq!(
        state.handle("capture.report", &params).unwrap()["accepted"],
        true
    );
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM clips WHERE bytes_total=0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}
