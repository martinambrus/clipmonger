//! Approval, enabling, installing, hostile plugins, the feature switch and
//! the real program. Nothing here needs a request to be permitted.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use clipmonger_daemon::{approve_plugin_folder, PluginLimits};
use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::methods::PLUGINS_CHANGED_TOPIC;
use serde_json::{json, Value};

use crate::support::{
    call, launches, limits, script, serial, wait_dead, wait_until, write_plugin, Fixture, TestDir,
};

fn idle() -> Value {
    script(vec![])
}

/// Long enough for a host to have started what it should not.
fn settle() {
    std::thread::sleep(Duration::from_millis(600));
}

fn running(id: &str) -> Fixture {
    let mut fixture = Fixture::new();
    fixture.approved(id, &[], idle());
    fixture.start();
    fixture.wait_state(id, "running");
    fixture.wait_done(id);
    fixture
}

#[test]
fn host_dropped_in_folder_is_listed_not_enabled_and_nothing_runs() {
    let mut fixture = Fixture::new();
    fixture.add("dropped", &["clips.read"], idle());
    fixture.start();
    let plugin = fixture.wait_state("dropped", "not_enabled");
    assert_eq!(plugin["version"], "0.1.0");
    assert_eq!(plugin["permissions"], json!(["clips.read"]));
    settle();
    assert_eq!(launches(&fixture.dir, "dropped"), 0);
}

#[test]
fn host_enable_without_a_question_needs_confirmation() {
    let mut fixture = Fixture::new();
    fixture.add("unasked", &[], idle());
    fixture.start();
    let error = fixture.refused("plugin.enable", json!({"id": "unasked"}));
    assert_eq!(error.code, "confirm_required");
    settle();
    assert_eq!(launches(&fixture.dir, "unasked"), 0);
}

#[test]
fn host_enable_with_a_wrong_question_is_refused() {
    let mut fixture = Fixture::new();
    fixture.add("wrong", &[], idle());
    fixture.start();
    let question = fixture.question("wrong");
    assert!(question.len() >= 32, "128 random bits, got {question}");
    fixture.refused(
        "plugin.enable",
        json!({"id": "wrong", "question": "0".repeat(32)}),
    );
    settle();
    assert_eq!(launches(&fixture.dir, "wrong"), 0);
    assert_eq!(fixture.plugin("wrong")["state"], "not_enabled");
}

#[test]
fn host_enable_with_the_asked_question_starts_the_plugin() {
    let mut fixture = Fixture::new();
    fixture.add("asked", &[], idle());
    fixture.start();
    let question = fixture.question("asked");
    fixture.ok(
        "plugin.enable",
        json!({"id": "asked", "question": question}),
    );
    fixture.wait_event(PLUGINS_CHANGED_TOPIC);
    fixture.wait_state("asked", "running");
    wait_until("the launch", || launches(&fixture.dir, "asked") == 1);
}

#[test]
fn host_files_changed_between_question_and_yes_are_refused() {
    let mut fixture = Fixture::new();
    fixture.add("swapped", &[], idle());
    fixture.start();
    let question = fixture.question("swapped");
    std::fs::write(fixture.folder("swapped").join("later"), "x").expect("change");
    fixture.refused(
        "plugin.enable",
        json!({"id": "swapped", "question": question}),
    );
    settle();
    assert_eq!(launches(&fixture.dir, "swapped"), 0);
}

#[test]
fn host_a_changed_file_stops_the_plugin_and_drops_the_approval_for_good() {
    let mut fixture = Fixture::new();
    fixture.add("edited", &[], idle());
    fixture.start();
    let question = fixture.question("edited");
    fixture.ok(
        "plugin.enable",
        json!({"id": "edited", "question": question}),
    );
    fixture.wait_state("edited", "running");
    fixture.wait_done("edited");
    let added = fixture.folder("edited").join("added");
    std::fs::write(&added, "x").expect("change");
    fixture.wait_state("edited", "changed");
    wait_dead(&fixture.heartbeat("edited"));

    fixture.stop();
    let started = launches(&fixture.dir, "edited");
    fixture.start();
    settle();
    assert_eq!(launches(&fixture.dir, "edited"), started, "changed");

    fixture.stop();
    std::fs::remove_file(added).expect("revert");
    fixture.start();
    settle();
    assert_eq!(launches(&fixture.dir, "edited"), started, "reverted");
    fixture.refused(
        "plugin.enable",
        json!({"id": "edited", "question": question}),
    );
    fixture.refused("plugin.enable", json!({"id": "edited"}));
}

