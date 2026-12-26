use super::DaemonState;
use clipmonger_core::Store;
use rusqlite::Connection;
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    sync::{mpsc, Arc, Barrier},
    thread,
    time::Duration,
};
use uuid::Uuid;

struct Fixture {
    path: PathBuf,
    state: Arc<DaemonState>,
    archive: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("daemon-restore-{}", Uuid::now_v7()));
        let state = Arc::new(DaemonState::new(Store::open(&path).unwrap()));
        state.set_profile_dir(&path);
        assert!(state.ingest_capture(
            "test",
            false,
            &[("text/plain".into(), b"original".to_vec())]
        ));
        let archive = path.join("source.zip");
        state
            .handle("backup.create", &json!({"dest": archive}))
            .unwrap();
        Self {
            path,
            state,
            archive,
        }
    }
    fn restore(&self) -> Result<serde_json::Value, clipmonger_ipc::proto::IpcError> {
        self.state
            .handle("backup.restore", &json!({"src": self.archive}))
    }
    fn texts(&self) -> Vec<String> {
        self.state.handle("history.list", &json!({})).unwrap()["clips"]
            .as_array()
            .unwrap()
            .iter()
            .map(|clip| clip["preview"].as_str().unwrap().to_owned())
            .collect()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn actual_candidate_open_failure_keeps_same_daemon_usable() {
    let fixture = Fixture::new();
    let fake = Arc::new(super::autostart::FakeAutostartCounter::new());
    fixture
        .state
        .set_autostart_service(super::autostart::AutostartService::with_fake(
            fake.clone(),
            false,
        ))
        .unwrap();
    archive_config(&fixture);
    fs::write(fixture.path.join("config.toml"), b"# retained config\n").unwrap();
    *fixture.state.restore_hook.lock().unwrap() = Some(Box::new(|prepared| {
        Connection::open(prepared.incoming().join("clipstore.sqlite3"))
            .unwrap()
            .execute_batch("PRAGMA user_version=99")
            .unwrap();
    }));
    let error = fixture.restore().unwrap_err();
    assert_eq!(error.code, "downgrade_refused");
    assert_eq!(fake.counts(), (0, 0, 0));
    assert_eq!(fixture.texts(), ["original"]);
    assert!(fixture.state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"later capture".to_vec())]
    ));
    assert!(fixture.texts().contains(&"later capture".to_owned()));
    assert_eq!(
        fs::read(fixture.path.join("config.toml")).unwrap(),
        b"# retained config\n"
    );
    let reopened = Store::open(&fixture.path).unwrap();
    assert_eq!(reopened.list_history(100, 0, false).unwrap().len(), 2);
}

#[test]
fn actual_old_reopen_failure_reports_unavailable_and_retains_recovery() {
    let fixture = Fixture::new();
    archive_config(&fixture);
    let profile = fixture.path.clone();
    *fixture.state.restore_hook.lock().unwrap() = Some(Box::new(move |prepared| {
        // Real primary rename failure followed by real old-DB open refusal.
        fs::remove_file(prepared.incoming().join("clipstore.sqlite3")).unwrap();
        Connection::open(profile.join("clipstore.sqlite3"))
            .unwrap()
            .execute_batch("PRAGMA user_version=99")
            .unwrap();
    }));
    let error = fixture.restore().unwrap_err();
    assert_eq!(error.code, "unavailable");
    assert!(error.message.contains("restore failed:"));
    assert!(error.message.contains("recovery failed:"));
    assert!(fixture.state.store.read().unwrap().is_none());
    let recovery: Vec<_> = fs::read_dir(&fixture.path)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".restore-"))
        .collect();
    assert_eq!(recovery.len(), 1);
    assert!(recovery[0].path().is_dir());
    let original = Connection::open(fixture.path.join("clipstore.sqlite3")).unwrap();
    let preview: String = original
        .query_row("SELECT preview FROM clips", [], |row| row.get(0))
        .unwrap();
    assert_eq!(preview, "original");
    assert_eq!(
        fs::read(fixture.path.join("config.toml")).unwrap(),
        b"# original config\n"
    );
    for (method, params) in [
        ("history.list", json!({})),
        ("history.get", json!({"clip":"missing"})),
        ("history.delete", json!({"clip":"missing"})),
        ("history.pin", json!({"clip":"missing"})),
        ("history.update", json!({"clip":"missing"})),
        ("capture.report", json!({"payloads":{"text/plain":"bmV3"}})),
        ("capture.report", json!({"event":{"sensitive":true}})),
        (
            "blob.put",
            json!({"clip":"id","mime":"text/plain","seq":0,"data_b64":"bmV3","eof":true}),
        ),
    ] {
        assert_eq!(
            fixture.state.handle(method, &params).unwrap_err().code,
            "unavailable",
            "{method}"
        );
    }
}

