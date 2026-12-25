//! The context menu of a history clip, one for both layouts, and what its
//! entries ask for.

use clipmonger_core::text_transform::TextTransform;
use uuid::Uuid;

use super::PopupApp;
use crate::{ipc_bridge::UiCmd, plugin_menu, strings};

/// What a menu entry asks for.
pub(super) enum Choice {
    /// Pin the clip, or unpin it with `false`.
    Pin(Uuid, bool),
    Edit(Uuid),
    MakePermanent(Uuid),
    /// Run the macro, the first id, on the clip.
    RunMacro(Uuid, Uuid),
    ShowQr,
    PasteAs(Uuid, TextTransform),
    Rules(String),
    Delete(Uuid),
    Plugin(plugin_menu::Pick),
    PasteTogether,
    Queue,
    DeleteMarked,
    /// Export the permanent group of this name alone.
    ExportGroup(String),
}

/// What the menu of one history clip needs to know of it.
pub(super) struct MenuClip<'a> {
    pub(super) id: Uuid,
    pub(super) pinned: bool,
    /// What "Pin or unpin" sets.
    pub(super) pin_to: bool,
    /// The clip holds no text that a QR code could show.
    pub(super) no_text: bool,
    pub(super) source: Option<&'a str>,
}

impl PopupApp {
    /// Draw the entries of a history clip's menu.
    pub(super) fn clip_menu(&mut self, ui: &mut egui::Ui, clip: &MenuClip) -> Option<Choice> {
        let mut choice = None;
        let entry = |ui: &mut egui::Ui, id: &str| {
            let clicked = ui.button(strings::text(id)).clicked();
            if clicked {
                ui.close();
            }
            clicked
        };
        let pin = if clip.pinned {
            "popup.unpin"
        } else {
            "popup.pin"
        };
        if entry(ui, pin) {
            choice = Some(Choice::Pin(clip.id, clip.pin_to));
        }
        if entry(ui, "popup.edit") {
            choice = Some(Choice::Edit(clip.id));
        }
        if entry(ui, "popup.make_permanent") {
            choice = Some(Choice::MakePermanent(clip.id));
        }
        if let Some((id, target)) = self.macro_menu(ui, clip.id) {
            choice = Some(Choice::RunMacro(id, target));
        }
        if self.qr_menu_item(ui, clip.id, clip.no_text) {
            choice = Some(Choice::ShowQr);
        }
        if let Some((id, transform)) = self.paste_as_menu(ui, clip.id) {
            choice = Some(Choice::PasteAs(id, transform));
        }
        if let Some(program) = super::rules_ui::menu_item(ui, clip.source) {
            choice = Some(Choice::Rules(program));
        }
        if entry(ui, "popup.delete") {
            choice = Some(Choice::Delete(clip.id));
        }
        if let Some(pick) = self.plugin_menu(ui, clip.id) {
            choice = Some(Choice::Plugin(pick));
        }
        choice
    }

    /// Do what a menu entry asked for.
    pub(super) fn apply_choice(&mut self, choice: Choice) {
        match choice {
            Choice::Pin(id, pinned) => self.send(UiCmd::PinClip(id, pinned)),
            Choice::Edit(id) => self.open_editor(id),
            Choice::MakePermanent(id) => self.open_make_permanent(id),
            Choice::RunMacro(id, clip) => self.pick_macro(id, clip),
            Choice::ShowQr => self.open_qr(),
            Choice::PasteAs(id, transform) => self.pick_transformed(id, transform),
            Choice::Rules(program) => self.open_program_rules(program),
            Choice::Delete(id) => self.send(UiCmd::DeleteClip(id)),
            Choice::Plugin(pick) => self.pick_plugin(pick),
            Choice::PasteTogether => self.paste_marked(),
            Choice::Queue => self.queue_marked(),
            Choice::DeleteMarked => self.ask_delete_marked(),
            Choice::ExportGroup(name) => self.open_group_export(&name),
        }
    }
}
