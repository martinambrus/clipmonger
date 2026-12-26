//! Encryption in Settings: turning it on and off, the passphrase, the keychain,
//! unlocking, and the passphrase of a backup to restore.

use std::time::{Duration, Instant};

use clipmonger_ipc::proto::IpcError;
use serde_json::Value;

use super::lock_ui::{converting_view, refused_text};
use super::settings_ui::ConfigWindowState;
use crate::ipc_bridge::{is_transport_error, EncryptionStep as Step, UiCmd};
use crate::opener::human_bytes;
use crate::secret::{Secret, PASSPHRASE_CHARS};
use crate::strings;

/// The longest new passphrase the service takes, in bytes.
const MAX_BYTES: usize = 1024;
/// How often a locked history's countdown and progress are drawn again.
const REPAINT: Duration = Duration::from_millis(500);

/// The fields, whose typed text egui also keeps in its widget states.
const FIELDS: [&str; 5] = [
    "encryption_current",
    "encryption_new",
    "encryption_again",
    "encryption_unlock",
    "encryption_restore",
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Form {
    #[default]
    Closed,
    TurnOn,
    Change,
    TurnOff,
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // Independent facts about the screen.
pub(super) struct Panel {
    /// The last `encryption.status`.
    pub(super) status: Option<Value>,
    asked: bool,
    /// The service does not know encryption.
    unavailable: bool,
    plan: Option<Result<Value, IpcError>>,
    plan_asked: bool,
    pub(super) form: Form,
    pub(super) current: Secret,
    pub(super) new: Secret,
    pub(super) again: Secret,
    pub(super) unlock: Secret,
    pub(super) restore: Secret,
    pub(super) keychain_box: bool,
    /// The choice submitted with the pending turn-on request.
    pending_keychain: Option<bool>,
    /// Set up the keychain once encryption is on.
    want_keychain: bool,
    /// A change is on its way.
    sending: bool,
    /// The passphrase was changed.
    changed: bool,
    error: Option<String>,
    wrong: bool,
    unlock_error: Option<String>,
    unlocking: bool,
    /// No passphrase is tried before this.
    retry_at: Option<Instant>,
    /// The backup of the restore under way.
    pub(super) restore_path: String,
    /// It needs a passphrase; true once one was refused.
    pub(super) restore_ask: Option<bool>,
    wipe_widgets: bool,
}

impl Panel {
    pub(super) fn encrypted(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s["encryption"] == "on")
    }

    pub(super) fn locked(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s["locked"] == true)
    }

    fn converting(&self) -> Option<&Value> {
        self.status
            .as_ref()
            .map(|s| &s["converting"])
            .filter(|c| c.is_object())
    }

    /// `encryption.status` was answered; what has to be asked for next.
    pub(super) fn take_status(&mut self, outcome: &Result<Value, IpcError>) -> Option<UiCmd> {
        let body = match outcome {
            Ok(body) => body,
            Err(error) => {
                self.unavailable = !is_transport_error(error);
                return None;
            }
        };
        self.unavailable = false;
        let was_converting = self.converting().is_some();
        let was_encrypted = self.encrypted();
        self.status = Some(body.clone());
        self.wait(body["retry_after_ms"].as_u64().unwrap_or(0));
        let converting = self.converting().is_some();
        if (was_converting && !converting) || was_encrypted != self.encrypted() {
            self.plan = None;
            self.plan_asked = false;
        }
        if converting || !self.want_keychain {
            return None;
        }
        self.want_keychain = false;
        let last = &body["last"];
        (last["direction"] == "encrypt" && last["ok"] == true)
            .then_some(UiCmd::EncryptionKeychain(true))
    }

    /// A request of this screen was answered.
    pub(super) fn reply(&mut self, step: Step, outcome: &Result<Value, IpcError>) {
        if step == Step::Plan {
            self.plan = Some(outcome.clone());
            return;
        }
        self.sending = false;
        if step == Step::Enable {
            self.want_keychain = self.pending_keychain.take().unwrap_or(false) && outcome.is_ok();
        }
        match outcome {
            Ok(_) => {
                if step == Step::Passphrase {
                    self.changed = true;
                }
                if step != Step::Keychain {
                    self.close_form();
                }
            }
            Err(error) => {
                self.error = Some(error_text(&error.code, &error.message, &Value::Null));
            }
        }
    }

    /// `encryption.unlock` was answered.
    pub(super) fn unlocked(&mut self, outcome: &Result<Value, IpcError>) {
        self.unlocking = false;
        match outcome {
            Ok(body) if body["unlocked"] == true => {
                if let Some(status) = &mut self.status {
                    status["locked"] = false.into();
                }
            }
            Ok(body) => {
                self.wrong = body["error"] == "wrong_passphrase";
                self.wait(body["retry_after_ms"].as_u64().unwrap_or(0));
            }
            Err(error) => {
                self.unlock_error = Some(error_text(&error.code, &error.message, &Value::Null));
            }
        }
    }

    fn wait(&mut self, millis: u64) {
        self.retry_at = (millis > 0).then(|| Instant::now() + Duration::from_millis(millis));
    }

    /// The service is gone: ask it all again when it is back.
    pub(super) fn offline(&mut self) {
        self.status = None;
        self.asked = false;
        self.plan = None;
        self.plan_asked = false;
        self.sending = false;
        self.unlocking = false;
        self.want_keychain = false;
        self.pending_keychain = None;
    }

    /// Nothing typed stays.
    pub(super) fn forget_typed(&mut self) {
        self.close_form();
        self.unlock.clear();
        self.wrong = false;
        self.unlock_error = None;
        self.forget_restore();
    }

    pub(super) fn close_form(&mut self) {
        self.form = Form::Closed;
        self.current.clear();
        self.new.clear();
        self.again.clear();
        self.keychain_box = false;
        self.error = None;
        self.wipe_widgets = true;
    }

    pub(super) fn forget_restore(&mut self) {
        self.restore.clear();
        self.restore_ask = None;
        self.wipe_widgets = true;
    }

    /// The tab shown now is `tab`: nothing typed on another one stays.
    pub(super) fn left_behind(&mut self, tab: &str) {
        if tab != "encryption" && self.form != Form::Closed {
            self.close_form();
        }
        if tab != "databases" && !self.restore.is_empty() {
            self.restore.clear();
            self.wipe_widgets = true;
        }
    }

    /// egui keeps copies of typed text to undo to.
    fn wipe_widgets(&mut self, ui: &egui::Ui) {
        if std::mem::take(&mut self.wipe_widgets) {
            ui.data_mut(|data| {
                for id in FIELDS {
                    data.remove::<egui::text_edit::TextEditState>(egui::Id::unique(id));
                }
            });
        }
    }

    fn open(&mut self, form: Form) {
        self.close_form();
        self.form = form;
        self.changed = false;
        if form == Form::TurnOn {
            // The files of now, not of when the screen was opened.
            self.plan = None;
            self.plan_asked = false;
        }
    }
}

