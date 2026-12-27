use clipmonger_core::convert::{Cleanup, Direction, Recovery};
use clipmonger_core::store_files::{ENCRYPTED_DB, KEYCHAIN_MARKER, KEY_FILE};
use clipmonger_ipc::proto::IpcError;

use super::*;
use crate::{append_audit, EncryptionJobs, TransferJobs};

const NEW_PASSPHRASE: &str = "zq-marker-second-77d0";

/// A plain profile holding what `seed` puts there, then closed.
fn plain(name: &str, seed: impl FnOnce(&DaemonState)) -> TestDir {
    let dir = folder(name);
    let state = DaemonState::new(Store::open(&dir).unwrap());
    state.set_profile_dir(&dir);
    seed(&state);
    drop(state);
    dir
}

struct Daemon {
    // Dropped first: it waits for a conversion that still runs.
    _conversions: EncryptionJobs,
    _transfers: TransferJobs,
    state: Arc<DaemonState>,
    keychain: Arc<MemoryKeychain>,
}

fn daemon(state: Arc<DaemonState>, dir: &Path) -> Daemon {
    state.set_profile_dir(dir);
    state.read_history_state(dir);
    let keychain = Arc::new(MemoryKeychain::default());
    state.set_keychain(Arc::clone(&keychain) as Arc<dyn Keychain + Send + Sync>);
    state.set_work_factor(WORK_FACTOR);
    Daemon {
        _conversions: EncryptionJobs::start(&state),
        _transfers: TransferJobs::start(&state),
        state,
        keychain,
    }
}

fn open_plain(dir: &Path) -> Daemon {
    let state = Arc::new(DaemonState::new(Store::open(dir).unwrap()));
    daemon(state, dir)
}

fn open_encrypted(dir: &Path) -> Daemon {
    let daemon = daemon(Arc::new(DaemonState::new_locked()), dir);
    unlock(&daemon.state);
    daemon
}

fn request(state: &DaemonState, method: &str, params: Value) -> Result<Value, String> {
    state.handle_owned(method, params).map_err(|e| e.code)
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// How the conversion that runs ended.
fn ended(state: &DaemonState) -> Value {
    until("the conversion did not end", || {
        status(state)["converting"].is_null()
    });
    status(state)["last"].clone()
}

fn convert(state: &DaemonState, method: &str, params: Value) -> Value {
    assert_eq!(request(state, method, params), Ok(json!({"started": true})));
    ended(state)
}

/// Hold the next conversion at its first progress report.
fn pause(state: &DaemonState) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached, waiting) = mpsc::channel();
    let (go, released) = mpsc::channel::<()>();
    let mut first = true;
    state.set_conversion_hook(Box::new(move || {
        if std::mem::take(&mut first) {
            reached.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(60));
        }
    }));
    (waiting, go)
}

fn picture(state: &DaemonState) {
    assert!(state.ingest_capture("x11", false, &[("image/png".into(), vec![7; 400 * 1024])]));
}

fn assert_no_passphrase(dir: &Path, said: &str) {
    for secret in [PASSPHRASE, NEW_PASSPHRASE] {
        assert!(!said.contains(secret), "{said}");
        for (path, bytes) in files(dir) {
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "{path:?}"
            );
        }
    }
}

fn assert_refused_while_converting(state: &DaemonState) {
    for (method, params) in [
        ("encryption.unlock", json!({"passphrase": PASSPHRASE})),
        ("encryption.lock", json!({})),
        ("encryption.keychain", json!({"enable": true})),
        ("encryption.enable", json!({"passphrase": PASSPHRASE})),
        ("encryption.disable", json!({"passphrase": PASSPHRASE})),
        (
            "encryption.passphrase",
            json!({"old": PASSPHRASE, "new": "x"}),
        ),
        ("encryption.plan", json!({})),
    ] {
        assert_eq!(
            request(state, method, params),
            Err("busy".into()),
            "{method}"
        );
    }
}