#[test]
fn host_disable_stops_the_plugin_and_forgets_the_approval() {
    let fixture = running("off-again");
    fixture.ok("plugin.disable", json!({"id": "off-again"}));
    fixture.wait_state("off-again", "not_enabled");
    wait_dead(&fixture.heartbeat("off-again"));
    let error = fixture.refused("plugin.enable", json!({"id": "off-again"}));
    assert_eq!(error.code, "confirm_required");
}

#[test]
fn host_backup_restore_forgets_plugin_approvals() {
    let mut fixture = running("restored");
    let backup = fixture.dir.outside("backup.zip");
    fixture.ok("backup.create", json!({"dest": backup}));
    fixture.ok("backup.restore", json!({"src": backup}));
    fixture.wait_state("restored", "not_enabled");
    wait_dead(&fixture.heartbeat("restored"));
    fixture.stop();
    let started = launches(&fixture.dir, "restored");
    fixture.start();
    settle();
    assert_eq!(launches(&fixture.dir, "restored"), started);
}

#[test]
fn host_config_export_carries_no_plugin_key() {
    let fixture = running("exported");
    fixture.ok(
        "config.set",
        json!({"key": "plugins.enabled", "value": true}),
    );
    let toml = fixture.ok("config.export", json!({}))["toml"]
        .as_str()
        .expect("toml")
        .to_string();
    assert!(!toml.contains("plugins"), "{toml}");
    assert!(!toml.contains("exported"), "{toml}");
}

/// The plugin is launched three times and then left stopped for `problems`.
fn ends_stopped(fixture: &Fixture, id: &str, problems: &[&str]) {
    let plugin = fixture.wait_state(id, "stopped");
    let problem = plugin["problem"].as_str().unwrap_or_default();
    assert!(problems.contains(&problem), "{plugin}");
    assert_eq!(launches(&fixture.dir, id), 3, "{plugin}");
    wait_dead(&fixture.heartbeat(id));
    fixture.assert_healthy();
}

fn hostile(id: &str, script: Value, limits: PluginLimits) -> Fixture {
    let mut fixture = Fixture::new();
    fixture.approved(id, &[], script);
    fixture.start_with(limits);
    fixture
}

#[test]
fn host_a_plugin_that_exits_at_once_is_launched_three_times_then_stopped() {
    let fixture = hostile("quits", json!({"steps": [{"op": "exit"}]}), limits());
    ends_stopped(&fixture, "quits", &["crashed"]);
}

#[test]
fn host_a_plugin_that_never_says_hello_is_stopped_with_no_answer() {
    let fixture = hostile("mute", json!({"steps": []}), limits());
    ends_stopped(&fixture, "mute", &["no_answer"]);
}

#[test]
fn host_an_endless_line_stops_the_plugin() {
    let fixture = hostile(
        "endless",
        script(vec![json!({"op": "endless_line"})]),
        limits(),
    );
    ends_stopped(&fixture, "endless", &["too_much", "bad_message"]);
}

#[test]
fn host_a_flood_of_requests_is_too_much() {
    let flood = json!({"op": "flood", "method": "status", "params": {}, "count": 3000});
    let limits = PluginLimits {
        requests: 100,
        denials: u32::MAX,
        ..limits()
    };
    let fixture = hostile("flood", script(vec![flood]), limits);
    ends_stopped(&fixture, "flood", &["too_much"]);
}

#[test]
fn host_a_flood_of_denied_requests_is_stopped_and_the_audit_stays_bounded() {
    let flood = json!({"op": "flood", "method": "history.delete", "params": {}, "count": 3000});
    let fixture = hostile("pushy", script(vec![flood]), limits());
    ends_stopped(&fixture, "pushy", &["denied_often"]);
    let lines = fixture.denials().len();
    assert!((20..=63).contains(&lines), "{lines} audit lines");
}

#[test]
fn host_a_plugin_that_closes_its_input_is_stopped_reading() {
    let fixture = hostile(
        "closed",
        script(vec![json!({"op": "close_stdin"})]),
        limits(),
    );
    ends_stopped(&fixture, "closed", &["stopped_reading"]);
}

#[test]
fn host_a_plugin_that_never_reads_leaves_captures_quick_and_is_stopped_reading() {
    let mut fixture = Fixture::new();
    let go = fixture.dir.outside("go");
    fixture.approved(
        "deaf",
        &["events.capture"],
        script(vec![
            call("events.subscribe", json!({"topics": ["clip.captured"]})),
            json!({"op": "wait_file", "path": go}),
            json!({"op": "blast", "method": "status", "params": {}, "count": 3000}),
            json!({"op": "sleep"}),
        ]),
    );
    fixture.start_with(PluginLimits {
        requests: u32::MAX,
        denials: u32::MAX,
        ..limits()
    });
    fixture.wait_state("deaf", "running");
    fixture.wait_replies("deaf", "events.subscribe", 1);
    for n in 0..50 {
        let began = Instant::now();
        fixture.capture(&format!("copy {n}"));
        assert!(began.elapsed() < Duration::from_secs(1), "capture {n}");
    }
    std::fs::write(go, "").expect("signal");
    ends_stopped(&fixture, "deaf", &["stopped_reading"]);
}

