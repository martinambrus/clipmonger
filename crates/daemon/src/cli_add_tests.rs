use super::test_dir::TestDir;
use super::{encode_thumbnail_png, DaemonState, IpcError, Store, Value};

fn state(tag: &str) -> (TestDir, DaemonState) {
    let path = std::env::temp_dir().join(format!("cli-add-{tag}-{}", uuid::Uuid::now_v7()));
    let state = DaemonState::new(Store::open(&path).unwrap());
    (TestDir(path), state)
}

fn add(state: &DaemonState, mime: &str, bytes: &[u8]) -> Result<Value, IpcError> {
    let upload = uuid::Uuid::now_v7().to_string();
    state.handle("blob.put", &serde_json::json!({"clip":upload,"mime":mime,"seq":0,"eof":true,"data_b64":encode_thumbnail_png(bytes)}))?;
    state.handle(
        "history.add",
        &serde_json::json!({"upload":upload,"mime":mime,"bytes":bytes.len()}),
    )
}

#[test]
fn add_stores_and_dedupes_with_cli_origin() {
    let (_dir, state) = state("dedupe");
    let first = add(&state, "text/plain;charset=utf-8", b"hello CLI").unwrap();
    let second = add(&state, "text/plain;charset=utf-8", b"hello CLI").unwrap();
    assert!(first["id"].as_str().is_some());
    assert_eq!(first["id"], second["id"]);
    let clip = state
        .handle("history.get", &serde_json::json!({"clip":first["id"]}))
        .unwrap();
    assert_eq!(clip["clip"]["origin"], "clipmonger-cli");
    assert_eq!(clip["clip"]["search_text"], "hello CLI");
}

#[test]
fn add_refuses_patterns_blank_short_and_paused() {
    let (_dir, state) = state("refused");
    state.config.lock().unwrap().privacy.ignore_patterns = vec!["secret".into()];
    for (bytes, reason) in [
        (b"secret".as_slice(), "pattern"),
        (b"  \n".as_slice(), "blank"),
    ] {
        let error = add(&state, "text/plain;charset=utf-8", bytes).unwrap_err();
        assert!(error.message.contains(reason), "{error}");
    }
    state.config.lock().unwrap().monitor.min_len = 8;
    assert!(add(&state, "text/plain;charset=utf-8", b"tiny")
        .unwrap_err()
        .message
        .contains("short"));
    *state.monitoring_paused.lock().unwrap() = true;
    assert!(add(&state, "text/plain;charset=utf-8", b"long enough")
        .unwrap_err()
        .message
        .contains("paused"));
    assert_eq!(
        state
            .handle("history.list", &serde_json::json!({}))
            .unwrap()["clips"],
        serde_json::json!([])
    );
}

#[test]
fn add_oversize_is_metadata_only_and_binary_is_preserved() {
    let (_dir, state) = state("oversize");
    state.config.lock().unwrap().monitor.max_bytes = 4;
    let stub = state
        .handle(
            "history.add",
            &serde_json::json!({"mime":"image/png","bytes":100}),
        )
        .unwrap();
    let clip = state
        .handle("history.get", &serde_json::json!({"clip":stub["id"]}))
        .unwrap();
    assert!(clip["clip"]["preview"]
        .as_str()
        .unwrap()
        .contains("over 4 B"));
    assert!(!clip["clip"]["preview"].as_str().unwrap().contains("100 B"));
    assert_eq!(clip["clip"]["bytes_total"], 0);
    assert_eq!(clip["clip"]["formats"], serde_json::json!([]));
    assert!(
        state
            .ingest_oversize_checked(
                "windows",
                &[super::OversizeEntry {
                    mime: "image/png".into(),
                    bytes_hint: Some(100),
                }]
            )
            .unwrap(),
        "CLI input must not suppress a later real clipboard observation"
    );
    let binary = add(&state, "image/png", &[0, 255, 1, 2]).unwrap();
    let id = uuid::Uuid::parse_str(binary["id"].as_str().unwrap()).unwrap();
    let (_, payloads) = state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .get_clip(id)
        .unwrap()
        .unwrap();
    assert_eq!(payloads, [("image/png".to_string(), vec![0, 255, 1, 2])]);
}

