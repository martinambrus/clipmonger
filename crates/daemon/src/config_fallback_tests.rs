//! An unreadable config.toml must not weaken the privacy settings.
use super::test_dir::TestDir;
use super::*;
use clipmonger_platform::types::{BackendCaps, Level};
use serde_json::json;

const GOOD: &str = "[privacy]\nignore_patterns = [\"secret\"]\n";
const BROKEN: &str = "[privacy\nignore_patterns = [\"secret\"]\n";

fn profile(name: &str) -> TestDir {
    let path = std::env::temp_dir().join(format!("cfg-fallback-{name}-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&path).unwrap();
    TestDir(path)
}

/// A daemon started on `profile`, in the order main uses.
fn start(profile: &Path) -> DaemonState {
    let config = DaemonState::load_profile_config(profile);
    let state = DaemonState::new(Store::open(profile).unwrap());
    state.set_profile_dir(profile);
    state.set_config(config);
    state.note_capture_start();
    state
}

fn write_config(profile: &Path, text: &str) {
    std::fs::write(profile.join("config.toml"), text).unwrap();
}

fn read_config(profile: &Path) -> String {
    std::fs::read_to_string(profile.join("config.toml")).unwrap()
}

/// One copy as the GNOME extension reports it; true when it was stored.
fn copy(state: &DaemonState, text: &str) -> bool {
    let reply = state
        .handle(
            "capture.report",
            &json!({
                "event": {
                    "clip": new_id(), "origin": "Clipboard", "sensitive": false, "initial": false,
                    "offers": [{"mime": "text/plain", "bytes_hint": text.len()}]
                },
                "payloads": {"text/plain": encode_thumbnail_png(text.as_bytes())}
            }),
        )
        .unwrap();
    reply["accepted"] == true
}

fn stored(state: &DaemonState) -> usize {
    state
        .handle("history.list", &json!({"limit": 500}))
        .unwrap()["clips"]
        .as_array()
        .unwrap()
        .len()
}

fn status(state: &DaemonState) -> Value {
    state.handle("status", &json!({})).unwrap()
}

#[test]
fn no_config_file_stores_copies() {
    let dir = profile("first-start");
    let state = start(&dir);
    assert!(copy(&state, "ordinary"));
    assert_eq!(stored(&state), 1);
    assert_eq!(status(&state)["settings_file"], Value::Null);
}

#[test]
fn broken_file_keeps_the_last_good_privacy_settings() {
    let dir = profile("last-good");
    write_config(&dir, GOOD);
    drop(start(&dir));
    write_config(&dir, BROKEN);
    let state = start(&dir);
    assert!(!copy(&state, "a secret text"), "never-store pattern lost");
    assert!(copy(&state, "ordinary"));
    assert_eq!(stored(&state), 1);
    assert_eq!(read_config(&dir), BROKEN);
    assert_eq!(status(&state)["settings_file"]["using"], "last_good");
    let reply = state.handle("config.get", &json!({})).unwrap();
    assert_eq!(reply["file_fallback"], "last_good");
    assert_eq!(
        reply["config_path"],
        dir.join("config.toml").display().to_string()
    );
}

#[test]
fn broken_file_without_a_good_copy_stores_nothing() {
    let dir = profile("nothing");
    write_config(&dir, BROKEN);
    let state = start(&dir);
    assert!(!copy(&state, "ordinary"));
    assert_eq!(stored(&state), 0);
    assert_eq!(read_config(&dir), BROKEN);
    let status = status(&state);
    assert_eq!(status["settings_file"]["using"], "nothing");
    assert_eq!(
        status["settings_file"]["path"],
        dir.join("config.toml").display().to_string()
    );
    assert_eq!(status["monitoring_paused"], false);
    let upload = uuid::Uuid::now_v7().to_string();
    let mime = "text/plain";
    state
        .handle(
            "blob.put",
            &json!({"clip": upload, "mime": mime, "seq": 0, "eof": true,
                    "data_b64": encode_thumbnail_png(b"added")}),
        )
        .unwrap();
    let refused = state
        .handle(
            "history.add",
            &json!({"upload": upload, "mime": mime, "bytes": 5}),
        )
        .unwrap_err();
    assert_eq!(refused.message, "history.add: config.toml cannot be read");
}

#[test]
fn fixed_file_is_taken_after_two_equal_polls() {
    let dir = profile("recover");
    write_config(&dir, BROKEN);
    let state = start(&dir);
    write_config(&dir, "[privacy]\n");
    assert_eq!(state.poll_config_file(), None);
    assert!(!copy(&state, "one poll is not enough"));
    // The file changed between the polls, so it may still be being written.
    write_config(&dir, GOOD);
    assert_eq!(state.poll_config_file(), None);
    assert!(!copy(&state, "changing bytes are not taken"));
    assert!(state.poll_config_file().is_some());
    assert!(copy(&state, "ordinary"));
    assert!(!copy(&state, "a secret text"));
    assert_eq!(status(&state)["settings_file"], Value::Null);
    assert_eq!(read_config(&dir), GOOD);
}

#[test]
fn removed_file_ends_the_fallback_after_two_polls() {
    let dir = profile("removed");
    write_config(&dir, BROKEN);
    let state = start(&dir);
    std::fs::remove_file(dir.join("config.toml")).unwrap();
    assert_eq!(state.poll_config_file(), None);
    assert!(!copy(&state, "one poll is not enough"));
    assert!(state.poll_config_file().is_some());
    assert!(copy(&state, "ordinary"));
    assert!(!dir.join("config.toml").exists());
}

#[test]
fn setting_a_value_keeps_the_last_good_settings_and_the_broken_original() {
    let dir = profile("config-set");
    write_config(&dir, GOOD);
    drop(start(&dir));
    write_config(&dir, BROKEN);
    let state = start(&dir);
    state
        .handle(
            "config.set",
            &json!({"key": "history.max_items", "value": 100}),
        )
        .unwrap();
    assert!(
        read_config(&dir).contains("secret"),
        "pattern was not saved"
    );
    let backups: Vec<_> = std::fs::read_dir(&*dir)
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name()?.to_str()?;
            name.starts_with("config.toml.broken-").then_some(path)
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), BROKEN);
    assert_eq!(status(&state)["settings_file"], Value::Null);
    assert!(!copy(&state, "a secret text"));
}

