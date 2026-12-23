use clipmonger_core::{Config, Store};
use clipmonger_daemon::DaemonState;
use serde_json::json;
use std::{fs, path::PathBuf};

struct Profile {
    dir: PathBuf,
    state: DaemonState,
}
impl Profile {
    fn new(raw: &[u8]) -> Self {
        let dir = std::env::temp_dir().join(format!("config-safe-{}", uuid::Uuid::now_v7()));
        let state = DaemonState::new(Store::open(&dir).unwrap());
        state.set_profile_dir(&dir);
        fs::write(dir.join("config.toml"), raw).unwrap();
        state.set_config(Config::load(&dir.join("config.toml")).unwrap_or_default());
        Self { dir, state }
    }
    fn set(&self, n: u64) -> Result<serde_json::Value, clipmonger_ipc::proto::IpcError> {
        self.state
            .handle("config.set", &json!({"key":"history.max_images","value":n}))
    }
    fn status(&self) -> serde_json::Value {
        self.state.handle("config.get", &json!({})).unwrap()
    }
    fn backups(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.dir)
            .unwrap()
            .map(Result::unwrap)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.toml.broken-")
            })
            .map(|e| e.path())
            .collect()
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn first_edit_preserves_original_once_and_reports_problems() {
    for raw in [b"this is not [TOML".as_slice(), b"\xff\xfe", b"# keep these exact bytes\n[history]\nmax_items=17\nmax_images='typo'\n[popup]\nhotkey='ctrl+alt+j'\n"] {
        let profile = Profile::new(raw);
        let before = profile.status();
        assert_eq!(before["load_problems"].as_array().unwrap().len(), 1);
        assert!(before["broken_backup"].is_null());
        assert_eq!(profile.backups(), Vec::<PathBuf>::new());
        profile.set(7).unwrap();
        let backups = profile.backups();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), raw);
        let after = profile.status();
        assert_eq!(after["load_problems"], json!([]));
        assert_eq!(after["broken_backup"], backups[0].file_name().unwrap().to_str().unwrap());
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&backups[0]).unwrap().permissions().mode() & 0o777, 0o600);
        }
        profile.set(8).unwrap();
        assert_eq!(profile.backups(), backups);
        assert_eq!(fs::read(&backups[0]).unwrap(), raw);
        if raw.starts_with(b"#") {
            assert_eq!(profile.status()["config"]["history"]["max_items"], 17);
            assert_eq!(profile.status()["config"]["popup"]["hotkey"], "ctrl+alt+j");
        }
        assert_eq!(Config::load(&profile.dir.join("config.toml")).unwrap().history.max_images, 8);
    }
}

#[test]
fn clean_and_newer_configs_do_not_need_a_broken_backup() {
    let profile = Profile::new(b"config_version=99\n[history]\nmax_items=17\n");
    profile.set(7).unwrap();
    assert_eq!(profile.backups(), Vec::<PathBuf>::new());
    assert_eq!(profile.status()["load_problems"], json!([]));
    assert_eq!(profile.status()["warned_newer_version"], true);
}

#[test]
fn existing_backup_names_are_never_overwritten() {
    let profile = Profile::new(b"[history]\nmax_images='typo'\n");
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let existing: Vec<_> = (seconds..seconds + 60)
        .map(|s| {
            let path = profile.dir.join(format!("config.toml.broken-{s}"));
            fs::write(&path, b"older backup").unwrap();
            path
        })
        .collect();
    profile.set(7).unwrap();
    assert_eq!(profile.backups().len(), 61);
    for path in existing {
        assert_eq!(fs::read(path).unwrap(), b"older backup");
    }
}

