//! Macros in the running UI: the question before a program starts, the macro
//! that runs, what a macro asks the windows to do, and the popup's ways to
//! start one.

use std::time::{Duration, Instant};

use clipmonger_core::model::PermanentKind;
use clipmonger_ipc::proto::methods::ShowPopupEvent;
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;
use uuid::Uuid;

use super::{now_ms, HotkeyCycle, PopupApp};
use crate::ipc_bridge::{UiCmd, UiEvent};
use crate::macro_text::{name_prefix, placed, reason, visible, visible_lines, visible_name};
use crate::permanents::needs_clip;
use crate::plugin_panel;
use crate::shell::Event;
use crate::strings;

/// Run takes no click or key for this long, so that input meant for what was
/// there before starts nothing.
const ARM_DELAY: Duration = Duration::from_millis(500);

/// The daemon's question about one program.
#[derive(Debug)]
struct Question {
    id: String,
    name: String,
    command: String,
    /// The message of a script's `alert`, which is asked about instead of a
    /// program.
    alert: Option<String>,
    /// What the program gets and does, as catalog ids.
    effects: Vec<&'static str>,
    /// The website the copied text is sent to.
    site: Option<String>,
    /// When the form was first painted, or the window got the focus.
    shown_at: Option<Instant>,
    /// When the end of the command was first on screen.
    end_seen: Option<Instant>,
    had_focus: bool,
    /// The form was painted once. A hidden window draws nothing, so the focus
    /// of an earlier form can still be on a button in the same place.
    painted: bool,
    /// The popup was hidden before the question.
    opened: bool,
}

#[derive(Debug, Default)]
pub(super) struct MacroState {
    question: Option<Question>,
    /// Name of the macro that runs.
    pub(super) running: Option<String>,
    /// The popup asked for a macro that has not started yet.
    pub(super) picked: bool,
    /// The macro that runs was picked in the popup.
    from_popup: bool,
}

impl MacroState {
    pub(super) fn asking(&self) -> bool {
        self.question.is_some()
    }

    /// The popup has the keyboard focus.
    pub(super) fn focused(&mut self) {
        if let Some(question) = &mut self.question {
            if !question.had_focus {
                question.had_focus = true;
                question.shown_at = Some(Instant::now());
            }
        }
    }
}

impl PopupApp {
    /// Show the popup as a request does, or bring the open one forward.
    fn show_for_macro(&mut self) {
        self.feed(Event::Bridge(UiEvent::ShowPopup(ShowPopupEvent {
            source: "request".to_string(),
            ..ShowPopupEvent::default()
        })));
    }

    /// The `macro.confirm` push.
    pub(super) fn ask_about_program(&mut self, params: &Value) {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        let flag = |key: &str| params.get(key).and_then(Value::as_bool) == Some(true);
        if text("id").is_empty() {
            return;
        }
        let alert = params
            .get("alert")
            .and_then(Value::as_str)
            .map(visible_lines);
        let declared = flag("declared");
        let mut effects = Vec::new();
        if flag("shell") {
            effects.push("macro.confirm_shell");
        }
        if declared {
            effects.push("macro.confirm_script_input");
        } else if flag("input") {
            effects.push("macro.confirm_input");
        }
        let site = Some(visible(text("site"))).filter(|site| !site.is_empty());
        match text("output") {
            "paste" => effects.push("macro.confirm_paste"),
            "clipboard" => effects.push("macro.confirm_clipboard"),
            "script" => effects.push("macro.confirm_script_output"),
            // A web address is opened: nothing of it stays.
            _ if site.is_some() => {}
            _ => effects.push("macro.confirm_stays"),
        }
        let was_open = self.shell.desired().popup_open;
        let opened = self
            .macros
            .question
            .take()
            .map_or(!was_open, |question| question.opened);
        self.show_for_macro();
        self.pending_click = None;
        self.cycle = HotkeyCycle::Off;
        self.macros.question = Some(Question {
            id: text("id").to_string(),
            name: visible_name(text("name")),
            command: visible(text("command")),
            alert,
            effects,
            site,
            shown_at: None,
            end_seen: None,
            had_focus: false,
            painted: false,
            opened,
        });
    }

    /// A macro that types needs the window gone, also one open before.
    fn run_program(&mut self) {
        if let Some(question) = self.macros.question.take() {
            self.feed(Event::Dismiss);
            self.send(UiCmd::MacroAnswer(question.id, true));
        }
    }

