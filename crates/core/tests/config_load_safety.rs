use clipmonger_core::Config;
use std::{fs, path::PathBuf};

struct Profile(PathBuf);
impl Profile {
    fn new(text: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("config-load-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("config.toml"), text).unwrap();
        Self(dir)
    }
    fn load(&self) -> Config {
        Config::load(&self.0.join("config.toml")).expect("invalid values use local defaults")
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn bad_scalar_keeps_other_settings() {
    let cfg = Profile::new(
        "[history]\nmax_items = 'oops'\nmax_images = 12\n[popup]\nhotkey = 'ctrl+alt+j'\n",
    )
    .load();
    assert_eq!(cfg.history.max_items, Config::default().history.max_items);
    assert_eq!(cfg.history.max_images, 12);
    assert_eq!(cfg.popup.hotkey, "ctrl+alt+j");
    assert_eq!(cfg.load_problems.len(), 1);
    assert_eq!(cfg.load_problems[0].key, "history.max_items");
    assert!(!cfg.load_problems[0].reason.contains("oops"));
    let saved = cfg.to_toml().unwrap();
    assert!(!saved.contains("load_problems"));
}

#[test]
fn bad_nested_values_keep_siblings_and_valid_paste_entries() {
    let cfg = Profile::new("[monitor.format_limits]\nhtml = '1MB'\nimage = 400\n[popup]\npaste_chords = [{app='bad', chord=5}, {app='ok', chord='none'}, {app='old', chord='bogus'}]\n").load();
    assert!(!cfg.monitor.format_limits.contains_key("html"));
    assert_eq!(cfg.monitor.format_limits["image"], 400);
    assert_eq!(cfg.popup.paste_chords.len(), 1);
    assert_eq!(cfg.popup.paste_chords[0].app, "ok");
    let keys: Vec<_> = cfg.load_problems.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "monitor.format_limits.html",
            "popup.paste_chords[0]",
            "popup.paste_chords[2]"
        ]
    );
}

#[test]
fn wrong_section_type_only_defaults_that_section() {
    let cfg = Profile::new("monitor = 5\n[history]\nmax_items = 13\n").load();
    assert_eq!(cfg.monitor, Config::default().monitor);
    assert_eq!(cfg.history.max_items, 13);
    assert_eq!(cfg.load_problems[0].key, "monitor");
}

#[test]
fn unknown_keys_and_newer_version_survive() {
    let cfg = Profile::new(
        "config_version = 99\nfuture = 'keep'\n[history]\nmax_items = 13\nfuture_limit = 5\n",
    )
    .load();
    assert!(cfg.warned_newer_version);
    assert_eq!(cfg.config_version, 99);
    assert_eq!(cfg.load_problems, Vec::new());
    assert_eq!(cfg.extra["future"].as_str(), Some("keep"));
    assert_eq!(cfg.history.extra["future_limit"].as_integer(), Some(5));
}

#[test]
fn malformed_toml_uses_defaults() {
    let cfg = Profile::new("this is not [TOML").load();
    assert_eq!(cfg.history, Config::default().history);
    assert_eq!(cfg.load_problems[0].key, "config.toml");
}

#[test]
fn lenient_load_still_applies_environment() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "environment_child", "--ignored"])
        .env("CLIPMONGER_HISTORY_MAX_IMAGES", "37")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "owned environment-isolated helper"]
fn environment_child() {
    let cfg = Profile::new("[history]\nmax_items='bad'\nmax_images=12").load();
    assert_eq!(cfg.history.max_images, 37);
}

#[test]
fn invalid_enum_and_map_entries_default_independently() {
    let cfg = Profile::new(
        "[popup]\nsearch_mode='future_mode'\nkeys={paste=5, close='escape'}\npreview_width=91\n",
    )
    .load();
    assert_eq!(cfg.popup.search_mode, Config::default().popup.search_mode);
    assert_eq!(cfg.popup.preview_width, 91);
    assert!(!cfg.popup.keys.contains_key("paste"));
    assert_eq!(cfg.popup.keys["close"], "escape");
    assert_eq!(cfg.load_problems.len(), 2);
}