#[test]
fn invalid_incoming_restore_config_keeps_current_settings_with_a_fixed_warning() {
    use std::io::{Read, Write};
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let archive = profile.dir.join("incoming.zip");
    profile
        .state
        .handle("backup.create", &json!({"dest":archive}))
        .unwrap();
    let mut source = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    let entries: Vec<_> = (0..source.len())
        .map(|i| {
            let mut entry = source.by_index(i).unwrap();
            let name = entry.name().unwrap().to_string();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (name, bytes)
        })
        .collect();
    drop(source);
    for invalid in ["private-bad-value [TOML".to_string()] {
        let mut output = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        for (name, bytes) in &entries {
            output
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            if name == "config.toml" {
                output.write_all(invalid.as_bytes()).unwrap();
            } else if name == "manifest.toml" {
                let manifest = std::str::from_utf8(bytes)
                    .unwrap()
                    .lines()
                    .filter(|line| {
                        !line.starts_with("config_bytes") && !line.starts_with("config_sha256")
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                output.write_all(manifest.as_bytes()).unwrap();
            } else {
                output.write_all(bytes).unwrap();
            }
        }
        output.finish().unwrap();
        let result = profile
            .state
            .handle("backup.restore", &json!({"src":archive}))
            .unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["config_warning"], json!({"code":"unreadable"}));
        assert!(!result.to_string().contains("private-bad-value"));
        assert_eq!(profile.status()["config"]["history"]["max_items"], 17);
        assert_eq!(
            fs::read(profile.dir.join("config.toml")).unwrap(),
            b"[history]\nmax_items=17\n"
        );
        assert!(profile.state.handle("history.list", &json!({})).is_ok());
    }
}

#[test]
fn valid_restore_preserves_a_broken_destination_before_replacing_it() {
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let archive = profile.dir.join("valid.zip");
    profile
        .state
        .handle("backup.create", &json!({"dest":archive}))
        .unwrap();
    let raw = b"[history]\nmax_items='typo'\n";
    fs::write(profile.dir.join("config.toml"), raw).unwrap();
    profile
        .state
        .set_config(Config::load(&profile.dir.join("config.toml")).unwrap());
    profile
        .state
        .handle("backup.restore", &json!({"src":archive}))
        .unwrap();
    assert_eq!(profile.backups().len(), 1);
    assert_eq!(fs::read(&profile.backups()[0]).unwrap(), raw);
    assert_eq!(profile.status()["config"]["history"]["max_items"], 17);
    assert_eq!(profile.status()["load_problems"], json!([]));
}

#[test]
fn load_problem_logs_contain_keys_and_never_setting_values() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "load_problem_logs_child", "--ignored"])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "owned runtime-log child"]
fn load_problem_logs_child() {
    use clipmonger_core::runtime_log::{self, Role};
    let profile = Profile::new(b"[history]\nmax_items='private-invalid-value'\n[popup]\npaste_chords=[{app='private-program',chord='private-method'}]\n");
    runtime_log::init_global(&profile.dir, Role::Daemon).unwrap();
    Config::load(&profile.dir.join("config.toml")).unwrap();
    #[cfg(unix)]
    if !running_as_root() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            profile.dir.join("config.toml"),
            fs::Permissions::from_mode(0o200),
        )
        .unwrap();
        assert!(profile.set(7).is_err());
        fs::set_permissions(
            profile.dir.join("config.toml"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let archive = profile.dir.join("logged.zip");
    profile
        .state
        .handle("backup.create", &json!({"dest":archive}))
        .unwrap();
    profile
        .state
        .handle("backup.restore", &json!({"src":archive}))
        .unwrap();
    let records: Vec<serde_json::Value> = runtime_log::global_tail(&profile.dir, Role::Daemon, 10)
        .unwrap()
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for key in ["history.max_items", "popup.paste_chords[0]"] {
        assert_eq!(records.iter().filter(|r| r["key"] == key).count(), 2);
    }
    #[cfg(unix)]
    if !running_as_root() {
        let failure = records
            .iter()
            .find(|r| r["event"] == "config.backup_failed")
            .expect("backup failure is logged");
        assert_eq!(failure["class"], "io");
        assert!(failure["code"].is_string());
        for key in failure.as_object().unwrap().keys() {
            assert!(["ts", "sev", "event", "class", "code"].contains(&key.as_str()));
        }
    }
    let text = serde_json::to_string(&records).unwrap();
    for value in ["private-invalid-value", "private-program", "private-method"] {
        assert!(!text.contains(value));
    }
}

#[cfg(unix)]
fn running_as_root() -> bool {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .unwrap()
        .stdout
        == b"0\n"
}

#[cfg(unix)]
#[test]
fn unreadable_file_starts_with_defaults_but_refuses_edits() {
    use std::os::unix::fs::PermissionsExt;
    if running_as_root() {
        eprintln!("skipped: root bypasses file permissions");
        return;
    }
    let raw = b"[history]\nmax_items=17\n";
    let profile = Profile::new(raw);
    let path = profile.dir.join("config.toml");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let loaded = Config::load(&path);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let cfg = loaded.expect("unreadable config must not prevent startup");
    assert_eq!(cfg.load_problems[0].reason, "unreadable");
    profile.state.set_config(cfg);
    let before = profile.status();
    // Writing is allowed, so this refusal must come from preserving unreadable bytes.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
    assert_eq!(profile.status()["save_blocked"], "unreadable");
    let edit = profile.set(7);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let error = edit.unwrap_err();
    assert!(
        error
            .message
            .contains("could not preserve the original file"),
        "{}",
        error.message
    );
    assert_eq!(profile.backups(), Vec::<PathBuf>::new());
    assert_eq!(profile.status(), before);
    assert_eq!(fs::read(path).unwrap(), raw);
}

#[test]
fn removed_invalid_file_does_not_block_edits_or_create_a_later_backup() {
    let profile = Profile::new(b"[history]\nmax_items='typo'\n");
    fs::remove_file(profile.dir.join("config.toml")).unwrap();
    profile.set(7).expect("nothing remains to preserve");
    assert!(profile.status()["broken_backup"].is_null());
    assert_eq!(profile.backups(), Vec::<PathBuf>::new());
    profile.set(8).unwrap();
    assert!(
        profile.backups().is_empty(),
        "backup step was already completed"
    );
    assert_eq!(profile.status()["config"]["history"]["max_images"], 8);
}

#[test]
fn successful_edits_clear_only_the_key_and_its_children() {
    let profile = Profile::new(
        b"[history]\nmax_images='typo'\n[privacy]\ndenylist=['keep',5]\nstrict='no'\n",
    );
    let before = profile.status();
    assert!(profile
        .state
        .handle(
            "config.set",
            &json!({"key":"history.max_images","value":"bad"})
        )
        .is_err());
    assert_eq!(profile.status(), before);
    profile.set(7).unwrap();
    let after = profile.status();
    assert_eq!(after["load_problems"].as_array().unwrap().len(), 2);
    assert!(after["broken_backup"].is_string());
    profile
        .state
        .handle(
            "config.set",
            &json!({"key":"privacy.denylist","value":["keep"]}),
        )
        .unwrap();
    assert_eq!(
        profile.status()["load_problems"][0]["key"],
        "privacy.strict"
    );
    profile
        .state
        .handle(
            "config.set",
            &json!({"key":"privacy","value":{"strict":true}}),
        )
        .unwrap();
    assert_eq!(profile.status()["load_problems"], json!([]));
    assert!(profile.status()["broken_backup"].is_string());
    assert_eq!(profile.backups().len(), 1);
}

#[cfg(unix)]
#[test]
fn linked_config_refuses_plain_edits_with_an_actionable_message() {
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let path = profile.dir.join("config.toml");
    let external = profile.dir.with_extension("external-config");
    fs::rename(&path, &external).unwrap();
    std::os::unix::fs::symlink(&external, &path).unwrap();
    let before = profile.status();
    let result = profile.set(7);
    let bytes = fs::read(&external).unwrap();
    let linked = fs::symlink_metadata(&path)
        .unwrap()
        .file_type()
        .is_symlink();
    fs::remove_file(external).unwrap();
    let error = result.unwrap_err();
    assert!(error.message.contains("config.toml is a link; Clipmonger does not replace links. Edit the target file, or replace the link with a normal file."), "{}", error.message);
    assert_eq!(bytes, b"[history]\nmax_items=17\n");
    assert!(linked);
    assert_eq!(profile.status(), before);
}

#[test]
fn saving_a_section_child_clears_the_section_problem_only() {
    let profile = Profile::new(b"popup=5\n[history]\nmax_items='typo'\n");
    profile
        .state
        .handle(
            "config.set",
            &json!({"key":"popup.hotkey","value":"ctrl+alt+j"}),
        )
        .unwrap();
    assert_eq!(
        profile.status()["load_problems"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        profile.status()["load_problems"][0]["key"],
        "history.max_items"
    );
    assert!(profile.status()["broken_backup"].is_string());
}

#[test]
fn saving_a_shared_prefix_keeps_the_sibling_problem() {
    let profile = Profile::new(b"[popup.keys]\nx=5\n");
    assert_eq!(profile.status()["load_problems"][0]["key"], "popup.keys.x");
    profile
        .state
        .handle(
            "config.set",
            &json!({"key":"popup.key","value":"future-key"}),
        )
        .unwrap();
    assert_eq!(profile.status()["load_problems"][0]["key"], "popup.keys.x");
    profile
        .state
        .handle(
            "config.set",
            &json!({"key":"popup.keys","value":{"x":"escape"}}),
        )
        .unwrap();
    assert_eq!(profile.status()["load_problems"], json!([]));
    let status = profile.status();
    let backup = status["broken_backup"]
        .as_str()
        .expect("backup stays visible after repair");
    assert_eq!(
        fs::read(profile.dir.join(backup)).unwrap(),
        b"[popup.keys]\nx=5\n"
    );
}

#[cfg(unix)]
#[test]
fn read_only_invalid_config_is_refused_before_any_backup() {
    use std::os::unix::fs::PermissionsExt;
    if running_as_root() {
        eprintln!("skipped: root bypasses file permissions");
        return;
    }
    let raw = b"[history]\nmax_images='typo'\n";
    let profile = Profile::new(raw);
    let path = profile.dir.join("config.toml");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let error = profile.set(7).unwrap_err();
    assert!(
        error
            .message
            .contains("config.toml is read-only; check its permissions"),
        "{}",
        error.message
    );
    assert!(
        profile.backups().is_empty(),
        "a refused edit must not preserve a copy"
    );
    assert_eq!(profile.status()["save_blocked"], "read_only");
    assert!(profile.status()["broken_backup"].is_null());
    assert_eq!(fs::read(&path).unwrap(), raw);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        profile.status()["save_blocked"].is_null(),
        "status follows repaired permissions"
    );
}

#[cfg(unix)]
#[test]
fn linked_invalid_config_is_refused_without_copying_the_target() {
    for raw in [b"[history]\nmax_items='typo'\n".as_slice(), b"not [TOML"] {
        let profile = Profile::new(raw);
        let path = profile.dir.join("config.toml");
        let target = profile.dir.join("target.toml");
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let before = profile.status();
        assert_eq!(before["save_blocked"], "link");
        let error = profile.set(7).unwrap_err();
        assert!(error.message.contains("config.toml is a link; Clipmonger does not replace links. Edit the target file, or replace the link with a normal file."), "{}", error.message);
        assert!(
            profile.backups().is_empty(),
            "the link target must not be copied"
        );
        assert_eq!(fs::read(&target).unwrap(), raw);
        assert!(path.is_symlink());
        assert_eq!(profile.status(), before);
    }
}

fn restore_pattern_limit_backup(patterns: &[String], expected_key: &str, expected_reason: &str) {
    let raw = format!(
        "[privacy]\nignore_patterns={}\n",
        serde_json::to_string(patterns).unwrap()
    );
    let profile = Profile::new(raw.as_bytes());
    assert_eq!(
        profile.status()["load_problems"][0]["reason"],
        expected_reason
    );
    let archive = profile.dir.join("pattern-limits.zip");
    profile
        .state
        .handle("backup.create", &json!({"dest":archive}))
        .expect("this version can create this backup");
    profile.set(7).unwrap();
    assert_eq!(
        profile.backups().len(),
        1,
        "the destination already preserved an earlier file"
    );
    let path = profile.dir.join("config.toml");
    fs::write(&path, b"[history]\nmax_items=17\n").unwrap();
    profile.state.set_config(Config::load(&path).unwrap());
    profile
        .state
        .handle("backup.restore", &json!({"src":archive}))
        .expect("runtime regex limits must not prevent restoring our own backup");
    assert_eq!(fs::read(&path).unwrap(), raw.as_bytes());
    let status = profile.status();
    assert_eq!(status["load_problems"].as_array().unwrap().len(), 1);
    assert_eq!(status["load_problems"][0]["key"], expected_key);
    assert_eq!(status["load_problems"][0]["reason"], expected_reason);
    assert_eq!(
        status["config"]["privacy"]["ignore_patterns"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    assert_eq!(profile.backups().len(), 1);
    profile.set(8).unwrap();
    assert_eq!(
        profile.backups().len(),
        2,
        "the restored file needs its own original copy"
    );
    let saved = profile.status();
    let backup = saved["broken_backup"].as_str().unwrap();
    assert_eq!(fs::read(profile.dir.join(backup)).unwrap(), raw.as_bytes());
    assert!(profile.state.handle("history.list", &json!({})).is_ok());
}

#[test]
fn restore_accepts_a_backup_with_patterns_past_the_cap() {
    restore_pattern_limit_backup(
        &(0..101).map(|i| format!("^secret{i}$")).collect::<Vec<_>>(),
        "privacy.ignore_patterns[100]",
        "too many patterns",
    );
}

#[test]
fn restore_accepts_a_backup_with_a_combined_pattern_limit() {
    restore_pattern_limit_backup(
        &(0..100).map(|i| format!(r"{i}\w{{8}}")).collect::<Vec<_>>(),
        "privacy.ignore_patterns",
        "combined pattern set exceeds limits",
    );
}

#[cfg(unix)]
#[test]
fn write_only_config_reports_a_block_only_when_preservation_needs_read_access() {
    use std::os::unix::fs::PermissionsExt;
    if running_as_root() {
        eprintln!("skipped: root bypasses file permissions");
        return;
    }
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let path = profile.dir.join("config.toml");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
    let blocked = profile.status()["save_blocked"].clone();
    let result = profile.set(7);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    result.expect("a clean config does not need a preservation read");
    assert!(blocked.is_null());

    let profile = Profile::new(b"[history]\nmax_images='typo'\n[privacy]\nstrict='typo'\n");
    profile.set(7).unwrap();
    let path = profile.dir.join("config.toml");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
    let blocked = profile.status()["save_blocked"].clone();
    let result = profile.set(8);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    result.expect("an original already preserved does not need another read");
    assert!(blocked.is_null());
    assert_eq!(profile.backups().len(), 1);
}

#[test]
fn bad_value_backup_restores_with_startup_safety_and_preserves_before_edit() {
    let raw = b"[history]\nmax_items='private-bad-value'\n[privacy]\nstrict='private-bad-value'\n";
    let profile = Profile::new(raw);
    let before = profile.status();
    let archive = profile.dir.join("bad-values.zip");
    let reply = profile
        .state
        .handle("backup.create", &json!({"dest":archive}))
        .unwrap();
    assert!(!reply.to_string().contains("private-bad-value"));
    profile.set(7).unwrap();
    let reply = profile
        .state
        .handle("backup.restore", &json!({"src":archive}))
        .unwrap();
    assert!(!reply.to_string().contains("private-bad-value"));
    assert_eq!(fs::read(profile.dir.join("config.toml")).unwrap(), raw);
    let restored = profile.status();
    assert_eq!(restored["load_problems"], before["load_problems"]);
    assert_eq!(restored["config"], before["config"]);
    assert!(!restored.to_string().contains("private-bad-value"));
    profile.set(8).unwrap();
    assert_eq!(profile.backups().len(), 2);
    let status = profile.status();
    assert_eq!(
        fs::read(profile.dir.join(status["broken_backup"].as_str().unwrap())).unwrap(),
        raw
    );
}

#[test]
fn config_set_keeps_environment_overrides_out_of_the_file() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "config_set_environment_child", "--ignored"])
        .env("CLIPMONGER_HISTORY_MAX_ITEMS", "777")
        .env("CLIPMONGER_AUTOSTART_ENABLED", "true")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "owned environment-isolated helper"]
