use std::process::{Command, Stdio};

#[test]
fn add_arguments_and_empty_stdin() {
    for args in [
        vec!["add", "--help"],
        vec!["add", "--mime", "image/png", "--help"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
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
            ("config.get", json!({"config":4})),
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
            ("config.get", json!({"config":4})),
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
            ("config.get", Ok(json!({"config":10}))),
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
