//! The menu of a history clip and of a permanent group, one for both
//! layouts, and what its entries ask for.
//!
//! The menu belongs to a clip or a group, not to a row's place in the list,
//! it takes every key while it is open and it must not move while the popup
//! grows around it. egui does none of this by itself, so which menu is open
//! and which entry the keys are on is kept here.

use std::collections::VecDeque;

use clipmonger_core::text_transform::TextTransform;
use uuid::Uuid;

use super::PopupApp;
use crate::{clip_sets::Item, ipc_bridge::UiCmd, keymap, plugin_menu, shell::Event, strings};

/// What a menu needs besides its entries: its frame and the gap to the edges.
const MENU_MARGIN: f32 = 24.0;

/// The passes a keyboard menu waits for its row to be scrolled into view.
const SCROLL_PASSES: u8 = 3;

/// The passes a key waits for the menu to draw what the key before it did.
/// A row that a reload hides must not keep Escape from closing the menu.
const KEY_PASSES: u8 = 20;

/// `contents`, scrolled where the window cannot hold them, and their full
/// size.
pub(super) fn scrolled<R>(
    ui: &mut egui::Ui,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> (R, egui::Vec2) {
    let room = ui.ctx().content_rect().height() - MENU_MARGIN;
    // The scroll area rounds its width to whole pixels, and a menu as wide as
    // its last pass would lose some in each one until its widest entry wraps.
    if !ui.is_sizing_pass() {
        ui.set_min_width(ui.available_width().ceil());
    }
    let area = egui::ScrollArea::vertical()
        .animated(false)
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

/// The entry the keys are on. The menu is level 0, a submenu level 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cursor {
    /// None yet: a menu opened by the mouse.
    Nothing,
    /// The first of this level that can be chosen.
    First(u8),
    At(u8, egui::Id),
}

/// An entry as a pass drew it.
#[derive(Debug, Clone, Copy)]
struct Drawn {
    /// Which entry it is, whatever stands above it.
    key: egui::Id,
    widget: egui::Id,
    level: u8,
    enabled: bool,
    submenu: bool,
}

/// The open menu.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // Independent facts of one menu.
struct Open {
    target: Target,
    /// Where the pointer was, for a menu opened by the mouse. One opened by a
    /// key has none and follows its row.
    at: Option<egui::Pos2>,
    /// Where the menu stands once a submenu has opened: the popup grows for
    /// it, and the menu must not move from under the pointer then.
    pinned: Option<egui::Pos2>,
    /// Whether this pass drew the menu's line.
    seen: bool,
    /// A key was pressed for this menu, or opened it: the focus returns to
    /// where it was.
    keyed: bool,
    return_focus: Option<egui::Id>,
    cursor: Cursor,
    /// The cursor's entry has to be scrolled into view.
    moved: bool,
    /// The entry Enter chose.
    chosen: Option<egui::Id>,
    /// The entries of the last pass, and of this one.
    entries: Vec<Drawn>,
    drawing: Vec<Drawn>,
    /// The button of the submenu shown in the last pass, and in this one.
    sub: Option<egui::Id>,
    sub_drawing: Option<egui::Id>,
    in_sub: bool,
    /// The button of the submenu to open in this pass's drawing.
    opening: Option<egui::Id>,
    /// The open submenu is to be closed in this pass's drawing.
    closing: bool,
    /// The passes spent scrolling to the row.
    waited: u8,
    /// Keys still to be acted on, each with whether it is a repeat.
    queued: VecDeque<(egui::Key, bool)>,
    /// The last pass drew the entries.
    drawn: bool,
    /// The passes the next key has waited.
    stalled: u8,
}

/// What a key asks of the menu as a whole.
enum Turn {
    Stay,
    Close,
    Chose,
}

impl Open {
    fn new(target: Target, at: Option<egui::Pos2>, return_focus: Option<egui::Id>) -> Self {
        let by_keys = at.is_none();
        Self {
            target,
            at,
            pinned: None,
            seen: true,
            keyed: by_keys,
            return_focus,
            cursor: if by_keys {
                Cursor::First(0)
            } else {
                Cursor::Nothing
            },
            moved: false,
            chosen: None,
            entries: Vec::new(),
            drawing: Vec::new(),
            sub: None,
            sub_drawing: None,
            in_sub: false,
            opening: None,
            closing: false,
            waited: 0,
            queued: VecDeque::new(),
            drawn: false,
            stalled: 0,
        }
    }

    fn entry_of(&self, key: egui::Id) -> Option<Drawn> {
        self.entries.iter().copied().find(|entry| entry.key == key)
    }

    /// Move to the next entry that can be chosen, round at the ends.
    fn step(&mut self, down: bool) {
        let level = u8::from(
            self.sub.is_some() && matches!(self.cursor, Cursor::At(1, _) | Cursor::First(1)),
        );
        let keys: Vec<egui::Id> = self
            .entries
            .iter()
            .filter(|entry| entry.level == level && entry.enabled)
            .map(|entry| entry.key)
            .collect();
        if keys.is_empty() {
            return;
        }
        let at = match self.cursor {
            Cursor::At(_, key) => keys.iter().position(|other| *other == key),
            _ => None,
        };
        let next = match (at, down) {
            (Some(at), true) => (at + 1) % keys.len(),
            (Some(at), false) => (at + keys.len() - 1) % keys.len(),
            (None, true) => 0,
            (None, false) => keys.len() - 1,
        };
        self.cursor = Cursor::At(level, keys[next]);
        self.moved = true;
    }

    /// Open the submenu the cursor is on; whether it is on one.
    fn enter_submenu(&mut self) -> bool {
        let Cursor::At(0, key) = self.cursor else {
            return false;
        };
        let Some(entry) = self
            .entry_of(key)
            .filter(|entry| entry.submenu && entry.enabled)
        else {
            return false;
        };
        // The mouse may have opened it already.
        self.opening = (self.sub != Some(entry.widget)).then_some(entry.widget);
        self.cursor = Cursor::First(1);
        true
    }

    /// Close the open submenu; whether there was one.
    fn leave_submenu(&mut self) -> bool {
        let Some(button) = self.sub.take() else {
            return false;
        };
        self.closing = true;
        self.cursor = self
            .entries
            .iter()
            .find(|entry| entry.widget == button)
            .map_or(Cursor::Nothing, |entry| Cursor::At(0, entry.key));
        true
    }

    fn key(&mut self, key: egui::Key, repeat: bool) -> Turn {
        self.keyed = true;
        match key {
            egui::Key::ArrowDown => self.step(true),
            egui::Key::ArrowUp => self.step(false),
            // A held key moves along the entries and does nothing else.
            _ if repeat => {}
            egui::Key::ArrowRight => {
                self.enter_submenu();
            }
            egui::Key::ArrowLeft => {
                self.leave_submenu();
            }
            // A submenu that only the pointer holds open is not one the keys
            // can leave: egui would open it again under the resting pointer.
            egui::Key::Escape => {
                let inside = matches!(self.cursor, Cursor::At(1, _) | Cursor::First(1));
                if !(inside && self.leave_submenu()) {
                    return Turn::Close;
                }
            }
            egui::Key::Enter if !self.enter_submenu() => {
                if let Cursor::At(_, key) = self.cursor {
                    self.chosen = Some(key);
                    return Turn::Chose;
                }
            }
            _ => {}
        }
        Turn::Stay
    }

    /// The key whose turn it is. Each one acts on the menu as drawn after the
    /// one before, so that it never lands on the entry that one has left.
    fn next_key(&mut self) -> Option<(egui::Key, bool)> {
        let ready = self.drawn && !matches!(self.cursor, Cursor::First(_));
        if !ready && !self.queued.is_empty() && self.stalled < KEY_PASSES {
            self.stalled += 1;
            return None;
        }
        self.stalled = 0;
        let (key, repeat) = self.queued.pop_front()?;
        // With nothing on the screen, only leaving is safe.
        (self.drawn || key == egui::Key::Escape).then_some((key, repeat))
    }

    /// Record an entry that was just drawn, and show it if the keys are on it.
    fn note(&mut self, key: egui::Id, response: &egui::Response, level: u8, submenu: bool) {
        let enabled = response.enabled();
        self.drawing.push(Drawn {
            key,
            widget: response.id,
            level,
            enabled,
            submenu,
        });
        if self.cursor == Cursor::First(level) && enabled {
            self.cursor = Cursor::At(level, key);
            self.moved = true;
        }
        if self.cursor != Cursor::At(level, key) {
            return;
        }
        // Asked in every pass: egui moves the focus by itself on Escape.
        response.request_focus();
        if std::mem::take(&mut self.moved) {
            response.scroll_to_me(None);
        }
        // egui's own focus style is too faint to tell what Enter would do.
        response
            .ctx
            .layer_painter(response.layer_id)
            .with_clip_rect(response.interact_rect)
            .rect_stroke(
                response.rect,
                4.0,
                egui::Stroke::new(1.5, response.ctx.global_style().visuals.strong_text_color()),
                egui::StrokeKind::Inside,
            );
    }
}

/// The menus of the popup.
#[derive(Debug, Default)]
pub(super) struct Menu {
    open: Option<Open>,
    pointer_down: [bool; 2],
    /// Tells one opening from the next.
    serial: u64,
    /// The Enter that chose an entry is still down: its repeats do nothing.
    hold_enter: bool,
    /// The focus while no menu was open.
    last_focus: Option<egui::Id>,
}

impl Menu {
    /// Close whatever is open, for good.
    pub(super) fn close(&mut self) {
        self.open = None;
        self.pointer_down = [false; 2];
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Buttons whose clicks belong to a menu, primary then middle. A press
    /// keeps its release even if the menu's row goes away.
    pub(super) fn owns_pointer(&mut self, ctx: &egui::Context) -> [bool; 2] {
        let open = self.is_open();
        ctx.input(|input| {
            let mut discard = [false; 2];
            for (index, button) in [egui::PointerButton::Primary, egui::PointerButton::Middle]
                .into_iter()
                .enumerate()
            {
                let mut old_press = self.pointer_down[index];
                for event in &input.events {
                    if let egui::Event::PointerButton {
                        button: event_button,
                        pressed,
                        ..
                    } = event
                    {
                        if *event_button != button {
                            continue;
                        }
                        if *pressed {
                            // A new press recovers a lost release for this button.
                            old_press = false;
                            self.pointer_down[index] = open;
                        } else {
                            discard[index] |= old_press;
                            old_press = false;
                            self.pointer_down[index] = false;
                        }
                    }
                }
                // The popup aggregates clicks per button for the whole pass,
                // so an old release also discards a later click of that button.
                discard[index] |= self.pointer_down[index];
            }
            discard
        })
    }

    /// Take an entry that was just drawn; whether it was chosen. `key` tells
    /// it apart from the others.
    pub(super) fn entry(&mut self, key: &str, response: &egui::Response) -> bool {
        let key = egui::Id::unique(key);
        let Some(open) = &mut self.open else {
            return response.clicked();
        };
        open.note(key, response, u8::from(open.in_sub), false);
        response.clicked() || (open.chosen == Some(key) && response.enabled())
    }

    /// Before the button of a submenu is drawn: close it if a key asked.
    pub(super) fn turn_submenu(&mut self, ui: &mut egui::Ui) {
        let Some(open) = &mut self.open else {
            return;
        };
        if std::mem::take(&mut open.closing) {
            egui::containers::menu::MenuState::from_ui(ui, |state, _| state.open_item = None);
        }
    }

    /// The entries that follow are those of a submenu.
    pub(super) fn begin_submenu(&mut self) {
        if let Some(open) = &mut self.open {
            open.in_sub = true;
        }
    }

    pub(super) fn end_submenu(&mut self) {
        if let Some(open) = &mut self.open {
            open.in_sub = false;
        }
    }

    /// The button of a submenu, after it was drawn; `shown` says whether the
    /// submenu was.
    pub(super) fn submenu_button(&mut self, key: &str, response: &egui::Response, shown: bool) {
        if let Some(open) = &mut self.open {
            if shown {
                open.sub_drawing = Some(response.id);
            }
            open.note(egui::Id::unique(key), response, 0, true);
        }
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
    /// Keep the keys from everything but the open menu, and do what they ask
    /// of it, one a pass. Runs before anything is drawn or reads a key.
    pub(super) fn menu_input(&mut self, ctx: &egui::Context) {
        if self.menu.hold_enter {
            let mut hold = true;
            ctx.input_mut(|input| {
                input.events.retain(|event| match event {
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed,
                        repeat,
                        ..
                    } if hold => {
                        hold = *pressed && *repeat;
                        !hold
                    }
                    _ => true,
                });
            });
            self.menu.hold_enter = hold;
        }
        if !self.menu.is_open() {
            return;
        }
        // Neither a waiting click nor a released hotkey may paste under it.
        self.pending_click = None;
        self.cycle = super::HotkeyCycle::Off;
        // Tab and the arrows would take the focus out of the menu.
        ctx.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        let mut keys = Vec::new();
        ctx.input_mut(|input| {
            input.events.retain(|event| match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => {
                    // A chord is none of the menu's keys.
                    if modifiers.is_none() {
                        keys.push((*key, *repeat));
                    } else {
                        keys.push((egui::Key::Tab, *repeat));
                    }
                    false
                }
                egui::Event::Text(_)
                | egui::Event::Paste(_)
                | egui::Event::Copy
                | egui::Event::Cut
                | egui::Event::Ime(_) => false,
                _ => true,
            });
        });
        for (key, repeat) in keys {
            if super::popup_keys_ui::is_modifier(key) {
                continue;
            }
            self.feed(Event::Key);
            // Tab has no part in the menu; it stands for a chord too.
            if key == egui::Key::Tab {
                continue;
            }
            if let Some(open) = &mut self.menu.open {
                open.queued.push_back((key, repeat));
            }
        }
        // What the key did shows in the next pass, and a waiting one takes
        // its turn there; otherwise the popup sleeps with the menu open.
        let acted = self.menu_key(ctx);
        if acted
            || self
                .menu
                .open
                .as_ref()
                .is_some_and(|open| !open.queued.is_empty())
        {
            ctx.request_repaint();
        }
    }

    /// Act on the next key the menu has waiting; whether one had its turn.
    fn menu_key(&mut self, ctx: &egui::Context) -> bool {
        let Some(open) = &mut self.menu.open else {
            return false;
        };
        let Some((key, repeat)) = open.next_key() else {
            return false;
        };
        match open.key(key, repeat) {
            Turn::Stay => {
                // egui opens a submenu for a click alone, and takes Enter on
                // the focused button for one.
                if let Some(button) = open.opening.take() {
                    ctx.memory_mut(|memory| memory.request_focus(button));
                    ctx.input_mut(|input| {
                        input.events.push(egui::Event::Key {
                            key: egui::Key::Enter,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    });
                }
            }
            Turn::Chose => self.menu.hold_enter = true,
            Turn::Close => {
                // A held Escape must not go on to close the popup.
                self.qr.hold_escape();
                self.dismiss_menu(ctx);
            }
        }
        true
    }

    /// Close the menu and give the focus back.
    pub(super) fn dismiss_menu(&mut self, ctx: &egui::Context) {
        let Some(open) = self.menu.open.take() else {
            return;
        };
        if !open.keyed {
            return;
        }
        ctx.memory_mut(|memory| {
            if let Some(focus) = open.return_focus {
                memory.request_focus(focus);
            } else if let Some(entry) = memory.focused() {
                memory.surrender_focus(entry);
            }
        });
    }

    /// Drop the text and the key presses that follow the menu key in its
    /// pass. The menu opens after the search field is drawn, so the field would
    /// take them and the changed list would lose the menu its line. Releases
    /// stay, or a key would seem to be held.
    pub(super) fn keep_text_from_menu_key(&mut self, ctx: &egui::Context) {
        let chord = ctx.input(|input| {
            input.events.iter().position(|event| {
                let egui::Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                } = event
                else {
                    return false;
                };
                super::popup_ui::key_event(*key, *physical_key, *modifiers)
                    .is_some_and(|key| self.vm.action_for(&key) == Some(keymap::Action::Menu))
            })
        });
        let Some(chord) = chord else {
            return;
        };
        if self.selected_menu().is_none() {
            return;
        }
        ctx.input_mut(|input| {
            let mut at = 0;
            input.events.retain(|event| {
                at += 1;
                at <= chord + 1
                    || !matches!(
                        event,
                        egui::Event::Key { pressed: true, .. }
                            | egui::Event::Text(_)
                            | egui::Event::Paste(_)
                            | egui::Event::Copy
                            | egui::Event::Cut
                            | egui::Event::Ime(_)
                    )
            });
        });
    }

    /// The menu key: open the menu of the selected line, if it has one.
    pub(super) fn open_menu_by_key(&mut self, ctx: &egui::Context) {
        let Some(target) = self.selected_menu() else {
            return;
        };
        self.pending_click = None;
        self.cycle = super::HotkeyCycle::Off;
        self.menu.serial = self.menu.serial.wrapping_add(1);
        let focus = ctx.memory(egui::Memory::focused);
        self.menu.open = Some(Open::new(target, None, focus));
        self.sets_reveal = true;
        self.request_reveal(ctx);
        ctx.request_repaint();
    }

    /// Whose menu the selected line has.
    fn selected_menu(&mut self) -> Option<Target> {
        if self.permanent_view() {
            return None;
        }
        let id = if self.sets_layout {
            let items = self.sets.items();
            match items.get(self.sets.selected_index(&items)?)? {
                Item::GroupHeader(group) => {
                    let group = self.sets.groups().get(*group)?;
                    return Some(Target::Group(group.name.clone()));
                }
                Item::Pinned(row) | Item::Clip(row) => {
                    let row = self.sets.rows().get(*row)?;
                    row.group.is_none().then_some(row.id)?
                }
                _ => return None,
            }
        } else if let Some(rows) = self.vm.compact_rows() {
            let row = rows.get(self.vm.selected)?;
            row.group.is_none().then_some(row.id)?
        } else {
            self.vm.clip_at(self.vm.selected)?.id
        };
        Some(if self.marks.len() > 1 {
            Target::Marked(id)
        } else {
            Target::Clip(id)
        })
    }

    /// The menu of `line`, drawn at its `response` while it is open. A
    /// secondary click opens it. `contents` is told whether this is the menu
    /// of the marked clips.
    pub(super) fn line_menu(
        &mut self,
        response: &egui::Response,
        line: Line,
        contents: impl FnOnce(&mut Self, &mut egui::Ui, bool) -> Option<Choice>,
    ) -> Option<Choice> {
        let ctx = &response.ctx;
        if response.secondary_clicked() {
            self.menu.serial = self.menu.serial.wrapping_add(1);
            let focus = self.menu.last_focus;
            self.menu.open = response
                .interact_pointer_pos()
                .map(|at| Open::new(Target::of(line), Some(at), focus));
            if let Some(focused) = ctx.memory(egui::Memory::focused) {
                ctx.memory_mut(|memory| memory.surrender_focus(focused));
            }
        }
        let open = self.menu.open.as_mut()?;
        if !open.target.is_at(line) {
            return None;
        }
        open.seen = true;
        let marked = matches!(open.target, Target::Marked(_));
        if marked && self.marks.len() < 2 {
            self.dismiss_menu(ctx);
            return None;
        }
        if open.at.is_none() && open.waited < SCROLL_PASSES {
            // The row has to be in view for the menu to open at it.
            if response.interact_rect.height() + 1.0 < response.rect.height() {
                open.waited += 1;
                response.scroll_to_me(None);
                ctx.request_repaint();
                return None;
            }
            open.waited = SCROLL_PASSES;
        }
        let at = open.pinned.or(open.at);
        let id = egui::Id::unique(("line_menu", self.menu.serial));
        let mut popup = egui::Popup::menu(response)
            .id(id)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .open_memory(Some(egui::SetOpenCommand::Bool(true)));
        if let Some(at) = at {
            popup = popup.at_position(at);
        }
        let shown = popup.show(|ui| self.menu_body(ui, |app, ui| contents(app, ui, marked)));
        let (rect, choice) = shown.map_or((None, None), |shown| {
            (Some(shown.response.rect), shown.inner)
        });
        if choice.is_some() || !egui::Popup::is_id_open(ctx, id) {
            self.dismiss_menu(ctx);
        } else if let (Some(rect), Some(open)) = (rect, &mut self.menu.open) {
            if open.at.is_some() && self.submenu_size != egui::Vec2::ZERO {
                open.pinned.get_or_insert(rect.min);
            }
        }
        choice
    }

    /// After a pass of the list: a menu whose line is gone closes.
    pub(super) fn end_menu_pass(&mut self, ctx: &egui::Context) {
        let loading = self.compact.loading;
        let Some(open) = &mut self.menu.open else {
            if !ctx.input(|input| input.pointer.any_down() || input.pointer.any_released()) {
                self.menu.last_focus = ctx.memory(egui::Memory::focused);
            }
            return;
        };
        open.chosen = None;
        open.drawn = false;
        if std::mem::take(&mut open.seen) {
            // The row may still be scrolling into view.
            if !open.drawing.is_empty() {
                open.drawn = true;
                open.entries = std::mem::take(&mut open.drawing);
                let before = std::mem::replace(&mut open.sub, open.sub_drawing.take());
                // The mouse can close a submenu the keys are in.
                if before.is_some() && open.sub.is_none() {
                    if let Cursor::At(1, _) | Cursor::First(1) = open.cursor {
                        open.cursor = Cursor::Nothing;
                    }
                }
            }
            // The keys wait for a level that has not been drawn yet.
            if let Cursor::First(level) = open.cursor {
                if !loading && !open.entries.iter().any(|entry| entry.level == level) {
                    ctx.request_repaint();
                }
            }
        } else if !loading {
            self.dismiss_menu(ctx);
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
        let entry = |menu: &mut Menu, ui: &mut egui::Ui, id: &str| {
            let chosen = menu.entry(id, &ui.button(strings::text(id)));
            if chosen {
                ui.close();
            }
            chosen
        };
        let pin = if clip.pinned {
            "popup.unpin"
        } else {
            "popup.pin"
        };
        if entry(&mut self.menu, ui, pin) {
            choice = Some(Choice::Pin(clip.id, clip.pin_to));
        }
        if entry(&mut self.menu, ui, "popup.edit") {
            choice = Some(Choice::Edit(clip.id));
        }
        if entry(&mut self.menu, ui, "popup.make_permanent") {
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
        if let Some(program) = super::rules_ui::menu_item(ui, &mut self.menu, clip.source) {
            choice = Some(Choice::Rules(program));
        }
        if entry(&mut self.menu, ui, "popup.delete") {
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

#[cfg(test)]
mod tests {
    use super::{Menu, Open, Target};

    fn pointer_event(button: egui::PointerButton, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::pos2(10.0, 10.0),
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn pointer_events(menu: &mut Menu, ctx: &egui::Context, events: Vec<egui::Event>) -> bool {
        pointer_buttons(menu, ctx, events).contains(&true)
    }

    fn pointer_buttons(
        menu: &mut Menu,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> [bool; 2] {
        let mut owned = [false; 2];
        let raw = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw, |ui| owned = menu.owns_pointer(ui.ctx()));
        output.textures_delta.clear();
        owned
    }

    fn press(menu: &mut Menu, ctx: &egui::Context, button: egui::PointerButton) -> bool {
        pointer_events(menu, ctx, vec![pointer_event(button, true)])
    }

    #[test]
    fn pointer_ownership_keeps_a_release_before_the_next_press_in_one_pass() {
        for button in [egui::PointerButton::Primary, egui::PointerButton::Middle] {
            for next in [egui::PointerButton::Primary, egui::PointerButton::Middle] {
                let ctx = egui::Context::default();
                let mut menu = Menu {
                    open: Some(Open::new(Target::Clip(uuid::Uuid::nil()), None, None)),
                    ..Default::default()
                };
                assert!(press(&mut menu, &ctx, button));
                menu.open = None;
                assert!(
                    pointer_events(
                        &mut menu,
                        &ctx,
                        vec![pointer_event(button, false), pointer_event(next, true)],
                    ),
                    "owned={button:?}, next={next:?}"
                );
                assert!(!pointer_events(
                    &mut menu,
                    &ctx,
                    vec![pointer_event(next, false)],
                ));
                assert!(!press(&mut menu, &ctx, next));
            }
        }
    }

    #[test]
    fn pointer_ownership_survives_another_button_pressed_while_held() {
        for (button, other) in [
            (egui::PointerButton::Primary, egui::PointerButton::Middle),
            (egui::PointerButton::Middle, egui::PointerButton::Primary),
        ] {
            let ctx = egui::Context::default();
            let mut menu = Menu {
                open: Some(Open::new(Target::Clip(uuid::Uuid::nil()), None, None)),
                ..Default::default()
            };
            assert!(press(&mut menu, &ctx, button));
            menu.open = None;
            assert!(press(&mut menu, &ctx, other), "owned={button:?}");
            assert!(pointer_events(&mut menu, &ctx, Vec::new()));
            assert!(pointer_events(
                &mut menu,
                &ctx,
                vec![pointer_event(button, false)],
            ));
            assert!(!pointer_events(
                &mut menu,
                &ctx,
                vec![pointer_event(other, false)],
            ));
            assert!(!press(&mut menu, &ctx, button));
        }
    }

    #[test]
    fn pointer_ownership_ends_when_the_popup_closes() {
        for button in [egui::PointerButton::Primary, egui::PointerButton::Middle] {
            let (mut app, _sent) = super::super::transfer_tests::popup();
            let ctx = egui::Context::default();
            app.menu.open = Some(Open::new(Target::Clip(uuid::Uuid::nil()), None, None));
            assert!(press(&mut app.menu, &ctx, button));
            app.feed(crate::shell::Event::Dismiss);
            assert!(!app.shell.desired().popup_open);
            assert_eq!(app.menu.pointer_down, [false; 2]);
            app.feed(crate::shell::Event::TrayToggle);
            assert!(app.shell.desired().popup_open);
            assert!(!press(&mut app.menu, &ctx, button));
        }
    }

    #[test]
    fn pointer_ownership_recovers_from_a_lost_release_on_a_new_press() {
        for button in [egui::PointerButton::Primary, egui::PointerButton::Middle] {
            let ctx = egui::Context::default();
            let mut menu = Menu {
                open: Some(Open::new(Target::Clip(uuid::Uuid::nil()), None, None)),
                ..Default::default()
            };
            assert!(press(&mut menu, &ctx, button));
            // The menu disappeared while the system lost the release.
            menu.open = None;
            assert!(!press(&mut menu, &ctx, button));
            menu.open = Some(Open::new(Target::Clip(uuid::Uuid::nil()), None, None));
            assert!(press(&mut menu, &ctx, button));
        }
    }

    // Masks are relative to A and B, tested with either button as A.
    // Each pass gives menu visibility, events, discarded buttons, held ownership.
    type PointerPass = (bool, &'static [(usize, bool)], u8, u8);
    type PointerTrace = (&'static str, bool, &'static [PointerPass]);
    const POINTER_TRACES: &[PointerTrace] = &[
        ("press with menu open", false, &[(true, &[(0, true)], 1, 1)]),
        (
            "release after menu gone",
            true,
            &[(false, &[(0, false)], 1, 0)],
        ),
        (
            "whole click with menu open",
            false,
            &[(true, &[(0, true), (0, false)], 0, 0)],
        ),
        (
            "whole click without menu",
            false,
            &[(false, &[(0, true), (0, false)], 0, 0)],
        ),
        (
            "release then same press",
            true,
            &[
                (false, &[(0, false), (0, true)], 1, 0),
                (false, &[(0, false)], 0, 0),
            ],
        ),
        (
            "release then other press",
            true,
            &[
                (false, &[(0, false), (1, true)], 1, 0),
                (false, &[(1, false)], 0, 0),
            ],
        ),
        // Click actions are aggregated per button for the whole pass.
        (
            "old release then whole new click",
            true,
            &[(false, &[(0, false), (0, true), (0, false)], 1, 0)],
        ),
        (
            "other press while held",
            true,
            &[(false, &[(1, true)], 1, 1)],
        ),
        (
            "other release while held",
            true,
            &[
                (false, &[(1, true)], 1, 1),
                (false, &[(1, false)], 1, 1),
                (false, &[(0, false)], 1, 0),
            ],
        ),
        (
            "owned release before other release",
            true,
            &[
                (false, &[(1, true)], 1, 1),
                (false, &[(0, false)], 1, 0),
                (false, &[(1, false)], 0, 0),
            ],
        ),
        (
            "other press and owned release",
            true,
            &[
                (false, &[(1, true), (0, false)], 1, 0),
                (false, &[(1, false)], 0, 0),
            ],
        ),
        (
            "both release together",
            true,
            &[
                (false, &[(1, true)], 1, 1),
                (false, &[(0, false), (1, false)], 1, 0),
            ],
        ),
        (
            "both pressed with menu open",
            true,
            &[
                (true, &[(1, true)], 3, 3),
                (false, &[(0, false), (1, false)], 3, 0),
            ],
        ),
        (
            "lost release then same press",
            true,
            &[(false, &[(0, true)], 0, 0), (false, &[(0, false)], 0, 0)],
        ),
        (
            "lost release then whole click",
            true,
            &[(false, &[(0, true), (0, false)], 0, 0)],
        ),
        (
            "lost release then other clicks",
            true,
            &[
                (false, &[(1, true), (1, false)], 1, 1),
                (false, &[(1, true), (1, false)], 1, 1),
            ],
        ),
    ];

    #[test]
    fn pointer_ownership_trace_covers_each_button_and_event_order() {
        for buttons in [
            [egui::PointerButton::Primary, egui::PointerButton::Middle],
            [egui::PointerButton::Middle, egui::PointerButton::Primary],
        ] {
            let mask = |bits| {
                let a = bits & 1 != 0;
                let b = bits & 2 != 0;
                if buttons[0] == egui::PointerButton::Primary {
                    [a, b]
                } else {
                    [b, a]
                }
            };
            for &(name, owned, passes) in POINTER_TRACES {
                let ctx = egui::Context::default();
                let mut menu = Menu::default();
                if owned {
                    menu.open = Some(Open::new(Target::Clip(uuid::Uuid::nil()), None, None));
                    press(&mut menu, &ctx, buttons[0]);
                }
                for &(open, events, discard, held) in passes {
                    menu.open =
                        open.then(|| Open::new(Target::Clip(uuid::Uuid::nil()), None, None));
                    let events = events
                        .iter()
                        .map(|&(button, down)| pointer_event(buttons[button], down))
                        .collect();
                    assert_eq!(
                        pointer_buttons(&mut menu, &ctx, events),
                        mask(discard),
                        "{name}, {buttons:?}"
                    );
                    assert_eq!(menu.pointer_down, mask(held), "{name}, {buttons:?}");
                }
            }
        }
        // The popup-close row is exercised through Dismiss and TrayToggle by
        // pointer_ownership_ends_when_the_popup_closes.
    }
}
