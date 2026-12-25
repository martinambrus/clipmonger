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

#[test]
fn invalid_privacy_values_keep_valid_entries_and_choose_stricter_flags() {
    let cfg = Profile::new("[monitor]\nignores=['keep', 5, 'also']\n[privacy]\nstrict='no'\ndenylist=['private', false, 'secret']\nignore_patterns=['token', 4, '(bad', '^secret$']\n[popup]\nhide_from_capture=7\n[updates]\ncheck='no'\n").load();
    assert_eq!(cfg.monitor.ignores, ["keep", "also"]);
    assert_eq!(cfg.privacy.denylist, ["private", "secret"]);
    assert_eq!(cfg.privacy.ignore_patterns, ["token", "^secret$"]);
    assert!(cfg.privacy.strict);
    assert!(cfg.popup.hide_from_capture);
    assert!(!cfg.updates.check);
    let keys: Vec<_> = cfg.load_problems.iter().map(|p| p.key.as_str()).collect();
    for key in [
        "monitor.ignores[1]",
        "privacy.denylist[1]",
        "privacy.ignore_patterns[1]",
        "privacy.ignore_patterns[2]",
        "privacy.strict",
        "popup.hide_from_capture",
        "updates.check",
    ] {
        assert!(keys.contains(&key), "missing {key}: {keys:?}");
    }
    let compiled =
        clipmonger_core::ignore_patterns::IgnorePatterns::compile(&cfg.privacy.ignore_patterns);
    assert!(compiled.matches(&[("text/plain".into(), b"token".to_vec())]));
}

#[test]
fn unreadable_config_uses_defaults_and_reports_the_file() {
    let profile = Profile::new("");
    let path = profile.0.join("config.toml");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let cfg = Config::load(&path).expect("unreadable config must not prevent startup");
    assert_eq!(cfg.history, Config::default().history);
    assert_eq!(cfg.load_problems[0].key, "config.toml");
    assert_eq!(cfg.load_problems[0].reason, "unreadable");
}

#[test]
fn bare_privacy_strings_are_validated_as_single_entries() {
    let cfg = Profile::new("[privacy]\ndenylist='keepassxc'\nignore_patterns='^secret$'\n[monitor]\nignores='private-app'\n").load();
    assert_eq!(cfg.privacy.denylist, ["keepassxc"]);
    assert_eq!(cfg.privacy.ignore_patterns, ["^secret$"]);
    assert_eq!(cfg.monitor.ignores, ["private-app"]);
    assert_eq!(cfg.load_problems, Vec::new());

    let invalid = Profile::new("[privacy]\nignore_patterns='(bad'\n").load();
    assert_eq!(invalid.privacy.ignore_patterns, Vec::<String>::new());
    assert_eq!(invalid.load_problems.len(), 1);
    assert_eq!(invalid.load_problems[0].key, "privacy.ignore_patterns[0]");
}

#[test]
fn malformed_privacy_sections_choose_stricter_flags() {
    let cfg =
        Profile::new("privacy=true\npopup=5\nupdates='off'\n[history]\nmax_items=17\n").load();
    assert!(cfg.privacy.strict);
    assert!(cfg.popup.hide_from_capture);
    assert!(!cfg.updates.check);
    assert_eq!(cfg.history.max_items, 17);
    let keys: Vec<_> = cfg.load_problems.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(keys, ["popup", "privacy", "updates"]);
}

#[test]
fn valid_privacy_flags_keep_the_explicit_choices() {
    let cfg = Profile::new(
        "[privacy]\nstrict=false\n[popup]\nhide_from_capture=false\n[updates]\ncheck=true\n",
    )
    .load();
    assert!(!cfg.privacy.strict);
    assert!(!cfg.popup.hide_from_capture);
    assert!(cfg.updates.check);
    assert_eq!(cfg.load_problems, Vec::new());
}

#[test]
fn load_reports_patterns_dropped_at_the_compile_cap_with_original_indices() {
    use clipmonger_core::ignore_patterns::{IgnorePatterns, MAX_PATTERNS};
    let mut patterns: Vec<_> = (0..MAX_PATTERNS + 2)
        .map(|i| format!("^secret{i}$"))
        .collect();
    patterns.insert(0, "(bad".into());
    let raw = format!(
        "[privacy]\nignore_patterns={}\n",
        serde_json::to_string(&patterns).unwrap()
    );
    let cfg = Profile::new(&raw).load();
    assert_eq!(cfg.privacy.ignore_patterns, patterns[1..=MAX_PATTERNS]);
    let keys: Vec<_> = cfg.load_problems.iter().map(|p| p.key.clone()).collect();
    assert_eq!(
        keys,
        [
            "privacy.ignore_patterns[0]".to_string(),
            format!("privacy.ignore_patterns[{}]", MAX_PATTERNS + 1),
            format!("privacy.ignore_patterns[{}]", MAX_PATTERNS + 2),
        ]
    );
    let compiled = IgnorePatterns::compile(&cfg.privacy.ignore_patterns);
    assert!(compiled.matches(&[(
        "text/plain".into(),
        format!("secret{}", MAX_PATTERNS - 1).into_bytes()
    )]));
    assert!(!compiled.matches(&[(
        "text/plain".into(),
        format!("secret{MAX_PATTERNS}").into_bytes()
    )]));
}

