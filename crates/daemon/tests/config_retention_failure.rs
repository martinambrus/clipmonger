use clipmonger_core::{
    runtime_log::{self, Role},
    Config, Store,
};
use clipmonger_daemon::DaemonState;
use serde_json::{json, Value};

#[test]
fn config_set_retention_failure_is_logged_once_and_setting_stays_saved_and_live() {
    let dir = std::env::temp_dir().join(format!("config-retention-{}", uuid::Uuid::now_v7()));
    drop(Store::open(&dir).unwrap());
    let state = DaemonState::new(Store::open_readonly_recovery(&dir).unwrap());
    state.set_profile_dir(&dir);
    runtime_log::init_global(&dir, Role::Daemon).unwrap();
    for value in [3, 2] {
        assert_eq!(
            state
                .handle(
                    "config.set",
                    &json!({"key":"history.max_images","value":value})
                )
                .unwrap(),
            json!({"ok":true})
        );
        assert_eq!(
            state
                .handle("config.get", &json!({"key":"history.max_images"}))
                .unwrap()["config"],
            value
        );
        assert_eq!(
            Config::load(&dir.join("config.toml"))
                .unwrap()
                .history
                .max_images,
            value
        );
        let lines = state
            .handle("logs.tail", &json!({"source":"daemon"}))
            .unwrap();
        let failures: Vec<Value> = lines["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| serde_json::from_str::<Value>(line.as_str().unwrap()).unwrap())
            .filter(|line| line["event"] == "retention.failed")
            .collect();
        assert_eq!(failures.len(), usize::try_from(4 - value).unwrap());
        for failure in failures {
            assert_eq!(failure["sev"], "warn");
            assert_eq!(failure["operation"], "config_set");
            assert_eq!(failure["class"], "unsupported");
            assert_eq!(failure["code"], "unsupported");
        }
    }
    drop(state);
    std::fs::remove_dir_all(&dir).unwrap();
}
