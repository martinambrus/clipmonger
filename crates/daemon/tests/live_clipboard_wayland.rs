//! Removing a clip empties a Wayland clipboard that holds it, on a private
//! headless sway. Skips without sway. One test: the compositor address is
//! process-global.
#![cfg(all(unix, not(target_os = "macos"), feature = "backend-wayland"))]

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipmonger_backend_wayland::{WlLive, WlMonitor, WlMonitorOpts, WlTransfer};
use clipmonger_daemon::DaemonState;
use clipmonger_platform::traits::{ClipboardMonitor, ClipboardTransfer};
use serde_json::json;

struct Sway(Child, std::path::PathBuf);

impl Drop for Sway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn sway() -> Option<Sway> {
    let dir = std::env::temp_dir().join(format!("cm-live-daemon-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config");
    std::fs::write(&config, "xwayland disable\n").unwrap();
    let child = Command::new("sway")
        .arg("-c")
        .arg(&config)
        .env("XDG_RUNTIME_DIR", &dir)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(child) = child else {
        eprintln!("SKIP: no sway");
        return None;
    };
    let sway = Sway(child, dir.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("wayland-") && !name.contains('.') {
                std::env::remove_var("WAYLAND_SOCKET");
                std::env::set_var("WAYLAND_DISPLAY", dir.join(name));
                return Some(sway);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("SKIP: sway gave no socket");
    None
}

/// Feed the pending changes to the daemon; `true` if one was stored.
fn pump(state: &DaemonState, monitor: &mut WlMonitor, transfer: &WlTransfer) -> bool {
    let mut stored = false;
    let mut seen = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let events = monitor.poll(Duration::from_millis(300)).unwrap();
        if events.is_empty() && seen {
            break;
        }
        for event in events {
            seen = true;
            stored |= state
                .capture_event("wayland", &event, transfer, |_| {})
                .unwrap();
        }
    }
    stored
}

#[test]
fn delete_and_clear_empty_a_wayland_clipboard() {
    let Some(sway) = sway() else {
        return;
    };
    let profile = sway.1.join("profile");
    let state = DaemonState::new(clipmonger_core::Store::open(&profile).unwrap());
    state.set_live_clipboard("wayland", Arc::new(WlLive));
    let app = WlTransfer::connect().unwrap();
    let reader = WlTransfer::connect().unwrap();
    let mut monitor = WlMonitor::connect(WlMonitorOpts {
        primary: false,
        debounce_ms: 0,
        min_len: 3,
        capture_primary: false,
    })
    .unwrap();
    let text = |value: &str| {
        vec![
            ("text/plain".to_string(), value.as_bytes().to_vec()),
            (
                "text/plain;charset=utf-8".to_string(),
                value.as_bytes().to_vec(),
            ),
        ]
    };
    let listed = || {
        state.handle("history.list", &json!({})).unwrap()["clips"]
            .as_array()
            .unwrap()
            .clone()
    };
    let held = || String::from_utf8(reader.read("text/plain", 64).unwrap()).unwrap();

    app.write(&text("secret")).unwrap();
    assert!(pump(&state, &mut monitor, &reader));
    let id = listed()[0]["id"].clone();
    let reply = state
        .handle("history.delete", &json!({ "clip": id }))
        .unwrap();
    assert_eq!(reply["clipboard"], "emptied", "{reply}");
    assert_eq!(held(), "");
    assert!(!pump(&state, &mut monitor, &reader), "not a new copy");
    assert_eq!(listed(), Vec::<serde_json::Value>::new());

    app.write(&text("again")).unwrap();
    assert!(pump(&state, &mut monitor, &reader));
    app.write(&text("unrelated")).unwrap();
    let reply = state.handle("history.clear", &json!({})).unwrap();
    assert_eq!(reply["clipboard"], "kept", "{reply}");
    assert_eq!(held(), "unrelated");

    assert!(pump(&state, &mut monitor, &reader));
    let reply = state.handle("history.clear", &json!({})).unwrap();
    assert_eq!(reply["clipboard"], "emptied", "{reply}");
    assert_eq!(held(), "");
}
