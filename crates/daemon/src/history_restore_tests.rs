use clipmonger_core::store::PreparedRestore;

use super::*;

const SOURCE_CLIP: &str = "zq-clip-of-the-backup";
const TARGET_CLIP: &str = "zq-clip-of-the-target";

struct Archive {
    dir: TestDir,
    previews: Vec<String>,
}

impl Archive {
    fn path(&self) -> std::path::PathBuf {
        self.dir.join("backup.zip")
    }
}

fn seed_source(state: &DaemonState) {
    assert!(copy(state, SOURCE_CLIP));
    permanent(state, "from-backup", "Ctrl+Alt+7");
}

fn seed_target(state: &DaemonState) {
    assert!(copy(state, TARGET_CLIP));
    permanent(state, "of-target", "Ctrl+Alt+3");
}

/// A backup taken over IPC. An encrypted one opens with `NEW_PASSPHRASE`, so
/// that it cannot be taken for a target's own.
fn archive(name: &str, encrypt: bool) -> Archive {
    let daemon;
    let source = if encrypt {
        let (source, _key) = encrypted(&format!("{name}-src"), seed_source);
        key_file::change_passphrase(
            &source.join(KEY_FILE),
            &SecretString::from(PASSPHRASE.to_string()),
            &SecretString::from(NEW_PASSPHRASE.to_string()),
            WORK_FACTOR,
        )
        .unwrap();
        daemon = self::daemon(Arc::new(DaemonState::new_locked()), &source);
        assert_eq!(
            unlock_with(&daemon.state, NEW_PASSPHRASE),
            json!({"unlocked": true})
        );
        source
    } else {
        let source = plain(&format!("{name}-src"), seed_source);
        daemon = open_plain(&source);
        source
    };
    std::fs::write(source.join("config.toml"), "# of the source\n").unwrap();
    let dir = folder(&format!("{name}-zip"));
    let dest = dir.join("backup.zip");
    let made = request(&daemon.state, "backup.create", json!({"dest": dest}));
    assert_eq!(made, Ok(json!({"path": dest})));
    let previews = previews(&daemon.state);
    drop(daemon);
    Archive { dir, previews }
}

fn restore(
    state: &DaemonState,
    archive: &Archive,
    passphrase: Option<&str>,
) -> Result<Value, String> {
    let mut params = json!({"src": archive.path()});
    if let Some(passphrase) = passphrase {
        params["passphrase"] = json!(passphrase);
    }
    request(state, "backup.restore", params)
}

/// The reply may also warn that autostart is not available here.
fn succeeds(state: &DaemonState, archive: &Archive, passphrase: Option<&str>) {
    let reply = restore(state, archive, passphrase).unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
}

fn on_restore(state: &DaemonState, hook: impl FnOnce(&PreparedRestore) + Send + 'static) {
    *state.restore_hook.lock().unwrap() = Some(Box::new(hook));
}

fn state_of(state: &DaemonState) -> (String, bool, bool) {
    let now = status(state);
    (
        now["encryption"].as_str().unwrap().to_string(),
        now["locked"].as_bool().unwrap(),
        now["keychain"].as_bool().unwrap(),
    )
}

fn is(encryption: &str) -> (String, bool, bool) {
    (encryption.to_string(), false, false)
}

fn hotkeys(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(HOTKEY_FILE)).unwrap_or_default()
}

fn holding(dir: &Path, marker: &str) -> Vec<std::path::PathBuf> {
    files(dir)
        .into_iter()
        .filter(|(_, bytes)| bytes.windows(marker.len()).any(|w| w == marker.as_bytes()))
        .map(|(path, _)| path)
        .collect()
}

fn lock_and_unlock(state: &DaemonState, passphrase: &str, other: &str) {
    let shown = previews(state);
    assert_eq!(
        request(state, "encryption.lock", json!({})),
        Ok(json!({"locked": true}))
    );
    assert_eq!(unlock_with(state, other)["error"], "wrong_passphrase");
    state.end_unlock_pause();
    assert_eq!(unlock_with(state, passphrase), json!({"unlocked": true}));
    assert_eq!(previews(state), shown);
}

#[test]
fn an_encrypted_backup_turns_a_plain_profile_encrypted() {
    let source = archive("adopt", true);
    let dir = plain("adopt", seed_target);
    let daemon = open_plain(&dir);
    let state = &daemon.state;

    succeeds(state, &source, Some(NEW_PASSPHRASE));

    assert_eq!(state_of(state), is("on"));
    assert_eq!(previews(state), source.previews);
    assert!(hotkeys(&dir).contains("Ctrl+Alt+7"), "{}", hotkeys(&dir));
    assert!(!hotkeys(&dir).contains("Ctrl+Alt+3"));
    for marker in [SOURCE_CLIP, TARGET_CLIP] {
        assert_eq!(holding(&dir, marker), Vec::<std::path::PathBuf>::new());
    }
    lock_and_unlock(state, NEW_PASSPHRASE, PASSPHRASE);
    let said = format!("{}", status(state));
    drop(daemon);
    assert_no_passphrase(&dir, &said);
}

