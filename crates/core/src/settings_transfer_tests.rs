use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::config::{
    AutostartConfig, BarConfig, HistoryConfig, MonitorConfig, PasteChord, PasteDelivery,
    PasteSeparator, PluginsConfig, PopupConfig, UpdatesConfig, WindowsConfig,
};
use crate::search_matcher::SearchMode;

fn table(text: &str) -> toml::Value {
    toml::Value::Table(toml::from_str(text).unwrap())
}

/// Every field set, none to its default. No `..`: a new field must be added
/// here, and then to `SETTINGS` or `MACHINE_ONLY`.
#[allow(clippy::too_many_lines)]
fn everything() -> Config {
    Config {
        config_version: 1,
        monitor: MonitorConfig {
            formats: vec!["text/plain".into()],
            format_limits: BTreeMap::from([("html".into(), 10)]),
            max_bytes: 1000,
            min_len: 2,
            drop_blank: false,
            scroll_lock_toggle: true,
            ignores: vec!["vault".into()],
            office_picture_split: vec!["writer".into()],
            poll_ms: 100,
            capture_primary: true,
            primary_debounce_ms: 9,
            extra: BTreeMap::new(),
        },
        history: HistoryConfig {
            max_items: 11,
            max_images: 3,
            max_store_bytes: 5000,
            max_age_days: 4,
            dedupe_window: 7,
            extra: BTreeMap::new(),
        },
        popup: PopupConfig {
            search_mode: SearchMode::Fuzzy,
            search_fuzzy_fallback: false,
            hotkey: "ctrl+alt+j".into(),
            placement: "center".into(),
            preview_width: 40,
            preview_lines: 1,
            dismiss_on_focus_loss: false,
            keys: BTreeMap::from([("delete".into(), "ctrl+d".into())]),
            paste_chords: vec![PasteChord {
                app: "term".into(),
                chord: "shift+insert".into(),
            }],
            unicode_limit: 10,
            delivery_dwell_ms: 20,
            delivery: PasteDelivery::UnicodeInject,
            restore_clipboard: true,
            put_back_after_delete: true,
            paste_and_select: true,
            paste_separator: PasteSeparator::Tab,
            hide_from_capture: true,
            plain_paste_hotkey: "ctrl+alt+p".into(),
            ignore_next_hotkey: "ctrl+alt+i".into(),
            queue_hotkey: "ctrl+alt+q".into(),
            layout: "tabs".into(),
            clips_per_set: 20,
            middle_click: "pin".into(),
            double_click: "edit".into(),
            auto_switch: true,
            edge_trigger: "top_left".into(),
            edge_delay_ms: 900,
            right_hold: true,
            right_hold_delay_ms: 700,
            extra: BTreeMap::new(),
        },
        privacy: PrivacyConfig {
            strict: true,
            denylist: vec!["keeper".into()],
            ignore_patterns: vec![r"^\d{6}$".into()],
            rules: vec![table("app = 'bank'\nstore = false")],
            only_listed_programs: true,
            skip_unlisted_types: true,
            block_programs: true,
            extra: BTreeMap::new(),
        },
        autostart: AutostartConfig {
            enabled: true,
            extra: BTreeMap::new(),
        },
        windows: WindowsConfig {
            helper_auto_elevate: true,
            extra: BTreeMap::new(),
        },
        updates: UpdatesConfig {
            check: false,
            notice_shown: true,
            extra: BTreeMap::new(),
        },
        bar: BarConfig {
            enabled: true,
            items: 7,
            edge: "left".into(),
            monitor: "DP-1".into(),
            opacity: 50,
            extra: BTreeMap::new(),
        },
        plugins: PluginsConfig {
            enabled: false,
            tables: BTreeMap::from([("wordcount".into(), table("limit = 3"))]),
        },
        extra: BTreeMap::from([
            (
                "ui".into(),
                table(
                    "theme = { mode = 'light', font_scale = 1.5 }\n\
                     locale = 'sk'\nfallback_locale = 'de'\n\
                     native_notices = false",
                ),
            ),
            ("tray".into(), table("enabled = false")),
            ("logging".into(), table("level = 'warn'")),
            ("permanents".into(), table("groups = ['a']")),
        ]),
        warned_newer_version: false,
        load_problems: Vec::new(),
        file_fallback: None,
        env_source: None,
        env_overrides: crate::config::ConfigEnvOverrides::default(),
    }
}

/// The `section.field` names of a serialized configuration.
fn fields(config: &Config) -> Vec<String> {
    let mut out = Vec::new();
    for (section, value) in json(config).as_object().unwrap() {
        match value.as_object() {
            Some(table) => out.extend(table.keys().map(|field| format!("{section}.{field}"))),
            None => out.push(section.clone()),
        }
    }
    out
}

