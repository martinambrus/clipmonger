use clipmonger_core::Config;
use std::fs;

#[test]
fn save_replaces_an_existing_file_with_a_private_complete_file() {
    let dir = std::env::temp_dir().join(format!("config-atomic-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, b"old bytes").unwrap();
    #[cfg(unix)]
    let old_inode = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&path).unwrap().ino()
    };
    let mut config = Config::default();
    config.history.max_items = 17;
    config.save(&path).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        config.to_toml().unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_ne!(
            metadata.ino(),
            old_inode,
            "save must replace the file rather than truncate it"
        );
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn failed_save_in_read_only_directory_preserves_old_bytes() {
    use std::os::unix::fs::PermissionsExt;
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
    let dir = std::env::temp_dir().join(format!("config-atomic-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    let raw = b"# original bytes\n[history]\nmax_items=17\n";
    fs::write(&path, raw).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let result = Config::default().save(&path);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let bytes = fs::read(&path).unwrap();
    let entries = fs::read_dir(&dir).unwrap().count();
    fs::remove_dir_all(&dir).unwrap();
    assert!(result.is_err());
    assert_eq!(bytes, raw);
    assert_eq!(entries, 1, "no partial staging file is left behind");
}

#[cfg(unix)]
#[test]
fn read_only_config_is_not_replaced_in_a_writable_directory() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if std::process::Command::new("id")
        .arg("-u")
        .output()
        .unwrap()
        .stdout
        == b"0\n"
    {
        eprintln!("skipped: root bypasses file permissions");
        return;
    }
    let dir = std::env::temp_dir().join(format!("config-readonly-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    let raw = b"[history]\nmax_items=17\n";
    fs::write(&path, raw).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let inode = fs::metadata(&path).unwrap().ino();
    let result = Config::default().save(&path);
    let bytes = fs::read(&path).unwrap();
    let metadata = fs::metadata(&path).unwrap();
    let entries = fs::read_dir(&dir).unwrap().count();
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        result.is_err(),
        "owner read-only files must not be replaced"
    );
    assert_eq!(bytes, raw);
    assert_eq!(metadata.ino(), inode);
    assert_eq!(metadata.permissions().mode() & 0o777, 0o400);
    assert_eq!(entries, 1);
}

#[test]
fn write_access_probe_does_not_change_or_create_a_config() {
    use clipmonger_core::config_stage::ConfigStage;
    let dir = std::env::temp_dir().join(format!("config-probe-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    ConfigStage::check_target(&path).unwrap();
    assert!(
        !path.exists(),
        "checking a missing config must not create it"
    );
    fs::write(&path, b"original bytes").unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    ConfigStage::check_target(&path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert_eq!(fs::read(&path).unwrap(), b"original bytes");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        if fs::OpenOptions::new().write(true).open(&path).is_err() {
            let error = ConfigStage::check_target(&path).unwrap_err();
            assert_eq!(
                error.to_string(),
                "config.toml is read-only; check its permissions"
            );
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn commit_keeps_success_after_replacement_when_directory_sync_is_denied() {
    use clipmonger_core::config_stage::ConfigStage;
    use std::os::unix::fs::PermissionsExt;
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
    let dir = std::env::temp_dir().join(format!("config-sync-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, b"original bytes").unwrap();
    let stage = ConfigStage::create(&path, b"new bytes").unwrap();
    // Rename needs write and search access; opening the directory needs read access.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
    let cannot_sync = fs::File::open(&dir).is_err();
    let result = stage.commit();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let bytes = fs::read(&path).unwrap();
    let entries = fs::read_dir(&dir).unwrap().count();
    fs::remove_dir_all(dir).unwrap();
    assert!(cannot_sync, "the directory must refuse opening for sync");
    assert!(
        result.is_ok(),
        "a visible replacement must remain successful"
    );
    assert_eq!(bytes, b"new bytes");
    assert_eq!(entries, 1, "no staging file is left behind");
}

#[cfg(target_os = "linux")]
#[test]
fn busy_config_probe_reports_the_os_kind_without_changing_the_file() {
    use clipmonger_core::config_stage::ConfigStage;
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let dir = std::env::temp_dir().join(format!("config-busy-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
    let before = fs::metadata(&path).unwrap();
    let ready = dir.join("ready");
    let mut command = Command::new(&path);
    command
        .args(["--exact", "busy_config_probe_child", "--ignored"])
        .env("CLIPMONGER_PROBE_READY", &ready);
    // Another test's fork can briefly inherit the copy's writable descriptor.
    let mut attempts = 0;
    let mut child = loop {
        match command.spawn() {
            Ok(child) => break child,
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 4 =>
            {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => panic!("could not start busy-config helper: {error}"),
        }
    };
    let start = Instant::now();
    while !ready.exists() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let os_error = fs::OpenOptions::new().write(true).open(&path).unwrap_err();
    let error = ConfigStage::check_target(&path).unwrap_err();
    child.kill().unwrap();
    child.wait().unwrap();
    let after = fs::metadata(&path).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(error.kind(), os_error.kind());
    assert!(error
        .to_string()
        .contains("could not be opened for writing"));
    assert!(error
        .to_string()
        .contains(&format!("{:?}", os_error.kind())));
    assert!(!error.to_string().contains("read-only"));
    assert_eq!(before.len(), after.len());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "owned executable write-probe helper"]
fn busy_config_probe_child() {
    fs::write(
        std::env::var_os("CLIPMONGER_PROBE_READY").unwrap(),
        b"ready",
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(10));
}

#[cfg(windows)]
#[test]
fn sharing_violation_is_not_reported_as_read_only() {
    use clipmonger_core::config_stage::ConfigStage;
    use std::os::windows::fs::OpenOptionsExt;
    let dir = std::env::temp_dir().join(format!("config-shared-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, b"original bytes").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let os_error = fs::OpenOptions::new().write(true).open(&path).unwrap_err();
    let error = ConfigStage::check_target(&path).unwrap_err();
    drop(held);
    assert!(error
        .to_string()
        .contains("could not be opened for writing"));
    assert_eq!(error.kind(), std::io::ErrorKind::ResourceBusy);
    assert!(error
        .to_string()
        .contains(&format!("{:?}", os_error.kind())));
    assert_eq!(fs::read(&path).unwrap(), b"original bytes");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn effective_config_serialization_and_save_keep_environment_overrides_out() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "effective_config_save_child", "--ignored"])
        .env("CLIPMONGER_HISTORY_MAX_ITEMS", "777")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "owned environment-isolated helper"]
fn effective_config_save_child() {
    let dir = std::env::temp_dir().join(format!("config-env-save-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, b"[history]\nmax_items=17\nmax_images=5\n").unwrap();
    let effective = Config::load(&path).unwrap();
    assert_eq!(effective.history.max_items, 777);
    // Both public serialization paths must use the file's own values.
    let text = effective.to_toml().unwrap();
    effective.save(&path).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    for text in [text, saved] {
        let file: toml::Table = text.parse().unwrap();
        assert_eq!(file["history"]["max_items"].as_integer(), Some(17));
        assert_eq!(file["history"]["max_images"].as_integer(), Some(5));
    }
}

fn run_effective_config_edit_child(edit: &str) {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "effective_config_edit_child", "--ignored"])
        .env("CLIPMONGER_HISTORY_MAX_ITEMS", "777")
        .env("CONFIG_ENV_EDIT", edit)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn effective_config_save_preserves_unrelated_edits() {
    run_effective_config_edit_child("unrelated");
}

#[test]
fn effective_config_save_preserves_overridden_key_edits() {
    run_effective_config_edit_child("overridden");
}

#[test]
fn effective_config_reapply_preserves_edits() {
    run_effective_config_edit_child("reapply");
}

#[test]
#[ignore = "owned environment-isolated helper"]
fn effective_config_edit_child() {
    let dir = std::env::temp_dir().join(format!("config-env-edit-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, b"[history]\nmax_items=17\nmax_images=5\n").unwrap();
    let mut effective = Config::load(&path).unwrap();
    assert_eq!(effective.history.max_items, 777);
    let edit = std::env::var("CONFIG_ENV_EDIT").unwrap();
    let expected_items = if edit == "unrelated" { 17 } else { 29 };
    if edit != "unrelated" {
        effective.history.max_items = 29;
    }
    effective.popup.hotkey = "ctrl+alt+j".into();
    if edit == "reapply" {
        effective.apply_env();
        effective.apply_env();
        assert_eq!(effective.history.max_items, 777);
        assert_eq!(effective.popup.hotkey, "ctrl+alt+j");
    }
    let text = effective.to_toml().unwrap();
    effective.save(&path).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    for text in [text, saved] {
        let file: toml::Table = text.parse().unwrap();
        assert_eq!(
            file["history"]["max_items"].as_integer(),
            Some(expected_items)
        );
        assert_eq!(file["history"]["max_images"].as_integer(), Some(5));
        assert_eq!(file["popup"]["hotkey"].as_str(), Some("ctrl+alt+j"));
    }
    if edit == "reapply" {
        std::env::remove_var("CLIPMONGER_HISTORY_MAX_ITEMS");
        effective.apply_env();
        assert_eq!(effective.history.max_items, 29);
        assert_eq!(effective.popup.hotkey, "ctrl+alt+j");
        assert!(effective.env_source.is_none());
    }
    fs::remove_dir_all(&dir).unwrap();
}
