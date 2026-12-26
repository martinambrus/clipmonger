//! Encryption in Settings, drawn headless.
use std::path::PathBuf;
use std::sync::mpsc;

use serde_json::{json, Value};

use super::{AppParts, PopupApp, UiEvent, WindowKind, STATUS_PERIOD};
use crate::ipc_bridge::{Bridge, EncryptionStep, Transport, UiCmd};
use crate::runner::App;
use crate::secret::Secret;

const PASSPHRASE: &str = "correct horse 7";

fn secret(text: &str) -> Secret {
    let mut secret = Secret::new();
    secret.buffer().push_str(text);
    secret
}

struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    sent: mpsc::Receiver<UiCmd>,
}

impl Rig {
    fn new(tab: &str) -> Self {
        let (cmds, sent) = mpsc::channel();
        let (_, events) = mpsc::channel();
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("encryption-rig"),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: false,
            status_period: STATUS_PERIOD,
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        app.config.lock().unwrap().tab = tab.into();
        Self {
            app,
            ctx: egui::Context::default(),
            sent,
        }
    }

    fn status(&mut self, body: &Value) {
        let mut reply = json!({
            "encryption": "off", "locked": false, "reason": null, "held": 0,
            "retry_after_ms": 0, "keychain": false, "converting": null, "last": null,
        });
        for (key, value) in body.as_object().unwrap() {
            reply[key] = value.clone();
        }
        self.app.on_bridge(UiEvent::Encryption(Ok(reply)));
    }

    fn reply(&mut self, step: EncryptionStep, body: Value) {
        self.app.on_bridge(UiEvent::EncryptionReply(step, Ok(body)));
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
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
                egui::vec2(900.0, 2400.0),
            )),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut output = self
            .ctx
            .run_ui(input, |ui| app.ui(ui, WindowKind::Settings));
        output.textures_delta.clear();
        let mut texts = Vec::new();
        output
            .shapes
            .iter()
            .for_each(|s| walk(&s.shape, &mut texts));
        texts
    }

    fn text(&mut self) -> String {
        self.frame(Vec::new());
        self.frame(Vec::new())
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn click(&mut self, label: &str) {
        self.frame(Vec::new());
        let texts = self.frame(Vec::new());
        let at = texts
            .iter()
            .find(|(text, _)| text == label)
            .unwrap_or_else(|| panic!("no {label:?} in {texts:?}"))
            .1;
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(at)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]);
    }

    fn sent(&self) -> Vec<UiCmd> {
        self.sent.try_iter().collect()
    }

    fn panel<T>(&self, f: impl FnOnce(&mut super::encryption_ui::Panel) -> T) -> T {
        f(&mut self.app.config.lock().unwrap().encryption)
    }

    fn type_twice(&self, text: &str) {
        self.panel(|panel| {
            panel.new = secret(text);
            panel.again = secret(text);
        });
    }

    /// The turn-on dialog with a plan answered.
    fn turn_on_dialog(plan: Value) -> Self {
        let mut rig = Self::new("encryption");
        rig.status(&json!({}));
        rig.click("Turn on encryption…");
        rig.frame(Vec::new());
        assert!(rig.sent().contains(&UiCmd::EncryptionPlan));
        rig.reply(EncryptionStep::Plan, plan);
        rig
    }
}

fn plan() -> Value {
    json!({
        "corrupt_copies": ["clipstore.corrupt-1", "clipstore.corrupt-2"],
        "backups": ["backup.zip"], "restore_stages": ["restore-stage-9"],
        "refusal": null,
    })
}

#[test]
fn turning_on_lists_what_goes_and_what_stays_and_sends_the_listed_names() {
    let mut rig = Rig::turn_on_dialog(plan());
    let text = rig.text();
    for part in [
        "history is lost",
        "will be deleted:",
        "• clipstore.corrupt-1",
        "• clipstore.corrupt-2",
        "stay readable without the passphrase",
        "• backup.zip",
        "• restore-stage-9",
        "Older copies of files may remain",
        "Unlock automatically with the system keychain",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }

    rig.panel(|panel| {
        panel.new = secret(PASSPHRASE);
        panel.again = secret("another");
    });
    assert!(rig.text().contains("The two passphrases differ."));
    rig.click("Turn on");
    assert_eq!(rig.sent(), []);

    rig.type_twice(PASSPHRASE);
    let text = rig.text();
    assert!(!text.contains("horse"), "shown in clear: {text}");
    rig.click("Turn on");
    let sent = rig.sent();
    assert_eq!(
        sent,
        [UiCmd::EncryptionEnable(
            secret(PASSPHRASE),
            vec!["clipstore.corrupt-1".into(), "clipstore.corrupt-2".into()],
        )]
    );
    assert!(!format!("{sent:?}").contains("horse"));
}