#[test]
fn add_preserves_ignore_next_and_capture_status() {
    for oversize in [false, true] {
        let (_dir, state) = state("ignore-next");
        if oversize {
            state.config.lock().unwrap().monitor.max_bytes = 4;
        }
        state.note_skip("private");
        let before = state.status_reply()["last_skip"].clone();
        state
            .handle("monitor.set", &serde_json::json!({"skip_next":true}))
            .unwrap();
        let result = if oversize {
            state.handle(
                "history.add",
                &serde_json::json!({"mime":"text/plain","bytes":12}),
            )
        } else {
            add(&state, "text/plain", b"script input")
        };
        assert!(result.is_ok(), "{result:?}");
        assert!(state.skip_next_armed());
        assert_eq!(state.status_reply()["last_skip"], before);
        assert!(!state
            .ingest_capture_checked(
                "windows",
                false,
                &[("text/plain".into(), b"next real copy".to_vec())]
            )
            .unwrap());
        assert!(!state.skip_next_armed());
    }
}

#[test]
fn add_refusals_preserve_capture_status() {
    let (_dir, state) = state("status");
    state.note_skip("private");
    let before = state.status_reply()["last_skip"].clone();
    state.config.lock().unwrap().privacy.ignore_patterns = vec!["secret".into()];
    for bytes in [b"secret".as_slice(), b" \n".as_slice()] {
        assert!(add(&state, "text/plain", bytes).is_err());
        assert_eq!(state.status_reply()["last_skip"], before);
    }
    state.config.lock().unwrap().monitor.min_len = 8;
    assert!(add(&state, "text/plain", b"tiny").is_err());
    assert_eq!(state.status_reply()["last_skip"], before);
    state.config.lock().unwrap().privacy.strict = true;
    assert!(add(&state, "image/png", b"binary").is_err());
    assert_eq!(state.status_reply()["last_skip"], before);
    state.config.lock().unwrap().privacy.denylist = vec!["clipmonger-cli".into()];
    assert!(add(&state, "text/plain", b"denied input").is_err());
    assert_eq!(state.status_reply()["last_skip"], before);
}

#[test]
fn add_bad_params_claim_upload_and_prune_stale_assemblies() {
    for params in [
        serde_json::json!({"upload":"input","bytes":4}),
        serde_json::json!({"upload":"input","mime":42,"bytes":4}),
        serde_json::json!({"upload":"input","mime":"text","bytes":4}),
        serde_json::json!({"upload":"input","mime":"text/plain","bytes":0}),
        serde_json::json!({"upload":"input","mime":"text/plain","bytes":"bad"}),
        serde_json::json!({"upload":"input","mime":"text/plain","bytes":3}),
    ] {
        let (_dir, state) = state("cleanup");
        let mime = params["mime"].as_str().unwrap_or("text/plain");
        state.handle("blob.put", &serde_json::json!({"clip":"input","mime":mime,"seq":0,"eof":true,"data_b64":"ZGF0YQ=="})).unwrap();
        let mut blobs = state.blob_buf.lock().unwrap();
        blobs.insert(
            ("stale".into(), "text/plain".into()),
            super::BlobAsm {
                data: vec![1],
                next_seq: 1,
                updated_ms: super::now_ms() - 60_001,
                done: false,
                writes: 0,
            },
        );
        drop(blobs);
        assert_eq!(
            state.handle("history.add", &params).unwrap_err().code,
            "bad_params"
        );
        assert!(state.blob_buf.lock().unwrap().is_empty());
    }
}

#[test]
fn add_format_limit_refusals_preserve_ignore_next_and_capture_status() {
    // Cover uploaded input, metadata-only oversize input and the short-input check.
    for (max_bytes, min_len) in [(64, 0), (4, 0), (64, 16)] {
        let (_dir, state) = state("format-limit");
        {
            let mut cfg = state.config.lock().unwrap();
            cfg.monitor.max_bytes = max_bytes;
            cfg.monitor.min_len = min_len;
            cfg.monitor.format_limits.insert("text".into(), 4);
        }
        state.note_skip("private");
        let before = state.status_reply()["last_skip"].clone();
        state
            .handle("monitor.set", &serde_json::json!({"skip_next":true}))
            .unwrap();
        let error = if max_bytes == 4 {
            state
                .handle(
                    "history.add",
                    &serde_json::json!({"mime":"text/plain","bytes":8}),
                )
                .unwrap_err()
        } else {
            add(&state, "text/plain", b"too long").unwrap_err()
        };
        assert_eq!(error.code, "refused");
        assert_eq!(
            error.message,
            "history.add: over the size limit for this format"
        );
        assert!(state.skip_next_armed());
        assert_eq!(state.status_reply()["last_skip"], before);
        assert!(state.blob_buf.lock().unwrap().is_empty());
        assert_eq!(
            state
                .handle("history.list", &serde_json::json!({}))
                .unwrap()["clips"],
            serde_json::json!([])
        );
    }
}