/// Check a settings change by `method`, then apply it.
fn check_and_apply(state: &DaemonState, method: &str, mut params: Value) {
    let checked = state.handle(method, &params).unwrap();
    params["dry_run"] = json!(false);
    params["digest"] = checked["digest"].clone();
    state.handle(method, &params).unwrap();
}

#[test]
fn an_import_replaces_the_broken_file_and_keeps_the_last_good_settings() {
    let dir = profile("import");
    write_config(&dir, GOOD);
    drop(start(&dir));
    write_config(&dir, BROKEN);
    let state = start(&dir);
    let file = dir.join("imported.toml");
    std::fs::write(&file, "[history]\nmax_items = 900\n").unwrap();
    check_and_apply(&state, "config.import", json!({"path": file}));
    assert_eq!(status(&state)["settings_file"], Value::Null);
    assert!(read_config(&dir).contains("max_items = 900"));
    assert!(!copy(&state, "a secret text"));
    assert!(copy(&state, "ordinary"));
}

#[test]
fn a_reset_that_only_removes_a_setting_ends_the_fallback() {
    let dir = profile("reset");
    write_config(&dir, &format!("{GOOD}[logging]\nlevel = \"warn\"\n"));
    drop(start(&dir));
    write_config(&dir, BROKEN);
    let state = start(&dir);
    check_and_apply(&state, "config.reset", json!({"keys": ["logging.level"]}));
    assert_eq!(status(&state)["settings_file"], Value::Null);
    assert!(read_config(&dir).contains("secret"));
    assert!(!copy(&state, "a secret text"));
}

