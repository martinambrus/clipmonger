//! The locked history, drawn headless.
use std::io::Write;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

use serde_json::{json, Value};

use super::trace::Trace;
use super::{AppParts, PopupApp, UiEvent, WindowKind, STATUS_PERIOD};
use crate::ipc_bridge::UiCmd;
use crate::runner::App;
use crate::tray_logic::TrayAction;

const PASSPHRASE: &str = "correct horse 7";

struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    sent: mpsc::Receiver<UiCmd>,
    trace: Arc<Mutex<Vec<u8>>>,
}

impl Rig {
    fn new() -> Self {
        let (cmds, sent) = mpsc::channel();
        let (_, events) = mpsc::channel();
        let trace = Arc::new(Mutex::new(Vec::new()));
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("lock-rig"),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: true,
            status_period: STATUS_PERIOD,
            trace: Some(Trace::new(Box::new(Sink(Arc::clone(&trace))))),
            allow_foreground: Box::new(|| {}),
        });
        Self {
            app,
            ctx: egui::Context::default(),
            sent,
            trace,
        }
    }

    fn locked(body: &Value) -> Self {
        let mut rig = Self::new();
        rig.app
            .on_bridge(UiEvent::Status(json!({"locked": true, "held": 0})));
        rig.status(body);
        rig.frame(Vec::new());
        // The list asked for at start is refused, as the service does.
        for cmd in rig.sent() {
            if let UiCmd::CompactHistory(request) = cmd {
                let error = clipmonger_ipc::proto::IpcError::new("locked", "locked".into());
                rig.app
                    .on_bridge(UiEvent::CompactHistory(request, Err(error)));
            }
        }
        rig.sent();
        rig
    }

    fn status(&mut self, body: &Value) {
        let mut reply = json!({
            "encryption": "on", "locked": true, "reason": "encrypted", "held": 0,
            "retry_after_ms": 0, "converting": null,
        });
        for (key, value) in body.as_object().unwrap() {
            reply[key] = value.clone();
        }
        self.app.on_bridge(UiEvent::Encryption(Ok(reply)));
    }

    /// One pass of the popup; the texts drawn and what the window system is
    /// asked for.
    fn output(&mut self, events: Vec<egui::Event>) -> (Vec<(String, egui::Pos2)>, bool) {
        fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Text(text) => out.push((
                    text.galley.job.text.clone(),
                    text.pos + text.galley.size() / 2.0,
                )),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(input, |ui| app.ui(ui, WindowKind::Popup));
        output.textures_delta.clear();
        let mut texts = Vec::new();
        output
            .shapes
            .iter()
            .for_each(|s| walk(&s.shape, &mut texts));
        (texts, output.platform_output.ime.is_some())
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
        self.output(events).0
    }

    fn text(&mut self) -> String {
        self.frame(Vec::new());
        let texts = self.frame(Vec::new());
        texts
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(&mut self, key: egui::Key) {
        self.frame(vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
    }

    fn type_and_enter(&mut self, text: &str) {
        self.frame(Vec::new());
        self.frame(vec![egui::Event::Text(text.into())]);
        self.key(egui::Key::Enter);
    }

    fn sent(&self) -> Vec<UiCmd> {
        self.sent.try_iter().collect()
    }

    fn unlocks(&self) -> Vec<UiCmd> {
        self.sent()
            .into_iter()
            .filter(|cmd| matches!(cmd, UiCmd::EncryptionUnlock(_)))
            .collect()
    }
}

fn row(n: u128, preview: &str) -> crate::popup::CompactRow {
    crate::popup::CompactRow {
        match_tier: 0,
        id: uuid::Uuid::from_u128(n),
        pinned: false,
        preview: preview.into(),
        preview_truncated: false,
        kind: clipmonger_core::store::CompactKind::Text,
        thumbnail_hash: None,
        title: None,
        last_used_ms: 0,
        facts: clipmonger_core::store::ClipFacts::default(),
        group: None,
    }
}

#[test]
fn a_locked_history_asks_for_the_passphrase_and_never_says_offline() {
    let mut rig = Rig::locked(&json!({"held": 2}));
    let text = rig.text();
    assert!(text.contains("History is locked"), "{text}");
    assert!(text.contains("Unlock"), "{text}");
    assert!(text.contains("2 copies are waiting"), "{text}");
    assert!(!text.contains("Connection lost"), "{text}");
    assert!(!rig.output(Vec::new()).1, "an input method is left on");

    rig.status(&json!({"held": 1}));
    assert!(rig.text().contains("1 copy is waiting"));

    rig.key(egui::Key::Escape);
    assert!(!rig.app.shell().desired().popup_open);
}

#[test]
fn a_wrong_passphrase_says_so_and_counts_down() {
    let mut rig = Rig::locked(&json!({}));
    rig.type_and_enter(PASSPHRASE);
    let sent = rig.unlocks();
    let [UiCmd::EncryptionUnlock(typed)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(typed.expose(), PASSPHRASE);
    assert!(rig.text().contains("Unlocking"));

    rig.app.on_bridge(UiEvent::Unlocked(Ok(json!({
        "unlocked": false, "error": "wrong_passphrase", "message": "x", "retry_after_ms": 4000,
    }))));
    let text = rig.text();
    assert!(text.contains("Wrong passphrase."), "{text}");
    assert!(text.contains("Try again in 4 s."), "{text}");
    assert!(!text.contains('•'), "what was typed is still there: {text}");
    // Nothing is sent while the pause lasts.
    rig.type_and_enter(PASSPHRASE);
    assert_eq!(rig.unlocks(), []);
}

#[test]
fn the_passphrase_is_in_no_debug_or_trace_output() {
    let mut rig = Rig::locked(&json!({}));
    rig.type_and_enter(PASSPHRASE);
    let sent = rig.unlocks();
    let printed = format!("{sent:?}");
    assert!(
        printed.contains("EncryptionUnlock(Secret(..))"),
        "{printed}"
    );
    assert!(!printed.contains("horse"), "{printed}");
    rig.app
        .on_bridge(UiEvent::Unlocked(Ok(json!({"unlocked": true}))));
    rig.app.feed(crate::shell::Event::Dismiss);
    let trace = String::from_utf8(rig.trace.lock().unwrap().clone()).unwrap();
    assert!(trace.contains("hide"), "{trace}");
    assert!(!trace.contains("horse"), "{trace}");
}

#[test]
fn a_dismissed_passphrase_leaves_no_copy_to_undo_to() {
    let field = egui::Id::unique("lock_passphrase");
    let mut rig = Rig::locked(&json!({}));
    // The wipe that locking asks for is done before anything is typed.
    rig.app.logic(&rig.ctx, WindowKind::Popup);
    rig.frame(Vec::new());
    rig.frame(vec![egui::Event::Text(PASSPHRASE.into())]);
    assert!(rig.text().contains('•'), "the passphrase was typed");
    rig.app.logic(&rig.ctx, WindowKind::Popup);
    assert!(egui::text_edit::TextEditState::load(&rig.ctx, field).is_some());
    rig.app.feed(crate::shell::Event::Dismiss);
    // The runner's pass of logic, as after every frame.
    rig.app.logic(&rig.ctx, WindowKind::Popup);
    // The field keeps copies of the text to undo to.
    assert!(
        egui::text_edit::TextEditState::load(&rig.ctx, field).is_none(),
        "the dismissed passphrase is still in the field's undo history"
    );
    rig.app.feed(crate::shell::Event::TrayToggle);
    let text = rig.text();
    assert!(!text.contains('•'), "{text}");
    assert_eq!(rig.unlocks(), []);
}

#[test]
fn unlocking_shows_the_list_again() {
    let mut rig = Rig::locked(&json!({}));
    rig.type_and_enter(PASSPHRASE);
    rig.app
        .on_bridge(UiEvent::Unlocked(Ok(json!({"unlocked": true}))));
    assert!(!rig.text().contains("History is locked"));
    let sent = rig.sent();
    assert!(sent.contains(&UiCmd::ListPermanents), "{sent:?}");
    assert!(
        sent.iter()
            .any(|cmd| matches!(cmd, UiCmd::CompactHistory(_))),
        "{sent:?}"
    );
}

#[test]
fn a_conversion_shows_progress_instead_of_the_question() {
    let mut rig = Rig::locked(&json!({
        "reason": "converting",
        "converting": {"direction": "encrypt", "phase": "copying", "done": 3, "total": 8},
    }));
    let text = rig.text();
    assert!(text.contains("Turning encryption on"), "{text}");
    assert!(text.contains("3 of 8"), "{text}");
    assert!(!text.contains("Passphrase"), "{text}");
    assert!(rig.app.lock_deadline().is_some(), "progress is not polled");
}

#[test]
fn a_refused_history_says_why_that_nothing_was_deleted_and_how_to_go_on() {
    for (reason, parts) in [
        (
            "history_file_missing",
            vec!["clipstore.enc.sqlite3", "Put it back"],
        ),
        ("key_file_missing", vec!["clipstore.key", "Put it back"]),
        (
            "key_and_history_missing",
            vec!["clipstore.key", "Put both back"],
        ),
        (
            "two_histories",
            vec![
                "clipstore.sqlite3 together with the blobs folder",
                "move clipstore.enc.sqlite3 and clipstore.key",
            ],
        ),
        (
            "unfinished_conversion",
            vec!["clipstore.sqlite3", "put it back"],
        ),
        ("unavailable", vec!["Restart Clipmonger"]),
    ] {
        let mut rig = Rig::locked(&json!({"reason": reason}));
        let text = rig.text();
        assert!(
            text.contains("History cannot be opened"),
            "{reason}: {text}"
        );
        assert!(text.contains("Nothing was deleted."), "{reason}: {text}");
        assert!(!text.contains("Passphrase"), "{reason}: {text}");
        assert!(!text.contains("Connection lost"), "{reason}: {text}");
        for part in parts {
            assert!(text.contains(part), "{reason}: {part}: {text}");
        }
    }
}

#[test]
fn locking_drops_every_clip_the_ui_holds() {
    let mut rig = Rig::new();
    rig.app.on_bridge(UiEvent::Status(json!({"locked": false})));
    rig.app.on_bridge(UiEvent::Encryption(Ok(
        json!({"encryption": "on", "locked": false, "converting": null}),
    )));
    assert!(rig.app.lock.lockable());
    let permanents = json!({"permanents": [{
        "id": uuid::Uuid::from_u128(9), "group": "g", "name": "private name",
        "kind": "Paste", "body": "private body",
        "rev": {"wall_ms": 1, "dev": "d"},
    }]});
    rig.app.on_bridge(UiEvent::PermGroups(
        json!({"groups": [{"name": "g", "system": false, "count": 1}]}),
    ));
    rig.app.on_bridge(UiEvent::Permanents(permanents.clone()));
    rig.app.vm.set_compact_rows(vec![row(1, "private clip")]);
    rig.app.sets.extend(vec![row(1, "private clip")], false);
    rig.app.vm.query = "private".into();
    assert_eq!(rig.app.config.lock().unwrap().perm_vm.permanents.len(), 1);
    assert_eq!(rig.app.tray_permanents.groups.len(), 1);

    rig.app.on_tray(&TrayAction::LockNow);
    assert!(rig.sent().contains(&UiCmd::EncryptionLock));
    rig.app.on_bridge(UiEvent::Locked);

    let held = |app: &PopupApp| {
        assert_eq!(app.vm.query, "");
        assert!(app.vm.compact_rows().is_none_or(<[_]>::is_empty));
        assert_eq!((app.vm.clips().len(), app.vm.current()), (0, None));
        assert_eq!(app.sets.rows().len(), 0);
        assert_eq!(app.tray_permanents.groups.len(), 0);
        assert_eq!(app.config.lock().unwrap().perm_vm.permanents.len(), 0);
        assert!(!app.lock.lockable());
    };
    held(&rig.app);
    // Answers that were on their way bring nothing back.
    rig.app.on_bridge(UiEvent::Permanents(permanents));
    rig.app.on_bridge(UiEvent::History(json!({"clips": []})));
    held(&rig.app);
    rig.app.lock_tick(&rig.ctx);
    let text = rig.text();
    assert!(!text.contains("private"), "{text}");
}

#[test]
fn locking_closes_the_clip_menu_before_the_history_is_loaded_again() {
    let mut rig = Rig::new();
    rig.app.sets_layout = false;
    rig.app.vm.set_compact_rows(vec![row(1, "private clip")]);
    rig.app.open_menu_by_key(&rig.ctx);
    assert!(rig.app.menu.is_open());
    rig.app.menu_size = Some(egui::vec2(350.0, 700.0));
    rig.app.submenu_size = egui::vec2(150.0, 400.0);

    rig.app.on_bridge(UiEvent::Locked);

    assert!(!rig.app.menu.is_open());
    assert_eq!(rig.app.menu_size, None);
    assert_eq!(rig.app.submenu_size, egui::Vec2::ZERO);
    rig.status(&json!({"locked": false}));
    assert!(!rig.app.menu.is_open());
}

#[test]
fn locking_keeps_the_plugins_tray_entries_usable() {
    let mut rig = Rig::new();
    let entries = vec![crate::plugin_menu::Entry {
        plugin: "wc".into(),
        item: "status".into(),
        label: "Word count: Status".into(),
    }];
    rig.app.tray_permanents.plugins = entries.clone();

    rig.app.on_bridge(UiEvent::Locked);

    assert_eq!(rig.app.tray_permanents.plugins, entries);
    rig.app.on_tray(&TrayAction::PluginInvoke {
        plugin: "wc".into(),
        item: "status".into(),
    });
    assert!(rig
        .sent()
        .contains(&UiCmd::Plugin(crate::plugin_panel::Request::Invoke {
            plugin: "wc".into(),
            item: "status".into(),
            clip: None,
            target: None,
        })));
}

#[test]
fn a_locked_refusal_from_a_request_is_not_an_error_line() {
    let mut rig = Rig::new();
    let (cmds, events) = crate::ipc_bridge::Bridge::spawn(Box::new(Refusing));
    cmds.send(UiCmd::PermGroups).unwrap();
    let event = events
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(event, UiEvent::Locked);
    rig.app.on_bridge(event);
    assert!(rig.app.lock.locked());
    assert_eq!(rig.app.shell().error(), None);
}

struct Refusing;

impl crate::ipc_bridge::Transport for Refusing {
    fn call(
        &mut self,
        _method: &str,
        _params: &Value,
    ) -> Result<Value, clipmonger_ipc::proto::IpcError> {
        Err(clipmonger_ipc::proto::IpcError::new(
            "locked",
            "the history is locked".into(),
        ))
    }
}
