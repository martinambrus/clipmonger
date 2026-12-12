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
            vec![(method, json!({"copied":true}))],
        );
        assert!(output.status.success());
        assert_eq!(
            requests[1]["params"],
            json!({key:"chosen-id","deliver":"clipboard"})
        );
    }
}