#[test]
fn retention_purges_nothing_while_the_limits_are_unknown() {
    let dir = profile("retention");
    let state = start(&dir);
    {
        let store = state.store_read().unwrap();
        // More than the default item limit.
        for i in 0..800 {
            let payloads = [("text/plain".into(), format!("row {i}").into_bytes())];
            let (decision, _) = store_payloads(
                store.as_ref().unwrap(),
                "gnome",
                false,
                &payloads,
                i64::from(i) + 1,
            );
            assert!(matches!(decision, StoreDecision::Stored(_)));
        }
    }
    drop(state);
    write_config(&dir, BROKEN);
    let state = start(&dir);
    assert_eq!(state.enforce_retention_now().unwrap(), 0);
}

/// The last two are what an editor saving "with BOM" makes of an empty file.
const BLANK: [&str; 4] = ["", " \r\n\t\n", "\u{feff}", "\u{feff} \r\n"];

fn last_good_copy(profile: &Path) -> Option<String> {
    std::fs::read_to_string(profile.join("config.toml.last-good")).ok()
}

/// Two polls are what a settled file needs to be taken.
fn poll_twice(state: &DaemonState) -> bool {
    let first = state.poll_config_file();
    let second = state.poll_config_file();
    first.is_some() || second.is_some()
}

#[test]
fn a_blank_file_keeps_the_last_good_privacy_settings() {
    for blank in BLANK {
        let dir = profile("blank");
        write_config(&dir, GOOD);
        drop(start(&dir));
        write_config(&dir, blank);
        let state = start(&dir);
        assert!(!copy(&state, "a secret text"), "never-store pattern lost");
        assert!(copy(&state, "ordinary"));
        assert_eq!(status(&state)["settings_file"]["using"], "last_good");
        assert_eq!(last_good_copy(&dir).as_deref(), Some(GOOD));
        assert_eq!(read_config(&dir), blank);
    }
}

#[test]
fn first_start_with_a_blank_file_stores_copies() {
    for blank in BLANK {
        let dir = profile("blank-first");
        write_config(&dir, blank);
        let state = start(&dir);
        assert!(copy(&state, "ordinary"));
        assert_eq!(status(&state)["settings_file"], Value::Null);
        assert_eq!(last_good_copy(&dir), None, "a blank file was kept");
    }
}

#[test]
fn a_blank_last_good_copy_is_not_used() {
    for blank in BLANK {
        let dir = profile("blank-copy");
        write_config(&dir, BROKEN);
        std::fs::write(dir.join("config.toml.last-good"), blank).unwrap();
        let state = start(&dir);
        assert!(!copy(&state, "ordinary"));
        assert_eq!(status(&state)["settings_file"]["using"], "nothing");
    }
}

#[test]
fn a_blank_file_never_ends_a_fallback() {
    for good_copy in [true, false] {
        let dir = profile("blank-poll");
        if good_copy {
            write_config(&dir, GOOD);
            drop(start(&dir));
        }
        write_config(&dir, BROKEN);
        let state = start(&dir);
        for blank in BLANK {
            write_config(&dir, blank);
            assert!(!poll_twice(&state), "good_copy={good_copy}");
        }
        assert!(!copy(&state, "a secret text"), "good_copy={good_copy}");
        assert!(!status(&state)["settings_file"].is_null());
        write_config(&dir, GOOD);
        assert!(poll_twice(&state));
        assert!(copy(&state, "ordinary"));
    }
}

/// Pins today's behaviour: the mark alone makes a file blank.
#[test]
fn settings_saved_with_a_byte_order_mark_are_read() {
    let dir = profile("bom");
    write_config(&dir, &format!("\u{feff}{GOOD}"));
    let state = start(&dir);
    assert!(!copy(&state, "a secret text"));
    assert!(copy(&state, "ordinary"));
    assert_eq!(status(&state)["settings_file"], Value::Null);
}

