//! `clipmonger-cli show-popup` asks the daemon to open the popup
//! (`popup.open`); with no UI attached the daemon answers `delivered:false`
//! and would start the UI (turned off here with `CLIPMONGER_NO_UI_SPAWN`).

#[path = "support/test_dir.rs"]
mod test_dir;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use test_dir::TestDir;

use serde_json::Value;

fn sibling(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("test exe path");
    exe.parent()
        .and_then(Path::parent)
        .map(|dir| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .expect("binaries sit beside the test executable")
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The daemon, kept off the desktop of whoever runs the tests.
fn daemon_command() -> Command {
    let mut command = Command::new(sibling("clipmonger-daemon"));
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

/// The daemon is another package's binary, which `cargo test -p` of this one
/// does not build. CI builds the whole workspace, so there it must exist.
fn daemon_missing() -> bool {
    let daemon = sibling("clipmonger-daemon");
    let missing = !daemon.exists();
    if missing {
        assert!(
            std::env::var_os("CI").is_none(),
            "no daemon binary at {}",
            daemon.display()
        );
        eprintln!(
            "SKIP: no daemon binary at {}; run `cargo build -p clipmonger-daemon` first",
            daemon.display()
        );
    }
    missing
}

fn cli(profile: &Path, args: &[&str]) -> std::process::Output {
    Command::new(sibling("clipmonger-cli"))
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .arg("--profile-dir")
        .arg(profile)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("CLI must run")
}

#[test]
fn show_popup_opens_via_the_daemon() {
    if daemon_missing() {
        return;
    }
    let profile =
        TestDir(std::env::temp_dir().join(format!("cm-cli-popup-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&profile);
    std::fs::create_dir_all(&profile).expect("profile dir");
    let daemon = Daemon(
        daemon_command()
            .arg("--profile-dir")
            .arg(&*profile)
            .env("CLIPMONGER_NO_UI_SPAWN", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cli(&profile, &["status"]).status.success() {
        assert!(Instant::now() < deadline, "daemon never served");
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = cli(&profile, &["show-popup"]);
    assert!(
        out.status.success(),
        "show-popup must exit 0, stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).expect("JSON answer");
    assert_eq!(answer, serde_json::json!({"delivered": false}));
    drop(daemon);
}
