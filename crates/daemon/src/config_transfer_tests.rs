//! `config.export`, `config.import` and `config.reset` over the handler.

use std::sync::atomic::{AtomicU64, Ordering};

use clipmonger_core::settings_transfer::{export_toml, value_of};
use serde_json::{json, Value};

use super::test_dir::TestDir;
use super::tests::fresh_state;
use super::*;

static NEXT: AtomicU64 = AtomicU64::new(0);

/// Settings of every kind: scalars, lists, maps, rules and keys outside the
/// typed sections.
const CUSTOM: &str = r#"
[monitor]
format_limits = { html = 1000, image = 0 }
formats = ["text/plain", "text/html"]
ignores = ["vault"]
[history]
max_items = 900
max_age_days = 30
[popup]
hotkey = "ctrl+alt+k"
delivery = "unicode_inject"
keys = { delete = "ctrl+d" }
paste_chords = [{ app = "term", chord = "shift+insert" }]
[privacy]
denylist = ["keeper"]
ignore_patterns = ['^\d{6}$']
only_listed_programs = true
rules = [{ app = "bank", store = false }, { app = "*", skip = ["html"] }]
[updates]
check = false
[ui]
theme = { mode = "light", font_scale = 1.5 }
[tray]
enabled = false
[logging]
level = "warn"
[permanents]
groups = ["work"]
"#;

/// The file settings `toml` holds.
fn parsed(dir: &TestDir, toml: &str) -> clipmonger_core::Config {
    let path = dir.0.join("start.toml");
    std::fs::write(&path, toml).unwrap();
    let config = clipmonger_core::Config::load(&path).unwrap();
    assert_eq!(config.load_problems, []);
    config.without_env()
}

fn daemon(name: &str, toml: &str) -> (TestDir, DaemonState) {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let (dir, state) = fresh_state(&format!("transfer-{name}-{n}"));
    state.set_profile_dir(&dir.0);
    state.set_config(parsed(&dir, toml));
    (dir, state)
}