#[test]
fn busy_checkpoint_preserves_live_store_and_moves_nothing() {
    let fixture = Fixture::new();
    let reader = Connection::open(fixture.path.join("clipstore.sqlite3")).unwrap();
    reader.execute_batch("BEGIN; SELECT * FROM clips").unwrap();
    assert!(fixture.state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"committed WAL".to_vec())]
    ));
    let error = fixture.restore().unwrap_err();
    assert!(error.message.contains("busy"));
    assert!(fixture.state.store.read().unwrap().is_some());
    assert!(fixture.texts().contains(&"committed WAL".to_owned()));
    assert!(fixture.archive.exists());
    assert!(!fs::read_dir(&fixture.path)
        .unwrap()
        .map(Result::unwrap)
        .any(|entry| entry.file_name().to_string_lossy().starts_with(".restore-")));
    reader.execute_batch("ROLLBACK").unwrap();
    assert!(fixture.state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"after close refusal".to_vec())]
    ));
}

#[test]
fn concurrent_restore_backup_and_config_writers_wait_for_whole_transaction() {
    let fixture = Fixture::new();
    archive_config(&fixture);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *fixture.state.restore_hook.lock().unwrap() = Some(Box::new(move |_| {
        entered_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }));
    thread::scope(|scope| {
        let first = scope.spawn(|| fixture.restore());
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(fixture.state.profile_op.try_lock().is_err());
        assert!(fixture.state.store.try_read().is_err());
        let start = Arc::new(Barrier::new(4));
        let (done_tx, done_rx) = mpsc::channel();
        let mut workers = Vec::new();
        for (method, params) in [
            ("backup.restore", json!({"src":fixture.archive})),
            (
                "backup.create",
                json!({"dest":fixture.path.join("concurrent.zip")}),
            ),
            ("config.set", json!({"key":"history.max_items","value":17})),
        ] {
            let start = Arc::clone(&start);
            let done_tx = done_tx.clone();
            let state = &fixture.state;
            workers.push(scope.spawn(move || {
                start.wait();
                let result = state.handle(method, &params);
                done_tx.send(()).unwrap();
                result
            }));
        }
        start.wait();
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(
            fs::read_dir(&fixture.path)
                .unwrap()
                .map(Result::unwrap)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".restore-"))
                .count(),
            1
        );
        release_tx.send(()).unwrap();
        first.join().unwrap().unwrap();
        for worker in workers {
            worker.join().unwrap().unwrap();
        }
    });
    let live = fixture
        .state
        .handle("config.get", &json!({"key":"history.max_items"}))
        .unwrap()["config"]
        .as_u64()
        .unwrap();
    // Either serialized writer can finish last once the first restore releases
    // the gate. Disk and live state must describe that same final writer.
    assert!([1, 17].contains(&live));
    assert_eq!(
        clipmonger_core::Config::load(&fixture.path.join("config.toml"))
            .unwrap()
            .history
            .max_items,
        live
    );
    assert!(fixture.path.join("concurrent.zip").exists());
}

#[test]
fn capture_waits_for_cutover_before_taking_retention_config_snapshot() {
    let fixture = Fixture::new();
    archive_config(&fixture);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *fixture.state.restore_hook.lock().unwrap() = Some(Box::new(move |_| {
        entered_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }));
    let capture_started = Barrier::new(2);
    thread::scope(|scope| {
        let restore = scope.spawn(|| fixture.restore());
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let capture = scope.spawn(|| {
            capture_started.wait();
            fixture.state.handle(
                "capture.report",
                &json!({"payloads":{"text/plain":"YWZ0ZXIgY3V0b3Zlcg=="}}),
            )
        });
        capture_started.wait();
        assert!(fixture.state.profile_op.try_lock().is_err());
        release_tx.send(()).unwrap();
        restore.join().unwrap().unwrap();
        assert_eq!(capture.join().unwrap().unwrap()["accepted"], true);
    });
    assert_eq!(fixture.texts(), ["after cutover"]);
    assert_eq!(
        Store::open(&fixture.path)
            .unwrap()
            .list_history(100, 0, false)
            .unwrap()
            .len(),
        1
    );
}