#[test]
fn a_plain_backup_into_an_encrypted_profile_stays_encrypted() {
    let source = archive("into", false);
    let (dir, _key) = encrypted("into", seed_target);
    let daemon = open_encrypted(&dir);
    let state = &daemon.state;
    assert_eq!(
        request(state, "encryption.keychain", json!({"enable": true})),
        Ok(json!({"keychain": true}))
    );

    succeeds(state, &source, None);

    // The key is the same, so the keychain keeps unlocking.
    assert_eq!(state_of(state), ("on".into(), false, true));
    assert_eq!(previews(state), source.previews);
    assert!(hotkeys(&dir).contains("Ctrl+Alt+7"), "{}", hotkeys(&dir));
    assert!(!hotkeys(&dir).contains("Ctrl+Alt+3"));
    assert_eq!(holding(&dir, SOURCE_CLIP), Vec::<std::path::PathBuf>::new());
    lock_and_unlock(state, PASSPHRASE, NEW_PASSPHRASE);
    call(state, "encryption.lock", &json!({}));
    state.unlock_from_keychain();
    assert_eq!(previews(state), source.previews);
}

#[test]
fn a_refused_passphrase_changes_nothing() {
    let source = archive("refused", true);
    let plain_dir = plain("refused-plain", seed_target);
    let (encrypted_dir, _key) = encrypted("refused-enc", seed_target);
    std::fs::write(plain_dir.join(KEYCHAIN_MARKER), b"").unwrap();
    for (dir, encryption, daemon) in [
        (&plain_dir, "off", open_plain(&plain_dir)),
        (&encrypted_dir, "on", open_encrypted(&encrypted_dir)),
    ] {
        let state = &daemon.state;
        let shown = previews(state);
        let before = files(dir);
        let status_before = status(state);
        for (params, code) in [
            (json!({"src": source.path()}), "passphrase_required"),
            (
                json!({"src": source.path(), "passphrase": null}),
                "passphrase_required",
            ),
            (
                json!({"src": source.path(), "passphrase": ""}),
                "passphrase_required",
            ),
            (
                json!({"src": source.path(), "passphrase": PASSPHRASE}),
                "wrong_passphrase",
            ),
            (
                json!({"src": source.path(), "passphrase": 12}),
                "bad_params",
            ),
        ] {
            let error = state
                .handle_owned("backup.restore", params.clone())
                .unwrap_err();
            assert_eq!(error.code, code, "{params}");
            assert!(!error.message.contains(PASSPHRASE), "{}", error.message);
        }
        assert_eq!(files(dir), before, "{encryption}");
        assert_eq!(status(state), status_before);
        assert_eq!(previews(state), shown);
    }
}

#[test]
fn a_leftover_keychain_marker_does_not_turn_keychain_unlock_on() {
    for stuck in [false, true] {
        let name = if stuck { "marker-stuck" } else { "marker" };
        let source = archive(name, true);
        let dir = plain(name, seed_target);
        std::fs::write(dir.join(KEYCHAIN_MARKER), b"").unwrap();
        let daemon = open_plain(&dir);
        let state = &daemon.state;
        daemon
            .keychain
            .store(&DataKey::generate().unwrap())
            .unwrap();
        if stuck {
            state.set_keychain(Arc::new(StuckKeychain));
        }

        succeeds(state, &source, Some(NEW_PASSPHRASE));

        assert_eq!(state_of(state), is("on"), "stuck: {stuck}");
        assert!(!dir.join(KEYCHAIN_MARKER).exists());
        assert_eq!(daemon.keychain.load().unwrap().is_none(), !stuck);
        lock_and_unlock(state, NEW_PASSPHRASE, PASSPHRASE);
    }
}

#[test]
fn a_failing_restore_keeps_serving_the_old_history() {
    let source = archive("failing", true);
    let plain_dir = plain("failing-plain", seed_target);
    let (encrypted_dir, _key) = encrypted("failing-enc", seed_target);
    for (dir, encryption, lost, daemon) in [
        (&plain_dir, "off", KEY_FILE, open_plain(&plain_dir)),
        (
            &encrypted_dir,
            "on",
            ENCRYPTED_DB,
            open_encrypted(&encrypted_dir),
        ),
    ] {
        let state = &daemon.state;
        let shown = previews(state);
        on_restore(state, move |prepared| {
            std::fs::remove_file(prepared.incoming().join(lost)).unwrap();
        });

        assert_eq!(
            restore(state, &source, Some(NEW_PASSPHRASE)),
            Err("io".into()),
            "{encryption}"
        );

        assert_eq!(state_of(state), is(encryption));
        assert_eq!(previews(state), shown);
        assert!(copy(state, "after"));
        if encryption == "on" {
            assert!(hotkeys(dir).contains("Ctrl+Alt+3"), "{}", hotkeys(dir));
            lock_and_unlock(state, PASSPHRASE, NEW_PASSPHRASE);
        } else {
            assert!(!dir.join(HOTKEY_FILE).exists());
            assert!(!dir.join(KEY_FILE).exists());
        }
    }
}

