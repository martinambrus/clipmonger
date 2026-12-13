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

#[cfg(unix)]
#[test]
fn directory_sync_failure_refuses_save_and_logs_backup_failure() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "directory_sync_failure_child", "--ignored"])
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(unix)]
#[test]
#[ignore = "owned runtime-log child"]
fn directory_sync_failure_child() {
    use clipmonger_core::{
        config_stage::ConfigStage,
        runtime_log::{self, Role},
        Config, Store,
    };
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
    let dir = std::env::temp_dir().join(format!("config-backup-sync-{}", uuid::Uuid::now_v7()));
    let state = DaemonState::new(Store::open(&dir).unwrap());
    state.set_profile_dir(&dir);
    runtime_log::init_global(&dir, Role::Daemon).unwrap();
    let path = dir.join("config.toml");
    let raw = b"[history]\nmax_items=17\nmax_images='typo'\n";
    fs::write(&path, raw).unwrap();
    state.set_config(Config::load(&path).unwrap());
    let before = state.handle("config.get", &json!({})).unwrap();
    // Backup writing and staging still work when opening the parent for sync is denied.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
    let cannot_sync = fs::File::open(&dir).is_err();
    let writable = ConfigStage::create(&path, b"probe").is_ok();
    let result = state.handle("config.set", &json!({"key":"history.max_images","value":7}));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(cannot_sync, "the directory must refuse opening for sync");
    assert!(writable, "file write and sync must succeed independently");
    let error = result.unwrap_err();
    assert!(error
        .message
        .contains("could not preserve the original file"));
    assert_eq!(fs::read(&path).unwrap(), raw);
    assert_eq!(state.handle("config.get", &json!({})).unwrap(), before);
    assert!(!fs::read_dir(&dir).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("config.toml.broken-")));
    let records = runtime_log::global_tail(&dir, Role::Daemon, 10).unwrap();
    assert!(records.iter().any(|line| {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        record["event"] == "config.backup_failed" && record["class"] == "io"
    }));
    // A failed sync must leave preservation pending so a later save can retry.
    state
        .handle("config.set", &json!({"key":"history.max_images","value":7}))
        .unwrap();
    let after = state.handle("config.get", &json!({})).unwrap();
    let backup = after["broken_backup"].as_str().unwrap();
    assert_eq!(fs::read(dir.join(backup)).unwrap(), raw);
    assert_eq!(Config::load(&path).unwrap().history.max_images, 7);
    drop(state);
    fs::remove_dir_all(dir).unwrap();
}