#[test]
fn every_config_field_is_exported_or_machine_only() {
    let all = fields(&everything());
    for field in &all {
        let exported = SETTINGS.contains(&field.as_str());
        let machine = MACHINE_ONLY
            .iter()
            .any(|key| field == key || (key.ends_with('.') && field.starts_with(key)));
        assert!(
            exported != machine,
            "{field}: exported {exported}, machine {machine}"
        );
    }
    for key in SETTINGS {
        assert!(all.iter().any(|field| field == key), "{key} is not a field");
    }
}

#[test]
fn export_holds_every_setting_and_nothing_of_this_computer() {
    let mut config = everything();
    config.popup.extra.insert("mystery".into(), true.into());
    config.extra.insert("plugin".into(), table("secret = 'x'"));
    let text = export_toml(&config).unwrap();
    let parsed = parse(&text).unwrap();
    assert_eq!(parsed.ignored, []);
    assert_eq!(parsed.refused, []);
    assert_eq!(parsed.entries.len(), SETTINGS.len());
    for (key, value) in &parsed.entries {
        assert_eq!(*value, value_of(&config, key), "{key}");
    }
    for absent in ["autostart", "windows", "notice_shown", "mystery", "plugin"] {
        assert!(!text.contains(absent), "{absent} in {text}");
    }
    let empty = export_toml(&Config::default()).unwrap();
    assert!(empty.contains("rules = []"), "{empty}");
}

#[test]
fn parse_lists_what_it_leaves_out() {
    let parsed = parse(
        "config_version = 1\n\"popup.hotkey\" = 'x'\nupdates = { check = false, notice_shown = true }\n\
         [autostart]\nenabled = true\n[windows]\nhelper_auto_elevate = true\n\
         [monitor]\nnew_thing = 1\nmin_len = 1979-05-27\n[popup]\nhotkey = 'ctrl+alt+k'\n\
         [history]\nmax_items = 5\n[plugin]\na = 1\n",
    )
    .unwrap();
    let ignored: Vec<(&str, &str)> = parsed
        .ignored
        .iter()
        .map(|note| (note.key.as_str(), note.reason.as_str()))
        .collect();
    for expected in [
        ("config_version", THIS_COMPUTER),
        ("autostart", THIS_COMPUTER),
        ("windows", THIS_COMPUTER),
        ("updates.notice_shown", THIS_COMPUTER),
        ("monitor.new_thing", UNKNOWN),
        ("plugin", UNKNOWN),
        ("popup.hotkey", UNKNOWN),
    ] {
        assert!(ignored.contains(&expected), "{expected:?} in {ignored:?}");
    }
    assert_eq!(
        parsed.refused,
        [Note::new("monitor.min_len", "invalid value")]
    );
    let keys: Vec<_> = parsed.entries.iter().map(|(key, _)| *key).collect();
    assert_eq!(keys.len(), 3, "{keys:?}");

    let error = parse("not toml secret-word").unwrap_err().to_string();
    assert!(!error.contains("secret-word"), "{error}");

    let many = (0..150)
        .map(|n| format!("k{n} = 1\n"))
        .collect::<Vec<_>>()
        .concat();
    let parsed = parse(&many).unwrap();
    assert_eq!(parsed.ignored.len(), MAX_NOTES + 1);
    assert_eq!(parsed.ignored[MAX_NOTES].reason, "50 more");
}

/// Whether changing the defaults by `old`, then by `new`, is marked.
fn marked(key: &'static str, old: &serde_json::Value, new: &serde_json::Value) -> bool {
    let set = |value: &serde_json::Value| {
        let mut root = json(&Config::default());
        let (section, field) = key.split_once('.').unwrap();
        root[section][field] = value.clone();
        serde_json::from_value::<Config>(root).unwrap()
    };
    let changes = diff(&set(old), &set(new), &[key]);
    assert_eq!(changes.len(), 1, "{key}: {old} -> {new}");
    changes[0].weakens
}