#[cfg(unix)]
fn link_config(profile: &Path, target: &Path) {
    let _ = std::fs::remove_file(profile.join("config.toml"));
    std::os::unix::fs::symlink(target, profile.join("config.toml")).unwrap();
}

#[cfg(unix)]
#[test]
fn a_link_without_a_target_is_not_a_missing_file() {
    for good_copy in [true, false] {
        let dir = profile("dangling");
        if good_copy {
            write_config(&dir, GOOD);
            drop(start(&dir));
        }
        link_config(&dir, &dir.join("gone.toml"));
        let state = start(&dir);
        assert!(!copy(&state, "a secret text"), "good_copy={good_copy}");
        let using = if good_copy { "last_good" } else { "nothing" };
        assert_eq!(status(&state)["settings_file"]["using"], using);
        std::fs::write(dir.join("gone.toml"), GOOD).unwrap();
        assert!(poll_twice(&state));
        assert!(copy(&state, "ordinary"));
        assert!(!copy(&state, "a secret text"));
    }
}

#[cfg(unix)]
#[test]
fn a_link_losing_its_target_keeps_the_fallback_until_the_link_is_removed() {
    let dir = profile("dangling-poll");
    let target = dir.join("target.toml");
    std::fs::write(&target, BROKEN).unwrap();
    link_config(&dir, &target);
    let state = start(&dir);
    std::fs::remove_file(&target).unwrap();
    assert!(!poll_twice(&state));
    assert!(!copy(&state, "ordinary"));
    std::fs::remove_file(dir.join("config.toml")).unwrap();
    assert!(poll_twice(&state));
    assert!(copy(&state, "ordinary"));
}

/// What each copy of an original kept beside config.toml holds.
fn kept_originals(profile: &Path) -> Vec<String> {
    let mut kept: Vec<String> = std::fs::read_dir(profile)
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name()?.to_str()?;
            name.starts_with("config.toml.broken-")
                .then(|| std::fs::read_to_string(&path).unwrap())
        })
        .collect();
    kept.sort();
    kept
}

fn set_max_items(state: &DaemonState, value: u64) {
    state
        .handle(
            "config.set",
            &json!({"key": "history.max_items", "value": value}),
        )
        .unwrap();
}

/// A file that is not TOML, and one with a value that cannot be used.
const BROKEN_WHILE_RUNNING: [&str; 2] = [BROKEN, "[history]\nmax_items = \"many\"\n"];

#[test]
fn a_file_broken_while_running_is_kept_before_it_is_written_over() {
    for (start_with, broken) in [Some(GOOD), None]
        .into_iter()
        .flat_map(|first| BROKEN_WHILE_RUNNING.map(|broken| (first, broken)))
    {
        let dir = profile("running");
        if let Some(text) = start_with {
            write_config(&dir, text);
        }
        let state = start(&dir);
        write_config(&dir, broken);
        set_max_items(&state, 100);
        assert_eq!(kept_originals(&dir), [broken], "{start_with:?}");
        if start_with.is_some() {
            assert!(
                read_config(&dir).contains("secret"),
                "pattern was not saved"
            );
        }
        // Our own file is no original to keep.
        set_max_items(&state, 101);
        assert_eq!(kept_originals(&dir).len(), 1);
    }
}

#[test]
fn a_file_broken_again_is_kept_again() {
    let dir = profile("again");
    let rules = "[[privacy.rules]]\nstore = false\n";
    write_config(&dir, rules);
    let state = start(&dir);
    set_max_items(&state, 100);
    // The broken rule is saved as written, and is still the same original.
    set_max_items(&state, 101);
    assert_eq!(kept_originals(&dir), [rules]);
    write_config(&dir, BROKEN);
    set_max_items(&state, 102);
    assert_eq!(kept_originals(&dir), [rules, BROKEN]);
}