const RAW_CONFIG: &[u8] = b"# restored comment\nconfig_version = 99\nfuture = 'retained'\n[history]\nmax_items = 1\nfuture_limit = 42\n[popup]\nunicode_limit = 23\ndelivery_dwell_ms = 245\ndelivery = 'unicode_inject'\nrestore_clipboard = false\n";
fn archive_config(fixture: &Fixture) {
    fs::write(fixture.path.join("config.toml"), RAW_CONFIG).unwrap();
    fixture
        .state
        .handle("backup.create", &json!({"dest":fixture.archive}))
        .unwrap();
    fs::write(fixture.path.join("config.toml"), b"# original config\n").unwrap();
}
#[test]
fn config_restore_publishes_same_daemon_settings_caps_and_preserves_unknown() {
    use clipmonger_platform::types::{BackendCaps, Level, PasteCaps, PasteStrategy};
    let fixture = Fixture::new();
    archive_config(&fixture);
    fixture.state.register_backend(
        "windows",
        BackendCaps {
            monitor: Level::Full,
            transfer: Level::Full,
            hotkey: Level::Full,
            paste: PasteCaps {
                level: Level::Full,
                strategy: PasteStrategy::UnicodeInject,
                reason: String::new(),
            },
            tray: Level::Full,
            autostart: false,
            primary_selection: false,
            notes: Vec::new(),
        },
    );
    fixture.restore().unwrap();
    assert_eq!(
        fs::read(fixture.path.join("config.toml")).unwrap(),
        RAW_CONFIG
    );
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"history.max_items"}))
            .unwrap()["config"],
        1
    );
    assert_eq!(
        fixture.state.paste_budget(),
        (
            23,
            clipmonger_core::config::effective_delivery_dwell_ms(245),
            clipmonger_core::PasteDelivery::UnicodeInject,
            false
        )
    );
    assert_eq!(
        fixture.state.caps.snapshot()["backends"]["windows"]["paste"]["strategy"],
        "unicode_inject"
    );
    assert!(fixture.state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"new retention".to_vec())]
    ));
    assert_eq!(fixture.texts(), ["new retention"]);
    fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"popup.unicode_limit", "value":31}),
        )
        .unwrap();
    let saved = clipmonger_core::Config::load(&fixture.path.join("config.toml")).unwrap();
    assert_eq!(saved.extra["future"].as_str(), Some("retained"));
    assert_eq!(saved.history.extra["future_limit"].as_integer(), Some(42));
    assert_eq!(saved.popup.unicode_limit, 31);
    assert_eq!(fixture.state.paste_budget().0, 31);
}
#[test]
fn legacy_zip4_keeps_existing_live_config_and_fresh_absence() {
    for existing in [false, true] {
        let fixture = Fixture::new();
        let fake = Arc::new(super::autostart::FakeAutostartCounter::new());
        fixture
            .state
            .set_autostart_service(super::autostart::AutostartService::with_fake(
                fake.clone(),
                false,
            ))
            .unwrap();
        let mut config = clipmonger_core::Config::default();
        config.history.max_items = 67;
        config.popup.unicode_limit = 91;
        config.popup.restore_clipboard = false;
        fixture.state.set_config(config);
        if existing {
            fs::write(fixture.path.join("config.toml"), RAW_CONFIG).unwrap();
        }
        let before = fixture.state.config_json();
        let budget = fixture.state.paste_budget();
        let zip = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../core/tests/fixtures/backup-zip4.zip");
        fixture
            .state
            .handle("backup.restore", &json!({"src": zip}))
            .unwrap();
        assert_eq!(fixture.state.config_json(), before);
        assert_eq!(fake.counts(), (0, 0, 0));
        assert_eq!(fixture.state.paste_budget(), budget);
        if existing {
            assert_eq!(
                fs::read(fixture.path.join("config.toml")).unwrap(),
                RAW_CONFIG
            );
        } else {
            assert!(!fixture.path.join("config.toml").exists());
        }
        assert_ne!(fixture.texts(), Vec::<String>::new());
    }
}
#[test]
fn paste_snapshot_is_wholly_old_or_new_during_actual_restore_publication() {
    let fixture = Fixture::new();
    archive_config(&fixture);
    fixture.state.set_paste_limits(71, 183);
    let old = fixture.state.paste_budget();
    let new = (
        23,
        clipmonger_core::config::effective_delivery_dwell_ms(245),
        clipmonger_core::PasteDelivery::UnicodeInject,
        false,
    );
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *fixture.state.publication_hook.lock().unwrap() = Some(Box::new(move || {
        entered_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }));
    thread::scope(|scope| {
        let restore = scope.spawn(|| fixture.restore());
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        // The real writer has replaced Config but has not published the paste
        // tuple. The actual helper must return one complete generation.
        assert_eq!(
            fixture.state.config_json()["popup"]["delivery"],
            "unicode_inject"
        );
        let (writer_started_tx, writer_started_rx) = mpsc::channel();
        let (writer_done_tx, writer_done_rx) = mpsc::channel();
        let state = &fixture.state;
        let writer = scope.spawn(move || {
            writer_started_tx.send(()).unwrap();
            let result = state.handle("config.set", &json!({"key":"history.max_items","value":17}));
            writer_done_tx.send(()).unwrap();
            result
        });
        writer_started_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert!(fixture.state.profile_op.try_lock().is_err());
        assert!(matches!(
            writer_done_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        let observed = fixture.state.paste_budget();
        assert!(
            observed == old || observed == new,
            "mixed paste settings: {observed:?}"
        );
        release_tx.send(()).unwrap();
        restore.join().unwrap().unwrap();
        writer.join().unwrap().unwrap();
    });
    assert_eq!(fixture.state.paste_budget(), new);
}
#[test]
fn unsafe_destination_config_is_rejected_without_closing_live_store() {
    let fixture = Fixture::new();
    archive_config(&fixture);
    fs::remove_file(fixture.path.join("config.toml")).unwrap();
    fs::create_dir(fixture.path.join("config.toml")).unwrap();
    *fixture.state.restore_hook.lock().unwrap() = Some(Box::new(|_| {
        panic!("Store was closed before config preflight")
    }));
    assert!(fixture.restore().is_err());
    assert_eq!(fixture.texts(), ["original"]);
    assert!(fixture.state.restore_hook.lock().unwrap().is_some());
    assert!(fixture.state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"still usable".to_vec())]
    ));
}

