//! CLI black-box acceptance (foundation-v1, task DAEMON+CLI).
//!
//! RULER, not implementation. Pins the frozen binary contract from
//! `.agents/tmp/foundation-v1/daemon-cli/harness-spec.md`:
//! `clipmonger-cli --profile-dir <path> <cmd>`; daemon down -> exit 1 +
//! stderr `daemon not running`; daemon up -> JSON on stdout, exit 0.
//! Covers the daemon-down refusal plus status/list roundtrips and stop
//! against a spawned daemon.
//!
//! The builder MUST make this file compile and pass with no edit here.
//! Assumptions are listed in
//! `.agents/tmp/foundation-v1/daemon-cli/harness/README.md` (A1..A10).
//!
//! Run: `cargo test -p clipmonger-app-cli --test cli_acceptance`
//!
//! The daemon binary is located as a target-dir sibling of this test
//! executable (override with `CLIPMONGER_DAEMON_BIN`). Outside CI, the tests
//! that need it are skipped when it has not been built.

#[path = "support/test_dir.rs"]
mod test_dir;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use test_dir::TestDir;

use serde_json::Value;

static CTR: AtomicU64 = AtomicU64::new(0);

fn fresh_profile(tag: &str) -> TestDir {
    let n = CTR.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "clipmonger-cli-harness-{}-{tag}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("harness temp profile must be creatable");
    TestDir(dir)
}

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_clipmonger-cli")
}

/// Target-dir sibling of this test executable:
/// `<target>/<profile>/deps/<test>-<hash>` -> `<target>/<profile>/clipmonger-daemon`.
fn daemon_bin() -> PathBuf {
    if let Ok(path) = std::env::var("CLIPMONGER_DAEMON_BIN") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("current exe path");
    let sibling = exe
        .parent()
        .and_then(|deps| deps.parent())
        .map(|dir| dir.join(format!("clipmonger-daemon{}", std::env::consts::EXE_SUFFIX)));
    sibling.expect("daemon binary must sit beside the test executable")
}

/// The daemon is another package's binary, which `cargo test -p` of this one
/// does not build. CI builds the whole workspace, so there it must exist.
fn daemon_missing() -> bool {
    let missing = !daemon_bin().exists();
    if missing {
        assert!(
            std::env::var_os("CI").is_none(),
            "no daemon binary at {}",
            daemon_bin().display()
        );
        eprintln!(
            "SKIP: no daemon binary at {}; run `cargo build -p clipmonger-daemon` first",
            daemon_bin().display()
        );
    }
    missing
}

/// The daemon, kept off the desktop of whoever runs the tests.
fn daemon_command() -> Command {
    let mut command = Command::new(daemon_bin());
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "WAYLAND_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        command.env_remove(name);
    }
    command
}

fn run_cli(profile: &Path, args: &[&str]) -> Output {
    Command::new(cli_bin())
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .arg("--profile-dir")
        .arg(profile)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("CLI must run")
}

