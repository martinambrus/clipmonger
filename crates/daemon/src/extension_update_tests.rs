#[cfg(unix)]
use super::data_dirs;
use super::GNOME_EXTENSION_BUILD;
use crate::capture_rules_tests::{gnome, report, rows, set_rules, state, TEXT};
use crate::test_dir::TestDir;
use crate::DaemonState;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;

const CURRENT: Option<&str> = Some(r#"{"version": 3}"#);
const OLD: Option<&str> = Some(r#"{"version": 2}"#);

fn install(data_dir: &Path, metadata: &str) {
    let dir = data_dir.join("gnome-shell/extensions/clipmonger@extensions.clipmonger.dev");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("metadata.json"), metadata).unwrap();
}

/// A service whose GNOME looks in a user and a system folder of the test.
fn service(name: &str, user: Option<&str>, system: Option<&str>) -> (TestDir, DaemonState) {
    let (dir, mut state) = state(&format!("extension-{name}"), json!([]));
    let dirs: Vec<PathBuf> = ["user-data", "system-data"]
        .iter()
        .map(|part| dir.join(part))
        .collect();
    for (data_dir, metadata) in dirs.iter().zip([user, system]) {
        if let Some(metadata) = metadata {
            install(data_dir, metadata);
        }
    }
    state.extension_build.data_dirs = dirs;
    (dir, state)
}

const SETTINGS: [&str; 3] = ["denylist", "ignores", "rules"];

fn choose(state: &DaemonState, setting: &str) {
    if setting == "rules" {
        set_rules(state, json!([{"app": "vault", "store": false}]));
        return;
    }
    let mut config = state.config.lock().unwrap();
    match setting {
        "denylist" => config.privacy.denylist = vec!["vault".into()],
        "ignores" => config.monitor.ignores = vec!["vault".into()],
        "only_listed" => config.privacy.only_listed_programs = true,
        _ => unreachable!(),
    }
}

fn copied(state: &DaemonState, apps: &[&str], text: &str) -> bool {
    report(state, &gnome(apps, &[(TEXT, text.as_bytes())]))
}

fn skip_reason(state: &DaemonState) -> Value {
    state.handle("status", &json!({})).unwrap()["last_skip"]["reason"].clone()
}

fn action(state: &DaemonState) -> Value {
    state.handle("status", &json!({})).unwrap()["extension_update"]["action"].clone()
}

#[test]
fn an_old_extensions_nameless_copy_is_not_stored_while_a_login_would_help() {
    for setting in SETTINGS {
        for hello in [None, Some(2)] {
            let (_dir, state) = service(&format!("drop-{setting}-{hello:?}"), CURRENT, None);
            choose(&state, setting);
            state.gnome_extension_hello(hello);
            state.skip_next_copy.store(true, SeqCst);
            assert!(!copied(&state, &[], "nameless"), "{setting} {hello:?}");
            assert_eq!(rows(&state).len(), 0, "{setting} {hello:?}");
            assert_eq!(skip_reason(&state), "extension_old", "{setting}");
            assert!(state.skip_next_copy.load(SeqCst), "ignore next stays armed");
            state.skip_next_copy.store(false, SeqCst);
            assert!(copied(&state, &["editor"], "named"), "{setting}");
        }
    }
}

/// The list of programs to store refuses a nameless copy by itself, and as a
/// refusal it also keeps the text out and offers to clear it.
#[test]
fn the_list_of_programs_to_store_still_does_its_own_refusing() {
    let (_dir, state) = service("only-listed", CURRENT, None);
    choose(&state, "only_listed");
    state.gnome_extension_hello(None);
    assert!(!copied(&state, &[], "nameless"));
    assert_eq!(rows(&state).len(), 0);
    assert_eq!(skip_reason(&state), "allow_list");
}

#[test]
fn a_nameless_copy_already_on_the_clipboard_is_dropped_without_a_note() {
    let (_dir, state) = service("initial", CURRENT, None);
    choose(&state, "denylist");
    state.gnome_extension_hello(None);
    let mut params = gnome(&[], &[(TEXT, b"held")]);
    params["event"]["initial"] = json!(true);
    assert!(!report(&state, &params));
    assert_eq!(rows(&state).len(), 0);
    assert_eq!(skip_reason(&state), Value::Null);
}

#[test]
fn otherwise_a_nameless_copy_is_stored_as_before() {
    // No setting that needs a name.
    let (_dir, plain) = service("plain", CURRENT, None);
    plain.gnome_extension_hello(None);
    assert!(copied(&plain, &[], "no setting"));
    // Logging in would not bring a current extension.
    for (name, installed) in [("old", OLD), ("missing", None), ("garbage", Some("{"))] {
        let (_dir, state) = service(name, installed, None);
        choose(&state, "denylist");
        state.gnome_extension_hello(None);
        assert!(copied(&state, &[], "installed copy"), "{name}");
    }
    let (_dir, current) = service("current", CURRENT, None);
    choose(&current, "denylist");
    assert!(copied(&current, &[], "no hello"));
    current.gnome_extension_hello(Some(GNOME_EXTENSION_BUILD));
    assert!(copied(&current, &[], "current build"));
    current.gnome_extension_hello(None);
    current.gnome_extension_gone();
    assert!(copied(&current, &[], "gone"));
}

#[test]
fn status_says_what_finishes_the_update() {
    for (name, user, system, expected) in [
        ("user-current", CURRENT, OLD, "login"),
        ("user-newer", Some(r#"{"version": 9}"#), None, "login"),
        // extensions.gnome.org numbers `version` itself.
        (
            "numbered-by-the-site",
            Some(r#"{"version": 1, "clipmonger-build": 3}"#),
            None,
            "login",
        ),
        ("user-old", OLD, CURRENT, "install"),
        ("system-current", None, CURRENT, "login"),
        ("system-old", None, OLD, "install"),
        ("none", None, None, "login"),
        ("unreadable", Some("not json"), OLD, "login"),
    ] {
        let (_dir, state) = service(&format!("status-{name}"), user, system);
        assert_eq!(action(&state), Value::Null, "{name}: nothing connected");
        state.gnome_extension_hello(None);
        assert_eq!(action(&state), expected, "{name}");
        let text = state.handle("status", &json!({})).unwrap()["extension_update"]["text"].clone();
        assert_eq!(
            text,
            if expected == "login" {
                "Log out and in again to finish the update of Clipmonger's GNOME extension."
            } else {
                "Clipmonger's GNOME extension is out of date. Update it, then log out and in again."
            },
            "{name}"
        );
        state.gnome_extension_hello(Some(GNOME_EXTENSION_BUILD + 1));
        assert_eq!(action(&state), Value::Null, "{name}: newer build");
        state.gnome_extension_hello(Some(GNOME_EXTENSION_BUILD - 1));
        assert_eq!(action(&state), expected, "{name}");
        state.gnome_extension_gone();
        assert_eq!(action(&state), Value::Null, "{name}: gone");
    }
}

#[test]
fn the_expected_build_is_the_shipped_extensions_version() {
    let metadata: Value =
        serde_json::from_str(include_str!("../../../gnome-ext/metadata.json")).unwrap();
    assert_eq!(
        metadata["clipmonger-build"].as_u64(),
        Some(GNOME_EXTENSION_BUILD)
    );
}

#[cfg(unix)]
#[test]
fn extensions_are_looked_for_where_gnome_looks() {
    let dirs = |pairs: &[(&str, &str)]| {
        data_dirs(|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    };
    let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
    assert_eq!(
        dirs(&[("HOME", "/h")]),
        paths(&["/h/.local/share", "/usr/local/share", "/usr/share"])
    );
    assert_eq!(
        dirs(&[
            ("HOME", "/h"),
            ("XDG_DATA_HOME", "/d"),
            ("XDG_DATA_DIRS", "/a:/b")
        ]),
        paths(&["/d", "/a", "/b"])
    );
    assert_eq!(
        dirs(&[("HOME", "/h"), ("XDG_DATA_HOME", ""), ("XDG_DATA_DIRS", "")]),
        paths(&["/h/.local/share", "/usr/local/share", "/usr/share"])
    );
}
