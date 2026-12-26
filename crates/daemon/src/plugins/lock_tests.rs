use super::*;
use crate::plugins::grant::{Grant, Window};
use crate::test_dir::TestDir;
use crate::EncryptionJobs;
use clipmonger_core::Store;

const PASSPHRASE: &str = "gate-test-passphrase";

struct Rig {
    jobs: Option<EncryptionJobs>,
    supervisor: Supervisor,
    talk: Talk,
    state: Arc<DaemonState>,
    clip: uuid::Uuid,
    deliveries: Arc<AtomicUsize>,
    _profile: TestDir,
}

impl Rig {
    fn new(name: &str) -> Self {
        let profile = TestDir(
            std::env::temp_dir().join(format!("cm-plugin-lock-{name}-{}", std::process::id())),
        );
        std::fs::create_dir_all(&profile).unwrap();
        let state = Arc::new(DaemonState::new(Store::open(&profile).unwrap()));
        state.set_profile_dir(&profile);
        state.read_history_state(&profile);
        state.set_work_factor(4);
        assert!(state.ingest_capture(
            "x11",
            false,
            &[("text/plain".into(), b"gate fixture".to_vec())]
        ));
        let clip = state
            .with_store(|store| Ok(store.list_history(1, 0, false).unwrap()[0].id))
            .unwrap();
        let deliveries = Arc::new(AtomicUsize::new(0));
        let delivered = Arc::clone(&deliveries);
        *lock(&state.paste_delivery) = Some(Arc::new(move |found, payloads| {
            assert_eq!(found, clipmonger_platform::types::ClipRef(clip));
            assert!(payloads.iter().any(|(_, bytes)| bytes == b"gate fixture"));
            delivered.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"pasted": true}))
        }));
        let supervisor = Supervisor {
            state: Arc::downgrade(&state),
            profile: profile.to_path_buf(),
            id: "lock-test".into(),
            limits: PluginLimits::default(),
            stop: Arc::new(AtomicBool::new(false)),
            run: Arc::new(Mutex::new(Run::starting())),
            adds: Mutex::new(Vec::new()),
        };
        let (writer, _) = Writer::channel(WRITE_QUEUE);
        let talk = Talk {
            writer,
            hello: true,
            window: Instant::now(),
            requests: 0,
            denials: 0,
            sent: 0,
            permissions: vec![
                Permission::ClipsRead,
                Permission::ClipsWrite,
                Permission::PasteExecute,
            ],
            events: None,
            pending_capture: None,
        };
        let jobs = Some(EncryptionJobs::start(&state));
        Self {
            jobs,
            supervisor,
            talk,
            state,
            clip,
            deliveries,
            _profile: profile,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, IpcError> {
        self.supervisor.request(&mut self.talk, method, params)
    }

    fn grant(&self) {
        self.state.plugins.grants.set(
            "lock-test",
            Some(Grant {
                clip: self.clip,
                target: None,
                focus: None,
                window: Window::default(),
                until: Instant::now() + Duration::from_secs(60),
            }),
        );
    }

    fn enable(&self) {
        self.state
            .handle_owned("encryption.enable", json!({"passphrase": PASSPHRASE}))
            .unwrap();
    }

    fn assert_open(&mut self) {
        let before = self.deliveries.load(Ordering::SeqCst);
        assert!(self.request("history.list", json!({})).is_ok());
        assert!(self
            .request("history.get", json!({"id": self.clip}))
            .is_ok());
        assert!(self
            .request("history.add", json!({"text": "added by the gate"}))
            .is_ok());
        self.grant();
        assert!(
            self.request("paste.execute", json!({"id": self.clip}))
                .is_ok(),
            "the same plugin paste must succeed while history is open"
        );
        assert_eq!(self.deliveries.load(Ordering::SeqCst), before + 1);
    }

    fn assert_refused(&mut self) {
        let before = self.deliveries.load(Ordering::SeqCst);
        assert!(self.state.history_locked());
        for (method, params, code) in [
            ("history.list", json!({}), "unavailable"),
            ("history.get", json!({"id": self.clip}), "unavailable"),
            (
                "history.add",
                json!({"text": "refused gate input"}),
                "refused",
            ),
            ("paste.execute", json!({"id": self.clip}), "failed"),
        ] {
            assert_eq!(
                self.request(method, params).unwrap_err().code,
                code,
                "{method}"
            );
        }
        assert!(self
            .state
            .plugins
            .grants
            .take("lock-test", Instant::now())
            .is_none());
        assert_eq!(self.state.held_count(), 0);
        assert_eq!(self.deliveries.load(Ordering::SeqCst), before);
    }
}