#[test]
fn explicit_autostart_stages_and_preserves_old_values_on_failure() {
    use super::autostart::{AutostartService, FakeAutostartCounter};
    let fixture = Fixture::new();
    let fake = Arc::new(FakeAutostartCounter::new());
    fixture
        .state
        .set_autostart_service(AutostartService::with_fake(fake.clone(), false))
        .unwrap();
    let set = |key: &str, value: serde_json::Value| {
        fixture
            .state
            .handle("config.set", &json!({"key":key,"value":value}))
    };
    for (key, value) in [
        ("autostart", json!({})),
        ("autostart.enabled.x", json!(true)),
        ("autostart.enabled", json!("true")),
        ("autostart..x", json!(1)),
    ] {
        assert!(set(key, value).is_err());
    }
    assert_eq!(fake.counts(), (0, 0, 0));
    set("autostart.future", json!(3)).unwrap();
    set("history.max_items", json!(17)).unwrap();
    assert_eq!(fake.counts(), (0, 0, 0));
    fs::remove_file(fixture.path.join("config.toml")).unwrap();
    set("autostart.enabled", json!(true)).unwrap();
    set("autostart.enabled", json!(true)).unwrap();
    assert_eq!(fake.counts(), (2, 0, 0));
    let saved = fs::read(fixture.path.join("config.toml")).unwrap();
    assert_eq!(
        saved,
        fixture
            .state
            .config
            .lock()
            .unwrap()
            .to_toml()
            .unwrap()
            .as_bytes()
    );
    assert!(
        clipmonger_core::Config::load(&fixture.path.join("config.toml"))
            .unwrap()
            .autostart
            .enabled
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(fixture.path.join("config.toml"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    fake.set_fail_disable(true);
    let error = set("autostart.enabled", json!(false)).unwrap_err();
    assert!(error.message.contains("OS state may have changed"));
    assert_eq!(fs::read(fixture.path.join("config.toml")).unwrap(), saved);
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"autostart.enabled"}))
            .unwrap()["config"],
        true
    );
    assert!(!fs::read_dir(&fixture.path)
        .unwrap()
        .map(Result::unwrap)
        .any(|e| e
            .file_name()
            .to_string_lossy()
            .starts_with(".config.toml.stage-")));
}

#[test]
fn portable_autostart_set_is_unsupported_and_reported_in_status() {
    use super::autostart::{AutostartService, FakeAutostartCounter};
    for portable in [false, true] {
        let fixture = Fixture::new();
        let fake = Arc::new(FakeAutostartCounter::new());
        fixture
            .state
            .set_autostart_service(AutostartService::with_fake(fake.clone(), portable))
            .unwrap();
        let status = fixture.state.handle("status", &json!({})).unwrap();
        assert_eq!(status["autostart_portable"], portable);
        let result = fixture.state.handle(
            "config.set",
            &json!({"key":"autostart.enabled","value":true}),
        );
        if portable {
            let error = result.unwrap_err();
            assert_eq!(error.code, "unsupported", "got {error:?}");
            assert!(error.message.contains("portable mode"), "got {error:?}");
            assert_eq!(fake.counts(), (0, 0, 0));
            assert_eq!(
                fixture
                    .state
                    .handle("config.get", &json!({"key":"autostart.enabled"}))
                    .unwrap()["config"],
                false
            );
        } else {
            result.unwrap();
            assert_eq!(fake.counts(), (1, 0, 0));
        }
    }
}

