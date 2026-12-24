//! `config export` and `config import` against a scripted daemon.

#![cfg(unix)]

mod support;

use serde_json::{json, Value};

fn plan() -> Value {
    json!({
        "changes": [
            {"key": "privacy.strict", "old": true, "new": false, "weakens": true},
            {"key": "ui.theme", "old": null, "new": {"mode": "light"}, "weakens": false},
        ],
        "ignored": [{"key": "bad\u{9b}key", "reason": "unknown setting"}],
        "refused": [{"key": "history.max_items", "reason": "invalid value"}],
        "env_skipped": ["popup.hotkey"],
        "kept": [],
        "removes_clips": 4,
        "digest": "abc",
    })
}

#[test]
fn import_without_yes_lists_the_changes_and_stops() {
    let (output, requests) = support::run(
        &["config", "import", "s.toml"],
        &[],
        vec![("config.import", plan())],
    );
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in [
        "privacy.strict: true -> false  [weakens privacy]\n",
        "ui.theme: (not set) -> {\"mode\":\"light\"}\n",
        "ignored: bad\\u{9b}key (unknown setting)\n",
        "refused: history.max_items (invalid value)\n",
        "skipped, set by the environment: popup.hotkey\n",
        "applying removes 4 clips\n",
    ] {
        assert!(stdout.contains(line), "{line:?} in {stdout}");
    }
    assert_eq!(requests.len(), 2, "{requests:?}");
    let path = requests[1]["params"]["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).is_absolute(), "{path}");
    assert_eq!(requests[1]["params"].get("dry_run"), None);
}

#[test]
fn import_with_yes_applies_the_checked_file() {
    let (output, requests) = support::run(
        &["config", "import", "/tmp/s.toml", "--yes"],
        &[],
        vec![("config.import", plan()), ("config.import", plan())],
    );
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("changed 2 settings"));
    assert_eq!(
        requests[2]["params"],
        json!({"path": "/tmp/s.toml", "dry_run": false, "digest": "abc"})
    );
}

#[test]
fn export_to_stdout_prints_the_text_and_warns() {
    let (output, _) = support::run(
        &["config", "export", "-"],
        &[],
        vec![("config.export", json!({"toml": "[popup]\n"}))],
    );
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "[popup]\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("can read everything"));
}

