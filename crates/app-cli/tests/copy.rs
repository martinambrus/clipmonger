use std::process::Command;

#[test]
fn copy_commands_require_an_id() {
    for command in ["copy", "copy-permanent"] {
        let help = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
            .args(["--profile-dir", "unused", command, "--help"])
            .output()
            .unwrap();
        assert!(
            help.status.success(),
            "{}",
            String::from_utf8_lossy(&help.stderr)
        );
        assert!(String::from_utf8_lossy(&help.stdout).contains("<ID>"));
        let missing = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
            .args(["--profile-dir", "unused", command])
            .output()
            .unwrap();
        assert_eq!(missing.status.code(), Some(2));
    }
}

#[cfg(unix)]
mod support;

#[cfg(unix)]
#[test]
fn copy_requests_clipboard_delivery_for_history_and_permanent() {
    use serde_json::json;
    for (command, method, key) in [
        ("copy", "paste.execute", "clip"),
        ("copy-permanent", "permanent.exec", "id"),
    ] {
        let (output, requests) = support::run(
            &[command, "chosen-id"],
            &[],
            vec![
                ("status", json!({"paste_params":["transform","deliver"]})),
                (method, json!({"copied":true})),
            ],
        );
        assert!(output.status.success());
        assert_eq!(
            requests[2]["params"],
            json!({key:"chosen-id","deliver":"clipboard"})
        );
    }
}

/// An older service ignores `deliver` and pastes into the focused window.
#[cfg(unix)]
#[test]
fn copy_is_not_sent_to_a_service_that_would_paste_instead() {
    use clipmonger_ipc::proto::IpcError;
    use serde_json::json;
    for command in ["copy", "copy-permanent"] {
        for (status, said) in [
            (Ok(json!({"up":true})), "older"),
            (Ok(json!({"paste_params":["transform"]})), "older"),
            (
                Err(IpcError::new("unavailable", "gone".to_string())),
                "gone",
            ),
        ] {
            let (output, requests) =
                support::run_with_replies(&[command, "chosen-id"], &[], vec![("status", status)]);
            let methods: Vec<_> = requests.iter().map(|r| r["method"].clone()).collect();
            assert_eq!(methods, ["hello", "status"]);
            assert_eq!(output.status.code(), Some(1));
            assert_eq!(String::from_utf8_lossy(&output.stdout), "");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(said), "{said:?} in {stderr}");
        }
    }
}
