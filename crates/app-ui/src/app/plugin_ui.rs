//! The "Plugins" tab of Settings, the question before a plugin is enabled, and
//! the plugins' menu entries.

use clipmonger_core::i18n;
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;
use uuid::Uuid;

use super::{ConfigWindowState, PopupApp};
use crate::ipc_bridge::{UiCmd, UiEvent};
use crate::plugin_menu::{self, Pick};
use crate::plugin_panel::{permission_text, Action, Panel, Plugin, Request};
use crate::shell::Event;
use crate::strings;

/// What a menu needs besides its entries: its frame and the gap to the edges.
const MENU_MARGIN: f32 = 24.0;

/// The language the plugins' own texts are asked for in.
fn locale(config: &ConfigWindowState) -> Option<String> {
    let set = config
        .doc
        .as_ref()
        .and_then(|doc| doc.get("ui.locale"))
        .and_then(Value::as_str);
    match set {
        Some(tag) if tag != i18n::SYSTEM => Some(tag.to_string()),
        _ => i18n::system_locales().into_iter().next(),
    }
}

/// Ask for the list; also what a click on the tab does.
pub(super) fn refresh(config: &mut ConfigWindowState) -> Option<UiCmd> {
    let locale = locale(config);
    config.plugins.refresh(locale).map(UiCmd::Plugin)
}

impl PopupApp {
    pub(super) fn refresh_plugins(&mut self) {
        let cmd = self
            .config
            .lock()
            .ok()
            .and_then(|mut config| refresh(&mut config));
        if let Some(cmd) = cmd {
            self.send(cmd);
        }
    }

    /// The configuration was read: a new language needs the names again.
    pub(super) fn relocalise_plugins(&mut self) {
        let stale = self.config.lock().is_ok_and(|config| {
            config.plugins.enabled.is_some() && config.plugins.locale != locale(&config)
        });
        if stale {
            self.refresh_plugins();
        }
    }

    pub(super) fn on_plugin(&mut self, request: &Request, outcome: Result<Value, IpcError>) {
        if let Request::Invoke { plugin, .. } = request {
            if let Err(error) = outcome {
                self.refused_entry(plugin, &error);
            }
            return;
        }
        let next = self
            .config
            .lock()
            .ok()
            .and_then(|mut config| config.plugins.reply(request, outcome));
        if let Some(next) = next {
            self.send(UiCmd::Plugin(next));
        }
        if let Ok(config) = self.config.lock() {
            self.tray_permanents.plugins = plugin_menu::entries(&config.plugins, "tray");
        }
    }

    /// The popup is gone by now: open it with the reason, as for a macro.
    fn refused_entry(&mut self, plugin: &str, error: &IpcError) {
        let message = self
            .config
            .lock()
            .ok()
            .map(|config| plugin_menu::failure(&config.plugins, plugin, error));
        if let Some(message) = message {
            self.feed(Event::Bridge(UiEvent::PasteFailed(message)));
        }
    }

    /// The plugin entries that end the menu of the history clip `clip`;
    /// nothing when there is none.
    pub(super) fn plugin_menu(&self, ui: &mut egui::Ui, clip: Uuid) -> Option<Pick> {
        let entries = plugin_menu::entries(&self.config.lock().ok()?.plugins, "clip");
        if entries.is_empty() {
            return None;
        }
        ui.separator();
        let mut picked = None;
        for entry in entries {
            if ui.add(egui::Button::new(entry.label).truncate()).clicked() {
                picked = Some(Pick {
                    plugin: entry.plugin,
                    item: entry.item,
                    clip,
                });
                ui.close();
            }
        }
        // The popup is only as tall as its clips, and a menu cannot leave the
        // window: ask for the room.
        self.menu_height
            .set(Some(ui.min_rect().height() + MENU_MARGIN));
        picked
    }

    pub(super) fn pick_plugin(&mut self, pick: Pick) {
        let Pick { plugin, item, clip } = pick;
        self.feed(Event::PickPlugin { plugin, item, clip });
    }

    /// A tray entry has no clip and no window to speak of.
    pub(super) fn choose_in_tray(&mut self, plugin: &str, item: &str) {
        self.send(UiCmd::Plugin(Request::Invoke {
            plugin: plugin.to_string(),
            item: item.to_string(),
            clip: None,
            target: None,
        }));
    }

    pub(super) fn on_plugin_question(&mut self, params: &Value) {
        if let Ok(mut config) = self.config.lock() {
            config.plugins.pushed(params);
        }
    }
}

fn wrapped(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    ui.add(egui::Label::new(text).wrap())
}

fn error(ui: &mut egui::Ui, text: &str) {
    let color = ui.visuals().error_fg_color;
    wrapped(ui, egui::RichText::new(text).color(color));
}

/// The switch for all plugins; nothing before the service has listed them.
pub(super) fn switch(ui: &mut egui::Ui, panel: &Panel, send: &mut Vec<UiCmd>) {
    let Some(mut on) = panel.enabled else {
        return;
    };
    if ui.checkbox(&mut on, strings::text("plugin.use")).changed() {
        send.push(UiCmd::ConfigSet(
            "plugins.enabled".to_string(),
            Value::Bool(on),
        ));
    }
}