#[test]
fn host_a_plugin_that_changes_its_own_file_is_stopped_as_changed() {
    let mut fixture = Fixture::new();
    let own = fixture.folder("selfish").join("data");
    fixture.approved(
        "selfish",
        &[],
        script(vec![json!({"op": "append", "path": own})]),
    );
    fixture.start();
    fixture.wait_state("selfish", "changed");
    wait_dead(&fixture.heartbeat("selfish"));
    settle();
    assert_eq!(launches(&fixture.dir, "selfish"), 1);
    fixture.assert_healthy();
}

fn with_child(id: &str) -> (Fixture, std::path::PathBuf) {
    let mut fixture = Fixture::new();
    let child = fixture.dir.outside("child.beat");
    fixture.approved(id, &[], script(vec![json!({"op": "child", "path": child})]));
    fixture.start();
    fixture.wait_state(id, "running");
    wait_until("the child", || child.exists());
    (fixture, child)
}

#[test]
fn host_disable_ends_the_child_process_too() {
    let (fixture, child) = with_child("parent");
    fixture.ok("plugin.disable", json!({"id": "parent"}));
    wait_dead(&child);
    wait_dead(&fixture.heartbeat("parent"));
    fixture.assert_healthy();
}

#[test]
fn host_shutdown_ends_the_child_process_too() {
    let (mut fixture, child) = with_child("orphan");
    fixture.stop();
    wait_dead(&child);
    wait_dead(&fixture.heartbeat("orphan"));
}

#[test]
fn host_much_error_output_keeps_the_log_capped() {
    let mut fixture = Fixture::new();
    fixture.approved(
        "noisy",
        &[],
        script(vec![json!({"op": "stderr", "bytes": 1 << 20})]),
    );
    fixture.start();
    fixture.wait_state("noisy", "running");
    fixture.wait_done("noisy");
    let log = fixture.dir.profile().join("logs").join("plugin-noisy.log");
    wait_until("the error log", || {
        std::fs::metadata(&log).is_ok_and(|meta| meta.len() > 0)
    });
    settle();
    let length = std::fs::metadata(&log).expect("log").len();
    assert!(length <= 65 << 10, "{length} bytes");
    assert_eq!(fixture.plugin("noisy")["state"], "running");
    fixture.assert_healthy();
}

fn source(fixture: &Fixture, id: &str) -> std::path::PathBuf {
    let folder = fixture.dir.outside(&format!("source-{id}"));
    write_plugin(&fixture.dir, &folder, id, &[], idle());
    folder
}

#[test]
fn host_install_copies_a_folder_and_lists_it_not_enabled() {
    let mut fixture = Fixture::new();
    fixture.start();
    let got = fixture.ok("plugin.install", json!({"path": source(&fixture, "fresh")}));
    assert_eq!(got["id"], "fresh");
    assert!(fixture.folder("fresh").join("plugin.toml").is_file());
    assert_eq!(fixture.plugin("fresh")["state"], "not_enabled");
    settle();
    assert_eq!(launches(&fixture.dir, "fresh"), 0);
}

#[test]
fn host_install_of_a_taken_id_is_exists_and_replace_forgets_the_approval() {
    let fixture = running("taken");
    let from = source(&fixture, "taken");
    let error = fixture.refused("plugin.install", json!({"path": from}));
    assert_eq!(error.code, "exists");
    assert_eq!(fixture.plugin("taken")["state"], "running");
    fixture.ok("plugin.install", json!({"path": from, "replace": true}));
    fixture.wait_state("taken", "not_enabled");
    wait_dead(&fixture.heartbeat("taken"));
    fixture.refused("plugin.enable", json!({"id": "taken"}));
}

#[cfg(unix)]
#[test]
fn host_install_of_a_folder_with_a_link_is_invalid_and_copies_nothing() {
    let mut fixture = Fixture::new();
    fixture.start();
    let from = source(&fixture, "linked");
    std::os::unix::fs::symlink(fixture.dir.outside("elsewhere"), from.join("link")).expect("link");
    let error = fixture.refused("plugin.install", json!({"path": from}));
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("invalid", "link")
    );
    let left = std::fs::read_dir(fixture.dir.profile().join("plugins")).map_or(0, Iterator::count);
    assert_eq!(left, 0);
}