#[test]
fn weakening_changes_are_marked() {
    for (key, old, new) in [
        ("privacy.strict", json!(true), json!(false)),
        ("privacy.denylist", json!(["a", "b"]), json!(["a"])),
        ("privacy.ignore_patterns", json!(["a"]), json!(["b"])),
        ("monitor.ignores", json!(["a"]), json!([])),
        ("privacy.only_listed_programs", json!(true), json!(false)),
        ("privacy.skip_unlisted_types", json!(true), json!(false)),
        ("privacy.block_programs", json!(true), json!(false)),
        ("history.max_items", json!(10), json!(11)),
        ("history.max_images", json!(10), json!(0)),
        ("history.max_store_bytes", json!(10), json!(0)),
        ("history.max_age_days", json!(10), json!(20)),
        ("monitor.max_bytes", json!(10), json!(11)),
        (
            "monitor.format_limits",
            json!({"html": 10}),
            json!({"html": 11}),
        ),
        (
            "monitor.format_limits",
            json!({"html": 10}),
            json!({"html": 0}),
        ),
        (
            "monitor.format_limits",
            json!({"html": 10}),
            json!({"rtf": 1}),
        ),
        (
            "monitor.formats",
            json!(["text/plain"]),
            json!(["text/html"]),
        ),
        ("monitor.capture_primary", json!(false), json!(true)),
        ("popup.hide_from_capture", json!(true), json!(false)),
        (
            "privacy.rules",
            json!([{"app": "a", "store": false}]),
            json!([]),
        ),
        (
            "privacy.rules",
            json!([{"app": "a", "store": false}]),
            json!([{"app": "a", "store": true}]),
        ),
        (
            "privacy.rules",
            json!([{"app": "a", "store": false}]),
            json!([{"app": "*"}, {"app": "a", "store": false}]),
        ),
    ] {
        assert!(marked(key, &old, &new), "{key}: {old} -> {new}");
    }
}

#[test]
fn restricting_and_unrelated_changes_are_not_marked() {
    for (key, old, new) in [
        ("privacy.strict", json!(false), json!(true)),
        ("privacy.denylist", json!(["a"]), json!(["a", "b"])),
        ("privacy.ignore_patterns", json!([]), json!(["a"])),
        ("monitor.ignores", json!([]), json!(["a"])),
        ("privacy.only_listed_programs", json!(false), json!(true)),
        ("privacy.skip_unlisted_types", json!(false), json!(true)),
        ("privacy.block_programs", json!(false), json!(true)),
        ("history.max_items", json!(10), json!(9)),
        ("history.max_images", json!(0), json!(5)),
        ("history.max_age_days", json!(0), json!(20)),
        ("monitor.max_bytes", json!(10), json!(9)),
        (
            "monitor.format_limits",
            json!({"html": 10}),
            json!({"html": 9}),
        ),
        ("monitor.format_limits", json!({}), json!({"html": 9})),
        (
            "monitor.formats",
            json!(["text/plain", "text/html"]),
            json!(["text/plain"]),
        ),
        ("monitor.capture_primary", json!(true), json!(false)),
        ("popup.hide_from_capture", json!(false), json!(true)),
        ("popup.hotkey", json!("a"), json!("b")),
        (
            "privacy.rules",
            json!([{"app": "a", "store": false}]),
            json!([{"app": "a", "store": false}, {"app": "b", "store": false}]),
        ),
    ] {
        assert!(!marked(key, &old, &new), "{key}: {old} -> {new}");
    }
}

#[test]
fn an_added_rule_that_lists_a_program_is_marked() {
    let with = |rules: &[&str]| {
        let mut config = Config::default();
        config.privacy.only_listed_programs = true;
        config.privacy.rules = rules.iter().map(|rule| table(rule)).collect();
        config
    };
    let marked =
        |old: &[&str], new: &[&str]| diff(&with(old), &with(new), &["privacy.rules"])[0].weakens;
    assert!(marked(&[], &["app = 'a'"]));
    assert!(!marked(&[], &["app = 'a'\nstore = false"]));
    assert!(!marked(&[], &["app = '*'\nskip = ['html']"]));
    // The earlier rule for every program still decides for `a`.
    assert!(marked(
        &["app = '*'"],
        &["app = '*'", "app = 'a'\nstore = false"]
    ));
}

#[test]
fn diff_holds_only_changed_values() {
    let old = Config::default();
    assert_eq!(diff(&old, &old, SETTINGS), []);
    let mut new = old.clone();
    new.popup.hotkey = "ctrl+alt+k".into();
    let changes = diff(&old, &new, SETTINGS);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].key, "popup.hotkey");
    assert_eq!(changes[0].old, json!("ctrl+alt+h"));
    assert_eq!(changes[0].new, json!("ctrl+alt+k"));
}

