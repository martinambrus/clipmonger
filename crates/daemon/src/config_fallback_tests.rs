//! An unreadable config.toml must not weaken the privacy settings.
use super::test_dir::TestDir;
use super::*;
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
