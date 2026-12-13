#[cfg(unix)]
#[test]
fn backup_failure_refuses_a_write_that_would_otherwise_succeed() {
    use clipmonger_core::{Config, Store};
    use clipmonger_daemon::DaemonState;
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt};
    if std::process::Command::new("id")
        .arg("-u")
        .output()
        .unwrap()
        .stdout
        == b"0\n"
    {
        eprintln!("skipped: root bypasses directory permissions");
        return;
    }
    let dir = std::env::temp_dir().join(format!("config-write-{}", uuid::Uuid::now_v7()));
    let state = DaemonState::new(Store::open(&dir).unwrap());
    state.set_profile_dir(&dir);
    let path = dir.join("config.toml");
    let raw = b"[history]\nmax_items=17\nmax_images='typo'\n";
    fs::write(&path, raw).unwrap();
    state.set_config(Config::load(&path).unwrap_or_default());
    let before = state.handle("config.get", &json!({})).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
    // Staging needs directory access; preserving the original needs read access.
    let probe = clipmonger_core::config_stage::ConfigStage::create(&path, b"probe");
    let writable = probe.is_ok();
    drop(probe);
    let result = state.handle("config.set", &json!({"key":"history.max_images","value":7}));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let after_bytes = fs::read(&path).unwrap();
    let after = state.handle("config.get", &json!({})).unwrap();
    drop(state);
    fs::remove_dir_all(&dir).unwrap();
    assert!(writable, "staging must succeed independently of the backup");
    let error = result.unwrap_err();
    assert!(
        error
            .message
            .contains("could not preserve the original file"),
        "{}",
        error.message
    );
    assert_eq!(after_bytes, raw);
    assert_eq!(after, before);
}