pub(super) fn show(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    switch(ui, panel, send);
    wrapped(ui, strings::text("plugin.hint"));
    if panel.enabled.is_none() {
        return;
    }
    ui.separator();
    install(ui, panel, send);
    for plugin in panel.plugins.clone() {
        ui.separator();
        ui.push_id(&plugin.id, |ui| row(ui, panel, &plugin, send));
    }
}

fn install(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    ui.label(strings::text("plugin.folder"));
    ui.add(egui::TextEdit::singleline(&mut panel.path).desired_width(f32::INFINITY));
    let ready = !panel.installing && !panel.path.trim().is_empty();
    if ui
        .add_enabled(ready, egui::Button::new(strings::text("plugin.install")))
        .clicked()
    {
        send.extend(panel.install().map(UiCmd::Plugin));
    }
    if panel.replacing.is_some() {
        let question = wrapped(ui, strings::text("plugin.exists"));
        if std::mem::take(&mut panel.reveal) {
            question.scroll_to_me(None);
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button(strings::text("plugin.replace")).clicked() {
                send.extend(panel.replace_yes().map(UiCmd::Plugin));
            }
            if ui.button(strings::text("plugin.cancel")).clicked() {
                panel.replacing = None;
            }
        });
    }
    if let Some(message) = &panel.install_error {
        error(ui, message);
    }
}

fn permissions(ui: &mut egui::Ui, names: &[String]) {
    if names.is_empty() {
        wrapped(ui, strings::text("plugin.cap_none"));
        return;
    }
    wrapped(ui, strings::text("plugin.asks"));
    for name in names {
        wrapped(ui, format!("• {}", permission_text(name)));
    }
}

fn row(ui: &mut egui::Ui, panel: &mut Panel, plugin: &Plugin, send: &mut Vec<UiCmd>) {
    wrapped(ui, egui::RichText::new(plugin.shown_name()).strong());
    if !plugin.version.is_empty() {
        wrapped(ui, plugin.shown_version());
    }
    wrapped(ui, strings::text(plugin.state.text_id()));
    if let Some(problem) = plugin.problem_text() {
        error(ui, problem);
    }
    let asking = panel
        .question
        .as_ref()
        .is_some_and(|question| question.id == plugin.id);
    if asking {
        prompt(ui, panel, send);
    } else {
        // Nothing is known of a folder that is not usable.
        if !plugin.version.is_empty() {
            permissions(ui, &plugin.permissions);
        }
        if panel.removing.as_ref() == Some(&plugin.id) {
            removal(ui, panel, send);
        } else {
            actions(ui, panel, plugin, send);
        }
    }
    if let Some(message) = panel.errors.get(&plugin.id) {
        error(ui, message);
    }
}

fn actions(ui: &mut egui::Ui, panel: &mut Panel, plugin: &Plugin, send: &mut Vec<UiCmd>) {
    let waiting = panel.asked.as_ref() == Some(&plugin.id);
    ui.horizontal_wrapped(|ui| {
        for action in plugin.state.actions() {
            let (label, enabled) = match action {
                Action::Enable => ("plugin.enable_ask", !waiting),
                Action::Start => ("plugin.start", true),
                Action::Disable => ("plugin.disable", true),
                Action::Remove => ("plugin.remove_ask", true),
            };
            if !ui
                .add_enabled(enabled, egui::Button::new(strings::text(label)))
                .clicked()
            {
                continue;
            }
            match action {
                Action::Enable => send.push(UiCmd::Plugin(panel.ask(&plugin.id))),
                Action::Start => send.push(UiCmd::Plugin(panel.start(&plugin.id))),
                Action::Disable => send.push(UiCmd::Plugin(panel.disable(&plugin.id))),
                Action::Remove => panel.ask_remove(&plugin.id),
            }
        }
    });
}

fn removal(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    let question = wrapped(ui, strings::text("plugin.remove_question"));
    ui.horizontal_wrapped(|ui| {
        if ui.button(strings::text("plugin.remove")).clicked() {
            send.extend(panel.remove_yes().map(UiCmd::Plugin));
        }
        if ui.button(strings::text("plugin.cancel")).clicked() {
            panel.removing = None;
        }
    });
    if std::mem::take(&mut panel.reveal) {
        question.scroll_to_me(None);
    }
}

/// The warning stands before the list: it says what the list does not limit.
fn prompt(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    let Some(question) = &panel.question else {
        return;
    };
    let title = wrapped(ui, egui::RichText::new(question.title()).strong());
    if !question.version.is_empty() {
        wrapped(ui, question.shown_version());
    }
    let color = ui.visuals().strong_text_color();
    wrapped(
        ui,
        egui::RichText::new(strings::text("plugin.warning")).color(color),
    );
    permissions(ui, &question.permissions);
    ui.horizontal_wrapped(|ui| {
        if ui.button(strings::text("plugin.enable")).clicked() {
            send.extend(panel.yes().map(UiCmd::Plugin));
        }
        if ui.button(strings::text("plugin.cancel")).clicked() {
            panel.question = None;
        }
    });
    if std::mem::take(&mut panel.reveal) {
        title.scroll_to_me(Some(egui::Align::TOP));
    }
}
