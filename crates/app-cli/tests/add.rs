use std::process::{Command, Stdio};

#[test]
fn add_arguments_and_empty_stdin() {
    for args in [
        vec!["add", "--help"],
        vec!["add", "--mime", "image/png", "--help"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
            .env("LC_ALL", "C")
            .env_remove("LANGUAGE")
            .args(["--profile-dir", "/nonexistent/cli-add-test"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .args(["--profile-dir", "/nonexistent/cli-add-test", "add"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("empty stdin"));
}

#[cfg(unix)]
mod support;

#[cfg(unix)]
#[test]
fn add_uploads_binary_and_prints_daemon_id() {
    use serde_json::json;
    let (output, requests) = support::run(
        &["add", "--mime", "image/png"],
        &[0, 255, 1, 2],
        vec![
            (
                "config.get",
                json!({"config":{"max_bytes":4,"format_limits":{}}}),
            ),
            ("blob.put", json!({"ok":true})),
            ("history.add", json!({"id":"stored-id"})),
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        json!({"id":"stored-id"})
    );
    assert_eq!(requests[2]["params"]["data_b64"], "AP8BAg==");
    assert_eq!(requests[3]["params"]["bytes"], 4);
    assert_eq!(
        requests[2]["params"]["clip"],
        requests[3]["params"]["upload"]
    );
}

#[cfg(unix)]
#[test]
fn add_oversize_uploads_metadata_without_bytes() {
    use serde_json::json;
    let (output, requests) = support::run(
        &["add"],
        b"123456",
        vec![
            (
                "config.get",
                json!({"config":{"max_bytes":4,"format_limits":{}}}),
            ),
            ("history.add", json!({"id":"stub-id"})),
        ],
    );
    assert!(output.status.success());
    assert_eq!(requests[2]["params"]["bytes"], 5);
    assert_eq!(requests[2]["params"]["mime"], "text/plain;charset=utf-8");
    assert!(requests[2]["params"].get("upload").is_none());
}

#[test]
fn bad_mime_is_rejected_before_connecting_or_uploading() {
    let output = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .args([
            "--profile-dir",
            "/nonexistent/cli-add-test",
            "add",
            "--mime",
            "text",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("mime"));
}

#[cfg(unix)]
#[test]
fn add_refusal_exits_one_and_prints_reason_on_stderr() {
    use serde_json::json;
    let (output, _) = support::run_with_replies(
        &["add"],
        b"secret",
        vec![
            (
                "config.get",
                Ok(json!({"config":{"max_bytes":10,"format_limits":{}}})),
            ),
            ("blob.put", Ok(json!({"ok":true}))),
            (
                "history.add",
                Err(clipmonger_ipc::proto::IpcError::new(
                    "refused",
                    "history.add: pattern".into(),
                )),
            ),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert!(String::from_utf8_lossy(&output.stderr).contains("refused: history.add: pattern"));
}

#[cfg(unix)]
#[test]
fn add_class_limit_bounds_stdin_and_sends_only_refusal_metadata() {
    use serde_json::json;
    for (mime, class) in [
        ("text/plain;charset=utf-8", "text"),
        ("image/png", "image"),
        ("text/html", "html"),
    ] {
        let (output, requests) = support::run_with_replies(
            &["add", "--mime", mime],
            b"1234567890123456",
            vec![
                (
                    "config.get",
                    Ok(json!({"config":{"max_bytes":64,"format_limits":{class:4}}})),
                ),
                (
                    "history.add",
                    Err(clipmonger_ipc::proto::IpcError::new(
                        "refused",
                        "history.add: over the size limit for this format".into(),
                    )),
                ),
            ],
        );
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, Vec::<u8>::new());
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("refused: history.add: over the size limit for this format"));
        assert_eq!(requests[1]["params"]["key"], "monitor");
        assert_eq!(requests[2]["params"]["bytes"], 5);
        assert!(requests[2]["params"].get("upload").is_none());
    }
}

#[cfg(unix)]
#[test]
fn add_class_limit_keeps_boundary_zero_and_other_class_inputs() {
    use serde_json::json;
    for (class, limit) in [("image", 4), ("image", 0), ("text", 1)] {
        let (output, requests) = support::run(
            &["add", "--mime", "image/png"],
            &[0, 255, 1, 2],
            vec![
                (
                    "config.get",
                    json!({"config":{"max_bytes":4,"format_limits":{class:limit}}}),
                ),
                ("blob.put", json!({"ok":true})),
                ("history.add", json!({"id":"stored-id"})),
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(requests[2]["params"]["data_b64"], "AP8BAg==");
    }
}

#[cfg(unix)]
#[test]
fn add_class_limit_above_max_and_missing_format_limits_keep_size_cap() {
    use serde_json::json;
    for monitor in [
        json!({"max_bytes":4,"format_limits":{"text":100}}),
        json!({"max_bytes":4}),
    ] {
        let (output, requests) = support::run(
            &["add"],
            b"123456",
            vec![
                ("config.get", json!({"config":monitor})),
                ("history.add", json!({"id":"stub-id"})),
            ],
        );
        assert!(output.status.success());
        assert_eq!(requests[2]["params"]["bytes"], 5);
        assert!(requests[2]["params"].get("upload").is_none());
    }
}

#[cfg(unix)]
#[test]
fn add_config_failure_stops_before_upload() {
    let (output, requests) = support::run_with_replies(
        &["add"],
        b"123456",
        vec![(
            "config.get",
            Err(clipmonger_ipc::proto::IpcError::new(
                "unavailable",
                "config unavailable".into(),
            )),
        )],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(requests.len(), 2);
    assert!(String::from_utf8_lossy(&output.stderr).contains("config unavailable"));
}