fn assert_shared_ingest_script_limit(oversize: bool) {
    let (_dir, state) = state("shared-script-limit");
    state
        .config
        .lock()
        .unwrap()
        .monitor
        .format_limits
        .insert("text".into(), 4);
    state.note_skip("private");
    let before = state.status_reply()["last_skip"].clone();
    state
        .skip_next_copy
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let outcome = if oversize {
        state.ingest_oversize_id(
            "clipmonger-cli",
            &[super::OversizeEntry {
                mime: "text/plain".into(),
                bytes_hint: Some(12),
            }],
            super::now_ms(),
            clipmonger_core::entropy::random_u64,
            false,
        )
    } else {
        state.ingest_capture_id(
            "clipmonger-cli",
            false,
            &[("text/plain".into(), b"script input".to_vec())],
            false,
        )
    }
    .unwrap();
    assert!(matches!(
        outcome,
        super::IngestOutcome::Skipped("format_limit")
    ));
    assert_eq!(
        state.status_reply()["last_skip"],
        before,
        "oversize={oversize}"
    );
    assert!(state.skip_next_armed());
}

#[test]
fn shared_ingest_script_format_limit_payload_preserves_capture_state() {
    assert_shared_ingest_script_limit(false);
}

#[test]
fn shared_ingest_script_format_limit_oversize_preserves_capture_state() {
    assert_shared_ingest_script_limit(true);
}

fn assert_add_limit_contract(mime: &str, bytes: &[u8]) {
    let (_dir, state) = state("limit-boundary");
    state
        .config
        .lock()
        .unwrap()
        .monitor
        .format_limits
        .insert("text".into(), 4);
    let result = add(&state, mime, bytes).unwrap();
    let id = uuid::Uuid::parse_str(result["id"].as_str().unwrap()).unwrap();
    let (_, payloads) = state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .get_clip(id)
        .unwrap()
        .unwrap();
    assert_eq!(payloads, [(mime.to_string(), bytes.to_vec())]);
}

#[test]
fn add_limit_contract_exact_boundary_is_stored() {
    assert_add_limit_contract("text/plain", b"four");
}

#[test]
fn add_limit_contract_other_class_is_unlimited() {
    assert_add_limit_contract("text/html", b"<b>unlimited</b>");
}

#[test]
fn add_limit_contract_images_obey_picture_retention() {
    let (_dir, state) = state("image-retention");
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.monitor.format_limits.insert("image".into(), 8);
        cfg.history.max_images = 1;
        cfg.history.max_items = 1;
    }
    let text = add(&state, "text/plain", b"keep text").unwrap();
    let old = add(&state, "image/png", &[0, 255, 1, 2]).unwrap();
    let newest = add(&state, "image/png", &[0, 255, 3, 4]).unwrap();
    let guard = state.store_read().unwrap();
    let store = guard.as_ref().unwrap();
    let get = |value: &Value| {
        store
            .get_clip(uuid::Uuid::parse_str(value["id"].as_str().unwrap()).unwrap())
            .unwrap()
    };
    assert!(get(&old).is_none());
    assert!(get(&text).is_some());
    let (_, payloads) = get(&newest).unwrap();
    assert_eq!(payloads, [("image/png".into(), vec![0, 255, 3, 4])]);
}

#[test]
fn add_requests_retry_when_class_limit_was_raised_before_metadata_add() {
    let (_dir, state) = state("limit-race");
    // The client bounded stdin at the old text limit, then the setting rose.
    state
        .config
        .lock()
        .unwrap()
        .monitor
        .format_limits
        .insert("text".into(), 64);
    let error = state
        .handle(
            "history.add",
            &serde_json::json!({"mime":"text/plain","bytes":5}),
        )
        .unwrap_err();
    assert_eq!(error.code, "upload_required");
    assert!(error.retryable);
    assert!(add(&state, "text/plain", b"123456789").is_ok());
}
