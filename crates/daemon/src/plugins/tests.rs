//! What the harness of `tests/plugin_host.rs` does not reach.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use clipmonger_core::Store;
use serde_json::json;

use super::grant::{self, Grant, Grants};
use super::{approve_plugin_folder, views, PluginHost, PluginLimits};
use crate::test_dir::TestDir;
use crate::DaemonState;

fn profile(name: &str) -> TestDir {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("cm-plugin-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("plugins")).expect("profile");
    TestDir(dir)
}

/// A plugin that is a shell script writing `ran` beside the profile's plugins.
fn add(profile: &TestDir, id: &str) -> PathBuf {
    add_script(profile, id, "", ": > ../../ran\nexec 3>&1 cat >/dev/null\n")
}

fn add_script(profile: &TestDir, id: &str, capabilities: &str, script: &str) -> PathBuf {
    let folder = profile.join("plugins").join(id);
    std::fs::create_dir_all(&folder).expect("folder");
    let manifest = format!(
        "id = \"{id}\"\nversion = \"1\"\nipc_range = {{ min = 1, max = 1 }}\n\
         entrypoint = \"run.sh\"\ncapabilities = [{capabilities}]\n"
    );
    std::fs::write(folder.join("plugin.toml"), manifest).expect("manifest");
    let program = folder.join("run.sh");
    std::fs::write(&program, format!("#!/bin/sh\n{script}")).expect("program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).expect("mode");
    folder
}

fn daemon(profile: &TestDir) -> Arc<DaemonState> {
    let state = Arc::new(DaemonState::new(Store::open(profile).expect("store")));
    state.set_profile_dir(profile);
    state
}

fn state_of(state: &DaemonState) -> String {
    let list = state.handle("plugin.list", &json!({})).expect("list");
    list["plugins"][0]["state"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn a_folder_changed_while_the_daemon_was_down_does_not_start() {
    let profile = profile("offline");
    let folder = add(&profile, "edited");
    approve_plugin_folder(&profile, "edited").expect("approve");
    std::fs::write(folder.join("added"), "x").expect("change");
    let state = daemon(&profile);
    let host = PluginHost::start_with(&state, PluginLimits::default());
    let deadline = Instant::now() + Duration::from_secs(5);
    while state_of(&state) != "changed" {
        assert!(Instant::now() < deadline, "{}", state_of(&state));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!profile.join("ran").exists());
    drop(host);
}

#[test]
fn leftovers_of_an_install_are_removed_when_the_host_starts() {
    let profile = profile("sweep");
    for name in [".incoming-1", ".old-2", ".kept"] {
        std::fs::create_dir_all(profile.join("plugins").join(name)).expect("folder");
    }
    let state = daemon(&profile);
    drop(PluginHost::start(&state));
    assert!(!profile.join("plugins").join(".incoming-1").exists());
    assert!(!profile.join("plugins").join(".old-2").exists());
    assert!(profile.join("plugins").join(".kept").exists());
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn frame(method: &str, params: &str) -> String {
    format!(
        "printf '%s\\n' '{{\"v\":\"ipc/v1\",\"id\":\"{method}\",\"kind\":\"req\",\
         \"method\":\"{method}\",\"params\":{params}}}'\n"
    )
}

/// A running plugin with one tray item, which answers nothing.
fn silent_item(profile: &TestDir) -> (Arc<DaemonState>, PluginHost, PathBuf) {
    let script = frame("hello", r#"{"min":1,"max":1}"#)
        + &frame(
            "ui.contribute",
            r#"{"items":[{"id":"a","place":"tray","label":"A"}]}"#,
        )
        + "exec 3>&1 cat >/dev/null\n";
    let folder = add_script(profile, "menu", "\"ui.contribute\"", &script);
    approve_plugin_folder(profile, "menu").expect("approve");
    let state = daemon(profile);
    // The tick is far off: only an invocation can notice a change.
    let limits = PluginLimits {
        tick: Duration::from_secs(600),
        ..PluginLimits::default()
    };
    let host = PluginHost::start_with(&state, limits);
    wait_for("the item", || {
        let list = state.handle("plugin.list", &json!({})).expect("list");
        list["plugins"][0]["items"][0]["id"] == "a"
    });
    (state, host, folder)
}

fn invoke(state: &DaemonState) -> String {
    match state.handle("plugin.invoke", &json!({"plugin": "menu", "item": "a"})) {
        Ok(_) => "ok".into(),
        Err(error) => error.code,
    }
}

#[test]
fn a_plugin_may_leave_four_invocations_unanswered() {
    let profile = profile("busy");
    let (state, host, _) = silent_item(&profile);
    let codes: Vec<String> = (0..5).map(|_| invoke(&state)).collect();
    assert_eq!(codes, ["ok", "ok", "ok", "ok", "busy"]);
    drop(host);
}

#[test]
fn an_invocation_of_a_changed_plugin_stops_it() {
    let profile = profile("invoke-changed");
    let (state, host, folder) = silent_item(&profile);
    std::fs::write(folder.join("added"), "x").expect("change");
    assert_eq!(invoke(&state), "changed");
    assert_eq!(state_of(&state), "changed");
    drop(host);
}

#[test]
fn a_hello_without_version_1_stops_the_plugin_at_once() {
    let profile = profile("version");
    let script = "echo . >> ../../launches\n".to_string()
        + &frame("hello", r#"{"min":2,"max":3}"#)
        + "exec 3>&1 cat >/dev/null\n";
    add_script(&profile, "newer", "", &script);
    approve_plugin_folder(&profile, "newer").expect("approve");
    let state = daemon(&profile);
    let limits = PluginLimits {
        restart_pauses: [Duration::from_millis(10); 2],
        ..PluginLimits::default()
    };
    let host = PluginHost::start_with(&state, limits);
    wait_for("the stop", || state_of(&state) == "stopped");
    let list = state.handle("plugin.list", &json!({})).expect("list");
    assert_eq!(list["plugins"][0]["problem"], "version");
    let launches = std::fs::read_to_string(profile.join("launches")).expect("launches");
    assert_eq!(launches.lines().count(), 1);
    drop(host);
}

fn grant_until(until: Instant) -> Grant {
    Grant {
        clip: uuid::Uuid::nil(),
        target: None,
        focus: None,
        window: grant::Window::default(),
        until,
    }
}

#[test]
fn a_grant_is_used_once_by_its_own_plugin_before_its_time_ends() {
    let grants = Grants::default();
    let now = Instant::now();
    let until = now + Duration::from_secs(5);
    grants.set("a", Some(grant_until(until)));
    assert!(grants.take("b", now).is_none(), "another plugin");
    assert!(grants.take("a", now).is_some());
    assert!(grants.take("a", now).is_none(), "used");
    grants.set("a", Some(grant_until(until)));
    assert!(grants.take("a", until).is_none(), "over");
}

#[test]
fn where_windows_have_numbers_no_target_gives_no_grant() {
    let profile = profile("no-target");
    let state = daemon(&profile);
    assert!(!grant::desktop(&state).targets);
    state.caps.register_backend("windows", full_caps());
    let desktop = grant::desktop(&state);
    assert!(desktop.targets);
    assert_eq!(grant::bind(desktop, None, || None), None);
    assert_eq!(
        grant::bind(desktop, Some(7), || None),
        Some((Some(7), None))
    );
}

#[cfg(linux_wayland)]
#[test]
fn a_focus_change_ends_the_grant_where_only_it_can_be_seen() {
    let desktop = grant::Desktop {
        targets: false,
        focus: true,
    };
    assert_eq!(grant::bind(desktop, None, || None), None, "no window");
    let profile = profile("focus");
    let state = daemon(&profile);
    let editor = || vec!["editor".to_string()];
    state.focus.lock().expect("focus").activated(editor());
    let since = state.focus.lock().expect("focus").changes;
    let (_, focus) = grant::bind(desktop, None, || Some(since)).expect("bound");
    let held = Grant {
        focus,
        ..grant_until(Instant::now())
    };
    assert!(grant::still_there(&state, &held));
    state.focus.lock().expect("focus").activated(editor());
    assert!(!grant::still_there(&state, &held));
}

#[cfg(linux_wayland)]
#[test]
fn the_window_of_a_paste_is_looked_at_until_the_keys_are_pressed() {
    let profile = profile("focus-kept");
    let state = daemon(&profile);
    let activate = |id: &str| {
        let mut focus = state.focus.lock().expect("focus");
        focus.activated(vec![id.to_string()]);
        focus.changes
    };
    let since = activate("editor");
    assert!(state.focus_kept(&json!({"focus": since})));
    activate("terminal");
    assert!(!state.focus_kept(&json!({"focus": since})));
    assert!(state.focus_kept(&json!({})), "an ordinary paste names none");
}

fn plugin_adds(state: &DaemonState, text: &[u8], stopped: &std::sync::atomic::AtomicBool) -> bool {
    let (source, size) = ("clipmonger-plugin", text.len() as u64);
    let text = Some(text.to_vec());
    state
        .add_input(source, "text/plain", size, text, true, Some(stopped))
        .is_ok()
}

fn clips(state: &DaemonState) -> usize {
    let list = state.handle("history.list", &json!({})).expect("list");
    list["clips"].as_array().map_or(0, Vec::len)
}

/// A request that waited while its plugin was stopped finds another history.
#[test]
fn a_stopped_plugin_adds_nothing() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let profile = profile("stopped");
    let state = daemon(&profile);
    let stopped = AtomicBool::new(false);
    assert!(plugin_adds(&state, b"first", &stopped));
    let held = state.profile_op.lock().expect("lock");
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| plugin_adds(&state, b"later", &stopped));
        std::thread::sleep(Duration::from_millis(100));
        stopped.store(true, Ordering::SeqCst);
        drop(held);
        assert!(!waiting.join().expect("thread"));
    });
    assert_eq!(clips(&state), 1);
}

#[test]
fn a_plugin_adds_nothing_that_is_too_large_to_keep() {
    let profile = profile("too-large");
    let state = daemon(&profile);
    let mut config = clipmonger_core::Config::default();
    config.monitor.max_bytes = 2;
    state.set_config(config);
    assert!(!plugin_adds(&state, b"first", &false.into()));
    assert_eq!(clips(&state), 0);
}

#[test]
fn a_listed_folder_that_is_no_plugin_can_be_removed() {
    let profile = profile("no-plugin");
    let folder = profile.join("plugins").join("My Plugin");
    std::fs::create_dir_all(&folder).expect("folder");
    let state = daemon(&profile);
    assert_eq!(state_of(&state), "invalid");
    for name in ["../plugins", "..", "My Plugin/.."] {
        let refused = state.handle("plugin.remove", &json!({"id": name}));
        assert_eq!(refused.expect_err(name).code, "invalid_params");
    }
    state
        .handle("plugin.remove", &json!({"id": "My Plugin"}))
        .expect("removed");
    assert!(!folder.exists());
    assert!(profile.join("plugins").is_dir());
}

#[test]
fn a_capture_is_not_told_once_monitoring_is_paused() {
    let profile = profile("paused");
    let state = daemon(&profile);
    state.set_config(clipmonger_core::Config::default());
    let text = "aGVsbG8=";
    state
        .handle(
            "capture.report",
            &json!({"event": {"sensitive": false, "origin": "Clipboard"},
                    "payloads": {"text/plain": text}}),
        )
        .expect("capture");
    let list = state.handle("history.list", &json!({})).expect("list");
    let id = list["clips"][0]["id"].as_str().expect("id");
    let id = uuid::Uuid::parse_str(id).expect("uuid");
    assert!(views::captured(&state, id, true).unwrap().is_some());
    state
        .handle("monitor.set", &json!({"state": "Off"}))
        .expect("pause");
    assert!(views::captured(&state, id, true).is_err());
}

fn full_caps() -> clipmonger_platform::types::BackendCaps {
    use clipmonger_platform::types::{BackendCaps, Level, PasteCaps, PasteStrategy};
    BackendCaps {
        monitor: Level::Full,
        transfer: Level::Full,
        hotkey: Level::Full,
        paste: PasteCaps {
            level: Level::Full,
            strategy: PasteStrategy::ClipboardRestore,
            reason: String::new(),
        },
        tray: Level::Full,
        autostart: false,
        primary_selection: false,
        notes: Vec::new(),
    }
}

/// Copy `hello` as the capture backend would.
fn capture(state: &DaemonState) {
    state
        .handle(
            "capture.report",
            &json!({"event": {"sensitive": false, "origin": "Clipboard"},
                    "payloads": {"text/plain": "aGVsbG8="}}),
        )
        .expect("capture");
}

/// What the running plugin was sent, which its script keeps in `got`.
fn got(profile: &TestDir) -> String {
    std::fs::read_to_string(profile.join("got")).unwrap_or_default()
}

/// A running plugin that has subscribed twice.
fn subscribed_twice(profile: &TestDir) -> (Arc<DaemonState>, PluginHost) {
    let subscribe = frame("events.subscribe", r#"{"topics":["clip.captured"]}"#);
    let script = frame("hello", r#"{"min":1,"max":1}"#)
        + &subscribe
        + &subscribe
        + &frame("status", "{}")
        + "exec 3>&1 cat >../../got\n";
    add_script(profile, "ears", "\"events.capture\"", &script);
    approve_plugin_folder(profile, "ears").expect("approve");
    let state = daemon(profile);
    state.set_config(clipmonger_core::Config::default());
    let host = PluginHost::start_with(&state, PluginLimits::default());
    wait_for("the replies", || got(profile).contains("monitoring_paused"));
    (state, host)
}

#[test]
fn a_plugin_that_subscribes_twice_is_one_listener_and_still_hears() {
    let profile = profile("subscribe-twice");
    let (state, host) = subscribed_twice(&profile);
    assert_eq!(state.plugins.listeners.len(), 1);
    capture(&state);
    wait_for("the event", || got(&profile).contains("clip.captured"));
    drop(host);
}

#[test]
fn a_subscribed_plugin_receives_all_two_hundred_copies_held_while_locked() {
    let profile = profile("held-two-hundred");
    let (state, host) = subscribed_twice(&profile);
    state.set_work_factor(4);
    let jobs = crate::EncryptionJobs::start(&state);
    state
        .handle_owned(
            "encryption.enable",
            json!({"passphrase": "plugin-event-test"}),
        )
        .unwrap();
    drop(jobs);
    state.handle("encryption.lock", &json!({})).unwrap();
    for number in 0..crate::history_lock::HELD_COPIES {
        assert!(state.ingest_capture(
            "x11",
            false,
            &[("text/plain".into(), format!("held {number}").into_bytes())]
        ));
    }
    assert!(!got(&profile).contains("clip.captured"));
    state
        .handle_owned(
            "encryption.unlock",
            json!({"passphrase": "plugin-event-test"}),
        )
        .unwrap();
    wait_for("all held capture events", || {
        got(&profile)
            .matches("\"method\":\"clip.captured\"")
            .count()
            == crate::history_lock::HELD_COPIES
    });
    drop(host);
}

#[test]
fn a_run_that_ended_leaves_no_listener() {
    let profile = profile("listener-gone");
    let (state, host) = subscribed_twice(&profile);
    state
        .handle("plugin.disable", &json!({"id": "ears"}))
        .expect("disable");
    assert_eq!(state.plugins.listeners.len(), 0);
    drop(host);
}

#[test]
fn a_new_popup_cancels_every_pending_grant() {
    use crate::popup::PopupSource;
    use clipmonger_platform::types::HotkeyActivation;

    let profile = profile("popup-grant");
    let state = daemon(&profile);
    let until = Instant::now() + Duration::from_secs(60);
    let pending = || {
        for id in ["a", "b"] {
            state.plugins.grants.set(id, Some(grant_until(until)));
        }
    };
    let left = || {
        ["a", "b"]
            .iter()
            .filter(|id| state.plugins.grants.take(id, Instant::now()).is_some())
            .count()
    };
    pending();
    state.trigger_popup(PopupSource::Request);
    assert_eq!(left(), 0, "request");
    pending();
    state.trigger_popup_activation(HotkeyActivation::default());
    assert_eq!(left(), 0, "press");
    pending();
    state.trigger_popup_activation(HotkeyActivation::default());
    assert_eq!(left(), 2, "a press that opens nothing");
}

fn remove(state: &DaemonState, id: &str) {
    state
        .handle("plugin.remove", &json!({"id": id}))
        .expect("remove");
}

#[test]
fn removing_a_plugin_removes_its_log() {
    let profile = profile("remove-log");
    add(&profile, "chatty");
    let logs = profile.join("logs");
    std::fs::create_dir_all(&logs).expect("logs");
    let log = logs.join("plugin-chatty.log");
    std::fs::write(&log, "a clip").expect("log");
    let other = logs.join("plugin-other.log");
    std::fs::write(&other, "kept").expect("log");
    remove(&daemon(&profile), "chatty");
    assert!(!log.exists());
    assert!(other.exists());
}

#[test]
fn removing_a_plugin_unlinks_a_linked_log() {
    let profile = profile("remove-link");
    add(&profile, "linked");
    let logs = profile.join("logs");
    std::fs::create_dir_all(&logs).expect("logs");
    let victim = profile.join("victim");
    std::fs::write(&victim, "kept").expect("victim");
    let log = logs.join("plugin-linked.log");
    std::os::unix::fs::symlink(&victim, &log).expect("link");
    remove(&daemon(&profile), "linked");
    assert!(std::fs::symlink_metadata(&log).is_err());
    assert_eq!(std::fs::read_to_string(&victim).expect("victim"), "kept");
}

/// The line that answers `config.get` when the plugin's table holds `value`.
fn config_reply(name: &str, value: String) -> String {
    let profile = profile(name);
    let script = frame("hello", r#"{"min":1,"max":1}"#)
        + &frame("config.get", "{}")
        + &frame("status", "{}")
        + "exec 3>&1 cat >../../got\n";
    add_script(&profile, "reader", "\"config.read\"", &script);
    approve_plugin_folder(&profile, "reader").expect("approve");
    let state = daemon(&profile);
    let mut config = clipmonger_core::Config::default();
    let table = std::collections::BTreeMap::from([("x", value)]);
    config.plugins.tables.insert("reader".into(), table.into());
    state.set_config(config);
    let host = PluginHost::start_with(&state, PluginLimits::default());
    wait_for("the replies", || {
        got(&profile).contains("monitoring_paused")
    });
    drop(host);
    got(&profile)
        .lines()
        .find(|line| line.contains("\"id\":\"config.get\""))
        .expect("reply")
        .to_string()
}

#[test]
fn a_config_table_over_the_limit_is_refused() {
    // As JSON, `{"x":"..."}` adds 8 bytes to the value.
    let most = (64 << 10) - 8;
    let reply = config_reply("config-most", "v".repeat(most));
    assert!(reply.contains("\"result\""), "at the limit");
    let reply = config_reply("config-over", "v".repeat(most + 1));
    assert!(reply.contains("\"too_large\""), "{} bytes", reply.len());
    assert!(reply.len() < 1024);
}

/// Run `work` on a thread of its own, so that a hang fails the test. What hangs
/// is left behind: dropping a host that waits for it would hang as well.
fn within(seconds: u64, work: impl FnOnce() + Send + 'static) {
    let (done, end) = mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    end.recv_timeout(Duration::from_secs(seconds))
        .expect("hung or failed");
}

fn pipe(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.expect("mkfifo").success());
}

/// The path of the log of the plugin `chatty`, which prints `oops` as an error.
fn chatty(profile: &TestDir) -> PathBuf {
    let script = "echo oops >&2\n".to_string()
        + &frame("hello", r#"{"min":1,"max":1}"#)
        + "exec 3>&1 cat >/dev/null\n";
    add_script(profile, "chatty", "", &script);
    approve_plugin_folder(profile, "chatty").expect("approve");
    std::fs::create_dir_all(profile.join("logs")).expect("logs");
    profile.join("logs").join("plugin-chatty.log")
}

/// Run the plugin until its log at `log` is a file of its own, then stop it.
fn run_chatty(path: &Path, log: &Path) {
    let state = Arc::new(DaemonState::new(Store::open(path).expect("store")));
    state.set_profile_dir(path);
    let host = PluginHost::start_with(&state, PluginLimits::default());
    wait_for("the log", || {
        std::fs::symlink_metadata(log).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    });
    assert_eq!(std::fs::read_to_string(log).expect("log"), "oops\n");
    state
        .handle("plugin.disable", &json!({"id": "chatty"}))
        .expect("disable");
    drop(host);
}

#[test]
fn a_pipe_in_place_of_the_log_does_not_hang_the_supervisor() {
    let profile = profile("log-pipe");
    let log = chatty(&profile);
    pipe(&log);
    let path = profile.to_path_buf();
    within(5, move || run_chatty(&path, &log));
}

#[test]
fn a_link_in_place_of_the_log_keeps_its_target() {
    let profile = profile("log-link");
    let log = chatty(&profile);
    let victim = profile.join("victim");
    std::fs::write(&victim, "kept").expect("victim");
    std::os::unix::fs::symlink(&victim, &log).expect("link");
    let path = profile.to_path_buf();
    within(5, move || run_chatty(&path, &log));
    assert_eq!(std::fs::read_to_string(&victim).expect("victim"), "kept");
}

#[test]
fn a_pipe_in_place_of_the_approvals_reads_as_empty() {
    let profile = profile("approval-pipe");
    add(&profile, "asked");
    pipe(&profile.join("plugin-approvals"));
    pipe(&profile.join("run-approvals"));
    let path = profile.to_path_buf();
    within(5, move || {
        let state = Arc::new(DaemonState::new(Store::open(&path).expect("store")));
        state.set_profile_dir(&path);
        let host = PluginHost::start_with(&state, PluginLimits::default());
        assert_eq!(state_of(&state), "not_enabled");
        assert_eq!(crate::macro_approval::read(&path, "run-approvals"), "");
        drop(host);
    });
}

#[test]
fn a_linked_approval_file_is_still_read() {
    let profile = profile("approval-link");
    std::fs::write(profile.join("elsewhere"), "yes\n").expect("file");
    std::os::unix::fs::symlink(profile.join("elsewhere"), profile.join("run-approvals"))
        .expect("link");
    assert!(crate::macro_approval::approved(&profile, "yes"));
}

/// A replacement for the plugin `id` that cannot be installed.
fn replace_in_vain(state: &DaemonState, profile: &TestDir, id: &str) {
    let source = profile.join("source");
    std::fs::create_dir_all(&source).expect("source");
    let manifest = format!(
        "id = \"{id}\"\nversion = \"2\"\nipc_range = {{ min = 1, max = 1 }}\n\
         entrypoint = \"missing.sh\"\ncapabilities = []\n"
    );
    std::fs::write(source.join("plugin.toml"), manifest).expect("manifest");
    state
        .handle(
            "plugin.install",
            &json!({"path": &*source, "replace": true}),
        )
        .expect_err("no entrypoint");
}

#[test]
fn a_failed_replacement_leaves_a_crashed_plugin_stopped() {
    let profile = profile("replace-stopped");
    add_script(&profile, "broken", "", "echo . >> ../../launches\nexit 1\n");
    approve_plugin_folder(&profile, "broken").expect("approve");
    let state = daemon(&profile);
    let limits = PluginLimits {
        restart_pauses: [Duration::from_millis(10); 2],
        ..PluginLimits::default()
    };
    let host = PluginHost::start_with(&state, limits);
    wait_for("the stop", || state_of(&state) == "stopped");
    replace_in_vain(&state, &profile, "broken");
    let list = state.handle("plugin.list", &json!({})).expect("list");
    assert_eq!(list["plugins"][0]["state"], "stopped");
    assert_eq!(list["plugins"][0]["problem"], "crashed");
    drop(host);
    let launches = std::fs::read_to_string(profile.join("launches")).expect("launches");
    assert_eq!(launches.lines().count(), 3);
}

#[test]
fn a_failed_replacement_starts_a_running_plugin_again() {
    let profile = profile("replace-running");
    let script = "echo . >> ../../launches\n".to_string()
        + &frame("hello", r#"{"min":1,"max":1}"#)
        + "exec 3>&1 cat >/dev/null\n";
    add_script(&profile, "steady", "", &script);
    approve_plugin_folder(&profile, "steady").expect("approve");
    let state = daemon(&profile);
    let host = PluginHost::start_with(&state, PluginLimits::default());
    wait_for("the start", || state_of(&state) == "running");
    replace_in_vain(&state, &profile, "steady");
    wait_for("the restart", || state_of(&state) == "running");
    let launches = std::fs::read_to_string(profile.join("launches")).expect("launches");
    assert_eq!(launches.lines().count(), 2);
    drop(host);
}

/// A daemon with plugins enabled, whose programs' windows are the desk's.
fn desk(profile: &TestDir) -> (Arc<DaemonState>, grant::Desk) {
    let state = daemon(profile);
    let mut config = clipmonger_core::Config::default();
    config.plugins.enabled = true;
    state.set_config(config);
    let desk = state.fake_windows();
    (state, desk)
}

fn show(desk: &grant::Desk, pid: u64, window: u32) {
    desk.lock().expect("desk").insert(pid, window);
}

fn bound_to(state: &DaemonState, pid: u64) -> Grant {
    Grant {
        target: Some(pid),
        window: state.grant_window(pid),
        ..grant_until(Instant::now())
    }
}

#[test]
fn another_window_of_the_program_is_refused_before_anything_is_written() {
    let profile = profile("window-early");
    let (state, desk) = desk(&profile);
    show(&desk, 7, 1);
    let held = bound_to(&state, 7);
    assert!(grant::still_there(&state, &held), "the same window");
    show(&desk, 7, 2);
    assert!(!grant::still_there(&state, &held), "another window");
    show(&desk, 7, 1);
    assert!(grant::still_there(&state, &held), "back again");
}

#[test]
fn another_window_of_the_program_is_refused_right_before_the_keys() {
    let profile = profile("window-late");
    let (state, desk) = desk(&profile);
    show(&desk, 7, 1);
    let held = bound_to(&state, 7);
    grant::while_bound(&held.window, || {
        assert!(grant::paste_window_kept(), "the same window");
        show(&desk, 7, 2);
        assert!(!grant::paste_window_kept(), "another window");
    });
    assert!(grant::paste_window_kept(), "an ordinary paste names none");
}

#[test]
fn a_program_that_does_not_tell_its_window_is_bound_by_program() {
    let profile = profile("window-untold");
    let (state, desk) = desk(&profile);
    let held = bound_to(&state, 7);
    show(&desk, 7, 2);
    assert!(grant::still_there(&state, &held), "none told at the start");
    let held = bound_to(&state, 7);
    desk.lock().expect("desk").clear();
    assert!(grant::still_there(&state, &held), "none told now");
}

#[test]
fn a_grant_takes_the_window_noted_when_the_popup_opened() {
    let profile = profile("window-noted");
    let (state, desk) = desk(&profile);
    show(&desk, 7, 1);
    show(&desk, 8, 5);
    state.note_popup_window(Some(7));
    show(&desk, 7, 2);
    let other = bound_to(&state, 8);
    assert!(grant::still_there(&state, &other), "another program anew");
    let held = bound_to(&state, 7);
    assert!(
        !grant::still_there(&state, &held),
        "the window of the popup"
    );
    show(&desk, 7, 1);
    assert!(grant::still_there(&state, &held));
}

#[test]
fn an_open_without_a_target_forgets_the_window_of_the_one_before() {
    let profile = profile("window-stale");
    let (state, desk) = desk(&profile);
    show(&desk, 7, 1);
    state.note_popup_window(Some(7));
    state.note_popup_window(None);
    show(&desk, 7, 2);
    assert!(grant::still_there(&state, &bound_to(&state, 7)));
}

#[test]
fn an_invocation_for_a_clip_is_bound_to_the_window_of_the_popup() {
    let profile = profile("window-invoke");
    let script = frame("hello", r#"{"min":1,"max":1}"#)
        + &frame(
            "ui.contribute",
            r#"{"items":[{"id":"a","place":"clip","label":"A"}]}"#,
        )
        + "exec 3>&1 cat >/dev/null\n";
    add_script(
        &profile,
        "menu",
        "\"ui.contribute\", \"paste.execute\"",
        &script,
    );
    approve_plugin_folder(&profile, "menu").expect("approve");
    let (state, desk) = desk(&profile);
    let host = PluginHost::start_with(&state, PluginLimits::default());
    wait_for("the item", || {
        let list = state.handle("plugin.list", &json!({})).expect("list");
        list["plugins"][0]["items"][0]["id"] == "a"
    });
    capture(&state);
    let list = state.handle("history.list", &json!({})).expect("list");
    let clip = list["clips"][0]["id"].clone();
    show(&desk, 7, 1);
    state.note_popup_window(Some(7));
    show(&desk, 7, 2);
    let params = json!({"plugin": "menu", "item": "a", "clip": clip, "target": 7});
    state.handle("plugin.invoke", &params).expect("invoke");
    let held = state
        .plugins
        .grants
        .take("menu", Instant::now())
        .expect("grant");
    assert!(!grant::still_there(&state, &held));
    drop(host);
}

#[test]
fn a_slow_plugin_gets_a_reply_during_two_hundred_capture_replay() {
    let profile = profile("slow-replay-reply");
    let script = frame("hello", r#"{"min":1,"max":1}"#)
        + &frame("events.subscribe", r#"{"topics":["clip.captured"]}"#)
        + "IFS= read -r hello\nIFS= read -r subscribed\n: > ../../ready\n\
           while [ ! -f ../../ask ]; do sleep 0.02; done\n"
        + &frame("status", "{}")
        + "exec 3>&1 cat >../../got\n";
    add_script(
        &profile,
        "slow",
        "\"events.capture\", \"clips.read\"",
        &script,
    );
    approve_plugin_folder(&profile, "slow").unwrap();
    let state = daemon(&profile);
    // Long type lists fill the OS pipe even when it holds 64 KiB.
    let captured = state
        .with_store(|store| {
            Ok((0..crate::history_lock::HELD_COPIES)
                .map(|number| {
                    let payloads = (0..32)
                        .map(|mime| {
                            (
                                format!("application/x-{number}-{mime}-{}", "t".repeat(90)),
                                vec![1],
                            )
                        })
                        .collect::<Vec<_>>();
                    let (crate::StoreDecision::Stored(id), _) =
                        crate::store_payloads(store, "x11", false, &payloads, crate::now_ms())
                    else {
                        panic!("stored fixture")
                    };
                    id
                })
                .collect::<Vec<_>>())
        })
        .unwrap();
    assert_eq!(captured.len(), 200);
    let host = PluginHost::start_with(&state, PluginLimits::default());
    wait_for("subscription", || profile.join("ready").exists());
    state.plugin_held_captured(&captured);
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(profile.join("ask"), "").unwrap();
    wait_for("reply during replay", || {
        got(&profile).contains("monitoring_paused")
    });
    wait_for("replayed captures", || {
        got(&profile)
            .matches("\"method\":\"clip.captured\"")
            .count()
            == 200
    });
    let status = state.handle("plugin.list", &json!({})).unwrap();
    assert_eq!(status["plugins"][0]["state"], "running");
    assert!(status["plugins"][0]["problem"].is_null());
    drop(host);
}
