use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use clipmonger_core::key_file::{self, DataKey, SecretString};
use clipmonger_core::store_files::{
    ENCRYPTED_DB, HOTKEY_FILE, KEYCHAIN_MARKER, KEY_FILE, PLAIN_DB,
};
use clipmonger_core::Store;
use clipmonger_platform::traits::{ClipboardTransfer, HotkeyManager};
use clipmonger_platform::types::{
    Affinity, CaptureOrigin, HotkeyId, PayloadMap, Result as PlatformResult,
};
use serde_json::{json, Value};

use crate::history_lock::{HELD_BYTES, HELD_COPIES};
use crate::keychain::{Keychain, KeychainError, MemoryKeychain};
use crate::test_dir::TestDir;
use crate::{now_ms, DaemonState, OversizeEntry};

const PASSPHRASE: &str = "zq-marker-passphrase-51c9";
/// Below the real cost, which takes a second.
const WORK_FACTOR: u8 = 4;
const TEXT: &str = "text/plain;charset=utf-8";

fn folder(name: &str) -> TestDir {
    let path = std::env::temp_dir().join(format!("cm-lock-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    TestDir(path)
}

fn copy_of(key: &DataKey) -> DataKey {
    DataKey::from_vec(key.expose().to_vec()).unwrap()
}

/// An encrypted profile holding what `seed` puts there, then closed.
fn encrypted(name: &str, seed: impl FnOnce(&DaemonState)) -> (TestDir, DataKey) {
    let dir = folder(name);
    let key = DataKey::generate().unwrap();
    let store = Store::create_encrypted(&dir, copy_of(&key)).unwrap();
    key_file::create(
        &dir.join(KEY_FILE),
        &SecretString::from(PASSPHRASE.to_string()),
        &key,
        WORK_FACTOR,
    )
    .unwrap();
    let state = DaemonState::new(store);
    state.set_profile_dir(&dir);
    state.read_history_state(&dir);
    seed(&state);
    drop(state);
    (dir, key)
}

fn started(dir: &Path) -> Arc<DaemonState> {
    let state = Arc::new(DaemonState::new_locked());
    state.set_profile_dir(dir);
    state.read_history_state(dir);
    state
}

fn call(state: &DaemonState, method: &str, params: &Value) -> Value {
    state
        .handle(method, params)
        .unwrap_or_else(|e| panic!("{method}: {} {}", e.code, e.message))
}

fn code(state: &DaemonState, method: &str, params: &Value) -> String {
    state
        .handle(method, params)
        .err()
        .map_or_else(|| "ok".into(), |e| e.code)
}

fn status(state: &DaemonState) -> Value {
    call(state, "encryption.status", &json!({}))
}

fn unlock_with(state: &DaemonState, passphrase: &str) -> Value {
    state
        .handle_owned("encryption.unlock", json!({"passphrase": passphrase}))
        .unwrap()
}

fn unlock(state: &DaemonState) {
    assert_eq!(unlock_with(state, PASSPHRASE), json!({"unlocked": true}));
}

fn copy(state: &DaemonState, text: &str) -> bool {
    state.ingest_capture("x11", false, &[(TEXT.into(), text.into())])
}

/// Newest first.
fn history(state: &DaemonState) -> Vec<Value> {
    call(state, "history.list", &json!({"limit": 500}))["clips"]
        .as_array()
        .unwrap()
        .clone()
}

fn previews(state: &DaemonState) -> Vec<String> {
    history(state)
        .iter()
        .map(|clip| clip["preview"].as_str().unwrap().to_string())
        .collect()
}

fn permanent(state: &DaemonState, name: &str, hotkey: &str) -> String {
    let made = call(
        state,
        "permanent.create",
        &json!({"group": "work", "name": name, "body": "body", "hotkey": hotkey}),
    );
    made["permanent"]["id"].as_str().unwrap().to_string()
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                folders.push(path);
            } else {
                // A running log holds its empty lock file locked, which
                // Windows will not let anyone read; it holds no bytes anyway.
                let bytes = if entry.metadata().unwrap().len() == 0 {
                    Vec::new()
                } else {
                    std::fs::read(&path).unwrap()
                };
                found.insert(path.clone(), bytes);
            }
        }
    }
    found
}

#[test]
fn a_locked_start_changes_no_file() {
    let (dir, _key) = encrypted("start", |state| {
        assert!(copy(state, "kept"));
    });
    let before = files(&dir);
    let state = started(&dir);
    assert_eq!(
        status(&state),
        json!({
            "encryption": "on", "locked": true, "reason": "encrypted", "held": 0,
            "retry_after_ms": 0, "keychain": false, "warnings": [],
            "converting": null, "last": null,
        })
    );
    let reply = call(&state, "status", &json!({}));
    assert_eq!(reply["locked"], true);
    assert_eq!(reply["held"], 0);
    assert_eq!(reply["retention_failed"], false);
    assert!(copy(&state, "held"));
    assert_eq!(state.enforce_retention_now().unwrap(), 0);
    assert_eq!(unlock_with(&state, "not it")["error"], "wrong_passphrase");
    assert_eq!(
        call(&state, "status", &json!({}))["retention_failed"],
        false
    );
    assert_eq!(files(&dir), before);
}

