//! `unlock`, `lock`, `encryption status` and `add` against a scripted daemon.

#![cfg(unix)]

mod support;

use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

fn stdout(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn unlock_takes_one_line_of_stdin() {
    for input in [
        "correct horse\nnext line\n",
        "correct horse\r\n",
        "correct horse",
    ] {
        let (output, requests) = support::run(
            &["unlock"],
            input.as_bytes(),
            vec![("encryption.unlock", json!({"unlocked": true}))],
        );
        assert!(output.status.success(), "{input:?}: {output:?}");
        assert_eq!(requests.len(), 2, "{input:?}");
        assert_eq!(
            requests[1]["params"],
            json!({"passphrase": "correct horse"})
        );
        assert_eq!(stdout(&output), json!({"unlocked": true}));
    }
}

#[test]
fn unlock_says_when_the_passphrase_is_wrong_and_never_repeats_it() {
    let (output, _) = support::run(
        &["unlock"],
        b"correct horse\n",
        vec![(
            "encryption.unlock",
            json!({"unlocked": false, "error": "wrong_passphrase", "message": "x", "retry_after_ms": 1500}),
        )],
    );
    assert_eq!(output.status.code(), Some(1));
    let said = String::from_utf8_lossy(&output.stderr);
    assert_eq!(said.trim(), "wrong passphrase; try again in 2 s");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
}

#[test]
fn unlock_without_a_line_sends_nothing() {
    for input in ["", "\n"] {
        let (output, requests) = support::run(&["unlock"], input.as_bytes(), Vec::new());
        assert_eq!(output.status.code(), Some(2), "{input:?}");
        assert_eq!(requests.len(), 1, "only the hello: {requests:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "no passphrase on stdin"
        );
    }
}

#[test]
fn there_is_no_passphrase_argument() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
        .args(["--profile-dir", "unused", "unlock", "correct horse"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn lock_and_status_print_the_reply() {
    let (output, _) = support::run(
        &["lock"],
        &[],
        vec![("encryption.lock", json!({"locked": true}))],
    );
    assert_eq!(stdout(&output), json!({"locked": true}));
    let status = json!({"encryption": "on", "locked": true, "reason": "encrypted"});
    let (output, _) = support::run(
        &["encryption", "status"],
        &[],
        vec![("encryption.status", status.clone())],
    );
    assert!(output.status.success());
    assert_eq!(stdout(&output), status);
}

fn locked() -> IpcError {
    IpcError::new("locked", "the history is locked".into())
}

#[test]
fn add_while_locked_says_nothing_was_added() {
    let config = json!({"config": {"max_bytes": 1024, "format_limits": {}}});
    let (output, _) = support::run_with_replies(
        &["add"],
        b"text",
        vec![
            ("config.get", Ok(config)),
            ("blob.put", Ok(json!({}))),
            ("history.add", Err(locked())),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "the history is locked; nothing was added (unlock it with the unlock command)"
    );
}

#[test]
fn another_command_on_a_locked_history_names_the_way_out() {
    let (output, _) =
        support::run_with_replies(&["list"], &[], vec![("history.list", Err(locked()))]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "the history is locked; unlock it with the unlock command"
    );
}
