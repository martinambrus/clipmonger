use clipmonger_core::Store;
use clipmonger_daemon::DaemonState;
use serde_json::json;
use std::{fs, path::PathBuf};
use uuid::Uuid;
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn config_save_failure_does_not_publish_live_settings() {
    let scratch = Scratch(std::env::temp_dir().join(format!("config-save-{}", Uuid::now_v7())));
    let state = DaemonState::new(Store::open(&scratch.0).unwrap());
    state.set_profile_dir(&scratch.0);
    let mut before = state.handle("config.get", &json!({})).unwrap();
    fs::create_dir(scratch.0.join("config.toml")).unwrap();
    let refused = state
        .handle(
            "config.set",
            &json!({"key":"popup.unicode_limit","value":31}),
        )
        .unwrap_err();
    assert!(
        refused.to_string().contains("invalid config target"),
        "{refused}"
    );
    assert!(scratch.0.join("config.toml").is_dir());
    let mut after = state.handle("config.get", &json!({})).unwrap();
    // The status now reports why saving is refused; everything else is unchanged.
    assert_eq!(after["save_blocked"], "unreadable");
    after.as_object_mut().unwrap().remove("save_blocked");
    before.as_object_mut().unwrap().remove("save_blocked");
    assert_eq!(after, before);
}