/// A password field with its label.
fn secret_field(ui: &mut egui::Ui, label: &str, id: &str, secret: &mut Secret) -> egui::Response {
    ui.label(strings::text(label));
    let field = ui.add(
        egui::TextEdit::singleline(secret.buffer())
            .id(egui::Id::unique(id))
            .password(true)
            .char_limit(PASSPHRASE_CHARS)
            .desired_width(f32::INFINITY),
    );
    if field.has_focus() {
        // An input method would see, and may learn, what is typed.
        ui.ctx().output_mut(|output| output.ime = None);
    }
    field
}

fn warn(ui: &mut egui::Ui, text: &str) {
    let color = ui.visuals().warn_fg_color;
    ui.colored_label(color, text);
}

fn red(ui: &mut egui::Ui, text: &str) {
    let color = ui.visuals().error_fg_color;
    ui.colored_label(color, text);
}

fn names(ui: &mut egui::Ui, list: &Value) {
    for name in list.as_array().into_iter().flatten() {
        if let Some(name) = name.as_str() {
            ui.label(format!("• {name}"));
        }
    }
}

fn joined(list: &Value) -> String {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A refusal of the service in words; `body` holds what goes with the code.
fn error_text(code: &str, message: &str, body: &Value) -> String {
    let bytes = |key: &str| human_bytes(body[key].as_u64().unwrap_or(0));
    let id = match code {
        "wrong_passphrase" => "lock.wrong",
        "try_later" => "encryption.err_try_later",
        "key_file" => "lock.key_file",
        "busy" => "encryption.err_busy",
        "blocked" => "encryption.err_blocked",
        "no_space" => "encryption.err_no_space",
        "mismatch" => "encryption.err_mismatch",
        "interrupted" => "encryption.err_interrupted",
        "unresolved" | "journal_unreadable" | "unavailable" => "encryption.err_restart",
        "keychain" => "encryption.err_keychain",
        _ => "encryption.err_other",
    };
    // A refusal of the plan has no files in its body when it is a reply.
    let files = joined(&body["files"]);
    strings::text(id)
        .replace("{message}", message)
        .replace("{files}", &files)
        .replace("{needed}", &bytes("needed"))
        .replace("{free}", &bytes("free"))
}

/// The unlock field, or the progress, or why the history cannot be opened, at
/// the top of Settings while the history is locked.
pub(super) fn banner(ui: &mut egui::Ui, config: &mut ConfigWindowState, send: &mut Vec<UiCmd>) {
    let folder = config.profile.display().to_string();
    let panel = &mut config.encryption;
    panel.wipe_widgets(ui);
    if !panel.locked() {
        return;
    }
    ui.ctx().request_repaint_after(REPAINT);
    let status = panel.status.clone().unwrap_or_default();
    match status["reason"].as_str() {
        Some("converting") => converting_view(ui, &status["converting"]),
        Some("encrypted") => {
            ui.strong(strings::text("lock.title"));
            unlock_question(ui, panel, send);
        }
        Some(reason) => {
            ui.strong(strings::text("lock.refused_title"));
            ui.strong(strings::text("lock.nothing_deleted"));
            ui.label(refused_text(reason));
            ui.label(strings::text("lock.folder").replace("{path}", &folder));
        }
        None => {
            ui.strong(strings::text("lock.title"));
        }
    }
    if let Some(held) = status["held"].as_u64().filter(|held| *held > 0) {
        ui.label(strings::counted("lock.held", held));
    }
    ui.separator();
}

fn unlock_question(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    let left = panel.retry_at.map_or(0, |at| {
        let left = at.saturating_duration_since(Instant::now()).as_millis();
        left.div_ceil(1000)
    });
    let field = secret_field(
        ui,
        "lock.passphrase",
        "encryption_unlock",
        &mut panel.unlock,
    );
    let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let ready = left == 0 && !panel.unlocking && !panel.unlock.is_empty();
    let clicked = ui
        .add_enabled(ready, egui::Button::new(strings::text("lock.unlock")))
        .clicked();
    if ready && (entered || clicked) {
        panel.unlocking = true;
        panel.wrong = false;
        panel.unlock_error = None;
        panel.wipe_widgets = true;
        send.push(UiCmd::EncryptionUnlock(panel.unlock.take()));
    }
    if panel.unlocking {
        ui.label(strings::text("lock.unlocking"));
    }
    if panel.wrong {
        red(ui, strings::text("lock.wrong"));
    }
    if let Some(error) = &panel.unlock_error {
        red(ui, error);
    }
    if left > 0 {
        ui.label(strings::text("lock.retry").replace("{seconds}", &left.to_string()));
    }
}

/// The Encryption tab.
pub(super) fn tab(ui: &mut egui::Ui, panel: &mut Panel, now_ms: i64, send: &mut Vec<UiCmd>) {
    if panel.unavailable {
        ui.label(strings::text("encryption.unavailable"));
        return;
    }
    let Some(status) = panel.status.clone() else {
        if !std::mem::replace(&mut panel.asked, true) {
            send.push(UiCmd::EncryptionStatus);
        }
        ui.label(strings::text("encryption.loading"));
        return;
    };
    // The banner says all there is to say.
    if status["locked"] == true {
        return;
    }
    let encrypted = status["encryption"] == "on";
    last_result(ui, &status["last"], encrypted, now_ms);
    if encrypted {
        on(ui, panel, &status, send);
    } else {
        off(ui, panel, send);
    }
    if let Some(error) = &panel.error {
        red(ui, error);
    }
}

/// How the last change of encryption ended.
fn last_result(ui: &mut egui::Ui, last: &Value, encrypted: bool, now_ms: i64) {
    let Some(ok) = last["ok"].as_bool() else {
        return;
    };
    let direction = last["direction"].as_str();
    // A restore since then may have changed it back.
    if ok && encrypted == (direction == Some("decrypt")) {
        return;
    }
    if ok {
        ui.strong(strings::text(if direction == Some("decrypt") {
            "encryption.turned_off"
        } else {
            "encryption.turned_on"
        }));
        for (key, title) in [
            ("failed", "encryption.not_removed"),
            ("kept", "encryption.kept"),
        ] {
            if last[key].as_array().is_some_and(|list| !list.is_empty()) {
                warn(ui, strings::text(title));
                names(ui, &last[key]);
            }
        }
    } else {
        red(
            ui,
            strings::text(match direction {
                Some("encrypt") => "encryption.on_failed",
                Some("decrypt") => "encryption.off_failed",
                _ => "encryption.unsettled",
            }),
        );
        let code = last["error"].as_str().unwrap_or_default();
        if code == "damaged_picture" {
            damaged(ui, last, now_ms);
        } else {
            let message = last["message"].as_str().unwrap_or_default();
            red(ui, &error_text(code, message, last));
        }
    }
    ui.separator();
}

fn damaged(ui: &mut egui::Ui, last: &Value, now_ms: i64) {
    let clips = last["clips"].as_array().map_or(&[][..], Vec::as_slice);
    let count = last["count"].as_u64().unwrap_or(clips.len() as u64);
    red(ui, &strings::counted("encryption.damaged", count));
    for clip in clips {
        let age = strings::age(clip["created_ms"].as_i64().unwrap_or(0), now_ms);
        let line = strings::text("popup.fact_copied").replace("{age}", &age);
        ui.label(format!("• {line}"));
    }
    if count > clips.len() as u64 {
        ui.label(strings::counted("encryption.damaged_more", clips.len()));
    }
}

fn off(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    ui.label(strings::text("encryption.off"));
    if panel.form != Form::TurnOn {
        if ui.button(strings::text("encryption.turn_on")).clicked() {
            panel.open(Form::TurnOn);
        }
        return;
    }
    ui.strong(strings::text("encryption.turn_on_title"));
    warn(ui, strings::text("encryption.forgotten"));
    if !std::mem::replace(&mut panel.plan_asked, true) {
        send.push(UiCmd::EncryptionPlan);
    }
    // What is listed here is exactly what is named to the service.
    let mut remove = Vec::new();
    let mut possible = false;
    match &panel.plan {
        None => {
            ui.label(strings::text("encryption.plan_loading"));
        }
        Some(Err(error)) => red(ui, &error_text(&error.code, &error.message, &Value::Null)),
        Some(Ok(plan)) => {
            let refusal = &plan["refusal"];
            if refusal.is_object() {
                let code = refusal["error"].as_str().unwrap_or_default();
                let message = refusal["message"].as_str().unwrap_or_default();
                red(ui, &error_text(code, message, refusal));
            } else {
                possible = true;
            }
            remove = plan["corrupt_copies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if !remove.is_empty() {
                warn(ui, strings::text("encryption.deletes"));
                names(ui, &plan["corrupt_copies"]);
            }
            let stays: Vec<&Value> = ["backups", "restore_stages"]
                .iter()
                .filter(|key| plan[**key].as_array().is_some_and(|l| !l.is_empty()))
                .map(|key| &plan[*key])
                .collect();
            if !stays.is_empty() {
                warn(ui, strings::text("encryption.stays"));
                for list in &stays {
                    names(ui, list);
                }
            }
        }
    }
    ui.label(strings::text("encryption.other_backups"));
    ui.label(strings::text("encryption.remains"));
    secret_field(ui, "lock.passphrase", "encryption_new", &mut panel.new);
    secret_field(
        ui,
        "encryption.passphrase_again",
        "encryption_again",
        &mut panel.again,
    );
    let matching = matching(ui, panel);
    ui.checkbox(
        &mut panel.keychain_box,
        strings::text("encryption.keychain"),
    );
    ui.horizontal(|ui| {
        let ready = possible && matching && !panel.sending;
        if ui
            .add_enabled(ready, egui::Button::new(strings::text("encryption.start")))
            .clicked()
        {
            panel.sending = true;
            panel.error = None;
            panel.wipe_widgets = true;
            let typed = panel.new.take();
            panel.again.clear();
            panel.pending_keychain = Some(panel.keychain_box);
            send.push(UiCmd::EncryptionEnable(typed, std::mem::take(&mut remove)));
        }
        if ui.button(strings::text("encryption.cancel")).clicked() {
            panel.close_form();
        }
    });
}

/// Whether the two fields hold one passphrase the service takes; says why not.
fn matching(ui: &mut egui::Ui, panel: &Panel) -> bool {
    let (new, again) = (panel.new.expose(), panel.again.expose());
    if new.len() > MAX_BYTES {
        red(ui, strings::text("encryption.too_long"));
        return false;
    }
    if !again.is_empty() && new != again {
        red(ui, strings::text("encryption.mismatch"));
    }
    !new.is_empty() && new == again
}

fn on(ui: &mut egui::Ui, panel: &mut Panel, status: &Value, send: &mut Vec<UiCmd>) {
    ui.label(strings::text("encryption.on"));
    if panel.changed {
        ui.strong(strings::text("encryption.changed"));
    }
    if ui.button(strings::text("encryption.lock_now")).clicked() {
        panel.forget_typed();
        send.push(UiCmd::EncryptionLock);
    }
    let mut keychain = status["keychain"] == true;
    if ui
        .checkbox(&mut keychain, strings::text("encryption.keychain"))
        .changed()
    {
        panel.error = None;
        send.push(UiCmd::EncryptionKeychain(keychain));
    }
    ui.label(strings::text("encryption.remains"));
    ui.separator();
    match panel.form {
        Form::Change => change_form(ui, panel, send),
        Form::TurnOff => turn_off_form(ui, panel, send),
        _ => {
            ui.horizontal_wrapped(|ui| {
                if ui.button(strings::text("encryption.change")).clicked() {
                    panel.open(Form::Change);
                }
                if ui.button(strings::text("encryption.turn_off")).clicked() {
                    panel.open(Form::TurnOff);
                }
            });
        }
    }
}

fn change_form(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    secret_field(
        ui,
        "encryption.current",
        "encryption_current",
        &mut panel.current,
    );
    secret_field(ui, "encryption.new", "encryption_new", &mut panel.new);
    secret_field(
        ui,
        "encryption.new_again",
        "encryption_again",
        &mut panel.again,
    );
    ui.label(strings::text("encryption.old_backups"));
    let matching = matching(ui, panel);
    ui.horizontal(|ui| {
        let ready = matching && !panel.current.is_empty() && !panel.sending;
        if ui
            .add_enabled(
                ready,
                egui::Button::new(strings::text("encryption.apply_change")),
            )
            .clicked()
        {
            panel.sending = true;
            panel.error = None;
            panel.wipe_widgets = true;
            let (old, new) = (panel.current.take(), panel.new.take());
            panel.again.clear();
            send.push(UiCmd::EncryptionPassphrase(old, new));
        }
        if ui.button(strings::text("encryption.cancel")).clicked() {
            panel.close_form();
        }
    });
}

fn turn_off_form(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    warn(ui, strings::text("encryption.turn_off_warning"));
    secret_field(
        ui,
        "lock.passphrase",
        "encryption_current",
        &mut panel.current,
    );
    ui.horizontal(|ui| {
        let ready = !panel.current.is_empty() && !panel.sending;
        if ui
            .add_enabled(ready, egui::Button::new(strings::text("encryption.stop")))
            .clicked()
        {
            panel.sending = true;
            panel.error = None;
            panel.wipe_widgets = true;
            send.push(UiCmd::EncryptionDisable(panel.current.take()));
        }
        if ui.button(strings::text("encryption.cancel")).clicked() {
            panel.close_form();
        }
    });
}

/// Ask for the passphrase of an encrypted backup; it, once the user says so.
pub(super) fn restore_prompt(ui: &mut egui::Ui, panel: &mut Panel) -> Option<Secret> {
    let refused = panel.restore_ask?;
    ui.label(strings::text("encryption.restore_ask"));
    ui.label(panel.restore_path.as_str());
    if refused {
        red(ui, strings::text("lock.wrong"));
    }
    let field = secret_field(
        ui,
        "lock.passphrase",
        "encryption_restore",
        &mut panel.restore,
    );
    let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let mut typed = None;
    ui.horizontal(|ui| {
        let ready = !panel.restore.is_empty();
        let clicked = ui
            .add_enabled(
                ready,
                egui::Button::new(strings::text("encryption.restore")),
            )
            .clicked();
        if ready && (entered || clicked) {
            typed = Some(panel.restore.take());
            panel.forget_restore();
        }
        if ui.button(strings::text("encryption.cancel")).clicked() {
            panel.forget_restore();
        }
    });
    typed
}