fn config_set_environment_child() {
    let profile = Profile::new(b"[history]\nmax_items=17\n[autostart]\nenabled=false\n");
    assert_eq!(profile.status()["config"]["history"]["max_items"], 777);
    profile.set(7).unwrap();
    let file = fs::read_to_string(profile.dir.join("config.toml")).unwrap();
    assert!(file.contains("max_items = 17"));
    assert!(file.contains("max_images = 7"));
    assert!(file.contains("enabled = false"));
    assert_eq!(profile.status()["config"]["history"]["max_items"], 777);
    profile
        .state
        .handle("config.set", &json!({"key":"history.max_items","value":19}))
        .unwrap();
    profile.set(8).unwrap();
    let file = fs::read_to_string(profile.dir.join("config.toml")).unwrap();
    assert!(file.contains("max_items = 19"));
    assert!(file.contains("max_images = 8"));
    assert_eq!(profile.status()["config"]["history"]["max_items"], 777);
}

#[cfg(unix)]
#[test]
fn restore_read_only_config_refuses_before_preservation_or_profile_changes() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if running_as_root() {
        return;
    }
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let archive = profile.dir.join("incoming.zip");
    profile
        .state
        .handle("backup.create", &json!({"dest":archive}))
        .unwrap();
    let path = profile.dir.join("config.toml");
    let raw = b"[history]\nmax_items='private-bad-value'\n";
    fs::write(&path, raw).unwrap();
    profile.state.set_config(Config::load(&path).unwrap());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let before = profile.status();
    let inode = fs::metadata(&path).unwrap().ino();
    let names = || {
        let mut names: Vec<_> = fs::read_dir(&profile.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let files = names();
    let result = profile
        .state
        .handle("backup.restore", &json!({"src":archive}));
    let after = profile.status();
    let bytes = fs::read(&path).unwrap();
    let new_inode = fs::metadata(&path).unwrap().ino();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let error = result.unwrap_err();
    assert!(error
        .message
        .contains("config.toml is read-only; check its permissions"));
    assert_eq!(bytes, raw);
    assert_eq!(inode, new_inode);
    assert_eq!(after, before);
    // The restore lock stays, empty.
    let mut left = names();
    left.retain(|name| name != "restore.lock");
    assert_eq!(left, files);
    assert_eq!(profile.backups(), Vec::<PathBuf>::new());
}

#[cfg(unix)]
#[test]
fn non_file_config_targets_report_invalid_without_opening_them() {
    for fifo in [false, true] {
        let profile = Profile::new(b"[history]\nmax_items=17\n");
        let path = profile.dir.join("config.toml");
        fs::remove_file(&path).unwrap();
        if fifo {
            assert!(std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success());
        } else {
            fs::create_dir(&path).unwrap();
        }
        assert_eq!(profile.status()["save_blocked"], "invalid");
        let error = profile.set(7).unwrap_err();
        assert!(error.message.contains("invalid config target"));
        assert_eq!(profile.backups(), Vec::<PathBuf>::new());
    }
}

#[cfg(unix)]
#[test]
fn legacy_restore_keeps_read_only_config_untouched() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if running_as_root() {
        return;
    }
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let path = profile.dir.join("config.toml");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let before = fs::metadata(&path).unwrap();
    let archive =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/backup-zip4.zip");
    let result = profile
        .state
        .handle("backup.restore", &json!({"src":archive}));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(result.unwrap()["ok"], true);
    assert_eq!(fs::read(&path).unwrap(), b"[history]\nmax_items=17\n");
    let after = fs::metadata(&path).unwrap();
    assert_eq!(after.ino(), before.ino());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    assert_eq!(profile.status()["config"]["history"]["max_items"], 17);
    assert!(profile.state.handle("history.list", &json!({})).is_ok());
}

