//! The locked history in the popup: the passphrase question, the progress of a
//! conversion, why a history cannot be opened, and dropping every clip the UI
//! holds when it locks.

use std::time::{Duration, Instant};

use clipmonger_core::store_files::{ENCRYPTED_DB, KEY_FILE, PLAIN_DB};
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;

use super::PopupApp;
use crate::ipc_bridge::{EncryptionStep, UiCmd, UiEvent};
use crate::secret::{Secret, PASSPHRASE_CHARS};
use crate::shell::Event;
use crate::strings;

/// How often the open popup asks about a locked history: the number of waiting
/// copies and the retry countdown move.
const POLL: Duration = Duration::from_secs(1);
/// A conversion raises no event for its progress.
const CONVERTING_POLL: Duration = Duration::from_millis(500);

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // Independent facts about the lock.
pub(super) struct LockState {
    locked: bool,
    encrypted: bool,
    /// Why, as `encryption.status` says; `None` until it has answered.
    reason: Option<String>,
    converting: Option<Value>,
    /// Copies waiting for the unlock.
    held: u64,
    /// No passphrase is tried before this.
    retry_at: Option<Instant>,
    passphrase: Secret,
    wrong: bool,
    error: Option<String>,
    /// An unlock is on its way.
    unlocking: bool,
    asked_at: Option<Instant>,
    /// What the last `status` reply said.
    reported: Option<bool>,
    /// egui keeps typed text in its widget states: drop them at the next pass.
    wipe_widgets: bool,
    /// The passphrase field keeps copies of what was typed to undo to: drop
    /// them at the next pass.
    wipe_field: bool,
}

/// The id of the passphrase field.
fn passphrase_field() -> egui::Id {
    egui::Id::unique("lock_passphrase")
}

impl LockState {
    /// Nothing typed stays once the popup is closed.
    pub(super) fn forget_typed(&mut self) {
        self.passphrase.clear();
        self.wrong = false;
        self.error = None;
        self.wipe_field = true;
    }

    pub(super) fn locked(&self) -> bool {
        self.locked
    }

    /// Whether "Lock now" has something to do.
    pub(super) fn lockable(&self) -> bool {
        self.encrypted && !self.locked
    }

    fn wait(&mut self, millis: u64) {
        self.retry_at = (millis > 0).then(|| Instant::now() + Duration::from_millis(millis));
    }

    /// Seconds until a passphrase is taken again.
    fn pause_left(&self) -> u64 {
        self.retry_at.map_or(0, |at| {
            let left = at.saturating_duration_since(Instant::now()).as_millis();
            u64::try_from(left.div_ceil(1000)).unwrap_or(u64::MAX)
        })
    }
}

impl PopupApp {
    fn ask_encryption(&mut self) {
        self.lock.asked_at = Some(Instant::now());
        self.send(UiCmd::EncryptionStatus);
    }

