//! "Reset to defaults" at the end of the Advanced tab.

use clipmonger_ipc::proto::IpcError;
use serde_json::Value;

use super::PopupApp;
use crate::config_model::Tab;
use crate::ipc_bridge::UiCmd;
use crate::macro_text::visible;
use crate::reset_panel::{page_keys, Panel, Request, Scope};
use crate::strings;

impl PopupApp {
    pub(super) fn on_reset(&mut self, request: &Request, outcome: Result<Value, IpcError>) {
        let changed = self
            .config
            .lock()
            .ok()
            .and_then(|mut config| config.reset.reply(request, outcome));
        if let Some(keys) = changed {
            self.settings_changed(&keys);
        }
    }
}

/// `tabs` are the Settings tabs with their heading string ids.
pub(super) fn show(
    ui: &mut egui::Ui,
    panel: &mut Panel,
    tabs: &[(Tab, &str)],
    send: &mut Vec<UiCmd>,
) {
    ui.separator();
    ui.strong(strings::text("reset.title"));
    ui.label(strings::text("reset.pages"));
    let mut open = None;
    ui.horizontal_wrapped(|ui| {
        for (tab, label) in tabs {
            if !page_keys(*tab).is_empty() && ui.button(strings::text(label)).clicked() {
                open = Some(Scope::Page(*tab));
            }
        }
    });
    if ui.button(strings::text("reset.all")).clicked() {
        open = Some(Scope::All);
    }
    if let Some(scope) = open {
        send.extend(panel.open(scope).map(UiCmd::ConfigReset));
    }
    match &panel.outcome {
        Some(Ok(count)) => {
            ui.label(strings::counted("reset.done", count));
        }
        Some(Err(message)) => {
            let color = ui.visuals().error_fg_color;
            ui.colored_label(
                color,
                strings::text("reset.failed").replace("{message}", &visible(message)),
            );
        }
        None => {}
    }
    confirmation(ui, panel, tabs, send);
}

fn confirmation(ui: &mut egui::Ui, panel: &mut Panel, tabs: &[(Tab, &str)], send: &mut Vec<UiCmd>) {
    let Some(scope) = panel.scope else {
        return;
    };
    ui.separator();
    let title = match scope {
        Scope::All => strings::text("reset.confirm_all").to_string(),
        Scope::Page(wanted) => {
            let name = tabs
                .iter()
                .find(|(tab, _)| *tab == wanted)
                .map_or("", |(_, label)| strings::text(label));
            strings::text("reset.confirm_page").replace("{page}", name)
        }
    };
    let title = ui.strong(title);
    if std::mem::take(&mut panel.reveal) {
        title.scroll_to_me(Some(egui::Align::TOP));
    }
    ui.label(strings::text("reset.clips_kept"));
    let covers = panel
        .preview
        .as_ref()
        .is_some_and(|(asked, _)| asked.covers_privacy_lists());
    if covers {
        let mut on = panel.privacy_lists;
        if ui
            .checkbox(&mut on, strings::text("reset.privacy_lists"))
            .changed()
        {
            send.extend(panel.set_privacy_lists(on).map(UiCmd::ConfigReset));
        }
    }
    if panel.pending.is_some() {
        ui.label(strings::text("transfer.checking"));
    } else if let Some((_, reply)) = &panel.preview {
        super::transfer_ui::settings_changes(ui, reply, false);
        super::transfer_ui::unshown(ui, reply, "reset.unshown");
    }
    let ready = panel.confirm_request().is_some();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(ready, egui::Button::new(strings::text("reset.confirm")))
            .clicked()
        {
            send.extend(panel.confirm().map(UiCmd::ConfigReset));
        }
        if ui.button(strings::text("reset.cancel")).clicked() {
            panel.close();
        }
    });
}