#[test]
fn a_full_disk_stops_turning_on_before_it_starts() {
    let mut rig = Rig::turn_on_dialog(json!({
        "corrupt_copies": [], "backups": [], "restore_stages": [],
        "refusal": {"error": "no_space", "message": "x", "needed": 2048, "free": 1024},
    }));
    rig.type_twice(PASSPHRASE);
    let text = rig.text();
    assert!(
        text.contains("Not enough free disk space: 2.0 KB needed, 1.0 KB free."),
        "{text}"
    );
    assert!(!text.contains("will be deleted:"), "{text}");
    rig.click("Turn on");
    assert_eq!(rig.sent(), []);
}

#[test]
fn progress_is_shown_and_the_keychain_is_set_up_after_success() {
    let mut rig = Rig::turn_on_dialog(plan());
    rig.type_twice(PASSPHRASE);
    rig.click("Unlock automatically with the system keychain");
    rig.click("Turn on");
    rig.sent();
    rig.reply(EncryptionStep::Enable, json!({"started": true}));
    rig.status(&json!({
        "locked": true, "reason": "converting",
        "converting": {"direction": "encrypt", "phase": "copying", "done": 3, "total": 8},
    }));
    let text = rig.text();
    for part in ["Turning encryption on", "Copying clips…", "3 of 8"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("Passphrase"), "{text}");
    assert!(!rig
        .sent()
        .iter()
        .any(|cmd| matches!(cmd, UiCmd::EncryptionKeychain(_))));

    rig.status(&json!({
        "encryption": "on",
        "last": {"direction": "encrypt", "ok": true,
                 "failed": ["blobs/x"], "kept": ["clipstore.corrupt-3"]},
    }));
    assert!(rig.sent().contains(&UiCmd::EncryptionKeychain(true)));
    let text = rig.text();
    for part in [
        "Encryption was turned on.",
        "Encryption is on.",
        "• blobs/x",
        "• clipstore.corrupt-3",
        "Lock now",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    rig.reply(EncryptionStep::Keychain, json!({"keychain": true}));
    rig.status(&json!({"encryption": "on", "keychain": true,
        "last": {"direction": "encrypt", "ok": true, "failed": [], "kept": []}}));
    assert!(!rig.sent().contains(&UiCmd::EncryptionKeychain(true)));
}

#[test]
fn keychain_choice_survives_leaving_settings_before_enable_reply() {
    for close_window in [false, true] {
        let mut rig = Rig::turn_on_dialog(plan());
        rig.type_twice(PASSPHRASE);
        rig.click("Unlock automatically with the system keychain");
        rig.click("Turn on");
        rig.sent();
        if close_window {
            let mut input = egui::RawInput::default();
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .events
                .push(egui::ViewportEvent::Close);
            let app = &mut rig.app;
            let _ = rig
                .ctx
                .run_logic(&input, |ctx| app.logic(ctx, WindowKind::Settings));
        } else {
            rig.app.config.lock().unwrap().tab = "History".into();
            rig.frame(Vec::new());
        }
        rig.panel(|panel| {
            assert!(panel.form == super::encryption_ui::Form::Closed);
            assert!(!panel.keychain_box);
        });
        rig.reply(EncryptionStep::Enable, json!({"started": true}));
        rig.status(&json!({"locked": true, "reason": "converting",
            "converting": {"direction": "encrypt", "phase": "copying"}}));
        assert!(!rig.sent().contains(&UiCmd::EncryptionKeychain(true)));
        rig.status(&json!({"encryption": "on",
            "last": {"direction": "encrypt", "ok": true}}));
        assert!(
            rig.sent().contains(&UiCmd::EncryptionKeychain(true)),
            "close_window={close_window}"
        );
        rig.status(&json!({"encryption": "on",
            "last": {"direction": "encrypt", "ok": true}}));
        assert!(!rig.sent().contains(&UiCmd::EncryptionKeychain(true)));
    }
}

#[test]
fn enabling_uses_the_keychain_choice_at_submission() {
    for opt_in in [false, true] {
        let mut rig = Rig::turn_on_dialog(plan());
        rig.type_twice(PASSPHRASE);
        rig.panel(|panel| panel.keychain_box = opt_in);
        rig.click("Turn on");
        rig.sent();
        rig.panel(|panel| panel.keychain_box = !opt_in);
        rig.reply(EncryptionStep::Enable, json!({"started": true}));
        rig.status(&json!({"encryption": "on",
            "last": {"direction": "encrypt", "ok": true}}));
        assert_eq!(
            rig.sent().contains(&UiCmd::EncryptionKeychain(true)),
            opt_in
        );
    }
}

#[test]
fn a_failed_enable_discards_the_pending_keychain_choice() {
    let mut rig = Rig::turn_on_dialog(plan());
    rig.type_twice(PASSPHRASE);
    rig.click("Unlock automatically with the system keychain");
    rig.click("Turn on");
    rig.sent();
    rig.app.on_bridge(UiEvent::EncryptionReply(
        EncryptionStep::Enable,
        Err(clipmonger_ipc::proto::IpcError::new("busy", "x".into())),
    ));
    rig.status(&json!({"encryption": "on",
        "last": {"direction": "encrypt", "ok": true}}));
    assert!(!rig.sent().contains(&UiCmd::EncryptionKeychain(true)));
}

#[test]
fn a_second_turn_on_after_failure_uses_its_own_keychain_choice() {
    for first_choice in [false, true] {
        let mut rig = Rig::turn_on_dialog(plan());
        rig.type_twice(PASSPHRASE);
        rig.panel(|panel| panel.keychain_box = first_choice);
        rig.click("Turn on");
        assert!(matches!(
            rig.sent().as_slice(),
            [UiCmd::EncryptionEnable(_, _)]
        ));
        rig.app.on_bridge(UiEvent::EncryptionReply(
            EncryptionStep::Enable,
            Err(clipmonger_ipc::proto::IpcError::new("busy", "x".into())),
        ));
        assert!(!rig.sent().contains(&UiCmd::EncryptionKeychain(true)));

        let second_choice = !first_choice;
        rig.type_twice(PASSPHRASE);
        rig.panel(|panel| panel.keychain_box = second_choice);
        rig.click("Turn on");
        assert!(matches!(
            rig.sent().as_slice(),
            [UiCmd::EncryptionEnable(_, _)]
        ));
        rig.panel(|panel| panel.keychain_box = first_choice);
        rig.reply(EncryptionStep::Enable, json!({"started": true}));
        rig.status(&json!({"encryption": "on",
            "last": {"direction": "encrypt", "ok": true}}));
        assert_eq!(
            rig.sent().contains(&UiCmd::EncryptionKeychain(true)),
            second_choice,
            "first_choice={first_choice}"
        );
        rig.status(&json!({"encryption": "on",
            "last": {"direction": "encrypt", "ok": true}}));
        assert!(!rig.sent().contains(&UiCmd::EncryptionKeychain(true)));
    }
}

#[test]
fn a_success_that_no_longer_holds_is_not_shown() {
    let mut rig = Rig::new("encryption");
    rig.status(&json!({"encryption": "on",
        "last": {"direction": "decrypt", "ok": true, "failed": [], "kept": []}}));
    let text = rig.text();
    assert!(text.contains("Encryption is on."), "{text}");
    assert!(!text.contains("was turned off"), "{text}");
}

#[test]
fn damaged_pictures_are_counted_and_dated() {
    let mut rig = Rig::new("encryption");
    let now = super::now_ms();
    let day = 86_400_000;
    rig.status(&json!({"last": {
        "direction": "encrypt", "ok": false, "error": "damaged_picture", "message": "x",
        "count": 12,
        "clips": [{"id": "a", "created_ms": now - 3 * day}, {"id": "b", "created_ms": now - 5 * day}],
    }}));
    let text = rig.text();
    for part in [
        "Turning encryption on failed. Nothing was deleted.",
        "12 clips have a damaged picture file",
        "Delete them, or restore their files",
        "• Copied 3 days ago",
        "• Copied 5 days ago",
        "Only the first 2 are listed.",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[test]
fn failures_are_said_in_words() {
    let mut rig = Rig::new("encryption");
    for (last, part) in [
        (
            json!({"direction": "encrypt", "ok": false, "error": "blocked",
                   "message": "x", "files": ["a.new", "b.new"]}),
            "These files are in the way: a.new, b.new",
        ),
        (
            json!({"direction": "decrypt", "ok": false, "error": "interrupted", "message": "x"}),
            "Turning encryption off failed.",
        ),
        (
            json!({"ok": false, "error": "journal_unreadable", "message": "x"}),
            "Restart Clipmonger.",
        ),
    ] {
        rig.status(&json!({"last": last}));
        let text = rig.text();
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[test]
fn the_passphrase_is_changed_and_encryption_turned_off() {
    let mut rig = Rig::new("encryption");
    rig.status(&json!({"encryption": "on"}));
    rig.click("Change passphrase…");
    assert!(rig.text().contains("still open with the old passphrase"));
    rig.panel(|panel| panel.current = secret("old one"));
    rig.type_twice(PASSPHRASE);
    rig.sent();
    rig.click("Change passphrase");
    assert_eq!(
        rig.sent(),
        [UiCmd::EncryptionPassphrase(
            secret("old one"),
            secret(PASSPHRASE)
        )]
    );
    rig.reply(EncryptionStep::Passphrase, json!({"changed": true}));
    assert!(rig.text().contains("The passphrase was changed."));

    rig.click("Turn off encryption…");
    assert!(rig.text().contains("becomes readable by anyone"));
    rig.panel(|panel| panel.current = secret("wrong"));
    rig.click("Turn off");
    assert!(rig
        .sent()
        .contains(&UiCmd::EncryptionDisable(secret("wrong"))));
    let refused = clipmonger_ipc::proto::IpcError::new("wrong_passphrase", "x".into());
    rig.app.on_bridge(UiEvent::EncryptionReply(
        EncryptionStep::Disable,
        Err(refused),
    ));
    let text = rig.text();
    assert!(text.contains("Wrong passphrase."), "{text}");
    assert!(text.contains("becomes readable"), "{text}");

    rig.click("Lock now");
    assert!(rig.sent().contains(&UiCmd::EncryptionLock));
}

#[test]
fn a_locked_history_has_the_unlock_field_in_settings() {
    let mut rig = Rig::new("History");
    rig.status(&json!({"encryption": "on", "locked": true, "reason": "encrypted", "held": 1}));
    let text = rig.text();
    for part in ["History is locked", "Passphrase", "1 copy is waiting"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    rig.panel(|panel| panel.unlock = secret(PASSPHRASE));
    rig.click("Unlock");
    assert!(rig
        .sent()
        .contains(&UiCmd::EncryptionUnlock(secret(PASSPHRASE))));
    rig.app.on_bridge(UiEvent::Unlocked(Ok(json!({
        "unlocked": false, "error": "wrong_passphrase", "retry_after_ms": 4000,
    }))));
    let text = rig.text();
    assert!(text.contains("Wrong passphrase."), "{text}");
    assert!(text.contains("Try again in 4 s."), "{text}");
}

#[test]
fn an_encrypted_history_is_noted_at_backup_and_export() {
    let mut rig = Rig::new("databases");
    rig.status(&json!({}));
    let text = rig.text();
    assert!(!text.contains("the export file is not"), "{text}");
    assert!(!text.contains("are encrypted"), "{text}");
    rig.status(&json!({"encryption": "on"}));
    let text = rig.text();
    assert!(text.contains("but the export file is not"), "{text}");
    assert!(
        text.contains("Backups of this history are encrypted."),
        "{text}"
    );
    rig.app.feed(crate::shell::Event::SettingsOpen);
    rig.app
        .on_bridge(UiEvent::BackupDone("/p/backup.zip".into()));
    assert!(rig.text().contains("Encrypted backup saved: /p/backup.zip"));
}

#[test]
fn an_encrypted_backup_asks_for_its_passphrase() {
    let mut rig = Rig::new("databases");
    rig.status(&json!({}));
    rig.panel(|panel| panel.restore_path = "/p/old.zip".into());
    rig.app
        .on_bridge(UiEvent::RestorePassphrase { wrong: false });
    assert!(rig.sent().contains(&UiCmd::ConfigGetAfterRestore));
    let text = rig.text();
    assert!(text.contains("This backup is encrypted."), "{text}");
    assert!(!text.contains("Wrong passphrase."), "{text}");

    rig.app
        .on_bridge(UiEvent::RestorePassphrase { wrong: true });
    assert!(rig.text().contains("Wrong passphrase."));
    rig.sent();
    rig.panel(|panel| panel.restore = secret(PASSPHRASE));
    // The second "Restore" is the prompt's button.
    rig.click("Restore");
    assert!(rig.sent().contains(&UiCmd::BackupRestoreEncrypted(
        "/p/old.zip".into(),
        secret(PASSPHRASE)
    )));
    assert!(!rig.text().contains("This backup is encrypted."));
}

struct Refusing(&'static str);

impl Transport for Refusing {
    fn call(
        &mut self,
        _method: &str,
        _params: &Value,
    ) -> Result<Value, clipmonger_ipc::proto::IpcError> {
        Err(clipmonger_ipc::proto::IpcError::new(self.0, "no".into()))
    }
}

#[test]
fn a_restore_refused_for_its_passphrase_is_a_question_not_an_error() {
    for (code, wrong) in [("passphrase_required", false), ("wrong_passphrase", true)] {
        let (cmds, events) = Bridge::spawn(Box::new(Refusing(code)));
        cmds.send(UiCmd::BackupRestore("a.zip".into())).unwrap();
        let event = events
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(event, UiEvent::RestorePassphrase { wrong });
    }
}
