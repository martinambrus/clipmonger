//! The real daemon on an encrypted history: it starts locked, is unlocked and
//! locked over IPC, turns encryption off, and writes the passphrase nowhere.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use clipmonger_core::key_file::{self, DataKey, SecretString};
use clipmonger_core::store_files::KEY_FILE;
use clipmonger_core::Store;
use clipmonger_daemon::DaemonState;
use clipmonger_ipc::client::Client;
use serde_json::{json, Value};

const PASSPHRASE: &str = "zq-marker-passphrase-7e2a";

/// A test folder, removed when the test that made it ends.
struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The daemon, ended when dropped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn private_folder(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).expect("test folder");
    path
}

fn encrypted_profile(profile: &Path) {
    let key = DataKey::generate().expect("key");
    let spare = DataKey::from_vec(key.expose().to_vec()).expect("key");
    let state = DaemonState::new(Store::create_encrypted(profile, spare).expect("store"));
    assert!(state.ingest_capture(
        "x11",
        false,
        &[("text/plain;charset=utf-8".into(), b"kept clip".to_vec())]
    ));
    drop(state);
    let passphrase = SecretString::from(PASSPHRASE.to_string());
    key_file::create(&profile.join(KEY_FILE), &passphrase, &key, 4).expect("key file");
}

fn connect(profile: &Path, child: &mut Child) -> Client {
    let limit = Instant::now() + Duration::from_secs(30);
    loop {
        let socket = std::fs::read(profile.join("rendezvous.json"))
            .ok()
            .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
            .and_then(|found| Some(PathBuf::from(found.get("socket")?.as_str()?)));
        let token = std::fs::read_to_string(profile.join("token"));
        if let (Some(socket), Ok(token)) = (socket, token) {
            if let Ok(client) = Client::connect(&socket, token.trim()) {
                return client;
            }
        }
        assert!(Instant::now() < limit, "the daemon did not come up");
        assert!(child.try_wait().expect("child").is_none(), "daemon exited");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn assert_no_passphrase(folder: &Path) {
    for entry in std::fs::read_dir(folder).expect("folder").flatten() {
        let path = entry.path();
        let kind = entry.file_type().expect("file type");
        if kind.is_dir() {
            assert_no_passphrase(&path);
        } else if kind.is_file() {
            let bytes = std::fs::read(&path).expect("file");
            assert!(
                !bytes
                    .windows(PASSPHRASE.len())
                    .any(|w| w == PASSPHRASE.as_bytes()),
                "{}",
                path.display()
            );
        }
    }
}

#[test]
fn an_encrypted_profile_starts_locked_and_is_unlocked_over_ipc() {
    let root = TestDir(std::env::temp_dir().join(format!("cm-enc-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&root.0);
    let profile = private_folder(&root.0, "p");
    encrypted_profile(&profile);

    let mut command = Command::new(env!("CARGO_BIN_EXE_clipmonger-daemon"));
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "WAYLAND_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        command.env_remove(name);
    }
    for (name, folder) in [
        ("HOME", "h"),
        ("XDG_CONFIG_HOME", "c"),
        ("XDG_DATA_HOME", "d"),
        ("XDG_RUNTIME_DIR", "r"),
        ("TMPDIR", "t"),
    ] {
        command.env(name, private_folder(&root.0, folder));
    }
    let said = |name: &str| std::fs::File::create(root.0.join(name)).expect("output file");
    let child = command
        .args(["--profile-dir", &profile.to_string_lossy(), "--headless"])
        .stdin(Stdio::null())
        .stdout(said("stdout"))
        .stderr(said("stderr"))
        .spawn()
        .expect("daemon starts");
    let mut daemon = Daemon(child);
    let client = connect(&profile, &mut daemon.0);
    let call = |method: &str, params: Value| client.call(method, params).expect(method);

    let status = call("encryption.status", json!({}));
    assert_eq!(status["locked"], true, "{status}");
    assert_eq!(status["reason"], "encrypted", "{status}");
    assert_eq!(
        call("encryption.unlock", json!({"passphrase": PASSPHRASE})),
        json!({"unlocked": true})
    );
    let listed = call("history.list", json!({"limit": 10}));
    assert_eq!(listed["clips"][0]["preview"], "kept clip", "{listed}");
    assert_eq!(call("encryption.lock", json!({})), json!({"locked": true}));
    assert!(client.call("history.list", json!({})).is_err());

    assert_eq!(
        call("encryption.unlock", json!({"passphrase": PASSPHRASE})),
        json!({"unlocked": true})
    );
    assert_eq!(
        call("encryption.disable", json!({"passphrase": PASSPHRASE})),
        json!({"started": true})
    );
    let limit = Instant::now() + Duration::from_secs(60);
    let status = loop {
        let status = call("encryption.status", json!({}));
        if status["converting"].is_null() {
            break status;
        }
        assert!(Instant::now() < limit, "still converting: {status}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status["last"]["ok"], true, "{status}");
    assert_eq!(status["encryption"], "off", "{status}");
    let listed = call("history.list", json!({"limit": 10}));
    assert_eq!(listed["clips"][0]["preview"], "kept clip", "{listed}");
    assert!(!profile.join(KEY_FILE).exists());

    drop(daemon);
    // The profile, the runtime folder and what the daemon printed.
    assert_no_passphrase(&root.0);
}