#[test]
fn restore_applies_incoming_autostart_and_reports_post_commit_failure() {
    use super::autostart::{AutostartService, FakeAutostartCounter};
    for (enabled, portable, fail, warning) in [
        (true, false, false, None),
        (false, false, false, None),
        (true, false, true, Some("apply_failed")),
        (true, true, false, Some("portable")),
    ] {
        let fixture = Fixture::new();
        let fake = Arc::new(FakeAutostartCounter::new());
        fake.set_fail_enable(fail);
        fixture
            .state
            .set_autostart_service(AutostartService::with_fake(fake.clone(), portable))
            .unwrap();
        fs::write(
            fixture.path.join("config.toml"),
            format!("[autostart]\nenabled = {enabled}\n"),
        )
        .unwrap();
        fixture
            .state
            .handle("backup.create", &json!({"dest":fixture.archive}))
            .unwrap();
        fixture
            .state
            .ingest_capture("test", false, &[("text/plain".into(), b"later".to_vec())]);
        let result = fixture.restore().unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(
            result
                .get("autostart_warning")
                .and_then(|v| v["code"].as_str()),
            warning
        );
        assert_eq!(fixture.texts(), ["original"]);
        assert_eq!(
            fixture
                .state
                .handle("config.get", &json!({"key":"autostart.enabled"}))
                .unwrap()["config"],
            enabled
        );
        assert_eq!(
            clipmonger_core::Config::load(&fixture.path.join("config.toml"))
                .unwrap()
                .autostart
                .enabled,
            enabled
        );
        assert_eq!(
            fake.counts(),
            if portable {
                (0, 0, 0)
            } else if enabled {
                (1, 0, 0)
            } else {
                (0, 1, 0)
            }
        );
    }
}

#[test]
fn explicit_autostart_compensates_after_real_rename_failure() {
    use super::autostart::{AutostartAdapter, AutostartService};
    use clipmonger_platform::types::Result;
    struct ReplaceTarget {
        target: PathBuf,
        calls: std::sync::Mutex<Vec<bool>>,
    }
    impl AutostartAdapter for ReplaceTarget {
        fn enable(&self) -> Result<()> {
            self.calls.lock().unwrap().push(true);
            fs::remove_file(&self.target).unwrap();
            fs::create_dir(&self.target).unwrap();
            fs::write(self.target.join("owned"), b"fixture").unwrap();
            Ok(())
        }
        fn disable(&self) -> Result<()> {
            self.calls.lock().unwrap().push(false);
            Ok(())
        }
        fn is_enabled(&self) -> Result<bool> {
            Ok(false)
        }
    }
    let fixture = Fixture::new();
    let target = fixture.path.join("config.toml");
    fs::write(&target, b"[autostart]\nenabled = false\n").unwrap();
    let fake = Arc::new(ReplaceTarget {
        target,
        calls: std::sync::Mutex::new(Vec::new()),
    });
    fixture
        .state
        .set_autostart_service(AutostartService::with_adapter(fake.clone(), false))
        .unwrap();
    let error = fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"autostart.enabled","value":true}),
        )
        .unwrap_err();
    assert!(
        error.message.contains("commit failed") && error.message.contains("OS state may differ")
    );
    assert_eq!(*fake.calls.lock().unwrap(), vec![true, false]);
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"autostart.enabled"}))
            .unwrap()["config"],
        false
    );
    assert!(!fs::read_dir(&fixture.path)
        .unwrap()
        .map(std::result::Result::unwrap)
        .any(|e| e
            .file_name()
            .to_string_lossy()
            .starts_with(".config.toml.stage-")));
}

#[cfg(unix)]
#[test]
fn explicit_autostart_rejects_symlink_before_native_apply() {
    use super::autostart::{AutostartService, FakeAutostartCounter};
    let fixture = Fixture::new();
    let fake = Arc::new(FakeAutostartCounter::new());
    fixture
        .state
        .set_autostart_service(AutostartService::with_fake(fake.clone(), false))
        .unwrap();
    let target = fixture.path.join("other");
    fs::write(&target, b"untouched").unwrap();
    std::os::unix::fs::symlink(&target, fixture.path.join("config.toml")).unwrap();
    let error = fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"autostart.enabled","value":true}),
        )
        .unwrap_err();
    assert!(error.message.contains("config.toml is a link; Clipmonger does not replace links. Edit the target file, or replace the link with a normal file."), "{}", error.message);
    assert_eq!(fs::read(target).unwrap(), b"untouched");
    assert_eq!(fake.counts(), (0, 0, 0));
}