    /// Take the form away and leave the window as it was before it.
    fn close_question(&mut self) -> Option<String> {
        let question = self.macros.question.take()?;
        if question.opened {
            self.feed(Event::Dismiss);
        } else {
            self.focus_search = true;
        }
        Some(question.id)
    }

    /// Say no to an open question; nothing without one.
    pub(super) fn refuse_program(&mut self) {
        if let Some(id) = self.close_question() {
            self.send(UiCmd::MacroAnswer(id, false));
        }
    }

    /// The form in place of the popup's contents. Escape cancels wherever
    /// the focus is; Enter presses the focused button, which is Cancel until
    /// the user moves it.
    pub(super) fn render_confirm(&mut self, ui: &mut egui::Ui) {
        if self
            .macros
            .question
            .as_ref()
            .is_some_and(|question| question.alert.is_some())
        {
            return self.render_alert(ui);
        }
        let enter = take_enter(ui);
        let escape = ui.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        repeat: false,
                        ..
                    }
                )
            })
        });
        let Some(question) = &mut self.macros.question else {
            return;
        };
        let first = !std::mem::replace(&mut question.painted, true);
        let shown_at = *question.shown_at.get_or_insert_with(Instant::now);
        ui.strong(strings::text("macro.confirm_title"));
        let name = strings::text("macro.confirm_name").replace("{name}", &question.name);
        ui.add(egui::Label::new(name).truncate());
        if command_view(ui, question) {
            question.end_seen.get_or_insert_with(Instant::now);
        }
        // Time to read it all, from when all of it could be read.
        let left = question
            .end_seen
            .map(|seen| ARM_DELAY.saturating_sub(shown_at.max(seen).elapsed()));
        let (mut cancel, mut run) = (escape, false);
        ui.horizontal_wrapped(|ui| {
            let button = ui.button(strings::text("macro.confirm_cancel"));
            if first || ui.memory(|memory| memory.focused().is_none()) {
                button.request_focus();
            }
            focus_ring(ui, &button);
            cancel |= button.clicked();
            let button = ui.add_enabled(
                left.is_some_and(|left| left.is_zero()),
                egui::Button::new(strings::text("macro.confirm_run")),
            );
            focus_ring(ui, &button);
            // A disabled button cannot have the focus.
            let on_run = button.has_focus();
            run = button.clicked() || (enter && on_run);
            cancel |= enter && !on_run;
        });
        if let Some(left) = left.filter(|left| !left.is_zero()) {
            ui.ctx().request_repaint_after(left);
        }
        if cancel {
            // The same Escape must not go on to close a popup that stays.
            self.qr.hold_escape();
            self.refuse_program();
        } else if run {
            self.run_program();
        }
    }

    /// A script's message in place of the popup's contents. OK has the focus;
    /// it takes a key or a click only once the message was up for a moment.
    fn render_alert(&mut self, ui: &mut egui::Ui) {
        let enter = take_enter(ui);
        let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
        let Some(question) = &mut self.macros.question else {
            return;
        };
        let first = !std::mem::replace(&mut question.painted, true);
        let waited = question.shown_at.get_or_insert_with(Instant::now).elapsed();
        let left = ARM_DELAY.saturating_sub(waited);
        ui.strong(strings::text("macro.alert_title"));
        let name = strings::text("macro.confirm_name").replace("{name}", &question.name);
        ui.add(egui::Label::new(name).truncate());
        let message = question.alert.as_deref().unwrap_or_default();
        scrolled(ui, ("macro_alert", &question.id), |ui| {
            ui.add(egui::Label::new(message).wrap().selectable(false));
        });
        let (mut stop, mut ok) = (escape, false);
        ui.horizontal_wrapped(|ui| {
            let button = ui.button(strings::text("macro.alert_stop"));
            focus_ring(ui, &button);
            let on_stop = button.has_focus();
            stop |= button.clicked() || (enter && on_stop);
            let button = ui.button(strings::text("macro.alert_ok"));
            if first || ui.memory(|memory| memory.focused().is_none()) {
                button.request_focus();
            }
            focus_ring(ui, &button);
            ok = left.is_zero() && (button.clicked() || (enter && !on_stop));
        });
        if !left.is_zero() {
            ui.ctx().request_repaint_after(left);
        }
        if stop {
            self.qr.hold_escape();
            self.refuse_program();
        } else if ok {
            self.run_program();
        }
    }

    /// The `macro.state` push.
    pub(super) fn macro_state(&mut self, params: &Value) {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        let (name, code) = (text("name"), text("code"));
        match text("state") {
            "running" => {
                self.macros.running = Some(name.to_string());
                self.macros.from_popup = std::mem::take(&mut self.macros.picked);
            }
            state => {
                self.macros.running = None;
                // The macro is over, so there is nothing to answer.
                self.close_question();
                if state == "failed" {
                    self.macros.picked = false;
                    let number = |key: &str| params.get(key).and_then(Value::as_u64);
                    let notice = placed(&notice(name, code), number("line"), number("column"));
                    self.feed(Event::Bridge(UiEvent::PasteFailed(notice)));
                } else if state == "stopped" && self.shell.desired().popup_open {
                    let notice = notice(name, code);
                    self.feed(Event::Bridge(UiEvent::Error(notice)));
                }
            }
        }
    }

    /// A refused `permanent.exec`: a macro's reason comes from the catalog.
    pub(super) fn exec_failed(&mut self, id: Uuid, mut error: IpcError) {
        error.message = visible(&error.message);
        let name = self.config.lock().ok().and_then(|config| {
            config
                .perm_vm
                .permanents
                .iter()
                .find(|clip| clip.id == id && clip.kind == PermanentKind::Macro)
                .map(|clip| clip.name.clone())
        });
        match name {
            Some(name) => {
                self.macros.picked = false;
                let notice = notice(&name, &error.code);
                self.feed(Event::Bridge(UiEvent::PasteFailed(notice)));
            }
            None => self.feed(Event::Bridge(UiEvent::ExecFailed(id, error))),
        }
    }

    /// The `ui.open` push.
    pub(super) fn open_for_macro(&mut self, params: &Value) {
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        match text("window") {
            Some("settings") => {
                let tab = if text("tab") == Some("permanent") {
                    "PermanentClips"
                } else {
                    "History"
                };
                self.open_settings(Some(tab));
                self.settings_raise = true;
            }
            Some("editor") => {
                if let Some(clip) = text("clip").and_then(|id| Uuid::parse_str(id).ok()) {
                    self.show_for_macro();
                    self.open_editor(clip);
                }
            }
            Some("popup") => {
                // A macro that a hotkey started had no popup to keep open.
                if params.get("stay_open").and_then(Value::as_bool) == Some(true)
                    && !std::mem::take(&mut self.macros.from_popup)
                {
                    return;
                }
                self.show_for_macro();
                if let Some(search) = text("search") {
                    self.vm.query = search.to_string();
                    self.reconcile_query();
                }
            }
            _ => {}
        }
    }

    /// Whether the macro `id` works on a clicked history clip.
    fn needs_clip(&self, id: Uuid) -> Option<bool> {
        let config = self.config.lock().ok()?;
        let clip = config
            .perm_vm
            .permanents
            .iter()
            .find(|clip| clip.id == id && clip.kind == PermanentKind::Macro)?;
        Some(needs_clip(clip, &config.perm_vm.omitted_need_clip))
    }

    /// A permanent picked in one of the popup's lists.
    pub(super) fn pick_permanent(&mut self, id: Uuid) {
        match self.needs_clip(id) {
            // Only a history clip's menu has a clip to give it.
            Some(true) => {
                let why = reason("needs_clip").to_string();
                self.feed(Event::Bridge(UiEvent::Error(why)));
            }
            is_macro => {
                self.macros.picked = is_macro.is_some();
                self.feed(Event::PickPermanent {
                    id,
                    picked_ms: now_ms(),
                });
            }
        }
    }

    pub(super) fn pick_macro(&mut self, id: Uuid, clip: Uuid) {
        self.macros.picked = true;
        self.feed(Event::PickMacro {
            id,
            clip,
            picked_ms: now_ms(),
        });
    }

    /// The "Run macro" submenu of the history clip `clip`: the macros that
    /// work on a clicked clip. Returns the macro and clip picked.
    pub(super) fn macro_menu(&mut self, ui: &mut egui::Ui, clip: Uuid) -> Option<(Uuid, Uuid)> {
        let macros: Vec<(Uuid, String)> = {
            let config = self.config.lock().ok()?;
            let shown = config.perm_vm.group_names();
            config
                .perm_vm
                .permanents
                .iter()
                .filter(|entry| {
                    shown.contains(&entry.group)
                        && needs_clip(entry, &config.perm_vm.omitted_need_clip)
                })
                .map(|entry| (entry.id, entry.name.clone()))
                .collect()
        };
        if macros.is_empty() {
            return None;
        }
        let mut picked = None;
        let mut shown = false;
        self.menu.turn_submenu(ui);
        let menu = ui.menu_button(strings::text("popup.run_macro"), |ui| {
            shown = true;
            self.menu.begin_submenu();
            let ((), size) = super::menu_ui::scrolled(ui, |ui| {
                for (id, name) in &macros {
                    let shown = visible_name(name);
                    let mut label = name_prefix(&shown, plugin_panel::LABEL_CHARS).to_string();
                    if label.len() < shown.len() {
                        label.push('…');
                    }
                    let button = ui.add(egui::Button::new(label).truncate());
                    if self.menu.entry(&id.to_string(), &button) {
                        picked = Some((*id, clip));
                        ui.close();
                    }
                }
            });
            self.menu.end_submenu();
            self.submenu_size = size;
        });
        self.menu
            .submenu_button("popup.run_macro", &menu.response, shown);
        picked
    }

    /// The hint of a search result that is a permanent clip.
    pub(super) fn macro_row_hint(&self, id: Uuid, key: Option<String>) -> Option<String> {
        let is_macro = self.needs_clip(id).is_some();
        strings::macro_hint(is_macro, key)
    }
}