/// Long-running daemon; kills the child on drop (test cleanup).
struct Serving {
    child: Child,
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Wait until `cli --profile-dir P status` exits 0 with a JSON result on
/// stdout (bounded 10 s). Exit 0 alone is NOT enough (a stub exits 0 with
/// no output). Breaks early if the daemon child exits (fast FAIL on stubs).
fn wait_cli_up(daemon: &mut Child, profile: &Path) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let out = run_cli(profile, &["status"]);
        if out.status.success()
            && serde_json::from_str::<Value>(String::from_utf8_lossy(&out.stdout).trim()).is_ok()
        {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if let Ok(Some(status)) = daemon.try_wait() {
            return Err(format!(
                "daemon exited ({status}) before CLI status succeeded; last stderr: {stderr:?}"
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "CLI status never succeeded within 10s; last stderr: {stderr:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Spawn a serving daemon the CLI can talk to: `--profile-dir P` first,
/// then `--profile-dir P --headless` (A1). Total budget 10 s.
fn spawn_serving(profile: &Path) -> Result<Serving, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last = String::from("no spawn attempted");
    for extra in [&[] as &[&str], &["--headless"]] {
        let mut child = daemon_command()
            .arg("--profile-dir")
            .arg(profile)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn daemon: {e}"))?;
        match wait_cli_up(&mut child, profile) {
            Ok(()) => return Ok(Serving { child }),
            Err(e) => {
                last = format!("{e} (extra args {extra:?})");
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    Err(format!(
        "daemon never served profile {}: {last}",
        profile.display()
    ))
}

fn stdout_json(output: &Output, cmd: &str) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "`{cmd}` must exit 0, got {} stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_str(text.trim())
        .unwrap_or_else(|_| panic!("`{cmd}` stdout must be JSON, got: {text:?}"))
}

/// Daemon down: `status` and `list` exit 1 with `daemon not running` (D-F21).
#[test]
fn cli_daemon_down_is_exit_1_with_message() {
    let profile = fresh_profile("down");
    for cmd in ["status", "list"] {
        let output = run_cli(&profile, &[cmd]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "`{cmd}` with no daemon must exit 1, got {}",
            output.status
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("daemon not running"),
            "`{cmd}` stderr must contain `daemon not running`, got: {stderr:?}"
        );
    }
}

/// Daemon up: `status` prints a JSON result, exit 0.
#[test]
fn cli_status_roundtrip_against_daemon() {
    if daemon_missing() {
        return;
    }
    let profile = fresh_profile("status");
    let _daemon = spawn_serving(&profile).expect("daemon must serve");
    let output = run_cli(&profile, &["status"]);
    let value = stdout_json(&output, "status");
    assert!(
        value.is_object() || value.is_array(),
        "`status` must print a JSON result, got: {value}"
    );
}

/// Daemon up: `list` prints a JSON result, exit 0.
#[test]
fn cli_list_roundtrip_against_daemon() {
    if daemon_missing() {
        return;
    }
    let profile = fresh_profile("list");
    let _daemon = spawn_serving(&profile).expect("daemon must serve");
    let output = run_cli(&profile, &["list"]);
    let value = stdout_json(&output, "list");
    assert!(
        value.is_object() || value.is_array(),
        "`list` must print a JSON result, got: {value}"
    );
}

/// Daemon up: `permanent-delete` removes a clip `permanent-create` made.
#[test]
fn cli_permanent_create_then_delete() {
    if daemon_missing() {
        return;
    }
    let profile = fresh_profile("perm-delete");
    let _daemon = spawn_serving(&profile).expect("daemon must serve");
    let created = stdout_json(
        &run_cli(&profile, &["permanent-create", "Test", "Sig", "body text"]),
        "permanent-create",
    );
    let id = created["permanent"]["id"]
        .as_str()
        .expect("permanent-create must return the new id")
        .to_string();
    let deleted = stdout_json(
        &run_cli(&profile, &["permanent-delete", &id]),
        "permanent-delete",
    );
    assert_eq!(deleted["deleted"], true, "got: {deleted}");
    let listed = stdout_json(&run_cli(&profile, &["permanent-list"]), "permanent-list");
    let ids: Vec<&str> = listed["permanents"]
        .as_array()
        .expect("permanent-list returns permanents")
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(
        !ids.contains(&id.as_str()),
        "deleted clip still listed: {listed}"
    );
    let again = stdout_json(
        &run_cli(&profile, &["permanent-delete", &id]),
        "permanent-delete",
    );
    assert_eq!(
        again["deleted"], false,
        "a second delete finds nothing: {again}"
    );
}

/// Daemon up: `stop` exits 0 and the daemon process actually exits.
#[test]
fn cli_stop_stops_the_daemon() {
    if daemon_missing() {
        return;
    }
    let profile = fresh_profile("stop");
    let mut daemon = spawn_serving(&profile).expect("daemon must serve");
    let output = run_cli(&profile, &["stop"]);
    assert!(
        output.status.success(),
        "`stop` must exit 0, got {} stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    if !text.trim().is_empty() {
        serde_json::from_str::<Value>(text.trim())
            .unwrap_or_else(|_| panic!("non-empty `stop` stdout must be JSON, got: {text:?}"));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if daemon
            .child
            .try_wait()
            .expect("try_wait must work")
            .is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "daemon must exit within 10s of `stop`"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn run_cli_with_input(profile: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(cli_bin())
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .arg("--profile-dir")
        .arg(profile)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("CLI must run");
    std::io::Write::write_all(&mut child.stdin.take().expect("piped"), input).expect("stdin");
    child.wait_with_output().expect("CLI must finish")
}

fn said(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn exits(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{}", said(output));
}

/// A profile with two history clips and one permanent clip.
fn filled(profile: &Path) {
    for text in [&b"first clip"[..], b"second clip"] {
        exits(&run_cli_with_input(profile, &["add"], text), 0);
    }
    exits(
        &run_cli(profile, &["permanent-create", "work", "sig", "Regards"]),
        0,
    );
}

fn holds_it_all(profile: &Path) {
    let history = stdout_json(&run_cli(profile, &["list"]), "list").to_string();
    for text in ["first clip", "second clip"] {
        assert!(history.contains(text), "{history}");
    }
    let listed = stdout_json(&run_cli(profile, &["permanent-list"]), "permanent-list");
    let names = listed["permanents"].as_array().expect("permanents");
    assert!(names.iter().any(|p| p["name"] == "sig"), "{listed}");
}

/// Export to a ZIP and import it elsewhere: nothing changes before `--yes`,
/// and an existing file is replaced only with `--overwrite`.
#[test]
fn cli_export_and_import_a_zip() {
    if daemon_missing() {
        return;
    }
    let from = fresh_profile("export-from");
    let to = fresh_profile("export-to");
    let out = fresh_profile("export-out");
    let _from = spawn_serving(&from).expect("daemon must serve");
    let _to = spawn_serving(&to).expect("daemon must serve");
    filled(&from);
    let file = out.0.join("all.zip");
    let file = file.to_str().expect("temp path is text");

    let exported = run_cli(&from, &["export", file]);
    exits(&exported, 0);
    let stderr = String::from_utf8_lossy(&exported.stderr);
    assert!(stderr.contains("exporting: 3/3"), "{stderr}");
    assert!(
        stderr.contains("exported 2 history clips, 1 permanent clip and the settings"),
        "{stderr}"
    );
    assert!(stderr.contains("can read everything"), "{stderr}");

    let refused = run_cli(&from, &["export", file]);
    exits(&refused, 1);
    assert!(said(&refused).contains("--overwrite"), "{}", said(&refused));
    exits(&run_cli(&from, &["export", file, "--overwrite"]), 0);

    let checked = run_cli(&to, &["import", file]);
    exits(&checked, 2);
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(stdout.contains("history: 2 new"), "{stdout}");
    assert!(stdout.contains("permanent clips: 1 new"), "{stdout}");
    assert!(stdout.contains("--settings"), "{stdout}");
    assert!(!said(&run_cli(&to, &["list"])).contains("first clip"));

    let imported = run_cli(&to, &["import", file, "--yes", "--settings"]);
    exits(&imported, 0);
    let stdout = String::from_utf8_lossy(&imported.stdout);
    assert!(
        stdout.contains("imported 2 history clips, 1 permanent clip\n"),
        "{stdout}"
    );
    holds_it_all(&to);
}

/// JSON Lines goes through stdout and stdin, and leaves no temporary file.
#[test]
fn cli_export_and_import_jsonl_through_pipes() {
    if daemon_missing() {
        return;
    }
    let from = fresh_profile("pipe-from");
    let to = fresh_profile("pipe-to");
    let _from = spawn_serving(&from).expect("daemon must serve");
    let _to = spawn_serving(&to).expect("daemon must serve");
    filled(&from);
    let tmp = fresh_profile("pipe-tmp");
    let piped = |profile: &Path, args: &[&str], input: &[u8]| {
        let mut child = Command::new(cli_bin())
            .env("LC_ALL", "C")
            .env_remove("LANGUAGE")
            .arg("--profile-dir")
            .arg(profile)
            .args(args)
            .env("TMPDIR", &tmp.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("CLI must run");
        std::io::Write::write_all(&mut child.stdin.take().expect("piped"), input).expect("stdin");
        child.wait_with_output().expect("CLI must finish")
    };

    let exported = piped(&from, &["export", "-"], b"");
    exits(&exported, 0);
    let lines = String::from_utf8(exported.stdout.clone()).expect("UTF-8");
    assert!(
        lines.lines().all(|line| line.starts_with('{')),
        "only records on stdout: {lines}"
    );
    assert!(lines.contains("first clip"), "{lines}");
    exits(&piped(&from, &["export", "-", "--format", "zip"], b""), 2);

    exits(&piped(&to, &["import", "-"], &exported.stdout), 2);
    exits(&piped(&to, &["import", "-", "--yes"], &exported.stdout), 0);
    holds_it_all(&to);
    let bad = piped(&to, &["import", "-", "--yes"], b"not an export");
    exits(&bad, 1);
    assert!(said(&bad).contains("not_an_export"), "{}", said(&bad));
    #[cfg(unix)]
    assert_eq!(
        std::fs::read_dir(&tmp.0).expect("tmp").count(),
        0,
        "temporary files stay behind"
    );
}