    /// The lock's share of an event of the daemon, before the popup's own.
    /// True when nothing else may see it.
    pub(super) fn lock_bridge(&mut self, event: &UiEvent) -> bool {
        match event {
            UiEvent::Status(body) => {
                if let Some(held) = body.get("held").and_then(Value::as_u64) {
                    self.lock.held = held;
                }
                if let Some(locked) = body.get("locked").and_then(Value::as_bool) {
                    if locked {
                        self.enter_lock();
                    }
                    if self.lock.reported.replace(locked) != Some(locked) {
                        self.ask_encryption();
                    }
                }
                false
            }
            UiEvent::Offline(_) => {
                if let Ok(mut config) = self.config.lock() {
                    config.encryption.offline();
                }
                self.lock.reported = None;
                self.lock.unlocking = false;
                false
            }
            UiEvent::Encryption(outcome) => {
                let next = self
                    .config
                    .lock()
                    .ok()
                    .and_then(|mut config| config.encryption.take_status(outcome));
                if let Some(cmd) = next {
                    self.send(cmd);
                }
                // A service without encryption does not know the method.
                if let Ok(body) = outcome {
                    self.apply_encryption(body);
                }
                true
            }
            UiEvent::Unlocked(outcome) => {
                if let Ok(mut config) = self.config.lock() {
                    config.encryption.unlocked(outcome);
                }
                self.unlock_answered(outcome);
                if outcome.is_ok() {
                    self.ask_encryption();
                }
                true
            }
            UiEvent::Locked => {
                self.enter_lock();
                self.ask_encryption();
                true
            }
            UiEvent::EncryptionReply(step, outcome) => {
                if let Ok(mut config) = self.config.lock() {
                    config.encryption.reply(*step, outcome);
                }
                if *step != EncryptionStep::Plan {
                    self.ask_encryption();
                }
                true
            }
            UiEvent::RestorePassphrase { wrong } => {
                if let Ok(mut config) = self.config.lock() {
                    config.encryption.restore_ask = Some(*wrong);
                }
                // The form that the restore put aside comes back.
                self.send(UiCmd::ConfigGetAfterRestore);
                true
            }
            UiEvent::EncryptionChanged => {
                self.ask_encryption();
                true
            }
            UiEvent::CompactHistory(request, outcome) => {
                let refused = outcome.as_ref().is_err_and(|error| error.code == "locked");
                if !refused && !self.lock.locked {
                    return false;
                }
                // Also a refused request is no longer out.
                let _ = self.compact.result(request.clone(), outcome.clone());
                if refused && !self.lock.locked {
                    self.enter_lock();
                    self.ask_encryption();
                }
                true
            }
            UiEvent::CompactCurrent(tag, _) if self.lock.locked => {
                if self.current_pending == Some(*tag) {
                    self.current_pending = None;
                }
                true
            }
            // Asked before the lock, or an answer without its names.
            UiEvent::History(_)
            | UiEvent::HistoryClip(_)
            | UiEvent::Permanents(_)
            | UiEvent::PermGroups(_) => self.lock.locked,
            _ => false,
        }
    }

