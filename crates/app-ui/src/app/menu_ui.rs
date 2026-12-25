//! The menu of a history clip and of a permanent group, one for both
//! layouts, and what its entries ask for.
//!
//! The menu belongs to a clip or a group, not to a row's place in the list,
//! and it must not move while the popup grows around it. egui does neither by
//! itself, so which menu is open is kept here.

use clipmonger_core::text_transform::TextTransform;
use uuid::Uuid;

use super::PopupApp;
use crate::{ipc_bridge::UiCmd, plugin_menu, strings};

/// What a menu needs besides its entries: its frame and the gap to the edges.
const MENU_MARGIN: f32 = 24.0;

/// `contents`, scrolled where the window cannot hold them, and their full
/// size.
pub(super) fn scrolled<R>(
    ui: &mut egui::Ui,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> (R, egui::Vec2) {
    let room = ui.ctx().content_rect().height() - MENU_MARGIN;
    let area = egui::ScrollArea::vertical()
        .max_height(room)
        .min_scrolled_height(room)
        .show(ui, contents);
    (area.inner, area.content_size)
}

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

/// The line of the list a menu is drawn at.
#[derive(Clone, Copy)]
pub(super) enum Line<'a> {
    /// A history clip, and whether it is one of several marked.
    Clip {
        id: Uuid,
        marked: bool,
    },
    Group(&'a str),
}

/// Whose menu is open.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Clip(Uuid),
    /// The menu of the marked clips, at this clip's row.
    Marked(Uuid),
    Group(String),
}

impl Target {
    fn of(line: Line) -> Self {
        match line {
            Line::Clip { id, marked: false } => Self::Clip(id),
            Line::Clip { id, marked: true } => Self::Marked(id),
            Line::Group(name) => Self::Group(name.to_string()),
        }
    }

    fn is_at(&self, line: Line) -> bool {
        match (self, line) {
            (Self::Clip(mine) | Self::Marked(mine), Line::Clip { id, .. }) => *mine == id,
            (Self::Group(mine), Line::Group(name)) => mine == name,
            _ => false,
        }
    }
}

/// The open menu.
#[derive(Debug)]
struct Open {
    target: Target,
    /// Where the pointer was when the menu was asked for.
    at: egui::Pos2,
    /// Where the menu stands once a submenu has opened: the popup grows for
    /// it, and the menu must not move from under the pointer then.
    pinned: Option<egui::Pos2>,
    /// Whether this pass drew the menu's line.
    seen: bool,
}

/// The menus of the popup.
#[derive(Debug, Default)]
pub(super) struct Menu {
    open: Option<Open>,
    /// Tells one opening from the next.
    serial: u64,
}

impl Menu {
    /// Close whatever is open, for good.
    pub(super) fn close(&mut self) {
        self.open = None;
    }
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
    /// The menu of `line`, drawn at its `response` while it is open. A
    /// secondary click opens it. `contents` is told whether this is the menu
    /// of the marked clips.
    pub(super) fn line_menu(
        &mut self,
        response: &egui::Response,
        line: Line,
        contents: impl FnOnce(&mut Self, &mut egui::Ui, bool) -> Option<Choice>,
    ) -> Option<Choice> {
        if response.secondary_clicked() {
            self.menu.serial = self.menu.serial.wrapping_add(1);
            self.menu.open = response.interact_pointer_pos().map(|at| Open {
                target: Target::of(line),
                at,
                pinned: None,
                seen: true,
            });
        }
        let open = self.menu.open.as_mut()?;
        if !open.target.is_at(line) {
            return None;
        }
        open.seen = true;
        let marked = matches!(open.target, Target::Marked(_));
        let at = open.pinned.unwrap_or(open.at);
        let id = egui::Id::unique(("line_menu", self.menu.serial));
        let shown = egui::Popup::menu(response)
            .id(id)
            .open_memory(Some(egui::SetOpenCommand::Bool(true)))
            .at_position(at)
            .show(|ui| self.menu_body(ui, |app, ui| contents(app, ui, marked)));
        if !egui::Popup::is_id_open(&response.ctx, id) {
            self.menu.open = None;
        } else if let (Some(shown), Some(open)) = (&shown, &mut self.menu.open) {
            if self.submenu_size != egui::Vec2::ZERO {
                open.pinned.get_or_insert(shown.response.rect.min);
            }
        }
        shown.and_then(|shown| shown.inner)
    }

    /// After a pass of the list: a menu whose line is gone closes.
    pub(super) fn end_menu_pass(&mut self) {
        let loading = self.compact.loading;
        if let Some(open) = &mut self.menu.open {
            if !std::mem::take(&mut open.seen) && !loading {
                self.menu.close();
            }
        }
    }

    /// Draw a context menu and ask the popup for the room it takes: the popup
    /// is only as tall as its clips, and a menu cannot leave the window.
    fn menu_body(
        &mut self,
        ui: &mut egui::Ui,
        contents: impl FnOnce(&mut Self, &mut egui::Ui) -> Option<Choice>,
    ) -> Option<Choice> {
        self.submenu_size = egui::Vec2::ZERO;
        let (choice, size) = scrolled(ui, |ui| contents(self, ui));
        // A submenu opens beside its menu.
        let wanted = egui::vec2(
            size.x + self.submenu_size.x,
            size.y.max(self.submenu_size.y),
        ) + egui::Vec2::splat(MENU_MARGIN);
        self.menu_size = Some(self.menu_size.map_or(wanted, |old| old.max(wanted)));
        choice
    }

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
        // The menu is closed: its room must not add to what comes next.
        self.menu.close();
        self.menu_size = None;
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
