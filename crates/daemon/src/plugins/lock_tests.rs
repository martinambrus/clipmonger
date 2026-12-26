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
        let supervisor = Supervisor {
            state: Arc::downgrade(&state),
            profile: profile.to_path_buf(),
            id: "lock-test".into(),
            limits: PluginLimits::default(),
            stop: Arc::new(AtomicBool::new(false)),
            run: Arc::new(Mutex::new(Run::starting())),
            adds: Mutex::new(Vec::new()),
        };
        let (writer, _) = mpsc::sync_channel(WRITE_QUEUE);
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
        assert!(self.request("history.list", json!({})).is_ok());
        assert!(self
            .request("history.get", json!({"id": self.clip}))
            .is_ok());
        assert!(self
            .request("history.add", json!({"text": "added by the gate"}))
            .is_ok());
    }

    fn assert_refused(&mut self) {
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
}