#[test]
fn explicit_failure_can_change_adapter_state_without_committing_config() {
    use super::autostart::{AutostartAdapter, AutostartService};
    use clipmonger_platform::types::{Error, Result};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Partial {
        enabled: AtomicBool,
        calls: AtomicUsize,
    }
    impl AutostartAdapter for Partial {
        fn enable(&self) -> Result<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.enabled.store(true, Ordering::SeqCst);
            Err(Error::Io("private backend detail".into()))
        }
        fn disable(&self) -> Result<()> {
            panic!("unexpected disable")
        }
        fn is_enabled(&self) -> Result<bool> {
            panic!("unexpected query")
        }
    }
    let fixture = Fixture::new();
    let fake = Arc::new(Partial {
        enabled: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    fixture
        .state
        .set_autostart_service(AutostartService::with_adapter(fake.clone(), false))
        .unwrap();
    let target = fixture.path.join("config.toml");
    let original = b"[autostart]\nenabled = false\n";
    fs::write(&target, original).unwrap();
    let err = fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"autostart.enabled","value":true}),
        )
        .unwrap_err();
    assert!(err.message.contains("OS state may have changed"));
    assert!(!err.message.contains("private backend detail"));
    assert!(fake.enabled.load(Ordering::SeqCst));
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(&target).unwrap(), original);
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"autostart.enabled"}))
            .unwrap()["config"],
        false
    );
    assert!(!fs::read_dir(&fixture.path)
        .unwrap()
        .map(|entry| entry.unwrap())
        .any(|e| e
            .file_name()
            .to_string_lossy()
            .starts_with(".config.toml.stage-")));
}

#[test]
fn explicit_unavailable_and_invalid_target_fail_before_application() {
    use super::autostart::{AutostartService, FakeAutostartCounter};
    for portable in [false, true] {
        let fixture = Fixture::new();
        let fake = Arc::new(FakeAutostartCounter::new());
        let service = if portable {
            AutostartService::with_fake(fake.clone(), true)
        } else {
            AutostartService::unconfigured()
        };
        fixture.state.set_autostart_service(service).unwrap();
        let target = fixture.path.join("config.toml");
        fs::write(&target, b"[autostart]\nenabled = false\n").unwrap();
        let old = fs::read(&target).unwrap();
        let err = fixture
            .state
            .handle(
                "config.set",
                &json!({"key":"autostart.enabled","value":true}),
            )
            .unwrap_err();
        let code = if portable {
            "unsupported"
        } else {
            "unavailable"
        };
        assert_eq!(err.code, code);
        assert_eq!(fake.counts(), (0, 0, 0));
        assert_eq!(fs::read(&target).unwrap(), old);
        assert_eq!(
            fixture
                .state
                .handle("config.get", &json!({"key":"autostart.enabled"}))
                .unwrap()["config"],
            false
        );
        assert!(!fs::read_dir(&fixture.path)
            .unwrap()
            .map(Result::unwrap)
            .any(|e| e
                .file_name()
                .to_string_lossy()
                .starts_with(".config.toml.stage-")));
    }
    let fixture = Fixture::new();
    let fake = Arc::new(FakeAutostartCounter::new());
    fixture
        .state
        .set_autostart_service(AutostartService::with_fake(fake.clone(), false))
        .unwrap();
    let target = fixture.path.join("config.toml");
    fs::create_dir(&target).unwrap();
    assert!(fixture
        .state
        .handle(
            "config.set",
            &json!({"key":"autostart.enabled","value":true})
        )
        .is_err());
    assert!(target.is_dir());
    assert_eq!(fake.counts(), (0, 0, 0));
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"autostart.enabled"}))
            .unwrap()["config"],
        false
    );
}