/// A folder outside every profile.
fn outside(name: &str) -> TestDir {
    let path = std::env::temp_dir().join(format!("cm-transfer-out-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    TestDir(path)
}

fn current(state: &DaemonState) -> clipmonger_core::Config {
    state.config.lock().unwrap().without_env()
}

fn call(state: &DaemonState, method: &str, params: &Value) -> Value {
    state.handle(method, params).unwrap()
}

/// Dry run, then apply the same file.
fn import(state: &DaemonState, dir: &TestDir, text: &str) -> (Value, Value) {
    let path = dir.0.join("import.toml");
    std::fs::write(&path, text).unwrap();
    let checked = call(state, "config.import", &json!({"path": path}));
    let applied = call(
        state,
        "config.import",
        &json!({"path": path, "dry_run": false, "digest": checked["digest"]}),
    );
    (checked, applied)
}

/// List a reset, then apply that list.
fn reset(state: &DaemonState, params: &Value) -> Value {
    let checked = call(state, "config.reset", params);
    let mut apply = params.clone();
    apply["dry_run"] = Value::Bool(false);
    apply["digest"] = checked["digest"].clone();
    call(state, "config.reset", &apply)
}

fn keys(reply: &Value, list: &str) -> Vec<String> {
    reply[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            item.get("key")
                .unwrap_or(item)
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn add_clips(state: &DaemonState, count: i64) {
    add_clips_named(state, "clip", count);
}

fn add_clips_named(state: &DaemonState, name: &str, count: i64) {
    let guard = state.store_read().unwrap();
    let store = guard.as_ref().unwrap();
    let now = recency_ms();
    for n in 0..count {
        let payloads = vec![(
            "text/plain;charset=utf-8".to_string(),
            format!("{name} {n}").into_bytes(),
        )];
        store_payloads(store, "test", false, &payloads, now - count + n);
    }
}

fn clips(state: &DaemonState) -> usize {
    let guard = state.store_read().unwrap();
    let store = guard.as_ref().unwrap();
    store.list_history(1000, 0, false).unwrap().len()
}

#[test]
fn exported_settings_import_into_a_default_profile_unchanged() {
    let (_a, source) = daemon("source", CUSTOM);
    let (b_dir, target) = daemon("target", "");
    let out = outside("roundtrip");
    let file = out.0.join("settings.toml");
    let reply = call(&source, "config.export", &json!({"path": file}));
    assert_eq!(reply["path"], json!(file));
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(call(&source, "config.export", &json!({}))["toml"], text);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let (checked, applied) = import(&target, &b_dir, &text);
    assert_eq!(checked, applied);
    for list in ["ignored", "refused", "env_skipped"] {
        assert_eq!(applied[list], json!([]), "{list}");
    }
    assert!(keys(&applied, "changes").contains(&"popup.keys".to_string()));
    let saved = clipmonger_core::Config::load(&b_dir.0.join("config.toml")).unwrap();
    for config in [current(&target), saved.without_env()] {
        assert_eq!(export_toml(&config).unwrap(), text);
    }
    assert_eq!(
        serde_json::to_value(current(&target)).unwrap(),
        serde_json::to_value(current(&source)).unwrap()
    );
    // Nothing differs any more.
    assert_eq!(import(&target, &b_dir, &text).1["changes"], json!([]));
}

#[test]
fn export_refuses_the_profile_folder_existing_files_and_relative_paths() {
    let (dir, state) = daemon("export", "");
    let out = outside("export");
    let file = out.0.join("s.toml");
    std::fs::write(&file, "mine").unwrap();
    let error = |params: Value| state.handle("config.export", &params).unwrap_err().code;
    assert_eq!(error(json!({"path": file})), "target_exists");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
    call(
        &state,
        "config.export",
        &json!({"path": file, "overwrite": true}),
    );
    assert!(std::fs::read_to_string(&file).unwrap().contains("[popup]"));
    for inside in [dir.0.join("s.toml"), dir.0.join("blobs/s.toml")] {
        assert_eq!(error(json!({"path": inside})), "refused_path");
        assert!(!inside.exists());
    }
    assert_eq!(error(json!({"path": "s.toml"})), "invalid_params");
}

#[test]
fn a_dry_run_writes_nothing_and_a_changed_file_is_not_applied() {
    let (dir, state) = daemon("digest", "");
    let path = dir.0.join("import.toml");
    std::fs::write(&path, "[history]\nmax_items = 5\n").unwrap();
    let checked = call(&state, "config.import", &json!({"path": path}));
    assert_eq!(keys(&checked, "changes"), ["history.max_items"]);
    assert_eq!(current(&state).history.max_items, 750);
    assert!(!dir.0.join("config.toml").exists());

    std::fs::write(&path, "[history]\nmax_items = 1\n").unwrap();
    for digest in [checked["digest"].clone(), Value::Null] {
        let error = state
            .handle(
                "config.import",
                &json!({"path": path, "dry_run": false, "digest": digest}),
            )
            .unwrap_err();
        assert_eq!(error.code, "changed");
    }
    assert_eq!(current(&state).history.max_items, 750);
    assert!(!dir.0.join("config.toml").exists());
}

#[test]
fn invalid_values_are_refused_and_the_rest_applied() {
    let (dir, state) = daemon("invalid", "");
    let (_, reply) = import(
        &state,
        &dir,
        "[history]\nmax_items = -1\nmax_age_days = 9\n[popup]\nhotkey = 'ctrl+alt+k'\n\
         paste_chords = [{ app = '*', chord = 'nope' }]\nunheard_of = 1\n\
         [monitor]\nformat_limits = { video = 1 }\n[privacy]\nignore_patterns = ['(']\n\
         denylist = 'one'\n[autostart]\nenabled = true\n",
    );
    let mut refused = keys(&reply, "refused");
    refused.sort();
    assert_eq!(
        refused,
        [
            "history.max_items",
            "monitor.format_limits",
            "popup.paste_chords",
            "privacy.denylist",
            "privacy.ignore_patterns",
        ]
    );
    let mut ignored = keys(&reply, "ignored");
    ignored.sort();
    assert_eq!(ignored, ["autostart", "popup.unheard_of"]);
    let config = current(&state);
    assert_eq!(config.history.max_age_days, 9);
    assert_eq!(config.popup.hotkey, "ctrl+alt+k");
    assert_eq!(config.history.max_items, 750);
    assert!(!config.autostart.enabled);
    assert_eq!(config.privacy.ignore_patterns, Vec::<String>::new());
}

#[test]
fn an_environment_override_is_neither_exported_nor_imported() {
    let (dir, state) = daemon("env", "");
    // No other test reads this one.
    std::env::set_var("CLIPMONGER_POPUP_PREVIEW_LINES", "7");
    let mut config = parsed(&dir, "[popup]\npreview_lines = 2\n");
    config.apply_env();
    std::env::remove_var("CLIPMONGER_POPUP_PREVIEW_LINES");
    state.set_config(config);
    let text = call(&state, "config.export", &json!({}))["toml"].clone();
    let text = text.as_str().unwrap();
    assert!(text.contains("preview_lines = 2"), "{text}");

    // Asked first: applying reads the environment again.
    let reset = call(
        &state,
        "config.reset",
        &json!({"keys": ["popup.preview_lines"]}),
    );
    assert_eq!(keys(&reset, "env_skipped"), ["popup.preview_lines"]);
    assert_eq!(reset["changes"], json!([]));

    let (_, reply) = import(
        &state,
        &dir,
        "[popup]\npreview_lines = 5\npreview_width = 40\n",
    );
    assert_eq!(keys(&reply, "env_skipped"), ["popup.preview_lines"]);
    assert_eq!(keys(&reply, "changes"), ["popup.preview_width"]);
    assert_eq!(current(&state).popup.preview_lines, 2);
}

#[test]
fn an_import_says_how_many_clips_it_removes() {
    let (dir, state) = daemon("removes", "");
    add_clips(&state, 5);
    let (checked, applied) = import(&state, &dir, "[history]\nmax_items = 2\n");
    assert_eq!(checked["removes_clips"], 3);
    assert_eq!(applied["removes_clips"], 3);
    assert_eq!(clips(&state), 2);
    // Strict mode halves the caps.
    let (checked, _) = import(&state, &dir, "[privacy]\nstrict = true\n");
    assert_eq!(checked["removes_clips"], 1);
    assert_eq!(clips(&state), 1);
}

#[test]
fn reset_restores_the_chosen_keys_and_keeps_privacy_lists() {
    let (dir, state) = daemon("reset", CUSTOM);
    let dry = call(
        &state,
        "config.reset",
        &json!({"keys": ["popup.hotkey", "ui.theme"]}),
    );
    assert_eq!(keys(&dry, "changes"), ["popup.hotkey", "ui.theme"]);
    assert_eq!(current(&state).popup.hotkey, "ctrl+alt+k");
    reset(&state, &json!({"keys": ["popup.hotkey", "ui.theme"]}));
    let config = current(&state);
    assert_eq!(config.popup.hotkey, "ctrl+alt+h");
    assert_eq!(
        config.extra["ui"]["theme"]
            .get("mode")
            .and_then(|m| m.as_str()),
        Some("system")
    );
    assert_eq!(
        config.popup.delivery,
        clipmonger_core::PasteDelivery::UnicodeInject
    );
    let saved = std::fs::read_to_string(dir.0.join("config.toml")).unwrap();
    assert!(saved.contains("mode = \"system\""), "{saved}");

    let all = reset(&state, &json!({"all": true}));
    assert_eq!(
        keys(&all, "kept"),
        [
            "monitor.ignores",
            "privacy.denylist",
            "privacy.ignore_patterns",
            "privacy.rules",
            "privacy.only_listed_programs",
        ]
    );
    let config = current(&state);
    assert_eq!(config.privacy.denylist, ["keeper"]);
    assert_eq!(config.privacy.rules.len(), 2);
    assert!(config.privacy.only_listed_programs);
    assert_eq!(config.history.max_age_days, 0);
    assert_eq!(config.extra.keys().collect::<Vec<_>>(), ["ui"]);

    let lists = reset(&state, &json!({"all": true, "privacy_lists": true}));
    assert_eq!(lists["kept"], json!([]));
    assert!(lists["changes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|change| change["weakens"] == true));
    let mut defaults = serde_json::to_value(clipmonger_core::Config::default()).unwrap();
    defaults["ui"] = json!({"theme": clipmonger_core::settings_transfer::new_profile_theme()});
    assert_eq!(serde_json::to_value(current(&state)).unwrap(), defaults);
}

#[test]
fn reset_keeps_a_history_limit_that_would_remove_clips() {
    let (_dir, state) = daemon("kept", "[history]\nmax_items = 2000\nmax_age_days = 9\n");
    add_clips(&state, 760);
    let reply = reset(&state, &json!({"all": true}));
    assert_eq!(
        reply["kept"],
        json!([{"key": "history.max_items", "reason": "history_limit", "removes": 10}])
    );
    assert_eq!(
        keys(&reply, "changes"),
        ["history.max_age_days", "ui.theme"]
    );
    assert_eq!(reply["removes_clips"], 0);
    let config = current(&state);
    assert_eq!(config.history.max_items, 2000);
    assert_eq!(value_of(&config, "history.max_age_days"), json!(0));
    assert_eq!(clips(&state), 760);
}

#[test]
fn reset_lowers_a_history_limit_that_removes_nothing() {
    let (_dir, state) = daemon("lowered", "[history]\nmax_items = 2000\n");
    add_clips(&state, 3);
    let reply = reset(&state, &json!({"keys": ["history.max_items"]}));
    assert_eq!(reply["kept"], json!([]));
    assert_eq!(current(&state).history.max_items, 750);
    assert_eq!(clips(&state), 3);
}

#[test]
fn an_import_sets_no_hotkey_that_takes_a_typing_or_clipboard_key() {
    const KEYS: [&str; 4] = [
        "popup.hotkey",
        "popup.ignore_next_hotkey",
        "popup.plain_paste_hotkey",
        "popup.queue_hotkey",
    ];
    let (dir, state) = daemon("unsafe-keys", "");
    let before = current(&state);
    let (checked, applied) = import(
        &state,
        &dir,
        "[popup]\nhotkey = 'a'\nplain_paste_hotkey = 'ctrl+v'\n\
         ignore_next_hotkey = 'shift+b'\nqueue_hotkey = 'ctrl+Insert'\n",
    );
    for reply in [&checked, &applied] {
        let mut refused = keys(reply, "refused");
        refused.sort();
        assert_eq!(refused, KEYS, "{reply}");
        for note in reply["refused"].as_array().unwrap() {
            assert_eq!(note["reason"], "unsafe", "{reply}");
        }
        assert_eq!(keys(reply, "changes"), [""; 0]);
    }
    assert_eq!(current(&state), before);
    // Set here by the user, it stays a key the user may choose.
    call(
        &state,
        "config.set",
        &json!({"key": "popup.plain_paste_hotkey", "value": "ctrl+v"}),
    );
    let (checked, _) = import(&state, &dir, "[popup]\nhotkey = 'ctrl+alt+j'\n");
    assert_eq!(keys(&checked, "changes"), ["popup.hotkey"]);
}

/// What the check did not list must not be applied: a change the user made
/// after it would be undone unseen.
#[test]
fn a_setting_changed_since_the_check_refuses_the_apply() {
    let (dir, state) = daemon("stale", "");
    let path = dir.0.join("import.toml");
    std::fs::write(
        &path,
        "[privacy]\nstrict = false\n[popup]\npreview_width = 40\n",
    )
    .unwrap();
    let checked = call(&state, "config.import", &json!({"path": path}));
    assert_eq!(keys(&checked, "changes"), ["popup.preview_width"]);
    call(
        &state,
        "config.set",
        &json!({"key": "privacy.strict", "value": true}),
    );
    let before = current(&state);
    let error = state
        .handle(
            "config.import",
            &json!({"path": path, "dry_run": false, "digest": checked["digest"]}),
        )
        .unwrap_err();
    assert_eq!(error.code, "settings_changed", "{}", error.message);
    assert_eq!(current(&state), before);
}

#[test]
fn an_apply_that_would_remove_other_clips_than_listed_is_refused() {
    let (dir, state) = daemon("stale-removes", "");
    add_clips(&state, 2);
    let path = dir.0.join("import.toml");
    std::fs::write(&path, "[history]\nmax_items = 2\n").unwrap();
    let checked = call(&state, "config.import", &json!({"path": path}));
    assert_eq!(checked["removes_clips"], 0);
    add_clips_named(&state, "later", 3);
    let error = state
        .handle(
            "config.import",
            &json!({"path": path, "dry_run": false, "digest": checked["digest"]}),
        )
        .unwrap_err();
    assert_eq!(error.code, "settings_changed", "{}", error.message);
    assert_eq!(clips(&state), 5);
}

#[test]
fn a_reset_applies_only_the_list_that_was_confirmed() {
    let (_dir, state) = daemon("stale-reset", "[popup]\npreview_width = 40\n");
    let params = json!({"all": true});
    let checked = call(&state, "config.reset", &params);
    call(
        &state,
        "config.set",
        &json!({"key": "privacy.strict", "value": true}),
    );
    let before = current(&state);
    for digest in [checked["digest"].clone(), Value::Null] {
        let error = state
            .handle(
                "config.reset",
                &json!({"all": true, "dry_run": false, "digest": digest}),
            )
            .unwrap_err();
        assert_eq!(error.code, "settings_changed", "{}", error.message);
    }
    assert_eq!(current(&state), before);
    reset(&state, &params);
    assert!(!current(&state).privacy.strict);
}

/// The one change of `key`.
fn change(reply: &Value, key: &str) -> Value {
    let changes = reply["changes"].as_array().unwrap();
    let found = changes.iter().find(|change| change["key"] == key);
    found.unwrap_or_else(|| panic!("{key}: {reply}")).clone()
}

fn values(change: &Value, side: &str) -> Vec<Value> {
    let entries = change[side].as_array().unwrap();
    entries.iter().map(|entry| entry["value"].clone()).collect()
}

#[test]
fn a_change_of_a_list_names_every_entry_added_and_removed() {
    // Together over what one value of a reply may take.
    let stays: Vec<String> = ('c'..'i')
        .map(|c| format!("'{}'", c.to_string().repeat(900)))
        .collect();
    let stays = stays.join(", ");
    let long = "a".repeat(900);
    let start = format!(
        "[privacy]\nignore_patterns = [{stays}, '{long}']\n\
         rules = [{{ app = 'a', store = false }}, {{ app = 'b', store = false }}]\n\
         [popup]\nkeys = {{ delete = 'ctrl+d' }}\n"
    );
    let (dir, state) = daemon("lists", &start);
    let longer = "b".repeat(950);
    let (checked, applied) = import(
        &state,
        &dir,
        &format!(
            "[privacy]\nignore_patterns = [{stays}, '{longer}']\n\
             rules = [{{ app = 'b', store = false }}, {{ app = 'a', store = false }}]\n\
             [popup]\nkeys = {{ delete = 'ctrl+x' }}\n"
        ),
    );
    for reply in [&checked, &applied] {
        let patterns = change(reply, "privacy.ignore_patterns");
        assert_eq!(values(&patterns, "added"), [json!(longer)]);
        assert_eq!(values(&patterns, "removed"), [json!(long)]);
        assert_eq!(patterns["hidden"], 0);
        assert_eq!(patterns.get("old"), None, "no second copy of the list");
        let keys = change(reply, "popup.keys");
        assert_eq!(values(&keys, "added"), [json!("delete = ctrl+x")]);
        assert_eq!(values(&keys, "removed"), [json!("delete = ctrl+d")]);
        // The first matching rule decides, so a moved one is named with
        // its old and its new place.
        let rules = change(reply, "privacy.rules");
        let places = |side: &str| -> Vec<(Value, Value)> {
            let entries = rules[side].as_array().unwrap();
            let place = |e: &Value| (e["at"].clone(), e["value"]["app"].clone());
            entries.iter().map(place).collect()
        };
        assert_eq!(places("removed"), [(json!(1), json!("a"))], "{rules}");
        assert_eq!(places("added"), [(json!(2), json!("a"))], "{rules}");
    }
}

/// Past what a person could read the list is cut, and then nothing is
/// applied from it, whether it weakens privacy or not.
#[test]
fn a_list_too_long_to_show_is_not_applied() {
    let many: Vec<String> = (0..3000).map(|n| format!("'program {n}'")).collect();
    let start = format!("[privacy]\ndenylist = [{}]\n", many.join(", "));
    let (dir, state) = daemon("too-long", &start);
    let path = dir.0.join("import.toml");
    std::fs::write(&path, "[privacy]\ndenylist = []\n").unwrap();
    let params = json!({"keys": ["privacy.denylist"], "privacy_lists": true});
    for (method, apply) in [
        ("config.import", json!({"path": path})),
        ("config.reset", params),
    ] {
        let checked = refuses_the_apply(&state, method, apply, "privacy.denylist");
        let list = change(&checked, "privacy.denylist");
        assert_eq!(list["removed"].as_array().unwrap().len(), 2000, "{method}");
        assert_eq!(list["hidden"], 1000, "{method}");
        assert!(checked.to_string().len() < 300 * 1024, "{method}");
    }
    // Adding as many only restricts, and still cannot be read.
    let (dir, state) = daemon("long-added", "");
    let path = dir.0.join("import.toml");
    std::fs::write(&path, &start).unwrap();
    let checked = refuses_the_apply(
        &state,
        "config.import",
        json!({"path": path}),
        "privacy.denylist",
    );
    assert_eq!(change(&checked, "privacy.denylist")["hidden"], 1000);
}

/// Check with `method`, see that `key` is reported as unshown, and that the
/// apply is refused, naming it, with nothing changed.
fn refuses_the_apply(state: &DaemonState, method: &str, mut params: Value, key: &str) -> Value {
    let before = current(state);
    let checked = call(state, method, &params);
    assert_eq!(checked["unshown"], json!([key]), "{method}");
    params["dry_run"] = Value::Bool(false);
    params["digest"] = checked["digest"].clone();
    let error = state.handle(method, &params).unwrap_err();
    assert_eq!(error.code, "too_large", "{method}: {}", error.message);
    let what = if method == "config.reset" {
        "reset"
    } else {
        "file"
    };
    assert_eq!(
        error.message,
        format!(
            "{key} is too long to show, so this {what} cannot be applied. \
             Shorten it or set it by hand."
        )
    );
    assert_eq!(current(state), before, "{method}");
    checked
}

#[test]
fn a_single_value_too_long_to_show_is_not_applied() {
    let long = "a".repeat(201 * 1024);
    let (dir, state) = daemon("long-value", &format!("[logging]\nlevel = '{long}'\n"));
    let path = dir.0.join("import.toml");
    std::fs::write(&path, "[logging]\nlevel = 'info'\n").unwrap();
    for (method, params) in [
        ("config.import", json!({"path": path})),
        ("config.reset", json!({"keys": ["logging.level"]})),
    ] {
        let checked = refuses_the_apply(&state, method, params, "logging.level");
        assert_eq!(change(&checked, "logging.level")["weakens"], false);
    }
}

#[test]
fn a_long_value_is_shown_in_full_and_applied() {
    let (old, new) = ("a".repeat(150 * 1024), "b".repeat(150 * 1024));
    let (dir, state) = daemon("full-value", &format!("[logging]\nlevel = '{old}'\n"));
    let (checked, applied) = import(&state, &dir, &format!("[logging]\nlevel = '{new}'\n"));
    for reply in [checked, applied] {
        let level = change(&reply, "logging.level");
        assert_eq!((&level["old"], &level["new"]), (&json!(old), &json!(new)));
        assert_eq!(reply["unshown"], json!([]));
    }
}

/// Each fits by itself, but a reply is one line of bounded length.
#[test]
fn values_too_long_together_are_not_all_shown() {
    let (old, new) = ("a".repeat(190 * 1024), "b".repeat(190 * 1024));
    let start = format!("[logging]\nlevel = '{old}'\n[ui]\ntheme = '{old}'\n");
    let (dir, state) = daemon("together", &start);
    let path = dir.0.join("import.toml");
    let text = format!("[logging]\nlevel = '{new}'\n[ui]\ntheme = '{new}'\n");
    std::fs::write(&path, text).unwrap();
    let checked = call(&state, "config.import", &json!({"path": path}));
    assert_ne!(checked["unshown"], json!([]));
    assert!(checked.to_string().len() < 900 * 1024);
}