    fn apply_encryption(&mut self, body: &Value) {
        let Some(locked) = body.get("locked").and_then(Value::as_bool) else {
            return;
        };
        self.lock.encrypted = body["encryption"] == "on";
        if let Some(held) = body.get("held").and_then(Value::as_u64) {
            self.lock.held = held;
        }
        let wait = body
            .get("retry_after_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        self.lock.wait(wait);
        if locked {
            self.enter_lock();
            self.lock.reason = body["reason"].as_str().map(str::to_owned);
            self.lock.converting = Some(body["converting"].clone()).filter(Value::is_object);
        } else {
            self.leave_lock();
        }
    }

    fn unlock_answered(&mut self, outcome: &Result<Value, IpcError>) {
        self.lock.unlocking = false;
        match outcome {
            Ok(body) if body["unlocked"] == true => self.leave_lock(),
            Ok(body) => {
                self.lock.wrong = body["error"] == "wrong_passphrase";
                let wait = body
                    .get("retry_after_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                self.lock.wait(wait);
            }
            Err(error) => {
                if crate::ipc_bridge::is_transport_error(error) {
                    self.feed(Event::Bridge(UiEvent::Offline(error.message.clone())));
                    return;
                }
                let id = match error.code.as_str() {
                    "busy" => "lock.busy",
                    "key_file" => "lock.key_file",
                    _ => "lock.failed",
                };
                self.lock.error = Some(strings::text(id).replace("{message}", &error.message));
                self.ask_encryption();
            }
        }
    }

    fn enter_lock(&mut self) {
        if self.lock.locked {
            return;
        }
        self.lock.locked = true;
        self.lock.reason = None;
        self.lock.converting = None;
        self.lock.forget_typed();
        self.drop_clip_data();
        if let Ok(mut config) = self.config.lock() {
            config.encryption.forget_typed();
        }
    }

    fn leave_lock(&mut self) {
        if !self.lock.locked {
            return;
        }
        self.lock.locked = false;
        self.lock.reported = Some(false);
        self.lock.reason = None;
        self.lock.converting = None;
        self.lock.held = 0;
        self.lock.forget_typed();
        if self.shell.desired().popup_open {
            self.reset_compact(false);
            self.refresh_current();
            self.focus_search = true;
        }
        self.send(UiCmd::ListPermanents);
        self.send(UiCmd::PermGroups);
    }

    /// Drop every piece of clip data the UI holds.
    fn drop_clip_data(&mut self) {
        if let Some(thumbs) = &mut self.thumbnails {
            thumbs.reset();
        }
        self.bar.model.forget_all();
        self.bar.reset_thumbs();
        self.vm.forget_clips();
        self.sets.forget();
        if let Some(cancel) = self.compact.reset(String::new(), false, true) {
            self.send(cancel);
        }
        self.invalidate_current();
        self.kept = None;
        self.pending_click = None;
        self.pending_reveal = None;
        self.last_reveal = None;
        self.last_query.clear();
        self.popup_fit = None;
        self.cycle = super::HotkeyCycle::Off;
        self.marks.clear();
        self.make_permanent = None;
        self.edit = None;
        self.qr.clear();
        self.menu.close();
        self.menu_size = None;
        self.submenu_size = egui::Vec2::ZERO;
        self.refuse_program();
        self.macros = super::macro_ui::MacroState::default();
        self.tray_permanents = crate::tray_logic::PermanentsMenu {
            plugins: std::mem::take(&mut self.tray_permanents.plugins),
            ..crate::tray_logic::PermanentsMenu::default()
        };
        if let Ok(mut config) = self.config.lock() {
            config.perm_vm = crate::permanents::PermanentsVm::new();
            config.perm_source = None;
            config.perm_editor = crate::macro_editor::EditorState::default();
            config.perm_confirm_delete = None;
            config.perm_group_new.clear();
            config.clear_history_confirm = false;
            config.db_info = None;
            config.last_health = None;
            config.transfer = crate::transfer_panel::Panel::default();
        }
        self.lock.wipe_widgets = true;
    }

    /// The lock's work of one pass of the popup's logic.
    pub(super) fn lock_tick(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.lock.wipe_widgets) {
            ctx.memory_mut(|memory| memory.data.clear());
        }
        if std::mem::take(&mut self.lock.wipe_field) {
            ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(passphrase_field()));
        }
        if self.lock_deadline().is_some_and(|at| Instant::now() >= at) {
            self.ask_encryption();
        }
    }

    /// When the open popup or Settings asks about the locked history next.
    pub(super) fn lock_deadline(&self) -> Option<Instant> {
        let want = self.shell.desired();
        let shown = want.popup_open || want.settings_open;
        if !self.lock.locked || !shown || self.shell.offline() {
            return None;
        }
        let every = if self.lock.converting.is_some() {
            CONVERTING_POLL
        } else {
            POLL
        };
        Some(
            self.lock
                .asked_at
                .map_or_else(Instant::now, |at| at + every),
        )
    }