#[test]
fn restored_config_and_data_survive_partial_native_failure() {
    use super::autostart::{AutostartAdapter, AutostartService};
    use clipmonger_platform::types::{Error, Result};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Partial(AtomicBool);
    impl AutostartAdapter for Partial {
        fn enable(&self) -> Result<()> {
            self.0.store(true, Ordering::SeqCst);
            Err(Error::Io("private detail".into()))
        }
        fn disable(&self) -> Result<()> {
            panic!("unexpected disable")
        }
        fn is_enabled(&self) -> Result<bool> {
            panic!("unexpected query")
        }
    }
    let fixture = Fixture::new();
    let fake = Arc::new(Partial(AtomicBool::new(false)));
    fixture
        .state
        .set_autostart_service(AutostartService::with_adapter(fake.clone(), false))
        .unwrap();
    let raw = b"[autostart]\nenabled = true\n";
    fs::write(fixture.path.join("config.toml"), raw).unwrap();
    fixture
        .state
        .handle("backup.create", &json!({"dest":fixture.archive}))
        .unwrap();
    fixture
        .state
        .ingest_capture("test", false, &[("text/plain".into(), b"later".to_vec())]);
    let result = fixture.restore().unwrap();
    assert_eq!(
        result,
        json!({"ok":true,"autostart_warning":{"code":"apply_failed"}})
    );
    assert!(fake.0.load(Ordering::SeqCst));
    assert_eq!(fixture.texts(), ["original"]);
    assert_eq!(fs::read(fixture.path.join("config.toml")).unwrap(), raw);
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"autostart.enabled"}))
            .unwrap()["config"],
        true
    );
}

#[test]
fn unclean_config_autostart_edit_backs_up_once_even_when_os_apply_fails() {
    use super::autostart::{AutostartService, FakeAutostartCounter};
    let fixture = Fixture::new();
    let raw = b"# original bytes\n[history]\nmax_items='bad'\n[autostart]\nenabled=false\n";
    fs::write(fixture.path.join("config.toml"), raw).unwrap();
    fixture
        .state
        .set_config(clipmonger_core::Config::load(&fixture.path.join("config.toml")).unwrap());
    let fake = Arc::new(FakeAutostartCounter::new());
    fake.set_fail_enable(true);
    fixture
        .state
        .set_autostart_service(AutostartService::with_fake(fake.clone(), false))
        .unwrap();
    let set = || {
        fixture.state.handle(
            "config.set",
            &json!({"key":"autostart.enabled","value":true}),
        )
    };
    assert!(set().is_err());
    let before = fixture.state.handle("config.get", &json!({})).unwrap();
    let name = before["broken_backup"].as_str().unwrap();
    assert_eq!(fs::read(fixture.path.join(name)).unwrap(), raw);
    assert_eq!(fs::read(fixture.path.join("config.toml")).unwrap(), raw);
    fake.set_fail_enable(false);
    set().unwrap();
    let after = fixture.state.handle("config.get", &json!({})).unwrap();
    assert_eq!(after["broken_backup"], before["broken_backup"]);
    assert_eq!(after["load_problems"], before["load_problems"]);
    assert_eq!(fs::read(fixture.path.join(name)).unwrap(), raw);
    assert_eq!(after["config"]["autostart"]["enabled"], true);
}

#[test]
fn restore_applies_item_and_picture_retention_before_replying() {
    let fixture = Fixture::new();
    for (mime, bytes) in [
        ("text/plain", b"second".as_slice()),
        ("text/plain", b"third".as_slice()),
        ("image/png", b"picture-one".as_slice()),
        ("image/png", b"picture-two".as_slice()),
    ] {
        assert!(fixture
            .state
            .ingest_capture("test", false, &[(mime.into(), bytes.to_vec())]));
    }
    let raw = b"[history]\nmax_items=1\nmax_images=1\n";
    fs::write(fixture.path.join("config.toml"), raw).unwrap();
    fixture
        .state
        .handle("backup.create", &json!({"dest":fixture.archive}))
        .unwrap();
    assert_eq!(fixture.texts().len(), 5);
    // The default fixture has no autostart service, so this also covers warning replies.
    let reply = fixture.restore().unwrap();
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["autostart_warning"]["code"], "unavailable");
    let clips = fixture
        .state
        .with_store(|store| Ok(store.list_history(100, 0, false).unwrap()))
        .unwrap();
    assert_eq!(clips.len(), 2);
    assert_eq!(
        clips
            .iter()
            .filter(|clip| clip.formats == ["image/png"])
            .count(),
        1
    );
    assert!(clips.iter().any(|clip| clip.preview == "third"));
}

#[test]
fn restore_retention_failure_warns_once_and_keeps_restored_state() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "restore_tests::restore_retention_failure_child",
            "--ignored",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "owned runtime-log child"]
