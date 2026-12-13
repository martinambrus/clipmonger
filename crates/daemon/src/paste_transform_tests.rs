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
    state
        .ingest_capture_id(
            "test",
            false,
            &[("text/plain".into(), b"newer".to_vec())],
            false,
        )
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
    for (transform, message) in [
        (json!("plain"), "no text to transform"),
        (json!("unknown"), "unknown transform"),
        (json!(false), "unknown transform"),
        (json!(null), "unknown transform"),
    ] {
        let error = state
            .paste_execute_with(&json!({"clip":id,"transform":transform}), |_, _| {
                panic!("invalid transform must not deliver")
            })
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, message);
    }
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn transforms_file_paths_and_empty_results_without_retaining_rich_payloads() {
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
    let blank = [("text/plain".into(), b" \r\n ".to_vec())];
    let transformed =
        paste_transforms::transform_payloads(&blank, &json!({"transform":"trim"})).unwrap();
    assert_eq!(
        &*transformed,
        [("text/plain;charset=utf-8".into(), Vec::new())]
    );
    assert!(matches!(
        paste_transforms::transform_payloads(&files, &json!({})).unwrap(),
        std::borrow::Cow::Borrowed(_)
    ));
}