#[cfg(target_os = "linux")]
#[test]
fn busy_config_reports_unwritable_without_a_permissions_notice() {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let path = profile.dir.join("config.toml");
    fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
    let ready = profile.dir.join("ready");
    let mut command = Command::new(&path);
    command
        .args(["--exact", "busy_config_status_child", "--ignored"])
        .env("CLIPMONGER_BUSY_READY", &ready);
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
    let status = profile.status();
    let error = profile.set(7).unwrap_err();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(status["save_blocked"], "unwritable");
    assert!(error.message.contains("could not be opened for writing"));
    assert!(!error.message.contains("read-only"));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "owned executable write-probe helper"]
fn busy_config_status_child() {
    fs::write(std::env::var_os("CLIPMONGER_BUSY_READY").unwrap(), b"ready").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(10));
}

#[cfg(windows)]
#[test]
fn busy_config_reports_unwritable_on_windows() {
    use std::os::windows::fs::OpenOptionsExt;
    let profile = Profile::new(b"[history]\nmax_items=17\n");
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(profile.dir.join("config.toml"))
        .unwrap();
    assert_eq!(profile.status()["save_blocked"], "unwritable");
    let error = profile.set(7).unwrap_err();
    assert!(error.message.contains("could not be opened for writing"));
    drop(held);
}

#[test]
fn a_broken_rule_stays_reported_after_the_rules_are_saved() {
    let profile = Profile::new(b"[[privacy.rules]]\nstore=false\n");
    let problem = "privacy.rules[0].app";
    assert_eq!(profile.status()["load_problems"][0]["key"], problem);
    let kept = json!({"store": false});
    for (key, value) in [
        (
            "privacy.rules",
            json!([kept, {"app": "keepassxc", "store": false}]),
        ),
        (
            "privacy",
            json!({"rules": [kept], "only_listed_programs": false}),
        ),
    ] {
        profile
            .state
            .handle("config.set", &json!({"key": key, "value": value}))
            .unwrap();
        let problems = profile.status()["load_problems"].clone();
        assert_eq!(problems.as_array().unwrap().len(), 1, "after {key}");
        assert_eq!(problems[0]["key"], problem, "after {key}");
    }
    profile
        .state
        .handle(
            "config.set",
            &json!({"key": "privacy.rules", "value": [{"app": "keepassxc", "store": false}]}),
        )
        .unwrap();
    assert_eq!(profile.status()["load_problems"], json!([]));
}
