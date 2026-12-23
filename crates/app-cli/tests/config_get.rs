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
        let mut replies = vec![("config.get", json!({"config":value}))];
        if args.len() > 2 {
            replies.push(("config.get", json!({"config":{},"load_problems":[]})));
        }
        let (output, _) = support::run(&args, &[], replies);
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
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

#[cfg(unix)]
#[test]
fn config_get_warns_about_load_problems_on_stderr() {
    use serde_json::{json, Value};
    let full = json!({
        "config": {"monitor": {"max_bytes": 4}},
        "load_problems": [
            {"key": "monitor.max_bytes", "reason": "invalid type"},
            {"key": "config.toml", "reason": "unreadable"},
        ],
        "save_blocked": "link",
        "broken_backup": "config.toml.broken-1",
        "warned_newer_version": true,
    });
    let keyed = json!({"config": 4});
    for (args, replies, value) in [
        (
            vec!["config", "get"],
            vec![("config.get", full.clone())],
            full["config"].clone(),
        ),
        (
            vec!["config", "get", "monitor.max_bytes"],
            vec![("config.get", keyed), ("config.get", full.clone())],
            json!(4),
        ),
    ] {
        let (output, _) = support::run(&args, &[], replies);
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            value
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        for part in [
            "monitor.max_bytes: invalid type",
            "all settings use their defaults",
            "config.toml is a link",
            "config.toml.broken-1",
            "newer version",
        ] {
            assert!(stderr.contains(part), "{part:?} in {stderr}");
        }
    }
    for (state, part) in [
        ("invalid", "not a normal file"),
        ("read_only", "read-only"),
        ("unwritable", "could not be opened for writing"),
        ("unreadable", "cannot be read"),
    ] {
        let reply = json!({"config": {}, "load_problems": [], "save_blocked": state});
        let (output, _) = support::run(&["config", "get"], &[], vec![("config.get", reply)]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(part), "{state}: {stderr}");
    }
}

#[cfg(unix)]
#[test]
fn config_get_says_what_stands_in_for_an_unreadable_file() {
    use serde_json::json;
    for (using, effect) in [
        ("last_good", "the last readable settings are in use"),
        ("nothing", "no copies are stored until it is fixed"),
    ] {
        let reply = json!({
            "config": {},
            "load_problems": [{"key": "config.toml", "reason": "invalid TOML"}],
            "file_fallback": using,
            "config_path": "/p/config.toml",
        });
        let (output, _) = support::run(&["config", "get"], &[], vec![("config.get", reply)]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "warning: /p/config.toml could not be loaded (invalid TOML); {effect}"
            )),
            "{stderr}"
        );
    }
}