    /// The popup of a locked history. Escape closes it.
    pub(super) fn render_locked(&mut self, ui: &mut egui::Ui) {
        // Before the field, which would take it to give up the focus.
        let escape = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let reason = self.lock.reason.clone();
        let mut submit = false;
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match reason.as_deref() {
                Some("converting") => self.render_converting(ui),
                Some("encrypted") => {
                    ui.heading(strings::text("lock.title"));
                    submit = self.render_question(ui);
                    self.render_held(ui);
                }
                Some(other) => {
                    self.render_refused(ui, other);
                    self.render_held(ui);
                }
                None => {
                    ui.heading(strings::text("lock.title"));
                }
            });
        });
        if escape {
            self.lock.forget_typed();
            self.feed(Event::Dismiss);
        } else if submit {
            self.lock.unlocking = true;
            self.lock.wrong = false;
            self.lock.error = None;
            let typed = self.lock.passphrase.take();
            self.send(UiCmd::EncryptionUnlock(typed));
        }
    }

    /// The passphrase field and its button; true when what is typed is to be
    /// tried.
    fn render_question(&mut self, ui: &mut egui::Ui) -> bool {
        let id = passphrase_field();
        let left = self.lock.pause_left();
        ui.label(strings::text("lock.passphrase"));
        let field = ui.add(
            egui::TextEdit::singleline(self.lock.passphrase.buffer())
                .id(id)
                .password(true)
                .char_limit(PASSPHRASE_CHARS)
                .desired_width(f32::INFINITY),
        );
        // An input method would see, and may learn, what is typed.
        ui.ctx().output_mut(|output| output.ime = None);
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui.memory(|memory| memory.focused().is_none()) {
            field.request_focus();
        }
        let ready = left == 0 && !self.lock.unlocking && !self.lock.passphrase.is_empty();
        let clicked = ui
            .add_enabled(ready, egui::Button::new(strings::text("lock.unlock")))
            .clicked();
        let submit = ready && (entered || clicked);
        if submit {
            // It keeps copies of the text to undo to.
            ui.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
        }
        if self.lock.unlocking {
            ui.label(strings::text("lock.unlocking"));
        }
        let red = ui.visuals().error_fg_color;
        if self.lock.wrong {
            ui.colored_label(red, strings::text("lock.wrong"));
        }
        if let Some(error) = &self.lock.error {
            ui.colored_label(red, error);
        }
        if left > 0 {
            ui.label(strings::text("lock.retry").replace("{seconds}", &left.to_string()));
        }
        submit
    }

    fn render_held(&self, ui: &mut egui::Ui) {
        if self.lock.held > 0 {
            ui.add_space(8.0);
            ui.label(strings::counted("lock.held", self.lock.held));
        }
    }

    fn render_converting(&self, ui: &mut egui::Ui) {
        converting_view(ui, &self.lock.converting.clone().unwrap_or_default());
        self.render_held(ui);
    }

    /// What is wrong, that nothing was deleted, and how to go on.
    fn render_refused(&self, ui: &mut egui::Ui, reason: &str) {
        ui.heading(strings::text("lock.refused_title"));
        ui.strong(strings::text("lock.nothing_deleted"));
        ui.label(refused_text(reason));
        if let Ok(config) = self.config.lock() {
            let folder = config.profile.display().to_string();
            ui.add_space(8.0);
            ui.label(strings::text("lock.folder").replace("{path}", &folder));
        }
    }
}

/// How far turning encryption on or off is.
pub(super) fn converting_view(ui: &mut egui::Ui, converting: &Value) {
    ui.heading(strings::text(if converting["direction"] == "decrypt" {
        "lock.decrypting"
    } else {
        "lock.encrypting"
    }));
    ui.label(strings::text(match converting["phase"].as_str() {
        Some("copying") => "lock.phase_copying",
        Some("verifying") => "lock.phase_verifying",
        Some("cleaning_up") => "lock.phase_cleaning_up",
        _ => "lock.phase_starting",
    }));
    let done = converting["done"].as_u64().unwrap_or(0);
    let total = converting["total"].as_u64().unwrap_or(0);
    if total > 0 {
        #[allow(clippy::cast_precision_loss)]
        let part = done as f32 / total as f32;
        ui.add(egui::ProgressBar::new(part));
        ui.label(
            strings::text("lock.progress")
                .replace("{done}", &done.to_string())
                .replace("{total}", &total.to_string()),
        );
    }
}

/// Why a history cannot be opened and how to go on.
pub(super) fn refused_text(reason: &str) -> String {
    let id = match reason {
        "history_file_missing" => "lock.history_file_missing",
        "key_file_missing" => "lock.key_file_missing",
        "key_and_history_missing" => "lock.key_and_history_missing",
        "two_histories" => "lock.two_histories",
        "unfinished_conversion" => "lock.unfinished_conversion",
        _ => "lock.unavailable",
    };
    strings::text(id)
        .replace("{plain}", PLAIN_DB)
        .replace("{encrypted}", ENCRYPTED_DB)
        .replace("{key}", KEY_FILE)
}