#[test]
fn host_remove_deletes_only_that_plugin_folder() {
    let mut fixture = Fixture::new();
    fixture.add("goes", &[], idle());
    fixture.add("stays", &[], idle());
    let kept = fixture.dir.outside("kept");
    std::fs::create_dir_all(&kept).expect("folder");
    std::fs::write(kept.join("file"), "x").expect("file");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&kept, fixture.folder("goes").join("link")).expect("link");
    fixture.start();
    fixture.ok("plugin.remove", json!({"id": "goes"}));
    assert!(!fixture.folder("goes").exists());
    assert!(fixture.folder("stays").join("plugin.toml").is_file());
    assert!(kept.join("file").is_file());
    assert_eq!(fixture.plugin("goes"), Value::Null);
}

fn config_off(profile: &Path) {
    std::fs::write(profile.join("config.toml"), "[plugins]\nenabled = false\n").expect("config");
}

#[test]
fn host_with_plugins_switched_off_nothing_runs() {
    let mut fixture = Fixture::new();
    fixture.approved("idle", &[], idle());
    let profile = fixture.dir.profile();
    config_off(&profile);
    fixture
        .state
        .set_config(clipmonger_core::Config::load(&profile.join("config.toml")).expect("config"));
    fixture.start();
    fixture.wait_state("idle", "off");
    assert_eq!(fixture.ok("plugin.list", json!({}))["enabled"], false);
    settle();
    assert_eq!(launches(&fixture.dir, "idle"), 0);
}

#[test]
fn host_the_switch_stops_and_starts_approved_plugins() {
    let fixture = running("switched");
    fixture.ok(
        "config.set",
        json!({"key": "plugins.enabled", "value": false}),
    );
    fixture.wait_state("switched", "off");
    wait_dead(&fixture.heartbeat("switched"));
    fixture.ok(
        "config.set",
        json!({"key": "plugins.enabled", "value": true}),
    );
    fixture.wait_state("switched", "running");
    wait_until("the second launch", || {
        launches(&fixture.dir, "switched") == 2
    });
}

/// The daemon program; killed if the test fails.
struct Serving(Child);

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(dir: &TestDir) -> (Serving, Client) {
    let profile = dir.profile();
    let mut command = Command::new(env!("CARGO_BIN_EXE_clipmonger-daemon"));
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "WAYLAND_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        command.env_remove(name);
    }
    let child = command
        .env("CLIPMONGER_NO_UI_SPAWN", "1")
        .arg("--profile-dir")
        .arg(&profile)
        .arg("--headless")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("daemon");
    let serving = Serving(child);
    let mut client = None;
    wait_until("the daemon", || {
        let socket = std::fs::read(profile.join("rendezvous.json"))
            .ok()
            .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
            .and_then(|file| file["socket"].as_str().map(str::to_string));
        let token = std::fs::read_to_string(profile.join("token")).unwrap_or_default();
        client = socket.and_then(|socket| Client::connect(Path::new(&socket), token.trim()).ok());
        client.is_some()
    });
    (serving, client.expect("client"))
}

#[test]
fn host_real_daemon_starts_an_approved_plugin_and_stop_ends_it_and_its_child() {
    let _serial = serial();
    let dir = TestDir::new();
    let child = dir.outside("child.beat");
    write_plugin(
        &dir,
        &dir.profile().join("plugins").join("real"),
        "real",
        &[],
        script(vec![
            json!({"op": "child", "path": child}),
            json!({"op": "sleep"}),
        ]),
    );
    approve_plugin_folder(&dir.profile(), "real").expect("approve");
    let (mut daemon, client) = serve(&dir);
    let heartbeat = dir.outside("real.beat");
    wait_until("the plugin and its child", || {
        heartbeat.exists() && child.exists()
    });
    let began = Instant::now();
    client.call("daemon.stop", json!({})).expect("daemon.stop");
    wait_until("the daemon to end", || {
        daemon.0.try_wait().is_ok_and(|status| status.is_some())
    });
    assert!(began.elapsed() < Duration::from_secs(10));
    wait_dead(&heartbeat);
    wait_dead(&child);
}

#[test]
fn host_real_daemon_with_plugins_switched_off_starts_nothing() {
    let _serial = serial();
    let dir = TestDir::new();
    write_plugin(
        &dir,
        &dir.profile().join("plugins").join("real"),
        "real",
        &[],
        idle(),
    );
    approve_plugin_folder(&dir.profile(), "real").expect("approve");
    config_off(&dir.profile());
    let (_daemon, client) = serve(&dir);
    let list = client.call("plugin.list", json!({})).expect("plugin.list");
    assert_eq!(list["enabled"], false, "{list}");
    assert_eq!(list["plugins"][0]["state"], "off", "{list}");
    settle();
    assert_eq!(launches(&dir, "real"), 0);
}