#[test]
fn plugin_history_gate_refuses_locked_history_and_an_earlier_paste_grant() {
    let mut rig = Rig::new("locked");
    rig.assert_open();
    rig.enable();
    // Joining the conversion also installs the encrypted history.
    drop(rig.jobs.take());
    rig.grant();
    rig.state.handle("encryption.lock", &json!({})).unwrap();
    rig.assert_refused();
    rig.state
        .handle_owned("encryption.unlock", json!({"passphrase": PASSPHRASE}))
        .unwrap();
    assert_eq!(
        rig.request("history.list", json!({})).unwrap()["clips"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    rig.assert_open();
    assert_eq!(rig.deliveries.load(Ordering::SeqCst), 2);
}

#[test]
fn plugin_history_gate_refuses_converting_history_and_an_earlier_paste_grant() {
    let mut rig = Rig::new("converting");
    rig.assert_open();
    rig.grant();
    let (reached, waiting) = mpsc::channel();
    let (go, released) = mpsc::channel();
    let mut first = true;
    rig.state.set_conversion_hook(Box::new(move || {
        if std::mem::take(&mut first) {
            reached.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(60));
        }
    }));
    rig.enable();
    waiting.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(!rig.state.handle("encryption.status", &json!({})).unwrap()["converting"].is_null());
    rig.assert_refused();
    go.send(()).unwrap();
    drop(rig.jobs.take());
    assert_eq!(
        rig.request("history.list", json!({})).unwrap()["clips"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    rig.assert_open();
    assert_eq!(rig.deliveries.load(Ordering::SeqCst), 2);
}

fn interrupted_replay(name: &str, encrypted: bool) {
    let mut rig = Rig::new(name);
    if encrypted {
        rig.enable();
        drop(rig.jobs.take());
    }
    for number in 1..crate::history_lock::HELD_COPIES {
        assert!(rig.state.ingest_capture(
            "x11",
            false,
            &[(
                "text/plain".into(),
                format!("interrupted fixture {number}").into_bytes()
            )]
        ));
    }
    let captured = rig
        .state
        .with_store(|store| {
            Ok(store
                .list_history(500, 0, false)
                .unwrap()
                .iter()
                .rev()
                .map(|clip| clip.id)
                .collect::<Vec<_>>())
        })
        .unwrap();
    assert_eq!(captured.len(), 200);
    rig.talk.permissions.push(Permission::EventsCapture);
    rig.talk.events = Some(rig.state.plugin_captures_for_test());
    let (writer, written) = Writer::channel(1);
    rig.talk.writer = writer;
    rig.state.plugin_held_captured(&captured);
    rig.supervisor.tell_captures(&mut rig.talk);
    drop(written.recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(rig.talk.pending_capture.is_some());
    if encrypted {
        rig.state.handle("encryption.lock", &json!({})).unwrap();
    } else {
        rig.state
            .handle("monitor.set", &json!({"state": "Off"}))
            .unwrap();
    }
    for _ in 0..200 {
        rig.supervisor.tell_captures(&mut rig.talk);
        std::thread::yield_now();
    }
    assert!(
        written.try_recv().is_err(),
        "no capture may go out during interruption"
    );
    if encrypted {
        rig.state
            .handle_owned("encryption.unlock", json!({"passphrase": PASSPHRASE}))
            .unwrap();
    } else {
        rig.state
            .handle("monitor.set", &json!({"state": "On"}))
            .unwrap();
    }
    for expected in &captured[1..] {
        rig.supervisor.tell_captures(&mut rig.talk);
        let bytes = written
            .recv_timeout(Duration::from_millis(100))
            .expect("an interrupted replay must retain every remaining id");
        let frame: Envelope = serde_json::from_slice(&bytes.take_bytes().unwrap()).unwrap();
        assert_eq!(frame.params.unwrap()["id"], json!(expected));
    }
    rig.supervisor.tell_captures(&mut rig.talk);
    assert!(
        written.try_recv().is_err(),
        "resumed captures are sent once"
    );
}

#[test]
fn replay_retains_pending_ids_across_a_history_lock() {
    interrupted_replay("replay-lock", true);
}

#[test]
fn replay_retains_pending_ids_across_a_capture_pause() {
    interrupted_replay("replay-pause", false);
}

#[test]
fn a_history_lock_redacts_queued_plugin_replies_and_defers_captures() {
    let mut rig = Rig::new("queued-content");
    rig.enable();
    drop(rig.jobs.take());
    let (writer, written) = Writer::channel(WRITE_QUEUE);
    rig.talk.writer = writer;
    rig.talk.events = Some(rig.state.plugin_captures_for_test());
    for (id, method) in [
        ("queued-get", "history.get"),
        ("queued-list", "history.list"),
        ("queued-status", "status"),
    ] {
        let mut request = envelope(id.into(), FrameKind::Req);
        request.method = Some(method.into());
        request.params = Some(json!({"id": rig.clip}));
        rig.supervisor
            .frame(&mut rig.talk, &line(&request).unwrap())
            .unwrap();
    }
    rig.state.plugin_held_captured(&[rig.clip]);
    rig.supervisor.tell_captures(&mut rig.talk);
    assert_eq!(rig.talk.writer.queued.load(Ordering::SeqCst), 4);
    rig.state.handle("encryption.lock", &json!({})).unwrap();
    rig.supervisor.tell_captures(&mut rig.talk);
    let mut replies = Vec::new();
    while let Ok(bytes) = written.try_recv() {
        let Some(bytes) = queued_bytes(&bytes) else {
            continue;
        };
        let frame: Envelope = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(frame.kind, FrameKind::Res, "a capture must wait for unlock");
        if frame.id == "queued-status" {
            assert!(frame.result.is_some(), "unrelated replies must survive");
        } else {
            assert!(
                frame.result.is_none(),
                "queued history content must be forgotten"
            );
            assert_eq!(frame.error.unwrap().code, "locked");
        }
        replies.push(frame.id);
    }
    assert_eq!(replies, ["queued-get", "queued-list", "queued-status"]);
    assert_eq!(rig.talk.writer.queued.load(Ordering::SeqCst), 0);
    rig.supervisor.tell_captures(&mut rig.talk);
    assert!(written.try_recv().is_err());
    rig.state
        .handle_owned("encryption.unlock", json!({"passphrase": PASSPHRASE}))
        .unwrap();
    rig.supervisor.tell_captures(&mut rig.talk);
    let bytes = written
        .try_recv()
        .expect("the queued capture must resume after unlock");
    let frame: Envelope = serde_json::from_slice(&queued_bytes(&bytes).unwrap()).unwrap();
    assert_eq!(frame.method.as_deref(), Some("clip.captured"));
    assert_eq!(frame.params.unwrap()["id"], json!(rig.clip));
    drop(bytes);
    rig.supervisor.tell_captures(&mut rig.talk);
    assert!(written.try_recv().is_err(), "the capture must arrive once");
}

#[test]
fn a_history_reply_built_before_lock_stays_redacted_after_unlock() {
    let mut rig = Rig::new("reply-race");
    rig.enable();
    drop(rig.jobs.take());
    let (writer, written) = Writer::channel(WRITE_QUEUE);
    rig.talk.writer = writer;
    let (reached, waiting) = mpsc::channel();
    let (go, released) = mpsc::channel();
    *lock(&rig.state.plugins.reply_hook) = Some(Box::new(move || {
        reached.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(30)).unwrap();
    }));
    let mut request = envelope("racing-get".into(), FrameKind::Req);
    request.method = Some("history.get".into());
    request.params = Some(json!({"id": rig.clip}));
    std::thread::scope(|scope| {
        let supervisor = &rig.supervisor;
        let talk = &mut rig.talk;
        let worker = scope.spawn(move || supervisor.frame(talk, &line(&request).unwrap()));
        waiting.recv_timeout(Duration::from_secs(30)).unwrap();
        rig.state.handle("encryption.lock", &json!({})).unwrap();
        rig.state
            .handle_owned("encryption.unlock", json!({"passphrase": PASSPHRASE}))
            .unwrap();
        go.send(()).unwrap();
        worker.join().unwrap().unwrap();
    });
    let bytes = written.try_recv().unwrap();
    let frame: Envelope = serde_json::from_slice(&queued_bytes(&bytes).unwrap()).unwrap();
    assert_eq!(frame.id, "racing-get");
    assert!(
        frame.result.is_none(),
        "a reply from an earlier lock generation must be redacted"
    );
    assert_eq!(frame.error.unwrap().code, "locked");
}

fn queued_bytes(line: &QueuedLine) -> Option<Vec<u8>> {
    line.take_bytes()
}

#[test]
fn repeated_locks_keep_queued_captures_before_pending_and_live_ids() {
    let mut rig = Rig::new("queued-order");
    rig.enable();
    drop(rig.jobs.take());
    let mut captured = vec![rig.clip];
    for number in 0..3 {
        assert!(rig.state.ingest_capture(
            "x11",
            false,
            &[(
                "text/plain".into(),
                format!("queued-order fixture {number}").into_bytes()
            )]
        ));
        captured.push(
            rig.state
                .with_store(|store| Ok(store.list_history(1, 0, false).unwrap()[0].id))
                .unwrap(),
        );
    }
    let (writer, written) = Writer::channel(2);
    rig.talk.writer = writer;
    rig.talk.events = Some(rig.state.plugin_captures_for_test());
    rig.state.plugin_held_captured(&captured);
    for _ in 0..2 {
        rig.supervisor.tell_captures(&mut rig.talk);
        assert_eq!(rig.talk.pending_capture, Some(captured[2]));
        rig.state.handle("encryption.lock", &json!({})).unwrap();
        while let Ok(bytes) = written.try_recv() {
            assert!(
                queued_bytes(&bytes).is_none(),
                "queued captures must become ids"
            );
        }
        rig.state
            .handle_owned("encryption.unlock", json!({"passphrase": PASSPHRASE}))
            .unwrap();
    }
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while received.len() < captured.len() {
        rig.supervisor.tell_captures(&mut rig.talk);
        while let Ok(bytes) = written.try_recv() {
            let frame: Envelope = serde_json::from_slice(&queued_bytes(&bytes).unwrap()).unwrap();
            received.push(
                serde_json::from_value::<uuid::Uuid>(frame.params.unwrap()["id"].clone()).unwrap(),
            );
        }
        assert!(Instant::now() < deadline, "capture replay stalled");
    }
    assert_eq!(received, captured);
    rig.supervisor.tell_captures(&mut rig.talk);
    assert!(written.try_recv().is_err());
}