/// Whether Enter was pressed now; a key held since before does not count.
/// Taken from the input, so that egui presses no button with it.
fn take_enter(ui: &egui::Ui) -> bool {
    ui.input_mut(|input| {
        let fresh = input.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    repeat: false,
                    ..
                }
            )
        });
        input.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
        fresh
    })
}

/// What the program does, then its command; whether the end of the command is
/// on screen.
fn command_view(ui: &mut egui::Ui, question: &Question) -> bool {
    scrolled(ui, ("macro_command", &question.id), |ui| {
        for effect in &question.effects {
            ui.label(strings::text(effect));
        }
        if let Some(site) = &question.site {
            ui.label(strings::text("macro.confirm_sends").replace("{host}", site));
        }
        ui.add(
            egui::Label::new(egui::RichText::new(&question.command).monospace())
                .wrap()
                .selectable(false),
        );
    })
}

/// `contents`, scrolled by the page and arrow keys too, so that the buttons
/// below stay inside a small popup; whether its end is on screen.
fn scrolled(
    ui: &mut egui::Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    let buttons = ui.spacing().interact_size.y + 3.0 * ui.spacing().item_spacing.y;
    let view = egui::ScrollArea::vertical()
        // A new question starts at its top.
        .id_salt(salt)
        .max_height((ui.available_height() - buttons).max(40.0))
        .show(ui, |ui| {
            let line = ui.text_style_height(&egui::TextStyle::Monospace);
            let page = (ui.clip_rect().height() - line).max(line);
            let by: f32 = ui.input(|input| {
                input
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::Key {
                            key, pressed: true, ..
                        } => match key {
                            egui::Key::ArrowUp => Some(line),
                            egui::Key::ArrowDown => Some(-line),
                            egui::Key::PageUp => Some(page),
                            egui::Key::PageDown => Some(-page),
                            _ => None,
                        },
                        _ => None,
                    })
                    .sum()
            });
            if by != 0.0 {
                ui.scroll_with_delta_animation(
                    egui::vec2(0.0, by),
                    egui::style::ScrollAnimation::none(),
                );
            }
            contents(ui);
        });
    // Less than a point is rounding.
    view.state.clamped_offset().y + view.inner_rect.height() >= view.content_size.y - 1.0
}

/// egui's own focus style is too faint to tell which button a key would press.
fn focus_ring(ui: &egui::Ui, button: &egui::Response) {
    if button.has_focus() {
        ui.painter().rect_stroke(
            button.rect.expand(2.0),
            4.0,
            egui::Stroke::new(1.5, ui.visuals().strong_text_color()),
            egui::StrokeKind::Outside,
        );
    }
}

fn notice(name: &str, code: &str) -> String {
    strings::text("macro.notice")
        .replace("{name}", &visible_name(name))
        .replace("{reason}", reason(code))
}