/// What a live backend registers; `notes` and `transfer` tell what it reads.
fn backend(transfer: Level, notes: &[&str]) -> BackendCaps {
    use clipmonger_platform::types::{PasteCaps, PasteStrategy};
    BackendCaps {
        monitor: Level::Full,
        transfer,
        hotkey: Level::Full,
        paste: PasteCaps {
            level: Level::Full,
            strategy: PasteStrategy::ClipboardRestore,
            reason: String::new(),
        },
        tray: Level::Unavailable,
        autostart: true,
        primary_selection: false,
        notes: notes.iter().map(ToString::to_string).collect(),
    }
}

/// `restart_needed`, the same in `status` and the settings reply.
fn restart_needed(state: &DaemonState) -> Value {
    let listed = status(state)["restart_needed"].clone();
    let config = state.handle("config.get", &json!({})).unwrap();
    assert_eq!(config["restart_needed"], listed);
    listed
}

fn set(state: &DaemonState, key: &str, value: &Value) {
    state
        .handle("config.set", &json!({"key": key, "value": value}))
        .unwrap();
}

#[test]
fn settings_the_capture_did_not_start_with_are_listed_until_changed_back() {
    let dir = profile("restart-needed");
    write_config(&dir, BROKEN);
    let state = start(&dir);
    state.register_backend("x11", backend(Level::Full, &[]));
    assert_eq!(restart_needed(&state), json!([]));
    write_config(&dir, "[monitor]\ncapture_primary = true\n");
    assert_eq!(state.poll_config_file(), None);
    assert!(state.poll_config_file().is_some());
    assert_eq!(restart_needed(&state), json!(["monitor.capture_primary"]));
    set(&state, "monitor.capture_primary", &json!(false));
    assert_eq!(restart_needed(&state), json!([]));
    set(&state, "monitor.capture_primary", &json!(true));
    assert_eq!(restart_needed(&state), json!(["monitor.capture_primary"]));
    set(&state, "monitor.capture_primary", &json!(false));

    let file = dir.join("import.toml");
    std::fs::write(&file, "[monitor]\nprimary_debounce_ms = 9\npoll_ms = 700\n").unwrap();
    check_and_apply(&state, "config.import", json!({"path": file}));
    assert_eq!(
        restart_needed(&state),
        json!(["monitor.poll_ms", "monitor.primary_debounce_ms"])
    );
    check_and_apply(&state, "config.reset", json!({"all": true}));
    assert_eq!(restart_needed(&state), json!([]));
}

/// The GNOME extension captures on a compositor without data-control: it
/// reads no primary selection and takes a new poll interval at once.
#[test]
fn only_what_a_capture_worker_reads_needs_a_restart() {
    let dir = profile("restart-relevant");
    let state = start(&dir);
    state.register_backend("wayland", backend(Level::Unavailable, &[]));
    set(&state, "monitor.capture_primary", &json!(true));
    set(&state, "monitor.poll_ms", &json!(700));
    assert_eq!(restart_needed(&state), json!([]));
    state.register_backend("windows", backend(Level::Full, &[]));
    assert_eq!(restart_needed(&state), json!(["monitor.poll_ms"]));
}

#[cfg(linux_wayland)]
#[test]
fn data_control_reads_the_primary_selection() {
    use clipmonger_backend_wayland::{caps::caps_for, probe};
    let dir = profile("restart-data-control");
    let state = start(&dir);
    let found = probe::ProbeState {
        protocol: probe::Protocol::Ext,
        primary_supported: true,
        ..probe::ProbeState::default()
    };
    // Started without it, as the capture was.
    state.register_backend("wayland", caps_for(&found, false, false));
    set(&state, "monitor.capture_primary", &json!(true));
    assert_eq!(restart_needed(&state), json!(["monitor.capture_primary"]));
}