#[test]
fn export_to_an_existing_file_says_how_to_replace_it() {
    let error = clipmonger_ipc::proto::IpcError::new("target_exists", "exists".to_string());
    let (output, requests) = support::run_with_replies(
        &["config", "export", "/tmp/s.toml"],
        &[],
        vec![("config.export", Err(error))],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--overwrite"));
    assert_eq!(requests[1]["params"]["overwrite"], json!(false));
}

#[test]
fn import_with_settings_asks_for_a_plan_under_them() {
    for (args, settings) in [
        (&["import", "/tmp/a.zip"][..], false),
        (&["import", "/tmp/a.zip", "--settings"][..], true),
    ] {
        let (output, requests) = support::run(
            args,
            &[],
            vec![
                ("transfer.plan", json!({"job": 1})),
                (
                    "transfer.status",
                    json!({"state": "done", "result": {"digest": "abc"}}),
                ),
            ],
        );
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(requests[1]["params"]["settings"], json!(settings));
    }
}

#[test]
fn an_import_lists_every_hotkey_it_adds_and_words_why_one_is_left_out() {
    let added: Vec<Value> = (1..=120)
        .map(|n| json!({"group": "g", "name": format!("n{n}"), "hotkey": format!("ctrl+alt+{n}")}))
        .collect();
    let result = json!({
        "digest": "abc",
        "hotkeys_added": {"items": added, "count": 120},
        "hotkeys_dropped": {"items": [
            {"group": "g", "name": "p", "hotkey": "ctrl+v", "why": "unsafe"},
        ], "count": 1},
        "settings": {"changes": [], "refused": [{"key": "popup.hotkey", "reason": "unsafe"}]},
    });
    let (output, _) = support::run(
        &["import", "/tmp/a.zip", "--settings"],
        &[],
        vec![
            ("transfer.plan", json!({"job": 1})),
            (
                "transfer.status",
                json!({"state": "done", "result": result}),
            ),
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in [
        "hotkey added to g/n1: ctrl+alt+1\n",
        "hotkey added to g/n120: ctrl+alt+120\n",
        "hotkey dropped from g/p: ctrl+v (would take a typing or clipboard key)\n",
        "refused: popup.hotkey (would take a typing or clipboard key)\n",
    ] {
        assert!(stdout.contains(line), "{line:?} in {stdout}");
    }
}

#[test]
fn an_import_speaks_of_refused_records_not_lines() {
    let result = json!({"digest": "abc", "lines_refused": {"over_cap_line": 2}});
    let (output, _) = support::run(
        &["import", "/tmp/clips.dat"],
        &[],
        vec![
            ("transfer.plan", json!({"job": 1})),
            (
                "transfer.status",
                json!({"state": "done", "result": result}),
            ),
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("records refused, over cap line: 2\n"),
        "{stdout}"
    );
}

#[test]
fn a_change_of_a_list_prints_every_entry() {
    let added: Vec<Value> = (1..=300)
        .map(|n| json!({"value": format!("program {n}")}))
        .collect();
    let mut reply = plan();
    reply["changes"] = json!([
        {"key": "privacy.denylist", "weakens": true, "hidden": 7,
            "added": added, "removed": [{"value": "bad\u{9b}entry"}]},
        {"key": "privacy.rules", "weakens": false, "hidden": 0, "removed": [],
            "added": [{"at": 2, "value": {"app": "bank", "store": false}}]},
        {"key": "monitor.formats", "weakens": false, "hidden": 0,
            "added": [], "removed": []},
    ]);
    let (output, _) = support::run(
        &["config", "import", "s.toml"],
        &[],
        vec![("config.import", reply)],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in [
        "privacy.denylist:  [weakens privacy]\n",
        "  removed: bad\\u{9b}entry\n",
        "  added: program 1\n",
        "  added: program 300\n",
        "  7 more entries are not shown\n",
        "  added: {\"app\":\"bank\",\"store\":false} (position 2)\n",
        "monitor.formats:\n  only the order changes\n",
    ] {
        assert!(stdout.contains(line), "{line:?} in {stdout}");
    }
}

const UNSHOWN: &str = "privacy.denylist is too long to show, so this file cannot be applied. \
     Shorten it or set it by hand.";

fn unshown_plan() -> Value {
    let mut reply = plan();
    reply["changes"] = json!([{"key": "privacy.denylist", "weakens": false, "hidden": 1,
        "added": [{"value": "one"}], "removed": []}]);
    reply["unshown"] = json!(["privacy.denylist"]);
    reply
}

#[test]
fn a_setting_too_long_to_show_is_said_and_not_applied() {
    for yes in [false, true] {
        let mut args = vec!["config", "import", "s.toml"];
        args.extend(yes.then_some("--yes"));
        let (output, requests) = support::run(&args, &[], vec![("config.import", unshown_plan())]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains(UNSHOWN), "{yes}: {stdout}");
        assert!(!stderr.contains("run with --yes"), "{stderr}");
        assert_eq!(output.status.code(), Some(if yes { 1 } else { 2 }));
        assert_eq!(requests.len(), 2, "only the check: {requests:?}");
    }
}

#[test]
fn an_import_with_a_setting_too_long_to_show_starts_no_apply() {
    for yes in [false, true] {
        let mut args = vec!["import", "/tmp/a.zip", "--settings"];
        args.extend(yes.then_some("--yes"));
        let result = json!({"digest": "abc", "settings": unshown_plan()});
        let (output, requests) = support::run(
            &args,
            &[],
            vec![
                ("transfer.plan", json!({"job": 1})),
                (
                    "transfer.status",
                    json!({"state": "done", "result": result}),
                ),
            ],
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains(UNSHOWN), "{yes}: {stdout}");
        assert!(!stderr.contains("run with --yes"), "{stderr}");
        assert_eq!(output.status.code(), Some(if yes { 1 } else { 2 }));
        assert_eq!(requests.len(), 3, "no apply: {requests:?}");
    }
}

#[test]
fn clips_over_the_history_limit_come_with_what_to_do() {
    let result = json!({"digest": "abc",
        "history": {"new": 1, "duplicate": 0, "deleted": 0, "refused": {"history_limit": 3}}});
    let (output, _) = support::run(
        &["import", "/tmp/clips.dat"],
        &[],
        vec![
            ("transfer.plan", json!({"job": 1})),
            (
                "transfer.status",
                json!({"state": "done", "result": result}),
            ),
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines = "  refused, history limit: 3\n  \
        Imported clips never push out yours. Raise History maximum items (or the other \
        history limits) first to import them.\n";
    assert!(stdout.contains(lines), "{stdout}");
}
