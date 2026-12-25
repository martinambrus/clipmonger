//! `logging.level` decides which records the process writes.
use clipmonger_core::runtime_log::{
    apply_saved_level, global_emit, init_global, set_global_level, tail, Role, Severity, SinkConfig,
};

struct TestDir(std::path::PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The severities written by one record of each, after `set`.
fn written(profile: &std::path::Path, set: impl FnOnce()) -> Vec<&'static str> {
    let read = || tail(profile, Role::Daemon, 1000, &SinkConfig::default()).expect("tail");
    let before = read().len();
    set();
    for severity in [Severity::Info, Severity::Warn, Severity::Error] {
        global_emit(Role::Daemon, severity, "test.level", &[]).expect("emit");
    }
    read()[before..]
        .iter()
        .map(|line| {
            ["info", "warn", "error"]
                .into_iter()
                .find(|name| line.contains(&format!("\"sev\":\"{name}\"")))
                .expect("a severity")
        })
        .collect()
}

#[test]
fn records_below_the_saved_level_are_left_out() {
    let dir =
        TestDir(std::env::temp_dir().join(format!("clipmonger-log-level-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).expect("profile");
    init_global(&dir.0, Role::Daemon).expect("sink");
    let all = vec!["info", "warn", "error"];
    for (level, wanted) in [
        (Some("error"), vec!["error"]),
        (Some("warn"), vec!["warn", "error"]),
        (Some("info"), all.clone()),
        (Some("debug"), all.clone()),
        (Some("trace"), all.clone()),
        (Some("error"), vec!["error"]),
        (None, all.clone()),
    ] {
        assert_eq!(
            written(&dir.0, || set_global_level(level)),
            wanted,
            "{level:?}"
        );
    }
    std::fs::write(dir.0.join("config.toml"), "[logging]\nlevel = \"warn\"\n").expect("settings");
    assert_eq!(
        written(&dir.0, || apply_saved_level(&dir.0)),
        ["warn", "error"]
    );
}