#[test]
fn reset_plan_keeps_privacy_lists_unless_asked() {
    let plan = reset_plan(None, false);
    assert_eq!(plan.privacy_kept.len(), PRIVACY_LISTS.len());
    assert_eq!(plan.targets.len(), SETTINGS.len() - PRIVACY_LISTS.len());
    let target = |key: &str| {
        plan.targets
            .iter()
            .find(|(k, _)| *k == key)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(target("history.max_items"), Some(json!(750)));
    assert_eq!(target("updates.check"), Some(json!(true)));
    assert_eq!(
        target("ui.theme"),
        Some(json!({"mode": "system", "font_scale": 1.0}))
    );
    assert_eq!(reset_plan(None, true).targets.len(), SETTINGS.len());

    let keys: Vec<String> = ["popup.keys.*", "privacy.rules", "autostart.enabled", "nope"]
        .map(String::from)
        .to_vec();
    let plan = reset_plan(Some(&keys), false);
    assert_eq!(plan.targets, [("popup.keys", Some(json!({})))]);
    assert_eq!(plan.privacy_kept, ["privacy.rules"]);
    assert_eq!(plan.ignored.len(), 2);
}

#[test]
fn the_language_settings_travel_and_reset() {
    let mut config = everything();
    let parsed = parse(&export_toml(&config).unwrap()).unwrap();
    for (key, tag) in [("ui.locale", "sk"), ("ui.fallback_locale", "de")] {
        assert!(parsed.entries.contains(&(key, json!(tag))), "{key}");
        let plan = reset_plan(Some(&[key.to_string()]), false);
        assert_eq!(plan.targets, [(key, None)]);
        remove(&mut config, key);
    }
    assert!(config.extra["ui"].get("locale").is_none());
    assert!(config.extra["ui"].get("fallback_locale").is_none());
    assert!(config.extra["ui"].get("theme").is_some());
}

#[test]
fn removing_an_extra_setting_keeps_its_neighbours() {
    let mut config = everything();
    config
        .extra
        .insert("ui".into(), table("theme = 1\nother = 2"));
    remove(&mut config, "ui.theme");
    remove(&mut config, "tray.enabled");
    assert_eq!(config.extra["ui"], table("other = 2"));
    assert!(!config.extra.contains_key("tray"));
}

#[test]
fn every_theme_mode_is_exported_and_read_back() {
    for mode in ["system", "dark", "light", "contrast"] {
        let mut config = everything();
        config.extra.insert(
            "ui".into(),
            table(&format!("theme = {{ mode = \"{mode}\" }}")),
        );
        let parsed = parse(&export_toml(&config).unwrap()).unwrap();
        assert!(
            parsed
                .entries
                .contains(&("ui.theme", json!({ "mode": mode }))),
            "{mode}: {:?}",
            parsed.entries
        );
    }
}

#[test]
fn a_new_profile_file_holds_only_the_theme_a_reset_gives() {
    let file: toml::Table = NEW_PROFILE_CONFIG.parse().unwrap();
    assert_eq!(
        serde_json::to_value(file).unwrap(),
        json!({"ui": {"theme": new_profile_theme()}})
    );
}

#[test]
fn the_native_notices_setting_travels_and_resets() {
    let mut config = everything();
    config
        .extra
        .insert("ui".into(), table("native_notices = false"));
    let parsed = parse(&export_toml(&config).unwrap()).unwrap();
    assert!(parsed
        .entries
        .contains(&("ui.native_notices", json!(false))));
    let plan = reset_plan(Some(&["ui.native_notices".to_string()]), false);
    assert_eq!(plan.targets, [("ui.native_notices", None)]);
}

#[test]
fn a_native_notices_value_of_the_wrong_type_is_reported_and_left_out() {
    let dir = std::env::temp_dir().join(format!("cm-notices-type-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, "[ui]\nnative_notices = \"no\"\nlocale = \"sk\"\n").unwrap();
    let config = Config::load(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(config.load_problems.len(), 1);
    assert_eq!(config.load_problems[0].key, "ui.native_notices");
    assert_eq!(config.extra["ui"], table("locale = \"sk\""));
}

#[test]
fn earlier_theme_and_placement_values_load_unchanged() {
    let dir = std::env::temp_dir().join(format!("cm-earlier-values-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    for (placement, mode) in [("cursor", "dark"), ("center", "light")] {
        std::fs::write(
            &path,
            format!("[popup]\nplacement = \"{placement}\"\n[ui.theme]\nmode = \"{mode}\"\nfont_scale = 1.25\n"),
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert!(
            config.load_problems.is_empty(),
            "{:?}",
            config.load_problems
        );
        assert_eq!(config.popup.placement, placement);
        assert_eq!(
            config.extra["ui"],
            table(&format!("theme = {{ mode = '{mode}', font_scale = 1.25 }}"))
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