fn restore_retention_failure_child() {
    use clipmonger_core::runtime_log::{self, Role};
    let fixture = Fixture::new();
    assert!(fixture.state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"second".to_vec())]
    ));
    let raw = b"[history]\nmax_items=1\n";
    fs::write(fixture.path.join("config.toml"), raw).unwrap();
    fixture
        .state
        .handle("backup.create", &json!({"dest":fixture.archive}))
        .unwrap();
    runtime_log::init_global(&fixture.path, Role::Daemon).unwrap();
    *fixture.state.restore_hook.lock().unwrap() = Some(Box::new(|prepared| {
        Connection::open(prepared.incoming().join("clipstore.sqlite3")).unwrap()
            .execute_batch("CREATE TRIGGER refuse_trim BEFORE DELETE ON clips BEGIN SELECT RAISE(FAIL, 'private-retention-detail'); END;").unwrap();
    }));
    assert_eq!(fixture.restore().unwrap()["ok"], true);
    assert_eq!(
        fixture
            .state
            .handle("config.get", &json!({"key":"history.max_items"}))
            .unwrap()["config"],
        1
    );
    assert_eq!(fs::read(fixture.path.join("config.toml")).unwrap(), raw);
    assert_eq!(fixture.texts().len(), 2);
    let lines = runtime_log::global_tail(&fixture.path, Role::Daemon, 100).unwrap();
    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let failures: Vec<_> = records
        .iter()
        .filter(|r| r["event"] == "retention.failed")
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["sev"], "warn");
    assert_eq!(failures[0]["operation"], "backup_restore");
    assert!(failures[0]["class"].is_string());
    assert!(failures[0]["code"].is_string());
    assert!(!lines.join("\n").contains("private-retention-detail"));
}

#[test]
fn skipped_restore_settings_log_only_key_and_kind() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "restore_tests::skipped_restore_settings_log_child",
            "--ignored",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "owned runtime-log child"]
fn skipped_restore_settings_log_child() {
    use clipmonger_core::runtime_log::{self, Role};
    let fixture = Fixture::new();
    runtime_log::init_global(&fixture.path, Role::Daemon).unwrap();
    for (raw, kind) in [
        (b"private-bad-value = [".as_slice(), "invalid_toml"),
        (b"\xff", "not_utf8"),
    ] {
        let config = fixture.path.join("config.toml");
        fs::write(&config, raw).unwrap();
        fixture
            .state
            .handle("backup.create", &json!({"dest":fixture.archive}))
            .unwrap();
        let current = b"[history]\nmax_items=17\n";
        fs::write(&config, current).unwrap();
        fixture
            .state
            .set_config(clipmonger_core::Config::load(&config).unwrap());
        let reply = fixture.restore().unwrap();
        assert_eq!(
            reply,
            json!({"ok":true,"config_warning":{"code":"unreadable"}})
        );
        assert_eq!(fs::read(&config).unwrap(), current);
        assert_eq!(fixture.texts(), ["original"]);
        let lines = runtime_log::global_tail(&fixture.path, Role::Daemon, 100).unwrap();
        assert!(!lines.join("\n").contains("private-bad-value"));
        let record: serde_json::Value = lines
            .iter()
            .rev()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|r| r["event"] == "config.restore_skipped")
            .unwrap();
        assert_eq!(record["key"], "config.toml");
        assert_eq!(record["kind"], kind);
        for key in record.as_object().unwrap().keys() {
            assert!(["ts", "sev", "event", "key", "kind"].contains(&key.as_str()));
        }
    }
}

#[test]
fn retention_purge_logs_the_callers_operation() {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "restore_tests::retention_origin_child",
            "--ignored",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "owned runtime-log child"]
fn retention_origin_child() {
    use clipmonger_core::runtime_log::{self, Role};
    let fixture = Fixture::new();
    runtime_log::init_global(&fixture.path, Role::Daemon).unwrap();
    for origin in ["backup_restore", "config_set", "retention_scheduled"] {
        fixture
            .state
            .handle(
                "config.set",
                &json!({"key":"history.max_items","value":100}),
            )
            .unwrap();
        assert!(fixture.state.ingest_capture(
            "test",
            false,
            &[("text/plain".into(), origin.as_bytes().to_vec())]
        ));
        match origin {
            "backup_restore" => {
                fs::write(
                    fixture.path.join("config.toml"),
                    b"[history]\nmax_items=1\n",
                )
                .unwrap();
                fixture
                    .state
                    .handle("backup.create", &json!({"dest":fixture.archive}))
                    .unwrap();
                fixture.restore().unwrap();
            }
            "config_set" => {
                fixture
                    .state
                    .handle("config.set", &json!({"key":"history.max_items","value":1}))
                    .unwrap();
            }
            _ => {
                let mut config = clipmonger_core::Config::default();
                config.history.max_items = 1;
                fixture.state.set_config(config);
                fixture.state.enforce_retention_now().unwrap();
            }
        }
        let record = runtime_log::global_tail(&fixture.path, Role::Daemon, 100)
            .unwrap()
            .iter()
            .rev()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|r| r["event"] == "retention.purged")
            .unwrap();
        assert_eq!(record["origin"], origin);
        assert_eq!(fixture.texts().len(), 1);
    }
}