#[test]
fn load_stops_validating_patterns_after_the_cap() {
    use clipmonger_core::ignore_patterns::MAX_PATTERNS;
    let mut patterns: Vec<_> = (0..MAX_PATTERNS).map(|i| format!("^secret{i}$")).collect();
    patterns.insert(0, "(bad".into());
    let kept = patterns[1..].to_vec();
    patterns.extend((0..200).map(|_| "(bad".to_string()));
    patterns.push("^overflow$".into());
    let entries: Vec<_> = patterns
        .iter()
        .map(|pattern| serde_json::json!(pattern))
        .chain([serde_json::json!(7)])
        .collect();
    let raw = format!(
        "[privacy]\nignore_patterns={}\n",
        serde_json::to_string(&entries).unwrap()
    );
    let cfg = Profile::new(&raw).load();
    assert_eq!(cfg.privacy.ignore_patterns, kept);
    assert_eq!(cfg.load_problems.len(), 203);
    assert_eq!(cfg.load_problems[0].key, "privacy.ignore_patterns[0]");
    assert_eq!(cfg.load_problems[0].reason, "invalid pattern");
    for (index, problem) in cfg.load_problems[1..202].iter().enumerate() {
        assert_eq!(
            problem.key,
            format!("privacy.ignore_patterns[{}]", MAX_PATTERNS + 1 + index)
        );
        assert_eq!(problem.reason, "too many patterns");
    }
    assert_eq!(
        cfg.load_problems[202].key,
        format!("privacy.ignore_patterns[{}]", MAX_PATTERNS + 202)
    );
    assert_eq!(cfg.load_problems[202].reason, "invalid type or value");
}

#[test]
fn load_reports_patterns_that_cannot_compile_together() {
    use clipmonger_core::ignore_patterns::{validate, validate_all};
    let patterns: Vec<_> = (0..100).map(|i| format!(r"{i}\w{{8}}")).collect();
    for pattern in &patterns {
        validate(pattern).expect("each pattern must fit on its own");
    }
    assert!(
        validate_all(&patterns).is_err(),
        "the fixture must exceed the combined size limit"
    );
    let raw = format!(
        "[privacy]\nignore_patterns={}\n",
        serde_json::to_string(&patterns).unwrap()
    );
    let cfg = Profile::new(&raw).load();
    assert_eq!(cfg.privacy.ignore_patterns, patterns);
    assert_eq!(cfg.load_problems.len(), 1);
    assert_eq!(cfg.load_problems[0].key, "privacy.ignore_patterns");
    assert!(!cfg.load_problems[0].reason.contains("\\w"));
}

#[test]
fn oversized_monitor_formats_file_keeps_first_32_and_records_problem() {
    let names = (0..35)
        .map(|i| format!("application/x-custom-{i}"))
        .collect::<Vec<_>>();
    let profile = Profile::new(&format!(
        "[monitor]\nmax_bytes=123\nformats={}\n",
        serde_json::to_string(&names).unwrap()
    ));
    let cfg = profile.load();
    assert_eq!(cfg.monitor.formats, names[..32]);
    assert_eq!(cfg.monitor.max_bytes, 123);
    assert_eq!(cfg.load_problems[0].key, "monitor.formats");
    assert_eq!(
        cfg.load_problems[0].reason,
        "monitor.formats keeps the first 32 formats"
    );
}

#[test]
fn oversized_monitor_formats_environment_keeps_first_32_and_warns() {
    let names = (0..35)
        .map(|i| format!("application/x-env-{i}"))
        .collect::<Vec<_>>();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "oversized_monitor_formats_environment_child",
            "--ignored",
            "--nocapture",
        ])
        .env("CLIPMONGER_MONITOR_FORMATS", names.join(","))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "owned environment-isolated helper"]
fn oversized_monitor_formats_environment_child() {
    use clipmonger_core::runtime_log::{self, Role};
    let profile = Profile::new("");
    runtime_log::init_global(&profile.0, Role::Daemon).unwrap();
    let cfg = profile.load();
    assert_eq!(
        cfg.monitor.formats,
        (0..32)
            .map(|i| format!("application/x-env-{i}"))
            .collect::<Vec<_>>()
    );
    let log = fs::read_to_string(profile.0.join("logs/daemon.log")).unwrap();
    assert!(
        log.lines().any(|line| {
            let record: serde_json::Value = serde_json::from_str(line).unwrap();
            record["sev"] == "warn"
                && record["event"] == "config.monitor_formats_truncated"
                && record["count"] == "32"
        }),
        "{log}"
    );
}

#[test]
fn a_bad_plugin_switch_is_off_and_plugin_tables_are_kept() {
    let cfg = Profile::new("[plugins]\nenabled='yes'\n[plugins.wordcount]\nlimit=3\n").load();
    assert!(!cfg.plugins.enabled);
    assert_eq!(
        cfg.plugins.tables["wordcount"]["limit"].as_integer(),
        Some(3)
    );
    assert!(!Profile::new("plugins=5\n").load().plugins.enabled);
    assert!(Profile::new("[plugins.wordcount]\n").load().plugins.enabled);
}
