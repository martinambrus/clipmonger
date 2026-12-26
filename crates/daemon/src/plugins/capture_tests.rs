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
    let (writer, written) = mpsc::sync_channel(1);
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
        let frame: Envelope = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(frame.method.as_deref(), Some("clip.captured"));
        assert_eq!(frame.params.unwrap()["id"], json!(expected));
    }
}
