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
    ConfigStage::check_target(&path).unwrap();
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
