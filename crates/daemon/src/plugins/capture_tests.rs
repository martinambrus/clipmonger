use super::*;
use crate::test_dir::TestDir;
use clipmonger_core::Store;

#[test]
fn held_capture_delivery_retries_a_full_plugin_writer() {
    let profile =
        TestDir(std::env::temp_dir().join(format!("cm-plugin-held-writer-{}", std::process::id())));
    std::fs::create_dir_all(&profile).unwrap();
    let state = Arc::new(DaemonState::new(Store::open(&profile).unwrap()));
    state.set_profile_dir(&profile);
    for number in 0..crate::history_lock::HELD_COPIES {
        assert!(state.ingest_capture(
            "x11",
            false,
            &[(
                "text/plain".into(),
                format!("writer fixture {number}").into_bytes()
            )]
        ));
    }
    let captured = state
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
    let events = state.plugin_captures_for_test();
    let (writer, written) = Writer::channel(1);
    let mut talk = Talk {
        writer,
        hello: true,
        window: Instant::now(),
        requests: 0,
        denials: 0,
        sent: 0,
        permissions: vec![Permission::EventsCapture],
        events: Some(events),
        pending_capture: None,
    };
    let supervisor = Supervisor {
        state: Arc::downgrade(&state),
        profile: profile.to_path_buf(),
        id: "capture-test".into(),
        limits: PluginLimits::default(),
        stop: Arc::new(AtomicBool::new(false)),
        run: Arc::new(Mutex::new(Run::starting())),
        adds: Mutex::new(Vec::new()),
    };
    state.plugin_held_captured(&captured);
    assert_eq!(captured.len(), crate::history_lock::HELD_COPIES);
    for expected in captured {
        // The next event always meets a full writer before the previous one
        // is read. It must remain an id until the writer has room.
        let deadline = Instant::now() + Duration::from_secs(2);
        let bytes = loop {
            supervisor.tell_captures(&mut talk);
            if let Ok(bytes) = written.try_recv() {
                break bytes;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };
        let frame: Envelope = serde_json::from_slice(&bytes.take_bytes().unwrap()).unwrap();
        assert_eq!(frame.method.as_deref(), Some("clip.captured"));
        assert_eq!(frame.params.unwrap()["id"], json!(expected));
    }
}

#[test]
fn a_request_during_a_slow_two_hundred_capture_replay_keeps_running() {
    let profile = TestDir(
        std::env::temp_dir().join(format!("cm-plugin-replay-reply-{}", std::process::id())),
    );
    std::fs::create_dir_all(&profile).unwrap();
    let state = Arc::new(DaemonState::new(Store::open(&profile).unwrap()));
    state.set_profile_dir(&profile);
    for number in 0..crate::history_lock::HELD_COPIES {
        assert!(state.ingest_capture(
            "x11",
            false,
            &[(
                "text/plain".into(),
                format!("reply fixture {number}").into_bytes()
            )]
        ));
    }
    let captured = state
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
    let events = state.plugin_captures_for_test();
    let (writer, written) = Writer::channel(WRITE_QUEUE);
    let mut talk = Talk {
        writer,
        hello: true,
        window: Instant::now(),
        requests: 0,
        denials: 0,
        sent: 0,
        permissions: vec![Permission::EventsCapture],
        events: Some(events),
        pending_capture: None,
    };
    let supervisor = Supervisor {
        state: Arc::downgrade(&state),
        profile: profile.to_path_buf(),
        id: "capture-test".into(),
        limits: PluginLimits::default(),
        stop: Arc::new(AtomicBool::new(false)),
        run: Arc::new(Mutex::new(Run::starting())),
        adds: Mutex::new(Vec::new()),
    };
    state.plugin_held_captured(&captured);
    // Withhold reads long enough for a replay to fill the writer.
    for _ in 0..WRITE_QUEUE {
        supervisor.tell_captures(&mut talk);
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut request = envelope("during-replay".into(), FrameKind::Req);
    request.method = Some("status".into());
    request.params = Some(json!({}));
    assert_eq!(
        supervisor.frame(&mut talk, &line(&request).unwrap()),
        Ok(()),
        "a replay must not end the run as stopped_reading"
    );
    let mut received = Vec::new();
    let mut replied = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while received.len() < captured.len() || !replied {
        supervisor.tell_captures(&mut talk);
        if let Ok(bytes) = written.try_recv() {
            let frame: Envelope = serde_json::from_slice(&bytes.take_bytes().unwrap()).unwrap();
            if frame.id == "during-replay" {
                assert!(frame.error.is_none());
                assert!(frame.result.unwrap().get("monitoring_paused").is_some());
                replied = true;
            } else {
                received.push(
                    serde_json::from_value::<uuid::Uuid>(frame.params.unwrap()["id"].clone())
                        .unwrap(),
                );
            }
        }
        assert!(Instant::now() < deadline, "replay stalled");
        std::thread::yield_now();
    }
    assert_eq!(received, captured);
}

struct CaptureRig {
    supervisor: Supervisor,
    talk: Talk,
    written: Receiver<QueuedLine>,
    state: Arc<DaemonState>,
    profile: TestDir,
}

impl CaptureRig {
    fn new(name: &str) -> Self {
        let profile = TestDir(
            std::env::temp_dir().join(format!("cm-plugin-capture-{name}-{}", std::process::id())),
        );
        std::fs::create_dir_all(&profile).unwrap();
        let state = Arc::new(DaemonState::new(Store::open(&profile).unwrap()));
        state.set_profile_dir(&profile);
        let events = state.plugin_captures_for_test();
        let (writer, written) = Writer::channel(WRITE_QUEUE);
        let talk = Talk {
            writer,
            hello: true,
            window: Instant::now(),
            requests: 0,
            denials: 0,
            sent: 0,
            permissions: vec![Permission::ClipsRead, Permission::EventsCapture],
            events: Some(events),
            pending_capture: None,
        };
        let supervisor = Supervisor {
            state: Arc::downgrade(&state),
            profile: profile.to_path_buf(),
            id: "capture-test".into(),
            limits: PluginLimits::default(),
            stop: Arc::new(AtomicBool::new(false)),
            run: Arc::new(Mutex::new(Run::starting())),
            adds: Mutex::new(Vec::new()),
        };
        Self {
            supervisor,
            talk,
            written,
            state,
            profile,
        }
    }

    fn capture(&self, text: Vec<u8>) -> uuid::Uuid {
        assert!(self
            .state
            .ingest_capture("x11", false, &[("text/plain".into(), text)]));
        self.state
            .with_store(|store| Ok(store.list_history(1, 0, false).unwrap()[0].id))
            .unwrap()
    }
}

#[test]
fn a_missing_blob_does_not_block_later_plugin_captures() {
    let mut rig = CaptureRig::new("missing-blob");
    let damaged = rig.capture(vec![b'x'; 300 << 10]);
    let blobs = std::fs::read_dir(rig.profile.join("blobs"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(blobs.len(), 1);
    std::fs::remove_file(blobs[0].path()).unwrap();
    assert_eq!(
        views::captured(&rig.state, damaged, true).unwrap_err().code,
        "corrupt"
    );
    let healthy = rig.capture(b"later fixture".to_vec());
    rig.supervisor.tell_captures(&mut rig.talk);
    let bytes = rig
        .written
        .try_recv()
        .expect("an unreadable clip must not block later captures");
    let frame: Envelope = serde_json::from_slice(&bytes.take_bytes().unwrap()).unwrap();
    assert_eq!(frame.params.unwrap()["id"], json!(healthy));
    assert!(rig.talk.pending_capture.is_none());
    assert!(rig.written.try_recv().is_err());
}

#[test]
fn a_stalled_plugin_does_not_reread_pending_capture_text() {
    let mut rig = CaptureRig::new("read-count");
    for number in 0..WRITE_QUEUE / 2 {
        rig.capture(format!("read-count fixture {number}").into_bytes());
    }
    let pending = rig.capture(vec![b'x'; 300 << 10]);
    for _ in 0..WRITE_QUEUE {
        rig.supervisor.tell_captures(&mut rig.talk);
    }
    let reads = rig.state.plugins.capture_reads.load(Ordering::SeqCst);
    for _ in 0..100 {
        rig.supervisor.tell_captures(&mut rig.talk);
    }
    assert_eq!(
        rig.state.plugins.capture_reads.load(Ordering::SeqCst),
        reads,
        "a full writer must prevent further store reads"
    );
    assert_eq!(reads, WRITE_QUEUE / 2, "only admitted captures need a read");
    drop(rig.written.try_recv().unwrap());
    rig.supervisor.tell_captures(&mut rig.talk);
    assert_eq!(
        rig.state.plugins.capture_reads.load(Ordering::SeqCst),
        reads + 1
    );
    let mut received = Vec::new();
    while let Ok(bytes) = rig.written.try_recv() {
        let frame: Envelope = serde_json::from_slice(&bytes.take_bytes().unwrap()).unwrap();
        received.push(frame.params.unwrap()["id"].clone());
    }
    assert_eq!(received.last(), Some(&json!(pending)));
    assert!(rig.written.try_recv().is_err());
}