#[test]
fn every_history_method_answers_locked() {
    let (dir, _key) = encrypted("methods", |_| {});
    let state = started(&dir);
    for method in [
        "history.list",
        "history.compact",
        "history.get",
        "history.add",
        "history.delete",
        "history.update",
        "history.payload",
        "history.thumbnail",
        "permanent.create",
        "permanent.from_clip",
        "permanent.update",
        "permanent.delete",
        "permanent.groups",
        "permanent.group_create",
        "db.info",
        "db.compact",
        "backup.create",
        "backup.restore",
        "transfer.export",
        "transfer.plan",
        "transfer.apply",
        "transfer.status",
        "transfer.cancel",
        "paste.execute",
        "paste.queue_start",
        "paste.queue_cancel",
        "macro.test",
    ] {
        assert_eq!(code(&state, method, &json!({})), "locked", "{method}");
    }
    for (key, value) in [
        ("history.max_items", json!(10)),
        ("history.max_items", json!(100_000)),
    ] {
        let params = json!({"key": key, "value": value});
        assert_eq!(code(&state, "config.set", &params), "locked", "{params}");
    }
    call(
        &state,
        "config.set",
        &json!({"key": "popup.auto_switch", "value": false}),
    );
    call(&state, "monitor.set", &json!({}));
    assert!(state.enforce_retention_now().is_ok());
}

/// Records what is bound, and presses the chord it is told to.
struct Keys {
    bound: Arc<Mutex<HashMap<HotkeyId, String>>>,
    press: Arc<Mutex<Option<String>>>,
}

impl HotkeyManager for Keys {
    const AFFINITY: Affinity = Affinity::Worker;
    fn register(&mut self, id: HotkeyId, chord: &str) -> PlatformResult<()> {
        self.bound.lock().unwrap().insert(id, chord.to_string());
        Ok(())
    }
    fn unregister(&mut self, id: HotkeyId) -> PlatformResult<()> {
        self.bound.lock().unwrap().remove(&id);
        Ok(())
    }
    fn poll(&mut self, _: Duration) -> PlatformResult<Vec<HotkeyId>> {
        let wanted = self.press.lock().unwrap().clone();
        let id = wanted.and_then(|wanted| {
            let bound = self.bound.lock().unwrap();
            bound
                .iter()
                .find(|(_, chord)| **chord == wanted)
                .map(|(id, _)| *id)
        });
        if id.is_some() {
            self.press.lock().unwrap().take();
        }
        Ok(id.into_iter().collect())
    }
    fn discard_pending(&mut self) -> PlatformResult<()> {
        Ok(())
    }
}

#[test]
fn hotkeys_work_without_the_history_and_a_permanent_press_asks() {
    let mut macro_free = String::new();
    let (dir, _key) = encrypted("hotkeys", |state| {
        macro_free = permanent(state, "zq-secret-name", "ctrl+alt+k");
        call(
            state,
            "config.set",
            &json!({"key": "popup.queue_hotkey", "value": "ctrl+alt+q"}),
        );
    });
    let side = std::fs::read_to_string(dir.join(HOTKEY_FILE)).unwrap();
    assert!(
        side.contains(&macro_free) && side.contains("ctrl+alt+k"),
        "{side}"
    );
    assert!(
        !side.contains("zq-secret-name") && !side.contains("body"),
        "{side}"
    );

    let state = started(&dir);
    state.set_config(DaemonState::load_profile_config(&dir));
    let listed = call(&state, "permanent.list", &json!({}));
    assert_eq!(listed["permanents"], json!([]));
    assert!(
        listed["extra_hotkeys"]
            .as_array()
            .unwrap()
            .contains(&json!({"id": macro_free, "hotkey": "ctrl+alt+k"})),
        "{listed}"
    );

    state.attach_event_hub(clipmonger_ipc::server::EventHub::new(vec![
        clipmonger_ipc::server::TopicRule {
            topic: clipmonger_ipc::proto::methods::SHOW_POPUP_TOPIC.to_string(),
            exclusive: true,
        },
    ]));
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    state.set_ui_launcher(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        true
    }));
    let bound = Arc::new(Mutex::new(HashMap::new()));
    let press = Arc::new(Mutex::new(Some("ctrl+alt+k".to_string())));
    let stop = AtomicBool::new(false);
    let mut presses = 0;
    let mut rounds = 0;
    let mut seen = Vec::new();
    let manager = || Keys {
        bound: Arc::clone(&bound),
        press: Arc::clone(&press),
    };
    crate::popup::run_hotkeys_with_activation(
        Some(manager()),
        &stop,
        || {
            bound.lock().unwrap().clear();
            Ok(manager())
        },
        || "ctrl+alt+h".into(),
        || {
            rounds += 1;
            seen = bound.lock().unwrap().values().cloned().collect();
            if rounds == 20 {
                stop.store(true, Ordering::SeqCst);
            }
        },
        |_| {},
        |_| unreachable!(),
        |_| {},
        Some(&state),
        |id, chord, pause| {
            state.press_permanent(id, chord, "x11", pause);
            presses += 1;
            if presses == 1 {
                *press.lock().unwrap() = Some("ctrl+alt+k".to_string());
            } else {
                stop.store(true, Ordering::SeqCst);
            }
        },
    );
    seen.sort();
    assert_eq!(seen, ["ctrl+alt+h", "ctrl+alt+k", "ctrl+alt+q"]);
    assert_eq!(presses, 2, "both presses arrived");
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the popup was asked for");
    let exec = call(&state, "permanent.exec", &json!({"id": macro_free}));
    assert_eq!(exec, json!({"ok": true, "locked": true}));
}

fn report(
    state: &DaemonState,
    clip: &str,
    initial: bool,
    offers: &Value,
    payloads: &Value,
) -> Value {
    call(
        state,
        "capture.report",
        &json!({
            "event": {
                "clip": clip, "origin": "Clipboard", "sensitive": false,
                "initial": initial, "offers": offers,
            },
            "payloads": payloads,
        }),
    )
}

