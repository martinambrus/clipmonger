use std::process::Command;

#[test]
fn config_get_accepts_optional_key_and_rejects_set() {
    for args in [
        vec!["config", "get", "--help"],
        vec!["config", "get", "monitor.max_bytes", "--help"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
            .args(["--profile-dir", "unused"])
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
        .args(["--profile-dir", "unused", "config", "set", "x", "y"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[cfg(unix)]
mod support;

#[cfg(unix)]
#[test]
fn config_get_prints_values_and_unknown_key_is_exit_one() {
    use serde_json::json;
    for (args, value) in [
        (vec!["config", "get"], json!({"monitor":{"max_bytes":4}})),
        (vec!["config", "get", "monitor.max_bytes"], json!(4)),
    ] {
        let (output, _) = support::run(&args, &[], vec![("config.get", json!({"config":value}))]);
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
            value
        );
    }
    let (output, _) = support::run(
        &["config", "get", "unknown.key"],
        &[],
        vec![
            ("config.get", json!({"config":null})),
            ("config.get", json!({"config":{"monitor":{}}})),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown config key"));
}

#[cfg(unix)]
#[test]
fn config_get_accepts_a_known_nullable_value() {
    use serde_json::json;
    let (output, _) = support::run(
        &["config", "get", "nullable"],
        &[],
        vec![
            ("config.get", json!({"config":null})),
            ("config.get", json!({"config":{"nullable":null}})),
        ],
    );
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "null");
}