#[test]
fn turning_on_keeps_the_copies_made_meanwhile() {
    use clipmonger_core::runtime_log::{self, Role};
    if !crate::office_split_tests::runtime_log_child(concat!(
        module_path!(),
        "::turning_on_keeps_the_copies_made_meanwhile"
    )) {
        return;
    }
    let dir = plain("on", |state| {
        assert!(copy(state, "one"));
        picture(state);
        assert!(copy(state, "two"));
    });
    runtime_log::init_global(&dir, Role::Daemon).unwrap();
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let before = history(state);
    permanent(state, "p", "Ctrl+Alt+7");
    let plan = call(state, "encryption.plan", &json!({}));
    assert!(plan["refusal"].is_null(), "{plan}");
    assert!(plan["blob_bytes"].as_u64().unwrap() >= 400 * 1024, "{plan}");
    assert!(plan["needed_bytes"].as_u64() < plan["free_bytes"].as_u64());
    assert_eq!(plan["corrupt_copies"], json!([]));
    for bad in [String::new(), "x".repeat(1025)] {
        let params = json!({"passphrase": bad});
        assert_eq!(
            request(state, "encryption.enable", params),
            Err("bad_params".into())
        );
    }
    let (waiting, go) = pause(state);
    let reply = request(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(reply, Ok(json!({"started": true})));
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    let during = status(state);
    assert_eq!(during["locked"], true);
    assert_eq!(during["reason"], "converting");
    assert_eq!(during["converting"]["direction"], "encrypt");
    assert_eq!(during["converting"]["phase"], "copying");
    assert!(during["converting"]["total"].is_u64());
    assert_eq!(code(state, "history.list", &json!({})), "locked");
    assert_refused_while_converting(state);
    // The hotkeys stay bound.
    let listed = call(state, "permanent.list", &json!({}));
    assert!(
        listed["extra_hotkeys"].to_string().contains("Ctrl+Alt+7"),
        "{listed}"
    );
    assert!(copy(state, "during-1"));
    assert!(copy(state, PASSPHRASE));
    assert!(copy(state, "during-2"));
    go.send(()).unwrap();
    let last = ended(state);
    assert_eq!(
        last,
        json!({"direction": "encrypt", "ok": true, "failed": [], "kept": []})
    );
    let after = status(state);
    assert_eq!(
        (after["encryption"].as_str(), after["locked"].as_bool()),
        (Some("on"), Some(false))
    );
    let clips = history(state);
    let texts = previews(state);
    assert_eq!(texts.len(), 5, "{texts:?}");
    assert_eq!(texts[0], "during-2");
    assert_eq!(texts[1], "during-1");
    assert_eq!(
        clips[2..].iter().map(|c| &c["id"]).collect::<Vec<_>>(),
        before.iter().map(|c| &c["id"]).collect::<Vec<_>>()
    );
    for name in [ENCRYPTED_DB, KEY_FILE, HOTKEY_FILE] {
        assert!(dir.join(name).exists(), "{name}");
    }
    append_audit(&dir, json!({"action": "zq", "op_hash": "abc123"}));
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(
        audit.contains("zq") && !audit.contains("op_hash"),
        "{audit}"
    );
    let said = format!(
        "{plan}{during}{after}{}{}",
        call(state, "status", &json!({})),
        call(state, "logs.tail", &json!({}))
    );
    drop(daemon);
    assert_no_passphrase(&dir, &said);
}

#[test]
fn an_open_popup_and_a_running_macro_do_not_stop_turning_on() {
    let mut id = String::new();
    let dir = plain("busy", |state| {
        for text in ["a", "b", "c"] {
            assert!(copy(state, text));
        }
        state
            .store
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .prepare_compact_history_index(
                Duration::from_secs(10),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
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
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let page = call(
        state,
        "history.compact",
        &json!({"owner": 1, "generation": 1, "query": "", "cursor": null,
                "byte_budget": 65536, "candidate_budget": 32, "row_budget": 1}),
    );
    assert!(
        !page["cursor"].is_null() || !page["next_cursor"].is_null(),
        "{page}"
    );
    let (_runner, log) = crate::macro_run_tests::pretend_desktop(state);
    call(state, "permanent.exec", &json!({ "id": id }));
    until("the macro did not start", || !log().is_empty());
    let last = convert(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true, "{last}");
    assert!(log().iter().all(|entry| entry != "key Tab"));
    assert_eq!(previews(state).len(), 3);
}

#[test]
fn turning_off_needs_the_passphrase_and_forgets_the_keychain() {
    let (dir, _key) = encrypted("off", |state| {
        assert!(copy(state, "secret"));
        permanent(state, "p", "Ctrl+Alt+7");
    });
    let daemon = open_encrypted(&dir);
    let state = &daemon.state;
    call(state, "encryption.keychain", &json!({"enable": true}));
    assert!(daemon.keychain.load().unwrap().is_some());
    let before = files(&dir);
    let reply = request(
        state,
        "encryption.disable",
        json!({"passphrase": "zq-wrong"}),
    );
    assert_eq!(reply, Err("wrong_passphrase".into()));
    assert!(status(state)["converting"].is_null());
    assert_eq!(status(state)["locked"], false);
    assert_eq!(files(&dir), before);
    state.end_unlock_pause();
    let last = convert(
        state,
        "encryption.disable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true, "{last}");
    assert_eq!(status(state)["encryption"], "off");
    assert_eq!(previews(state), ["secret"]);
    until("the keychain entry stayed", || {
        daemon.keychain.load().unwrap().is_none() && !dir.join(KEYCHAIN_MARKER).exists()
    });
    for name in [ENCRYPTED_DB, KEY_FILE, HOTKEY_FILE] {
        assert!(!dir.join(name).exists(), "{name}");
    }
    append_audit(&dir, json!({"action": "zq", "op_hash": "abc123"}));
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("abc123"), "{audit}");
    drop(daemon);
    let daemon = open_plain(&dir);
    assert_eq!(previews(&daemon.state), ["secret"]);
}

#[test]
fn a_marker_left_behind_is_removed_at_start_but_never_beside_a_history() {
    let dir = plain("stale", |_| {});
    let key = DataKey::generate().unwrap();
    for present in [Some(KEY_FILE), Some(ENCRYPTED_DB), None] {
        std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
        if let Some(name) = present {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let daemon = daemon(Arc::new(DaemonState::new_locked()), &dir);
        daemon.keychain.store(&key).unwrap();
        daemon.state.forget_stale_keychain();
        assert_eq!(
            daemon.keychain.load().unwrap().is_some(),
            present.is_some(),
            "{present:?}"
        );
        assert_eq!(
            dir.join(KEYCHAIN_MARKER).exists(),
            present.is_some(),
            "{present:?}"
        );
        if let Some(name) = present {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
    }
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let daemon = open_plain(&dir);
    daemon.keychain.store(&key).unwrap();
    daemon.state.start_keychain_unlock();
    until("the marker stayed", || !dir.join(KEYCHAIN_MARKER).exists());
    assert!(daemon.keychain.load().unwrap().is_none());
}

#[test]
fn a_new_passphrase_replaces_the_old_one() {
    let (dir, _key) = encrypted("change", |state| {
        assert!(copy(state, "secret"));
    });
    let daemon = open_encrypted(&dir);
    let state = &daemon.state;
    for new in [String::new(), "x".repeat(1025)] {
        let params = json!({"old": PASSPHRASE, "new": new});
        assert_eq!(
            request(state, "encryption.passphrase", params),
            Err("bad_params".into())
        );
    }
    let wrong = json!({"old": "zq-wrong", "new": NEW_PASSPHRASE});
    assert_eq!(
        request(state, "encryption.passphrase", wrong),
        Err("wrong_passphrase".into())
    );
    state.end_unlock_pause();
    let right = json!({"old": PASSPHRASE, "new": NEW_PASSPHRASE});
    assert_eq!(
        request(state, "encryption.passphrase", right),
        Ok(json!({"changed": true}))
    );
    let said = format!("{}", status(state));
    drop(daemon);
    assert_no_passphrase(&dir, &said);
    let second = started(&dir);
    assert_eq!(
        unlock_with(&second, PASSPHRASE)["error"],
        "wrong_passphrase"
    );
    second.end_unlock_pause();
    assert_eq!(
        unlock_with(&second, NEW_PASSPHRASE),
        json!({"unlocked": true})
    );
    assert_eq!(previews(&second), ["secret"]);
}

#[test]
fn a_conversion_that_fails_leaves_the_old_history() {
    let dir = plain("fails", |state| {
        assert!(copy(state, "one"));
        picture(state);
    });
    let blob = files(&dir.join("blobs")).into_keys().next().unwrap();
    std::fs::write(&blob, b"damaged").unwrap();
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let (waiting, go) = pause(state);
    let reply = request(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(reply, Ok(json!({"started": true})));
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(copy(state, "during"));
    assert!(copy(state, PASSPHRASE));
    go.send(()).unwrap();
    let last = ended(state);
    assert_eq!(last["ok"], false, "{last}");
    assert_eq!(last["direction"], "encrypt");
    assert!(
        last["error"].is_string() && last["message"].is_string(),
        "{last}"
    );
    assert!(!last.to_string().contains(dir.to_str().unwrap()), "{last}");
    let after = status(state);
    assert_eq!(after["locked"], false);
    assert_eq!(after["encryption"], "off");
    assert_eq!(previews(state)[0], "during");
    assert_eq!(previews(state).len(), 3);
    for name in [ENCRYPTED_DB, KEY_FILE, HOTKEY_FILE] {
        assert!(!dir.join(name).exists(), "{name}");
    }
}

#[test]
fn a_damaged_picture_is_named_until_its_clip_is_deleted() {
    let dir = plain("damaged", |state| {
        assert!(copy(state, "one"));
        picture(state);
    });
    let blob = files(&dir.join("blobs")).into_keys().next().unwrap();
    std::fs::write(&blob, b"damaged").unwrap();
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let listed = request(state, "history.list", json!({})).unwrap();
    let damaged = listed["clips"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["preview"] != "one")
        .unwrap()
        .clone();

    let last = convert(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["error"], "damaged_picture", "{last}");
    assert_eq!(last["count"], 1);
    assert_eq!(last["clips"].as_array().unwrap().len(), 1, "{last}");
    assert_eq!(last["clips"][0]["id"], damaged["id"]);
    assert!(last["clips"][0]["created_ms"].as_i64().unwrap() > 0);
    assert!(blob.exists(), "nothing is deleted by itself");
    assert_eq!(status(state)["encryption"], "off");

    request(state, "history.delete", json!({"clip": damaged["id"]})).unwrap();
    let last = convert(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true, "{last}");
}

/// There, but it does not let go of anything.
struct StuckKeychain;

impl Keychain for StuckKeychain {
    fn load(&self) -> Result<Option<DataKey>, KeychainError> {
        Err(KeychainError::Unavailable)
    }
    fn store(&self, _: &DataKey) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable)
    }
    fn remove(&self) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable)
    }
}

#[test]
fn a_leftover_marker_and_a_stuck_keychain_do_not_stop_turning_on() {
    let dir = plain("stuck", |state| {
        assert!(copy(state, "one"));
    });
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    state.set_keychain(Arc::new(StuckKeychain));
    let last = convert(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true, "{last}");
    assert_eq!(status(state)["keychain"], false);
    assert!(!dir.join(KEYCHAIN_MARKER).exists());
}

/// The entry is still to be removed, but it unlocks nothing.
#[test]
fn a_plain_history_does_not_say_that_the_keychain_unlocks_it() {
    let (dir, _key) = encrypted("plainmarker", |state| {
        assert!(copy(state, "secret"));
    });
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let daemon = open_encrypted(&dir);
    let state = &daemon.state;
    state.set_keychain(Arc::new(StuckKeychain));
    let last = convert(
        state,
        "encryption.disable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true, "{last}");
    // Kept, so that the entry is removed once the keychain answers.
    assert!(dir.join(KEYCHAIN_MARKER).exists());
    assert_eq!(status(state)["encryption"], "off");
    assert_eq!(status(state)["keychain"], false);
}

#[test]
fn wrong_passphrases_pause_turning_off_and_changing_too() {
    let (dir, _key) = encrypted("pause", |state| {
        assert!(copy(state, "secret"));
    });
    let daemon = open_encrypted(&dir);
    let state = &daemon.state;
    let off = |passphrase: &str| {
        state.handle_owned("encryption.disable", json!({"passphrase": passphrase}))
    };
    let change = |old: &str| {
        let params = json!({"old": old, "new": NEW_PASSPHRASE});
        state.handle_owned("encryption.passphrase", params)
    };
    let left = || status(state)["retry_after_ms"].as_u64().unwrap();
    let refused_for_now = |reply: Result<Value, IpcError>| {
        let error = reply.unwrap_err();
        assert_eq!(error.code, "try_later", "{}", error.message);
        assert!(error.retryable);
        assert!(
            error.message.starts_with("try again in "),
            "{}",
            error.message
        );
    };

    assert_eq!(off("zq-wrong").unwrap_err().code, "wrong_passphrase");
    assert!((1..=1000).contains(&left()), "{}", left());
    refused_for_now(off(PASSPHRASE));
    refused_for_now(change(PASSPHRASE));
    assert!(status(state)["converting"].is_null());

    state.end_unlock_pause();
    assert_eq!(change("zq-wrong").unwrap_err().code, "wrong_passphrase");
    assert!(left() > 1000, "{}", left());
    call(state, "encryption.lock", &json!({}));
    assert_eq!(unlock_with(state, PASSPHRASE)["error"], "try_later");

    state.end_unlock_pause();
    assert_eq!(unlock_with(state, "zq-wrong")["error"], "wrong_passphrase");
    state.end_unlock_pause();
    unlock(state);
    assert_eq!(off("zq-wrong").unwrap_err().code, "wrong_passphrase");
    state.end_unlock_pause();
    // The right one starts the count again.
    assert_eq!(change(PASSPHRASE).unwrap(), json!({"changed": true}));
    assert_eq!(left(), 0);
    assert_eq!(off("zq-wrong").unwrap_err().code, "wrong_passphrase");
    assert!((1..=1000).contains(&left()), "{}", left());
}

/// A transfer's folder of just now, holding a plain copy.
fn transfer_folder(temp: &Path, name: &str) -> (std::path::PathBuf, std::fs::File) {
    let dir = temp.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("copy"), "one").unwrap();
    let lock = std::fs::File::create(dir.join("lock")).unwrap();
    (dir, lock)
}

#[test]
fn turning_on_sweeps_leftover_copies_immediately() {
    let temp = folder("leftovers");
    let dir = plain("swept", |state| {
        assert!(copy(state, "one"));
    });
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    state.set_temp_folder(temp.to_path_buf());
    let (left, unheld) = transfer_folder(&temp, "cm-transfer-00000000000000ee");
    drop(unheld);
    let (running, held) = transfer_folder(&temp, "cm-arsclip-1-00000000000000ff");
    held.lock().unwrap();
    let last = convert(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true, "{last}");
    assert!(
        !left.exists(),
        "turning on leaves no abandoned plaintext transfer copy"
    );
    assert!(running.join("copy").exists());

    // Turning off keeps the young ones.
    let (young, unheld) = transfer_folder(&temp, "cm-transfer-00000000000000ab");
    drop(unheld);
    let last = convert(
        state,
        "encryption.disable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true, "{last}");
    drop(daemon);
    assert!(young.exists());
}

#[test]
fn turning_off_encryption_while_a_keychain_read_is_pending_keeps_plain_history() {
    let (dir, key) = encrypted("prompt-turn-off", |state| {
        assert!(copy(state, "kept"));
    });
    std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
    let daemon = daemon(started(&dir), &dir);
    let state = &daemon.state;
    let (go, task) = pending_keychain_unlock(state, &key);
    assert_eq!(
        request(
            state,
            "encryption.disable",
            json!({"passphrase": PASSPHRASE})
        ),
        Err("locked".into())
    );
    unlock(state);
    let last = convert(
        state,
        "encryption.disable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["ok"], true);
    // The keychain entry and its marker go on a thread of their own after the
    // conversion has ended.
    let deadline = Instant::now() + Duration::from_secs(10);
    while dir.join(KEYCHAIN_MARKER).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!dir.join(KEYCHAIN_MARKER).exists());
    let before = files(&dir);

    go.send(()).unwrap();
    task.join().unwrap();

    assert_eq!(status(state)["encryption"], "off");
    assert!(!state.history_locked());
    assert!(!dir.join(KEYCHAIN_MARKER).exists());
    assert!(!dir.join(ENCRYPTED_DB).exists());
    assert_eq!(previews(state), ["kept"]);
    assert_eq!(
        files(&dir),
        before,
        "a stale key must not reopen an encrypted store"
    );
}

#[test]
fn turning_on_waits_for_a_restore() {
    let dir = plain("restoring", |_| {});
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let restoring = state.begin_restore().unwrap();
    let params = json!({"passphrase": PASSPHRASE});
    assert_eq!(
        request(state, "encryption.enable", params),
        Err("busy".into())
    );
    assert!(status(state)["converting"].is_null());
    assert_eq!(status(state)["locked"], false);
    drop(restoring);
}

#[test]
fn a_conversion_that_panics_leaves_the_daemon_locked_and_the_history_whole() {
    let dir = plain("panics", |state| {
        assert!(copy(state, "one"));
        picture(state);
        assert!(copy(state, "two"));
    });
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let before = history(state);
    state.set_conversion_hook(Box::new(|| panic!("a test panic")));
    let last = convert(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    );
    assert_eq!(last["error"], "internal", "{last}");
    assert_eq!(status(state)["locked"], true);
    assert_eq!(code(state, "history.list", &json!({})), "locked");
    drop(daemon);
    let again = open_plain(&dir);
    assert_eq!(history(&again.state), before);
}

#[test]
fn what_recovery_did_at_start_is_reported() {
    let dir = plain("noted", |_| {});
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let cleanup = Cleanup {
        failed: vec![],
        kept: vec!["backup.zip".into()],
    };
    state.note_recovery(&Ok(Recovery::Finished(Direction::Encrypt, cleanup)));
    assert_eq!(
        status(state)["last"],
        json!({"direction": "encrypt", "ok": true, "failed": [], "kept": ["backup.zip"]})
    );
    state.note_recovery(&Ok(Recovery::RolledBack(Direction::Decrypt)));
    let last = status(state)["last"].clone();
    assert_eq!(
        (&last["direction"], &last["ok"], &last["error"]),
        (&json!("decrypt"), &json!(false), &json!("interrupted")),
        "{last}"
    );
    // Nothing to say keeps what was said.
    state.note_recovery(&Ok(Recovery::Nothing));
    assert_eq!(status(state)["last"], last);
}

#[path = "history_restore_tests.rs"]
mod restore;