#[test]
fn held_copies_notify_plugins_only_after_the_history_opens() {
    let (dir, _key) = encrypted("held-plugin-events", |_| {});
    let state = started(&dir);
    let events = state.plugin_captures_for_test();
    assert!(copy(&state, "held copy"));
    assert!(state.ingest_oversize(
        "x11",
        &[OversizeEntry {
            mime: "image/png".into(),
            bytes_hint: Some(900 * 1024 * 1024),
        }]
    ));
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));

    unlock(&state);

    let captured: Vec<_> = events.try_iter().collect();
    let expected: Vec<uuid::Uuid> = history(&state)
        .iter()
        .rev()
        .map(|clip| clip["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(expected.len(), 2);
    assert_eq!(captured, expected);
    assert!(copy(&state, "unlocked copy"));
    assert!(events.try_recv().is_ok());
}

#[test]
fn a_held_office_picture_precedes_matching_text_with_an_older_uuid() {
    let (dir, _key) = encrypted("held-office-order", |state| {
        let store = state.store.read().unwrap();
        let store = store.as_ref().unwrap();
        let payloads = [
            ("text/plain".into(), b"slide".to_vec()),
            ("text/html".into(), b"<b>slide</b>".to_vec()),
        ];
        let (decision, _) = crate::store_payloads(store, "gnome", false, &payloads, 123);
        let crate::StoreDecision::Stored(id) = decision else {
            panic!("text was not stored");
        };
        let (mut clip, _) = store.get_clip(id).unwrap().unwrap();
        store.soft_delete(id).unwrap();
        clip.id = uuid::Uuid::nil();
        store.insert_clip(&clip, &payloads).unwrap();
    });
    let state = started(&dir);
    crate::office_split_tests::configure(&state, &["powerpnt"]);
    assert_eq!(
        state
            .handle_capture(&crate::office_split_tests::report(
                Some("powerpnt"),
                b"slide"
            ))
            .unwrap()["accepted"],
        true
    );
    assert_eq!(state.held_count(), 1);
    assert!(copy(&state, "later copy"));
    unlock(&state);

    let clips = crate::office_split_tests::rows(&state);
    assert_eq!(clips.len(), 3);
    assert_eq!(clips[0].search_text, "later copy");
    assert_eq!(
        clips[1].id,
        uuid::Uuid::nil(),
        "matching text keeps its older UUID and stays above its picture"
    );
    assert_eq!(clips[2].formats, ["image/png"]);
    assert!(clips[0].last_used_ms > clips[1].last_used_ms);
    assert!(clips[1].last_used_ms > clips[2].last_used_ms);
    assert_eq!(
        clips[1].created_ms, 123,
        "deduplication keeps the original copy time"
    );
}

#[test]
fn held_copies_are_stored_once_in_order_with_their_times() {
    let (dir, _key) = encrypted("held", |state| {
        assert!(copy(state, "stored before"));
    });
    let state = started(&dir);
    let start = now_ms();

    assert!(copy(&state, "first copy"));
    let png: &[u8] = b"\x89PNG\r\n\x1a\nzq-picture";
    call(
        &state,
        "blob.put",
        &json!({"clip": "shot", "mime": "image/png", "seq": 0, "eof": true,
                "data_b64": crate::encode_thumbnail_png(png)}),
    );
    let reply = report(
        &state,
        "shot",
        false,
        &json!([{"mime": "image/png", "blob": true}]),
        &json!({}),
    );
    assert_eq!(reply, json!({"accepted": true}));
    assert!(state.ingest_oversize(
        "x11",
        &[OversizeEntry {
            mime: "image/png".into(),
            bytes_hint: Some(900 * 1024 * 1024),
        }]
    ));
    // Nothing to store, which would stay queued ahead of every later copy.
    assert!(!state.ingest_capture_checked("x11", false, &[]).unwrap());
    assert_eq!(status(&state)["held"], 3);
    assert_eq!(call(&state, "status", &json!({}))["held"], 3);

    unlock(&state);
    let end = now_ms();
    let clips = history(&state);
    assert_eq!(clips.len(), 4, "{clips:#?}");
    assert_eq!(clips[2]["preview"], "first copy");
    assert_eq!(clips[3]["preview"], "stored before");
    assert!(
        clips[1]["formats"] == json!(["image/png"]),
        "the picture is second: {clips:#?}"
    );
    assert_eq!(clips[0]["formats"], json!([]), "the stub is newest");
    let times: Vec<i64> = clips[..3]
        .iter()
        .map(|clip| clip["created_ms"].as_i64().unwrap())
        .collect();
    assert!(times[0] > times[1] && times[1] > times[2], "{times:?}");
    assert!(
        times.iter().all(|at| (start..=end + 2).contains(at)),
        "{times:?}"
    );
    assert_eq!(status(&state)["held"], 0);
    call(&state, "encryption.lock", &json!({}));
    unlock(&state);
    assert_eq!(history(&state).len(), 4, "nothing is stored twice");
}

#[test]
fn an_initial_observation_of_a_stored_copy_is_not_stored_again() {
    let (dir, _key) = encrypted("initial", |state| {
        assert!(copy(state, "older"));
        assert!(copy(state, "newest"));
    });
    let state = started(&dir);
    let offers = json!([{"mime": "text/plain", "bytes_hint": 5}]);
    let reply = report(
        &state,
        "c",
        true,
        &offers,
        &json!({"text/plain": crate::encode_thumbnail_png(b"older")}),
    );
    assert_eq!(reply, json!({"accepted": true}));
    unlock(&state);
    assert_eq!(previews(&state), ["newest", "older"]);
}

#[test]
fn refused_copies_are_never_held() {
    let (dir, _key) = encrypted("refused-copies", |_| {});
    let state = started(&dir);
    call(
        &state,
        "config.set",
        &json!({"key": "privacy.ignore_patterns", "value": ["^zq-ignored"]}),
    );
    assert!(!state.ingest_capture("x11", true, &[(TEXT.into(), b"private".to_vec())]));
    assert!(!copy(&state, "zq-ignored one"));
    call(&state, "monitor.set", &json!({"state": "Off"}));
    state
        .ingest_capture_checked("x11", false, &[(TEXT.into(), b"paused".to_vec())])
        .unwrap();
    let paused = report(
        &state,
        "p",
        false,
        &json!([{"mime": "text/plain"}]),
        &json!({"text/plain": crate::encode_thumbnail_png(b"paused report")}),
    );
    assert_eq!(paused, json!({"accepted": false}));
    call(&state, "monitor.set", &json!({"state": "On"}));
    call(&state, "monitor.set", &json!({"skip_next": true}));
    assert!(!copy(&state, "skipped"));
    unlock(&state);
    let stored = previews(&state);
    assert!(
        stored
            .iter()
            .all(|p| p != "private" && p != "zq-ignored one" && p != "skipped"),
        "{stored:?}"
    );
    // `ingest_capture` leaves pausing to the monitors.
    assert!(stored.iter().all(|p| p != "paused report"), "{stored:?}");
}

#[test]
fn the_held_copies_are_bounded() {
    let (dir, _key) = encrypted("bounds", |_| {});
    let state = started(&dir);
    for n in 0..HELD_COPIES + 5 {
        assert!(copy(&state, &format!("copy {n}")));
    }
    assert_eq!(state.held_count(), HELD_COPIES);
    assert!(copy(&state, "copy 10"));
    assert_eq!(state.held_count(), HELD_COPIES, "an equal copy only moves");
    unlock(&state);
    let stored = previews(&state);
    assert_eq!(stored.len(), HELD_COPIES);
    assert_eq!(stored[0], "copy 10");
    assert!(!stored.iter().any(|p| p == "copy 4"), "the oldest went");

    call(&state, "encryption.lock", &json!({}));
    let big = |n: u8| vec![(TEXT.to_string(), vec![n; 12 * 1024 * 1024])];
    for n in b'a'..b'h' {
        state.ingest_capture("x11", false, &big(n));
    }
    assert!(state.held_bytes() <= HELD_BYTES);
    assert_eq!(state.held_count(), 5);
}

#[test]
fn a_wrong_passphrase_waits_longer_and_leaks_nothing() {
    let (dir, _key) = encrypted("wrong", |_| {});
    let state = started(&dir);
    let before = files(&dir);
    let mut said = String::new();
    for expected in [1, 2, 4, 8, 16, 30, 30] {
        let reply = unlock_with(&state, "zq-not-the-passphrase");
        assert_eq!(reply["error"], "wrong_passphrase");
        assert_eq!(reply["retry_after_ms"], expected * 1000);
        let early = unlock_with(&state, PASSPHRASE);
        assert_eq!(early["error"], "try_later", "{early}");
        assert_eq!(early["message"], format!("try again in {expected} s"));
        assert!(early["retry_after_ms"].as_u64().unwrap() > 0);
        assert!(status(&state)["retry_after_ms"].as_u64().unwrap() > 0);
        assert!(copy(&state, "still captured"));
        let _ = write!(said, "{reply}{early}{}", status(&state));
        state.end_unlock_pause();
    }
    assert_eq!(files(&dir), before);
    assert!(
        !said.contains("zq-not") && !said.contains(PASSPHRASE),
        "{said}"
    );
    let error = state
        .handle_owned("encryption.unlock", json!({"passphrase": 12}))
        .unwrap_err();
    assert_eq!(error.code, "bad_params");
    unlock(&state);
    // The pause starts over after a success.
    call(&state, "encryption.lock", &json!({}));
    assert_eq!(unlock_with(&state, "no")["retry_after_ms"], 1000);
}

#[test]
fn the_copied_passphrase_is_not_stored_or_logged() {
    let (dir, _key) = encrypted("marker", |_| {});
    let state = started(&dir);
    assert!(copy(&state, PASSPHRASE));
    assert!(copy(&state, &format!("{PASSPHRASE}\n")));
    assert!(copy(&state, "something else"));
    unlock(&state);
    assert_eq!(previews(&state), ["something else"]);
    let said = format!(
        "{}{}{}",
        status(&state),
        call(&state, "status", &json!({})),
        call(&state, "logs.tail", &json!({}))
    );
    assert!(!said.contains(PASSPHRASE), "{said}");
    drop(state);
    for (path, bytes) in files(&dir) {
        assert!(
            !bytes
                .windows(PASSPHRASE.len())
                .any(|w| w == PASSPHRASE.as_bytes()),
            "{path:?}"
        );
    }
}

#[test]
fn locking_forgets_and_the_auto_switch_map_survives() {
    let (dir, _key) = encrypted("autoswitch", |state| {
        permanent(state, "n", "ctrl+alt+k");
        assert!(copy(state, "clip"));
        state
            .with_store(|store| {
                store
                    .set_auto_switch(&[("editor".into(), "work".into())])
                    .unwrap();
                Ok(())
            })
            .unwrap();
    });
    let state = started(&dir);
    let mut config = clipmonger_core::Config::default();
    config.popup.auto_switch = true;
    state.set_config(config);
    unlock(&state);
    assert_eq!(
        state.auto_switch_group(Some("editor")).as_deref(),
        Some("work")
    );
    call(&state, "encryption.lock", &json!({}));
    assert_eq!(state.auto_switch_group(Some("editor")), None);
    assert_eq!(status(&state)["locked"], true);
    assert_eq!(code(&state, "history.list", &json!({})), "locked");
    assert_eq!(code(&state, "encryption.lock", &json!({})), "ok", "twice");
    unlock(&state);
    assert_eq!(
        state.auto_switch_group(Some("editor")).as_deref(),
        Some("work")
    );
    let saved = state.with_store(|store| Ok(store.auto_switch())).unwrap();
    assert_eq!(saved, [("editor".to_string(), "work".to_string())]);
}

#[test]
fn a_plain_history_cannot_be_locked() {
    let dir = folder("plain");
    let state = DaemonState::new(Store::open(&dir).unwrap());
    state.set_profile_dir(&dir);
    state.read_history_state(&dir);
    assert_eq!(code(&state, "encryption.lock", &json!({})), "unsupported");
    assert_eq!(status(&state)["encryption"], "off");
    assert_eq!(status(&state)["locked"], false);
    permanent(&state, "n", "ctrl+alt+k");
    assert!(!dir.join(HOTKEY_FILE).exists());
}

#[test]
fn a_refused_profile_holds_copies_and_cannot_be_unlocked() {
    let (dir, _key) = encrypted("two", |_| {});
    std::fs::remove_file(dir.join(PLAIN_DB)).unwrap();
    let other = folder("two-plain");
    drop(Store::open(&other).unwrap());
    std::fs::copy(other.join(PLAIN_DB), dir.join(PLAIN_DB)).unwrap();
    let before = files(&dir);
    let state = started(&dir);
    assert_eq!(status(&state)["reason"], "two_histories");
    assert!(copy(&state, "held"));
    let error = state
        .handle_owned("encryption.unlock", json!({"passphrase": PASSPHRASE}))
        .unwrap_err();
    assert_eq!(error.code, "history_refused");
    state.unlock_from_keychain();
    assert!(state.history_locked());
    assert_eq!(files(&dir), before);
    assert!(before.keys().any(|path| path.ends_with(ENCRYPTED_DB)));
}

#[test]
fn locking_during_an_import_returns() {
    let source = folder("import-source");
    let export = source.join("export.cmexport");
    let (dir, _key) = encrypted("import", |state| {
        assert!(copy(state, "exported"));
    });
    let state = started(&dir);
    unlock(&state);
    let _jobs = crate::TransferJobs::start(&state);
    let finish = |job: &Value| loop {
        let status = call(&state, "transfer.status", &json!({"job": job["job"]}));
        if status["state"] != "running" {
            break status;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let job = call(
        &state,
        "transfer.export",
        &json!({"path": export, "history": true}),
    );
    finish(&job);
    let plan = call(&state, "transfer.plan", &json!({"path": export}));
    let plan = finish(&plan);
    let (reached, waiting) = mpsc::channel();
    let (go, released) = mpsc::channel::<()>();
    let mut first = true;
    *state.transfer.hook.lock().unwrap() = Some(Box::new(move |_, _| {
        if std::mem::take(&mut first) {
            reached.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(60));
        }
    }));
    call(
        &state,
        "transfer.apply",
        &json!({"path": export, "digest": plan["result"]["digest"]}),
    );
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    let (done, locked) = mpsc::channel();
    let locking = Arc::clone(&state);
    std::thread::spawn(move || done.send(locking.handle("encryption.lock", &json!({}))));
    let until = Instant::now() + Duration::from_secs(30);
    while !state.history_locked() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(100));
    drop(go);
    let reply = locked
        .recv_timeout(Duration::from_secs(30))
        .expect("deadlock");
    assert_eq!(reply.unwrap(), json!({"locked": true}));
    assert_eq!(code(&state, "transfer.status", &json!({})), "locked");
    unlock(&state);
    assert_eq!(previews(&state), ["exported"]);
}

/// A keychain that counts its reads and can refuse.
#[derive(Default)]
struct Counting {
    held: MemoryKeychain,
    loads: AtomicUsize,
    denied: AtomicBool,
}

impl Keychain for Counting {
    fn load(&self) -> crate::keychain::Result<Option<DataKey>> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        if self.denied.load(Ordering::SeqCst) {
            return Err(KeychainError::Unavailable);
        }
        self.held.load()
    }
    fn store(&self, key: &DataKey) -> crate::keychain::Result<()> {
        self.held.store(key)
    }
    fn remove(&self) -> crate::keychain::Result<()> {
        self.held.remove()
    }
}

