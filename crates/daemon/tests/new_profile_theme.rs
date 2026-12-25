//! A new profile starts with the theme that follows the system; a profile
//! that was used before keeps what it has.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use clipmonger_core::Config;

/// A test profile, removed when the test that made it ends.
struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn profile(tag: &str) -> TestDir {
    let dir = std::env::temp_dir().join(format!(
        "clipmonger-new-profile-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp profile");
    TestDir(dir)
}

/// Run the daemon on `profile` until it serves, then end it.
fn start_once(profile: &Path) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_clipmonger-daemon"));
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "WAYLAND_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        command.env_remove(name);
    }
    let mut child = command
        .args(["--profile-dir", &profile.to_string_lossy(), "--headless"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("daemon starts");
    let limit = Instant::now() + Duration::from_secs(30);
    // Written after the profile was opened and its settings were loaded.
    while !profile.join("rendezvous.json").exists() {
        assert!(Instant::now() < limit, "the daemon did not come up");
        assert!(child.try_wait().expect("child").is_none(), "daemon exited");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The saved theme's mode and font scale.
fn saved_theme(profile: &Path) -> (Option<String>, Option<f64>) {
    let config = Config::load(&profile.join("config.toml")).expect("config loads");
    let ui = serde_json::to_value(config.extra.get("ui")).expect("plain values");
    (
        ui["theme"]["mode"].as_str().map(str::to_string),
        ui["theme"]["font_scale"].as_f64(),
    )
}

#[test]
fn a_new_profile_follows_the_system_theme() {
    let dir = profile("fresh");
    start_once(&dir.0);
    assert_eq!(saved_theme(&dir.0), (Some("system".to_string()), Some(1.0)));
    // Nothing else is pinned: a later change of a default still reaches it.
    assert_eq!(
        std::fs::read_to_string(dir.0.join("config.toml")).expect("config"),
        clipmonger_core::settings_transfer::NEW_PROFILE_CONFIG
    );
    // Saved once: a later start leaves an edited file alone.
    let file = dir.0.join("config.toml");
    std::fs::write(&file, "[ui.theme]\nmode = \"light\"\n").expect("edit");
    let _ = std::fs::remove_file(dir.0.join("rendezvous.json"));
    start_once(&dir.0);
    assert_eq!(
        std::fs::read_to_string(&file).expect("config"),
        "[ui.theme]\nmode = \"light\"\n"
    );
}

#[test]
fn a_script_run_gives_a_new_profile_the_same_settings() {
    let dir = profile("script");
    let script = dir.0.join("script.jsonl");
    std::fs::write(&script, "").expect("script");
    let status = Command::new(env!("CARGO_BIN_EXE_clipmonger-daemon"))
        .args(["--profile-dir", &dir.0.to_string_lossy(), "--headless"])
        .arg("--script")
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .expect("daemon runs");
    assert!(status.success());
    assert_eq!(saved_theme(&dir.0), (Some("system".to_string()), Some(1.0)));
}

#[test]
fn a_profile_with_history_keeps_its_theme() {
    let dir = profile("store");
    drop(clipmonger_core::Store::open(&dir.0).expect("store"));
    start_once(&dir.0);
    assert!(!dir.0.join("config.toml").exists());
}

#[test]
fn old_settings_load_unchanged() {
    for (tag, text) in [
        ("dark", "[ui.theme]\nmode = \"dark\"\n"),
        ("light", "[ui.theme]\nmode = \"light\"\nfont_scale = 1.25\n"),
        ("empty-theme", "[ui.theme]\n"),
        ("scale", "[ui.theme]\nfont_scale = 1.5\n"),
        ("no-theme", "[popup]\nhotkey = \"ctrl+alt+k\"\n"),
    ] {
        for name in ["config.toml", "config.toml.last-good"] {
            let dir = profile(&format!("{tag}-{name}"));
            std::fs::write(dir.0.join(name), text).expect("old settings");
            start_once(&dir.0);
            assert_eq!(
                std::fs::read_to_string(dir.0.join(name)).expect("kept"),
                text,
                "{tag} {name}"
            );
            if name != "config.toml" {
                assert!(!dir.0.join("config.toml").exists(), "{tag} {name}");
            }
        }
    }
}