#[test]
fn a_history_restored_without_its_settings_is_taken_over() {
    let source = archive("settings", true);
    let dir = plain("settings", seed_target);
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    on_restore(state, |prepared| {
        std::fs::remove_file(prepared.incoming().join("config.toml")).unwrap();
    });

    let error = state
        .handle_owned(
            "backup.restore",
            json!({"src": source.path(), "passphrase": NEW_PASSPHRASE}),
        )
        .unwrap_err();

    assert!(
        error.message.contains("the history was restored"),
        "{}",
        error.message
    );
    assert_eq!(state_of(state), is("on"));
    assert_eq!(previews(state), source.previews);
    assert!(hotkeys(&dir).contains("Ctrl+Alt+7"), "{}", hotkeys(&dir));
    lock_and_unlock(state, NEW_PASSPHRASE, PASSPHRASE);
}

#[test]
fn a_restored_history_that_does_not_open_leaves_the_daemon_locked() {
    let source = archive("unopened", true);
    let dir = plain("unopened", seed_target);
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    on_restore(state, |prepared| {
        std::fs::write(prepared.incoming().join(ENCRYPTED_DB), [7; 8192]).unwrap();
    });

    assert!(restore(state, &source, Some(NEW_PASSPHRASE)).is_err());

    assert_eq!(state_of(state), ("on".into(), true, false));
    assert_eq!(code(state, "history.list", &json!({})), "locked");
    assert!(copy(state, "held"));
    assert_eq!(status(state)["held"], 1);
}

#[test]
fn restore_and_backup_are_refused_while_locked_or_converting() {
    let source = archive("busy", true);
    let out = source.dir.join("other.zip");
    let refused = |state: &DaemonState| {
        assert_eq!(
            restore(state, &source, Some(NEW_PASSPHRASE)),
            Err("locked".into())
        );
        assert_eq!(
            request(state, "backup.create", json!({"dest": out})),
            Err("locked".into())
        );
        assert!(!out.exists());
    };
    let (locked_dir, _key) = encrypted("busy-locked", seed_target);
    let locked = daemon(Arc::new(DaemonState::new_locked()), &locked_dir);
    let before = files(&locked_dir);
    refused(&locked.state);
    assert_eq!(files(&locked_dir), before);

    let dir = plain("busy-plain", seed_target);
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let (waiting, go) = pause(state);
    request(
        state,
        "encryption.enable",
        json!({"passphrase": PASSPHRASE}),
    )
    .unwrap();
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    refused(state);
    go.send(()).unwrap();
    assert_eq!(ended(state)["ok"], true);
}

#[test]
fn a_restore_is_refused_once_a_conversion_is_announced() {
    let source = archive("announced", false);
    let dir = plain("announced-target", seed_target);
    let daemon = open_plain(&dir);
    daemon.state.announce_conversion();
    assert_eq!(
        restore(&daemon.state, &source, None),
        Err("locked".to_string())
    );
}

/// What the subscribers of the daemon's events receive over one restore.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_leaves_no_passphrase_in_a_log_or_an_event() {
    use clipmonger_core::runtime_log::{self, Role};
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::proto::methods::ENCRYPTION_CHANGED_TOPIC;
    use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};

    if !crate::office_split_tests::runtime_log_child(concat!(
        module_path!(),
        "::a_restore_leaves_no_passphrase_in_a_log_or_an_event"
    )) {
        return;
    }
    let source = archive("events", true);
    let dir = plain("events", seed_target);
    runtime_log::init_global(&dir, Role::Daemon).unwrap();
    let daemon = open_plain(&dir);
    let state = &daemon.state;
    let topics = [ENCRYPTION_CHANGED_TOPIC];
    let hub = EventHub::new(
        topics
            .iter()
            .map(|topic| TopicRule {
                topic: (*topic).to_string(),
                exclusive: false,
            })
            .collect(),
    );
    state.attach_event_hub(hub.clone());
    let sock = source.dir.join("e.sock");
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let handler: clipmonger_ipc::server::Handler = Arc::new(|_, _| Ok(json!({})));
    let _server = Server::bind_with(&sock, "events".to_string(), handler, options)
        .await
        .unwrap();
    let mut stream = Client::connect(&sock, "events")
        .unwrap()
        .subscribe(&topics, json!({}))
        .unwrap();
    let (events, received) = mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((topic, params)) = stream.next_event() {
            if events.send(format!("{topic} {params}")).is_err() {
                return;
            }
        }
    });

    let wrong = restore(state, &source, Some(PASSPHRASE));
    assert_eq!(wrong, Err("wrong_passphrase".into()));
    let reply = restore(state, &source, Some(NEW_PASSPHRASE)).unwrap();

    let seen: Vec<String> =
        std::iter::from_fn(|| received.recv_timeout(Duration::from_millis(500)).ok()).collect();
    for topic in topics {
        assert!(
            seen.iter().any(|e| e.starts_with(topic)),
            "{topic}: {seen:?}"
        );
    }
    let said = format!(
        "{reply}{seen:?}{}{}",
        status(state),
        call(state, "logs.tail", &json!({"source": "daemon"}))
    );
    drop(daemon);
    assert_no_passphrase(&dir, &said);
}