#[test]
fn a_keychain_that_fails_leaves_the_history_locked() {
    let (dir, _key) = encrypted("keychain-fail", |_| {});
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let old_key = DataKey::generate().unwrap();
    for case in ["missing", "denied", "stale"] {
        let before = files(&dir);
        let keychain = Arc::new(Counting::default());
        keychain.denied.store(case == "denied", Ordering::SeqCst);
        if case == "stale" {
            keychain.store(&old_key).unwrap();
        }
        let state = started(&dir);
        state.set_keychain(keychain.clone());
        state.unlock_from_keychain();
        assert!(state.history_locked(), "{case}");
        assert_eq!(keychain.loads.load(Ordering::SeqCst), 1, "{case}");
        assert_eq!(files(&dir), before, "{case}");
        unlock(&state);
        // The passphrase puts the right key back, on a thread of its own.
        let until = Instant::now() + Duration::from_secs(10);
        while keychain.held.load().unwrap().is_none() {
            assert!(Instant::now() < until, "{case}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn the_keychain_unlocks_when_asked_to() {
    let (dir, key) = encrypted("keychain", |state| {
        assert!(copy(state, "clip"));
    });
    let keychain = Arc::new(Counting::default());
    let state = started(&dir);
    state.set_keychain(keychain.clone());
    let enable = json!({"enable": true});
    assert_eq!(code(&state, "encryption.keychain", &enable), "locked");
    state.unlock_from_keychain();
    assert_eq!(
        keychain.loads.load(Ordering::SeqCst),
        0,
        "no marker, no read"
    );
    unlock(&state);
    assert!(keychain.held.load().unwrap().is_none());
    call(&state, "encryption.keychain", &enable);
    assert_eq!(status(&state)["keychain"], true);
    assert_eq!(
        keychain.held.load().unwrap().unwrap().expose(),
        key.expose()
    );
    drop(state);

    let state = started(&dir);
    state.set_keychain(keychain.clone());
    assert!(copy(&state, "held"));
    state.unlock_from_keychain();
    assert!(!state.history_locked());
    assert_eq!(previews(&state), ["held", "clip"]);
    call(&state, "encryption.keychain", &json!({"enable": false}));
    assert!(keychain.held.load().unwrap().is_none());
    assert!(!dir.join(KEYCHAIN_MARKER).exists());
}

/// A system prompt that returns the key it read before it was dismissed.
struct PromptKeychain {
    held: MemoryKeychain,
    reached: mpsc::Sender<()>,
    released: Mutex<mpsc::Receiver<()>>,
}

impl Keychain for PromptKeychain {
    fn load(&self) -> crate::keychain::Result<Option<DataKey>> {
        let key = self.held.load()?;
        self.reached.send(()).unwrap();
        self.released
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        Ok(key)
    }

    fn store(&self, key: &DataKey) -> crate::keychain::Result<()> {
        self.held.store(key)
    }

    fn remove(&self) -> crate::keychain::Result<()> {
        self.held.remove()
    }
}

fn pending_keychain_unlock(
    state: &Arc<DaemonState>,
    key: &DataKey,
) -> (mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (reached, waiting) = mpsc::channel();
    let (go, released) = mpsc::channel();
    let keychain = PromptKeychain {
        held: MemoryKeychain::default(),
        reached,
        released: Mutex::new(released),
    };
    keychain.store(key).unwrap();
    state.set_keychain(Arc::new(keychain));
    let unlocking = Arc::clone(state);
    let task = std::thread::spawn(move || unlocking.unlock_from_keychain());
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    (go, task)
}

#[test]
fn a_pending_keychain_read_respects_lock_now_in_both_orders() {
    for keychain_first in [false, true] {
        for manual_first in [false, true] {
            let (dir, key) = encrypted("prompt-lock", |_| {});
            std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
            let state = started(&dir);
            let (go, task) = pending_keychain_unlock(&state, &key);
            if manual_first {
                unlock(&state);
            }
            if keychain_first {
                go.send(()).unwrap();
                task.join().unwrap();
                call(&state, "encryption.lock", &json!({}));
            } else {
                call(&state, "encryption.lock", &json!({}));
                go.send(()).unwrap();
                task.join().unwrap();
            }
            assert!(
                state.history_locked(),
                "keychain_first={keychain_first}, manual_first={manual_first}"
            );
        }
    }
}

#[test]
fn a_pending_keychain_read_respects_opt_out_and_lock_in_both_orders() {
    for keychain_first in [false, true] {
        let (dir, key) = encrypted("prompt-opt-out", |_| {});
        std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
        let state = started(&dir);
        let (go, task) = pending_keychain_unlock(&state, &key);
        unlock(&state);
        call(&state, "encryption.keychain", &json!({"enable": false}));
        if keychain_first {
            go.send(()).unwrap();
            task.join().unwrap();
            call(&state, "encryption.lock", &json!({}));
        } else {
            call(&state, "encryption.lock", &json!({}));
            go.send(()).unwrap();
            task.join().unwrap();
        }
        assert!(state.history_locked(), "keychain_first={keychain_first}");
        assert_eq!(status(&state)["keychain"], false);
    }
}

#[test]
fn opting_out_while_locked_cancels_a_pending_keychain_read_without_manual_unlock() {
    let (dir, key) = encrypted("prompt-opt-out-locked", |_| {});
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let state = started(&dir);
    let (go, task) = pending_keychain_unlock(&state, &key);
    assert!(copy(&state, "held"));

    let result = code(&state, "encryption.keychain", &json!({"enable": false}));
    go.send(()).unwrap();
    task.join().unwrap();

    assert_eq!(result, "locked");
    assert!(
        dir.join(KEYCHAIN_MARKER).exists(),
        "the refused request leaves the marker"
    );
    assert!(
        state.history_locked(),
        "opt-out alone cancels the pending install"
    );
    assert_eq!(state.held_count(), 1);
}

#[test]
fn a_manual_unlock_attempt_supersedes_a_pending_keychain_read() {
    let (dir, key) = encrypted("prompt-manual", |_| {});
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let state = started(&dir);
    let (go, task) = pending_keychain_unlock(&state, &key);
    let reply = unlock_with(&state, "wrong");
    go.send(()).unwrap();
    task.join().unwrap();
    assert_eq!(reply["error"], "wrong_passphrase");
    assert!(state.history_locked());
}

#[test]
fn a_new_profile_is_not_one_with_an_encrypted_history() {
    for name in [KEY_FILE, ENCRYPTED_DB] {
        let dir = folder("new");
        assert!(crate::new_profile::is_new(&dir));
        std::fs::write(dir.join(name), b"x").unwrap();
        assert!(!crate::new_profile::is_new(&dir), "{name}");
    }
}

#[test]
fn a_copy_too_big_to_hold_leaves_the_others() {
    let (dir, _key) = encrypted("too-big", |_| {});
    let state = started(&dir);
    for n in 0..3 {
        assert!(copy(&state, &format!("copy {n}")));
    }
    let huge: Vec<(String, Vec<u8>)> = [TEXT, "text/html", "text/rtf", "image/png", "image/bmp"]
        .iter()
        .map(|mime| ((*mime).to_string(), vec![b'x'; 14 * 1024 * 1024]))
        .collect();
    state.ingest_capture("x11", false, &huge);
    assert_eq!(state.held_count(), 3);
    unlock(&state);
    assert_eq!(previews(&state), ["copy 2", "copy 1", "copy 0"]);
}

#[test]
fn a_copy_that_fails_to_store_does_not_keep_back_the_later_ones() {
    let (dir, _key) = encrypted("bad-copy", |_| {});
    let state = started(&dir);
    assert!(copy(&state, "first"));
    // The store takes each format of a clip once.
    for bad in ["bad one", "bad two"] {
        assert!(state.ingest_capture(
            "x11",
            false,
            &[(TEXT.into(), bad.into()), (TEXT.into(), b"again".to_vec())],
        ));
    }
    assert!(copy(&state, "last"));
    unlock(&state);
    assert_eq!(previews(&state), ["last", "first"]);
    assert_eq!(status(&state)["held"], 2, "kept for the next try");
    state.store_held_now();
    assert_eq!(status(&state)["held"], 2);
    assert_eq!(previews(&state), ["last", "first"]);
}

#[test]
fn lock_now_locks_when_the_checkpoint_fails() {
    let (dir, key) = encrypted("busy", |state| {
        assert!(copy(state, "old"));
    });
    let state = started(&dir);
    unlock(&state);
    let reader = rusqlite::Connection::open(dir.join(ENCRYPTED_DB)).unwrap();
    let hex = key.expose().iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    reader
        .execute_batch(&format!("PRAGMA key = \"x'{hex}'\""))
        .unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader
        .query_row("SELECT count(*) FROM clips", [], |row| row.get(0))
        .unwrap();
    assert!(copy(&state, "new"));
    assert_eq!(
        state.handle("encryption.lock", &json!({})).unwrap(),
        json!({"locked": true})
    );
    assert!(state.history_locked());
    assert_eq!(code(&state, "history.list", &json!({})), "locked");
    drop(reader);
    unlock(&state);
    assert_eq!(previews(&state), ["new", "old"]);
}

/// A keychain whose `store` waits, as a prompt of the system does.
#[derive(Default)]
struct Prompting {
    held: MemoryKeychain,
    asked: AtomicUsize,
    answered: AtomicBool,
}

impl Keychain for Prompting {
    fn load(&self) -> crate::keychain::Result<Option<DataKey>> {
        self.held.load()
    }
    fn store(&self, key: &DataKey) -> crate::keychain::Result<()> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(20);
        while !self.answered.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.held.store(key)
    }
    fn remove(&self) -> crate::keychain::Result<()> {
        self.held.remove()
    }
}

impl Prompting {
    fn wait_until_asked(&self) {
        let until = Instant::now() + Duration::from_secs(10);
        while self.asked.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < until, "the keychain was not asked");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The reply of a call on a thread of its own.
fn in_background(
    state: &Arc<DaemonState>,
    method: &'static str,
    params: Value,
) -> mpsc::Receiver<Value> {
    let (done, reply) = mpsc::channel();
    let state = Arc::clone(state);
    std::thread::spawn(move || {
        let answer = state.handle_owned(method, params).map_err(|e| e.code);
        done.send(answer.unwrap_or_else(Value::from))
    });
    reply
}

fn soon(reply: &mpsc::Receiver<Value>, what: &str) -> Value {
    reply
        .recv_timeout(Duration::from_secs(8))
        .unwrap_or_else(|_| panic!("{what} waited for the keychain"))
}

#[test]
fn a_keychain_prompt_after_unlock_holds_nothing_up() {
    let (dir, _key) = encrypted("prompt", |_| {});
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let keychain = Arc::new(Prompting::default());
    let state = started(&dir);
    state.set_keychain(keychain.clone());
    let unlocked = in_background(
        &state,
        "encryption.unlock",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(soon(&unlocked, "unlock"), json!({"unlocked": true}));
    keychain.wait_until_asked();
    let disabled = in_background(&state, "encryption.keychain", json!({"enable": false}));
    // Past its check of the lock, and waiting its turn.
    std::thread::sleep(Duration::from_millis(200));
    let locked = in_background(&state, "encryption.lock", json!({}));
    assert_eq!(soon(&locked, "lock"), json!({"locked": true}));
    keychain.answered.store(true, Ordering::SeqCst);
    assert_eq!(soon(&disabled, "disable"), json!({"keychain": false}));
    assert!(keychain.held.load().unwrap().is_none());
    assert!(!dir.join(KEYCHAIN_MARKER).exists());
}

#[test]
fn lock_now_does_not_wait_for_a_prompt_of_enable() {
    let (dir, _key) = encrypted("prompt-enable", |_| {});
    let keychain = Arc::new(Prompting::default());
    let state = started(&dir);
    state.set_keychain(keychain.clone());
    unlock(&state);
    let enabled = in_background(&state, "encryption.keychain", json!({"enable": true}));
    keychain.wait_until_asked();
    let locked = in_background(&state, "encryption.lock", json!({}));
    assert_eq!(soon(&locked, "lock"), json!({"locked": true}));
    keychain.answered.store(true, Ordering::SeqCst);
    assert_eq!(soon(&enabled, "enable"), json!({"keychain": true}));
}

/// A clipboard holding one private text.
struct Private(&'static str);

impl ClipboardTransfer for Private {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> PlatformResult<Vec<String>> {
        Ok(vec![TEXT.into()])
    }
    fn read(&self, _: &str, _: u64) -> PlatformResult<Vec<u8>> {
        Ok(self.0.into())
    }
    fn write(&self, _: &PayloadMap) -> PlatformResult<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

#[test]
fn a_private_copy_stays_out_across_a_lock() {
    let (dir, _key) = encrypted("private-echo", |_| {});
    let state = started(&dir);
    unlock(&state);
    state.remember_sensitive_selection(&Private("zq-private"), CaptureOrigin::Clipboard);
    call(&state, "encryption.lock", &json!({}));
    // As a clipboard keeper offers it: without the hint.
    assert!(!copy(&state, "zq-private"));
    assert_eq!(status(&state)["held"], 0);
}

#[test]
fn an_ignored_copy_stays_out_across_a_lock() {
    let (dir, _key) = encrypted("skip-echo", |_| {});
    let state = started(&dir);
    unlock(&state);
    call(&state, "monitor.set", &json!({"skip_next": true}));
    assert!(!state.ingest_capture("x11", false, &[("text/plain".into(), b"zq-skip".to_vec())]));
    call(&state, "encryption.lock", &json!({}));
    report(
        &state,
        "again",
        true,
        &json!([{"mime": "text/plain"}]),
        &json!({"text/plain": crate::encode_thumbnail_png(b"zq-skip")}),
    );
    assert_eq!(status(&state)["held"], 0);
}

#[test]
fn locking_ends_a_running_macro() {
    let mut id = String::new();
    let (dir, _key) = encrypted("macro", |state| {
        assert!(copy(state, "kept"));
        let made = call(
            state,
            "permanent.create",
            &json!({"group": "work", "name": "m", "body": "x"}),
        );
        let mut clip = made["permanent"].clone();
        clip["kind"] = json!("Macro");
        clip["body"] = json!("a[WAIT=9000][TAB]");
        id = clip["id"].as_str().unwrap().to_string();
        call(state, "permanent.update", &json!({ "permanent": clip }));
    });
    let state = started(&dir);
    unlock(&state);
    let (_runner, log) = crate::macro_run_tests::pretend_desktop(&state);
    call(&state, "permanent.exec", &json!({ "id": id }));
    let until = Instant::now() + Duration::from_secs(10);
    while log().is_empty() {
        assert!(Instant::now() < until, "the macro did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    let started_at = Instant::now();
    let locked = in_background(&state, "encryption.lock", json!({}));
    assert_eq!(soon(&locked, "lock"), json!({"locked": true}));
    assert!(started_at.elapsed() < Duration::from_secs(5));
    let states = state.macros.states.lock().unwrap().clone();
    assert_eq!(states.last().unwrap()["state"], "stopped", "{states:?}");
    assert!(log().iter().all(|entry| entry != "key Tab"));
}

#[test]
fn a_locked_daemon_logs_no_failure() {
    use clipmonger_core::runtime_log::{self, Role, Severity};
    if !crate::office_split_tests::runtime_log_child(concat!(
        module_path!(),
        "::a_locked_daemon_logs_no_failure"
    )) {
        return;
    }
    let (dir, _key) = encrypted("quiet", |_| {});
    let state = started(&dir);
    runtime_log::init_global(&dir, Role::Daemon).unwrap();
    runtime_log::global_emit(Role::Daemon, Severity::Info, "retention.purged", &[]).unwrap();
    call(
        &state,
        "config.set",
        &json!({"key": "privacy.ignore_patterns", "value": ["^zq-ignored"]}),
    );
    assert!(copy(&state, "held"));
    assert!(!state.ingest_capture("x11", true, &[(TEXT.into(), b"private".to_vec())]));
    assert!(!copy(&state, "zq-ignored"));
    assert_eq!(state.enforce_retention_now().unwrap(), 0);
    let log = runtime_log::global_tail(&dir, Role::Daemon, 1000)
        .unwrap()
        .join("\n");
    assert!(log.contains("retention.purged"), "{log}");
    for bad in ["capture.unavailable", "retention.failed", "\"error\""] {
        assert!(!log.contains(bad), "{bad}: {log}");
    }
}

#[test]
fn settings_that_lower_a_limit_need_the_history() {
    let (dir, _key) = encrypted("limits", |_| {});
    let other = folder("limits-file");
    let file = other.join("settings.toml");
    std::fs::write(&file, "[history]\nmax_items = 1\n").unwrap();
    let state = started(&dir);
    let mut config = clipmonger_core::Config::default();
    config.history.max_items += 1000;
    state.set_config(config.clone());
    let before = files(&dir);
    for dry_run in [true, false] {
        let import = json!({"path": &*file, "dry_run": dry_run,
            "digest": clipmonger_core::settings_transfer::digest(
                &std::fs::read(&file).unwrap())});
        assert_eq!(
            code(&state, "config.import", &import),
            "locked",
            "{dry_run}"
        );
        let reset = json!({"keys": ["history.max_items"], "dry_run": dry_run});
        assert_eq!(code(&state, "config.reset", &reset), "locked", "{dry_run}");
    }
    assert_eq!(files(&dir), before);
    assert_eq!(
        call(&state, "config.get", &json!({"key": "history.max_items"}))["config"],
        config.history.max_items
    );
}

#[path = "history_convert_tests.rs"]
mod conversion;

#[test]
fn all_two_hundred_held_copies_reach_plugins_after_unlock() {
    let (dir, _key) = encrypted("held-plugin-full", |_| {});
    let state = started(&dir);
    let events = state.plugin_captures_for_test();
    for number in 0..HELD_COPIES {
        assert!(copy(&state, &format!("held copy {number}")));
    }
    assert_eq!(state.held_count(), HELD_COPIES);
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    unlock(&state);
    let expected: Vec<uuid::Uuid> = history(&state)
        .iter()
        .rev()
        .map(|clip| clip["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(expected.len(), HELD_COPIES);
    for (number, expected) in expected.into_iter().enumerate() {
        assert_eq!(
            events.recv_timeout(Duration::from_secs(2)),
            Ok(expected),
            "event {number}"
        );
    }
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn an_oversize_add_after_the_outer_lock_check_is_refused_without_holding() {
    let (dir, _key) = encrypted("locked-oversize-add", |_| {});
    let state = started(&dir);
    // Enter below handle's check, as when a lock wins the race with an add.
    let error = state
        .add_input(
            "clipmonger-cli",
            "text/plain",
            900 * 1024 * 1024,
            None,
            false,
            None,
        )
        .unwrap_err();
    assert_eq!(error.code, "locked");
    assert_eq!(state.held_count(), 0);
    unlock(&state);
    assert_eq!(history(&state).len(), 0);
}
