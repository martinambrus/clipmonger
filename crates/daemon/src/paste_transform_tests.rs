use super::*;
use clipmonger_platform::types::ClipRef;
use serde_json::json;

#[test]
fn transformed_paste_uses_original_clip_and_only_utf8_text() {
    let path = std::env::temp_dir().join(format!("transform-{}", uuid::Uuid::now_v7()));
    let state = DaemonState::new(Store::open(&path).unwrap());
    let original = vec![
        ("text/plain".into(), "straße ǆ".as_bytes().to_vec()),
        ("text/html".into(), b"<b>rich</b>".to_vec()),
    ];
    let IngestOutcome::Stored(id) = state
        .ingest_capture_id("test", false, &original, false)
        .unwrap()
    else {
        panic!("stored original")
    };
    let IngestOutcome::Stored(newer) = state
        .ingest_capture_id(
            "test",
            false,
            &[("text/plain".into(), b"newer".to_vec())],
            false,
        )
        .unwrap()
    else {
        panic!("stored newer")
    };
    state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .bump_clip(newer, 2)
        .unwrap();
    state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .bump_clip(id, 1)
        .unwrap();
    state
        .paste_execute_with(&json!({"clip":id,"transform":"upper"}), |clip, payloads| {
            assert_eq!(clip, ClipRef(id));
            assert_eq!(
                payloads,
                [(
                    "text/plain;charset=utf-8".into(),
                    "STRASSE Ǆ".as_bytes().to_vec()
                )]
            );
            assert_eq!(
                paste_transforms::helper_text(payloads).unwrap(),
                "STRASSE Ǆ"
            );
            state.copy_clip_with(clip, || {
                #[cfg(any(linux_x11, linux_wayland, macos_backend))]
                state.self_write_with(payloads, None, "test", || Ok::<_, IpcError>(()))?;
                Ok(json!({"copied":true}))
            })
        })
        .unwrap();
    let store = state.store_read().unwrap();
    assert_eq!(
        store.as_ref().unwrap().get_clip(id).unwrap().unwrap().1,
        original
    );
    drop(store);
    let history = state.handle("history.list", &json!({})).unwrap();
    assert_eq!(history["clips"][0]["id"], id.to_string());
    assert_eq!(history["clips"].as_array().unwrap().len(), 2);
    #[cfg(any(linux_x11, linux_wayland, macos_backend))]
    assert!(state.self_writes.lock().unwrap().should_suppress_from(
        &clipmonger_core::hash::content_hash(&[(
            "text/plain;charset=utf-8".into(),
            "STRASSE Ǆ".as_bytes().to_vec()
        )]),
        None,
        state.self_write_now(),
        Some("test")
    ));
    state
        .paste_execute_with(&json!({"clip":id}), |_, payloads| {
            assert_eq!(payloads, original);
            Ok(json!({"pasted":true}))
        })
        .unwrap();
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn transformed_paste_rejects_nontext_and_unknown_transforms_before_delivery() {
    let path = std::env::temp_dir().join(format!("transform-errors-{}", uuid::Uuid::now_v7()));
    let state = DaemonState::new(Store::open(&path).unwrap());
    let IngestOutcome::Stored(id) = state
        .ingest_capture_id(
            "test",
            false,
            &[("image/png".into(), vec![0x89, b'P'])],
            false,
        )
        .unwrap()
    else {
        panic!("stored picture")
    };
    for (transform, code, message) in [
        (json!("plain"), "invalid", "no text to transform"),
        (json!("unknown"), "bad_params", "unknown transform"),
        (json!(false), "bad_params", "unknown transform"),
        (json!(null), "bad_params", "unknown transform"),
    ] {
        let error = state
            .paste_execute_with(&json!({"clip":id,"transform":transform}), |_, _| {
                panic!("invalid transform must not deliver")
            })
            .unwrap_err();
        assert_eq!(error.code, code);
        assert_eq!(error.message, message);
    }
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn transforms_file_paths_without_retaining_rich_payloads() {
    let files = [(
        "text/uri-list".into(),
        b"file:///tmp/My%20Notes.txt\r\n".to_vec(),
    )];
    let transformed =
        paste_transforms::transform_payloads(&files, &json!({"transform":"upper"})).unwrap();
    let path = if cfg!(windows) {
        "\\TMP\\MY NOTES.TXT"
    } else {
        "/TMP/MY NOTES.TXT"
    };
    assert_eq!(
        &*transformed,
        [("text/plain;charset=utf-8".into(), path.as_bytes().to_vec())]
    );
    assert!(matches!(
        paste_transforms::transform_payloads(&files, &json!({})).unwrap(),
        std::borrow::Cow::Borrowed(_)
    ));
}

#[test]
fn transformed_paste_rejects_empty_results_before_delivery() {
    let path = std::env::temp_dir().join(format!("transform-empty-{}", uuid::Uuid::now_v7()));
    let mut cfg = clipmonger_core::Config::default();
    cfg.monitor.drop_blank = false;
    let state = DaemonState::with_config(Store::open(&path).unwrap(), cfg);
    let original = [("text/plain".into(), b" \r\n ".to_vec())];
    let IngestOutcome::Stored(id) = state
        .ingest_capture_id("test", false, &original, false)
        .unwrap()
    else {
        panic!("stored whitespace")
    };
    for transform in ["trim", "one_line", "no_blank_lines"] {
        let error = state
            .paste_execute_with(&json!({"clip":id,"transform":transform}), |_, _| {
                panic!("empty result must not deliver")
            })
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "nothing to paste after the transform");
    }
    assert_eq!(
        state
            .store_read()
            .unwrap()
            .as_ref()
            .unwrap()
            .get_clip(id)
            .unwrap()
            .unwrap()
            .1,
        original
    );
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn transformed_paste_checks_unknown_clip_then_oversize_before_bad_transform() {
    let path = std::env::temp_dir().join(format!("transform-order-{}", uuid::Uuid::now_v7()));
    let mut cfg = clipmonger_core::Config::default();
    cfg.monitor.max_bytes = 4;
    let state = DaemonState::with_config(Store::open(&path).unwrap(), cfg);
    let entries = [OversizeEntry {
        mime: "text/plain".into(),
        bytes_hint: Some(5),
    }];
    let IngestOutcome::Stored(id) = state
        .ingest_oversize_id("test", &entries, now_ms(), || Ok(42), false)
        .unwrap()
    else {
        panic!("stored oversize metadata")
    };
    for params in [
        json!({"clip":id}),
        json!({"clip":id,"transform":"plain"}),
        json!({"clip":id,"transform":"unknown"}),
    ] {
        let error = state.handle("paste.execute", &params).unwrap_err();
        assert_eq!(error.code, "unavailable");
        assert_eq!(
            error.message,
            "paste.execute: clip has no pasteable payload (too large)"
        );
    }
    let error = state
        .handle(
            "paste.execute",
            &json!({"clip":uuid::Uuid::now_v7(),"transform":"unknown"}),
        )
        .unwrap_err();
    assert_eq!(error.code, "backend");
    assert_eq!(error.message, "paste.execute: unknown clip");
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}
