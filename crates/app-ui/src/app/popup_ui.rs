//! The popup window contents: rendering and key handling.

use crate::macro_text::{visible, visible_name};
use crate::runner::shortcut_key;
use crate::shell::Event;
use crate::{ipc_bridge, keymap, popup, strings};
use clipmonger_core::text_transform::TextTransform;

use super::menu_ui::{Line, MenuClip};
use super::{now_ms, PopupApp};

/// Width in points around a preview line: panel margins, scroll bar and the
/// image thumbnail slot and the row padding.
const FIT_MARGIN: f32 = 72.0 + 2.0 * ROW_PAD;

/// Space between a row's rounded highlight and its contents, on each side.
const ROW_PAD: f32 = 6.0;

/// Space between a row's text and its key hint.
const HINT_GAP: f32 = 8.0;

/// One full-width popup list row. The whole row senses clicks and, like a
/// selectable label, paints its hover or selection background across the
/// full width and the height of its tallest item. `contents` adds the row's
/// thumbnail and text and gets the text colour.
pub(super) fn list_row(
    ui: &mut egui::Ui,
    selected: bool,
    contents: impl FnOnce(&mut egui::Ui, egui::Color32),
) -> egui::Response {
    hinted_row(ui, selected, None, contents)
}

/// The hint laid out as it is painted.
fn hint_galley(ui: &egui::Ui, hint: &str) -> std::sync::Arc<egui::Galley> {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let color = ui.visuals().weak_text_color();
    ui.fonts_mut(|fonts| fonts.layout_no_wrap(hint.to_owned(), font, color))
}

/// A [`list_row`] with `hint` right-aligned in weak text; the row's text
/// stops short of it.
pub(super) fn hinted_row(
    ui: &mut egui::Ui,
    selected: bool,
    hint: Option<&str>,
    contents: impl FnOnce(&mut egui::Ui, egui::Color32),
) -> egui::Response {
    let hint = hint.map(|hint| hint_galley(ui, hint));
    // Register the row as clickable when its child UI is created.
    // Adding click sense afterward clears focus on the next pass.
    let row_rect = egui::Rect::from_min_size(
        ui.next_widget_position(),
        egui::vec2(ui.available_width(), ui.spacing().interact_size.y),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(row_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center))
            .sense(egui::Sense::click()),
        |ui| {
            ui.set_min_size(row_rect.size());
            let response = ui.response();
            let visuals = ui.style().interact_selectable(&response, selected);
            let background = ui.painter().add(egui::Shape::Noop);
            // A long preview can widen the list beyond what is visible.
            let right = row_rect.max.x.min(ui.clip_rect().max.x) - ROW_PAD;
            let text_right = hint
                .as_ref()
                .map_or(right, |hint| right - hint.size().x - HINT_GAP);
            ui.add_space(ROW_PAD);
            ui.scope(|ui| {
                // Long text stops short of the highlight's right edge.
                // Clip only the sides: image rows grow taller than `row_rect`.
                let mut clip = ui.clip_rect();
                clip.min.x = clip.min.x.max(row_rect.min.x + ROW_PAD);
                clip.max.x = clip.max.x.min(text_right);
                ui.set_clip_rect(clip);
                contents(ui, visuals.text_color());
            });
            ui.add_space(ROW_PAD);
            if let Some(hint) = hint {
                let pos = egui::pos2(
                    right - hint.size().x,
                    ui.min_rect().center().y - hint.size().y / 2.0,
                );
                // Weak text is barely readable on a highlighted row.
                if selected || response.hovered() || response.has_focus() {
                    ui.painter()
                        .galley_with_override_text_color(pos, hint, visuals.text_color());
                } else {
                    ui.painter()
                        .galley(pos, hint, ui.visuals().weak_text_color());
                }
            }
            if selected || response.hovered() || response.has_focus() {
                ui.painter().set(
                    background,
                    egui::epaint::RectShape::new(
                        // The list's width even when a long preview is wider:
                        // its text is clipped inside the padding instead.
                        egui::Rect::from_x_y_ranges(row_rect.x_range(), ui.min_rect().y_range()),
                        visuals.corner_radius,
                        visuals.weak_bg_fill,
                        visuals.bg_stroke,
                        egui::StrokeKind::Inside,
                    ),
                );
            }
        },
    )
    .response
}

/// What the popup footer's buttons asked for in one pass.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // One flag per footer button.
struct Footer {
    /// "Open settings window".
    settings: bool,
    /// The first-run update notice was on screen.
    notice_shown: bool,
    /// Its "OK" and "Turn off" buttons.
    notice_ok: bool,
    notice_off: bool,
    /// "Download": the release page to open.
    download: Option<String>,
    /// "Cancel" beside the paste queue count.
    cancel_queue: bool,
    clear_refused: bool,
    /// The blank part of the footer was dragged.
    drag: bool,
}

/// A button of the footer. It takes drags too, so that one starting on it
/// does not move the popup.
fn footer_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(text).sense(egui::Sense::click_and_drag()))
}

/// How a clip row was clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Click {
    /// The primary button; `double` on the second click of a double click.
    Primary {
        double: bool,
    },
    /// The third quick click of the primary button.
    Triple,
    Middle,
    /// Activated without the mouse (keyboard focus, accessibility).
    Activate,
}

impl Click {
    /// How `response` was clicked this pass, if it was.
    pub(super) fn of(response: &egui::Response, discard: [bool; 2]) -> Option<Self> {
        if !discard[1] && response.middle_clicked() {
            Some(Self::Middle)
        } else if !discard[0] && response.clicked_by(egui::PointerButton::Primary) {
            Some(if response.triple_clicked() {
                Self::Triple
            } else {
                Self::Primary {
                    double: response.double_clicked(),
                }
            })
        } else {
            (response.clicked() && !response.clicked_by(egui::PointerButton::Primary))
                .then_some(Self::Activate)
        }
    }
}

/// A single click held back for the double-click delay.
#[derive(Debug)]
pub(super) struct PendingClick {
    /// The paste it asks for, which also names the clip.
    paste: popup::VmEffect,
    /// Egui time at which it runs.
    due: f64,
}

/// A row click that could act, excluding clicks that only close a menu.
pub(super) struct RowClick {
    time: f64,
    pos: egui::Pos2,
    count: u8,
}

/// The action a `popup.middle_click` or `popup.double_click` value names.
fn click_action(name: &str) -> Option<keymap::Action> {
    match name {
        "paste" => Some(keymap::Action::Paste),
        "paste_plain" => Some(keymap::Action::PasteInto),
        "pin" => Some(keymap::Action::Pin),
        "edit" => Some(keymap::Action::Edit),
        "remove" => Some(keymap::Action::Remove),
        _ => None,
    }
}

/// Whether Delete has nothing to remove from the text field `id`: it is
/// empty, or its caret is at the end with nothing selected.
fn delete_leaves_text(ctx: &egui::Context, id: egui::Id, text: &str) -> bool {
    let end = text.chars().count();
    end == 0
        || egui::TextEdit::load_state(ctx, id)
            .and_then(|state| state.cursor.char_range())
            .is_none_or(|range| range.primary.index.0 == end && range.secondary.index.0 == end)
}

/// The key press as the popup and the key editor name it, or `None` for a key
/// that cannot be bound.
pub(super) fn key_event(
    key: egui::Key,
    physical_key: Option<egui::Key>,
    modifiers: egui::Modifiers,
) -> Option<keymap::KeyEvent> {
    let key = shortcut_key(key, physical_key, modifiers);
    Some(keymap::KeyEvent {
        key: PopupApp::egui_key_to_chord_name(key)?,
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
        super_key: modifiers.mac_cmd,
    })
}

/// The icon leading a file row, drawn in the row's text colour: a page, a
/// folder or a stack of pages. The default fonts have no such glyphs.
pub(super) fn file_icon(ui: &mut egui::Ui, row: &popup::CompactRow, color: egui::Color32) {
    let Some(files) = row
        .facts
        .files
        .filter(|_| row.kind == clipmonger_core::store::CompactKind::File)
    else {
        return;
    };
    let side = ui
        .text_style_height(&egui::TextStyle::Body)
        .min(ui.spacing().interact_size.y);
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let stroke = egui::Stroke::new(1.0, color);
    let at = |x: f32, y: f32| rect.min + egui::vec2(x, y) * side;
    let line = |points: &[egui::Pos2]| {
        ui.painter().add(egui::Shape::line(points.to_vec(), stroke));
    };
    let outline = |points: &[egui::Pos2]| {
        ui.painter()
            .add(egui::Shape::closed_line(points.to_vec(), stroke));
    };
    // A page with a folded corner, its left and top edges at `x` and `y`.
    let page = |x: f32, y: f32| {
        let (right, bottom, fold) = (x + 0.6, y + 0.75, 0.22);
        outline(&[
            at(x, y),
            at(right - fold, y),
            at(right, y + fold),
            at(right, bottom),
            at(x, bottom),
        ]);
        line(&[
            at(right - fold, y),
            at(right - fold, y + fold),
            at(right, y + fold),
        ]);
    };
    if files > 1 {
        page(0.1, 0.22);
        line(&[at(0.28, 0.06), at(0.86, 0.06), at(0.86, 0.8)]);
    } else if row.facts.folder {
        outline(&[
            at(0.06, 0.16),
            at(0.4, 0.16),
            at(0.52, 0.3),
            at(0.94, 0.3),
            at(0.94, 0.84),
            at(0.06, 0.84),
        ]);
    } else {
        page(0.2, 0.12);
    }
}

/// The non-interactive text of a list row, so clicks reach the row.
pub(super) fn row_text(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    ui.add(egui::Label::new(egui::RichText::new(text).color(color)).selectable(false));
}

/// What a history row's tooltip can show.
#[derive(Clone, Copy)]
pub(super) struct RowTip<'a> {
    pub id: uuid::Uuid,
    pub preview: &'a str,
    /// Whether the row cuts the preview.
    pub cut: bool,
    /// The stored picture's hash, for an image row that has one.
    pub image: Option<&'a str>,
    pub swatch: Option<[u8; 4]>,
    /// The compact row of a history clip, for its facts.
    pub row: Option<&'a popup::CompactRow>,
}

impl PopupApp {
    /// The row's tooltip: the picture, colour value or cut preview, then the
    /// facts about a history clip.
    pub(super) fn row_tooltip(
        &mut self,
        ui: &egui::Ui,
        response: egui::Response,
        tip: RowTip<'_>,
        demand: &mut Vec<crate::thumbnail_worker::Key>,
    ) -> egui::Response {
        let facts = tip
            .row
            .filter(|row| row.group.is_none())
            .map(|row| strings::clip_facts(&row.facts, row.last_used_ms, now_ms()));
        let picture = tip.image.zip(self.thumbnails.as_mut());
        let content = match tip.swatch {
            _ if picture.is_some() => tip.cut.then(|| tip.preview.to_string()),
            Some(rgba) => Some(strings::colour_tooltip(rgba, tip.preview, tip.cut)),
            None => tip.cut.then(|| tip.preview.to_string()),
        };
        if picture.is_none() && content.is_none() && facts.is_none() {
            return response;
        }
        // The tooltip opens above or below the row, inside the popup window:
        // fit a picture, with the text under it, into the larger side.
        let window = ui.ctx().content_rect();
        let rect = response.rect;
        let text = if tip.cut { 40.0 } else { 0.0 }
            + facts.as_ref().map_or(0.0, |facts| {
                #[allow(clippy::cast_precision_loss)] // A handful of lines.
                let lines = facts.lines().count() as f32;
                lines * ui.text_style_height(&egui::TextStyle::Body)
            });
        let room = egui::vec2(
            window.width() - 24.0,
            (rect.top() - window.top()).max(window.bottom() - rect.bottom()) - 24.0 - text,
        );
        response.on_hover_ui(|ui| {
            if let Some((hash, thumbs)) = picture {
                thumbs.preview(ui, tip.id, Some(hash), room, demand);
            }
            if let Some(content) = content {
                ui.label(content);
            }
            if let Some(facts) = facts {
                ui.label(facts);
            }
        })
    }

    /// Apply one view-model effect: shell events for the keys that pick,
    /// dismiss or refresh, bridge commands for the rest.
    pub(super) fn apply_effect(&mut self, effect: popup::VmEffect) {
        match effect {
            popup::VmEffect::None => {}
            popup::VmEffect::Paste(id) => self.feed(Event::Pick {
                id,
                picked_ms: now_ms(),
            }),
            popup::VmEffect::PastePlain(id) => {
                // A picture has no text to paste.
                if self.holds_picture_only(id) {
                    self.apply_effect(popup::VmEffect::Paste(id));
                } else {
                    self.pick_transformed(id, TextTransform::Plain);
                }
            }
            popup::VmEffect::Dismiss => self.feed(Event::Dismiss),
            popup::VmEffect::Remove(id) => self.send(ipc_bridge::UiCmd::DeleteClip(id)),
            popup::VmEffect::Pin(id) => {
                let pinned = !self.vm.is_pinned(id);
                self.send(ipc_bridge::UiCmd::PinClip(id, pinned));
            }
            popup::VmEffect::Refresh => self.feed(Event::Refresh),
            popup::VmEffect::GroupTab(n) => {
                if let Ok(mut config) = self.config.lock() {
                    config
                        .perm_vm
                        .select_group(usize::from(n.saturating_sub(1)));
                    config.perm_source = Some(config.perm_vm.active_group);
                }
            }
            popup::VmEffect::ExecPermanent(id) => self.pick_permanent(id),
            popup::VmEffect::Edit(id) => self.open_editor(id),
        }
    }

    /// Whether the listed history clip `id` is a picture without text.
    fn holds_picture_only(&self, id: uuid::Uuid) -> bool {
        self.sets
            .rows()
            .iter()
            .chain(self.vm.compact_rows().into_iter().flatten())
            .find(|row| row.id == id)
            .map_or_else(
                || {
                    self.vm
                        .clips()
                        .iter()
                        .any(|clip| clip.id == id && super::qr_ui::formats_lack_text(&clip.formats))
                },
                super::qr_ui::picture_only,
            )
    }

    pub(super) fn egui_key_to_chord_name(key: egui::Key) -> Option<String> {
        let name = match key {
            egui::Key::ArrowUp => "ArrowUp",
            egui::Key::ArrowDown => "ArrowDown",
            egui::Key::ArrowLeft => "ArrowLeft",
            egui::Key::ArrowRight => "ArrowRight",
            egui::Key::Home => "Home",
            egui::Key::End => "End",
            egui::Key::PageUp => "PageUp",
            egui::Key::PageDown => "PageDown",
            egui::Key::Enter => "Enter",
            egui::Key::Escape => "Escape",
            egui::Key::Delete => "Delete",
            egui::Key::Backspace => "Backspace",
            egui::Key::Tab => "Tab",
            egui::Key::Space => "Space",
            egui::Key::Insert => "Insert",
            egui::Key::Colon => ":",
            egui::Key::Comma => ",",
            egui::Key::Backslash => "\\",
            egui::Key::Slash => "/",
            egui::Key::Pipe => "|",
            egui::Key::Questionmark => "?",
            egui::Key::Exclamationmark => "!",
            egui::Key::OpenBracket => "[",
            egui::Key::CloseBracket => "]",
            egui::Key::OpenCurlyBracket => "{",
            egui::Key::CloseCurlyBracket => "}",
            egui::Key::Backtick => "`",
            egui::Key::Minus => "-",
            egui::Key::Period => ".",
            egui::Key::Plus => "Plus",
            egui::Key::Equals => "=",
            egui::Key::Semicolon => ";",
            egui::Key::Quote => "'",
            egui::Key::A => "a",
            egui::Key::B => "b",
            egui::Key::C => "c",
            egui::Key::D => "d",
            egui::Key::E => "e",
            egui::Key::F => "f",
            egui::Key::G => "g",
            egui::Key::H => "h",
            egui::Key::I => "i",
            egui::Key::J => "j",
            egui::Key::K => "k",
            egui::Key::L => "l",
            egui::Key::M => "m",
            egui::Key::N => "n",
            egui::Key::O => "o",
            egui::Key::P => "p",
            egui::Key::Q => "q",
            egui::Key::R => "r",
            egui::Key::S => "s",
            egui::Key::T => "t",
            egui::Key::U => "u",
            egui::Key::V => "v",
            egui::Key::W => "w",
            egui::Key::X => "x",
            egui::Key::Y => "y",
            egui::Key::Z => "z",
            egui::Key::Num0 => "0",
            egui::Key::Num1 => "1",
            egui::Key::Num2 => "2",
            egui::Key::Num3 => "3",
            egui::Key::Num4 => "4",
            egui::Key::Num5 => "5",
            egui::Key::Num6 => "6",
            egui::Key::Num7 => "7",
            egui::Key::Num8 => "8",
            egui::Key::Num9 => "9",
            egui::Key::F1 => "F1",
            egui::Key::F2 => "F2",
            egui::Key::F3 => "F3",
            egui::Key::F4 => "F4",
            egui::Key::F5 => "F5",
            egui::Key::F6 => "F6",
            egui::Key::F7 => "F7",
            egui::Key::F8 => "F8",
            egui::Key::F9 => "F9",
            egui::Key::F10 => "F10",
            egui::Key::F11 => "F11",
            egui::Key::F12 => "F12",
            egui::Key::F13 => "F13",
            egui::Key::F14 => "F14",
            egui::Key::F15 => "F15",
            egui::Key::F16 => "F16",
            egui::Key::F17 => "F17",
            egui::Key::F18 => "F18",
            egui::Key::F19 => "F19",
            egui::Key::F20 => "F20",
            egui::Key::F21 => "F21",
            egui::Key::F22 => "F22",
            egui::Key::F23 => "F23",
            egui::Key::F24 => "F24",
            egui::Key::Menu => "Menu",
            _ => return None,
        };
        Some(name.to_string())
    }

    /// Forward special keys to the view-model; typing stays in the field.
    #[allow(clippy::too_many_lines)]
    fn handle_keys(
        &mut self,
        ctx: &egui::Context,
        search_focused: bool,
        delete_free: bool,
        events: &[egui::Event],
    ) {
        if events.iter().any(|event| {
            matches!(event, egui::Event::Key { key, pressed: true, .. }
                if !super::popup_keys_ui::is_modifier(*key))
        }) {
            self.feed(Event::Key);
        }
        let widget_focused = !search_focused && ctx.memory(|m| m.focused().is_some());
        let pressed: Vec<(keymap::KeyEvent, bool)> = {
            let mut out = Vec::new();
            for event in events {
                if self.qr.ignore_escape_repeat(event) {
                    continue;
                }
                if let egui::Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    repeat,
                    modifiers,
                } = event
                {
                    if ctx.text_edit_focused()
                        && modifiers.command_only()
                        && matches!(key, egui::Key::C | egui::Key::X | egui::Key::V)
                    {
                        continue;
                    }
                    if widget_focused && (*key == egui::Key::Enter || *key == egui::Key::Space) {
                        continue;
                    }
                    let Some(event) = key_event(*key, *physical_key, *modifiers) else {
                        continue;
                    };
                    out.push((event, *repeat));
                }
            }
            out
        };
        for (event, repeat) in pressed {
            let name = event.key.as_str();
            let unmodified = !event.ctrl && !event.alt && !event.super_key;
            let editing = search_focused && unmodified;
            // Delete is the list's when the field had nothing to delete. A
            // held key stays with the field that it started to edit.
            let delete = name == "Delete" && delete_free && !repeat;
            if editing
                && !delete
                && !popup::forwards_key_when_editing(name)
                && !name.starts_with('F')
            {
                continue;
            }
            let permanent = self.permanent_view();
            // Stopping comes before closing.
            if name == "Escape" && unmodified && !repeat && self.macros.running.is_some() {
                self.send(ipc_bridge::UiCmd::MacroStop);
                // A missed state push must not keep Escape from closing.
                self.macros.running = None;
                continue;
            }
            if name == "Backspace" && unmodified {
                self.vm.query.pop();
                self.reconcile_query();
                self.request_reveal(ctx);
                continue;
            }
            let Some(action) = self.vm.action_for(&event) else {
                continue;
            };
            if action == keymap::Action::Menu {
                if repeat {
                    continue;
                }
                self.open_menu_by_key(ctx);
                // The menu takes the keys that follow.
                if self.menu.is_open() {
                    break;
                }
                continue;
            }
            // A key held down must not paste again and again.
            if repeat
                && matches!(
                    action,
                    keymap::Action::Paste
                        | keymap::Action::PasteInto
                        | keymap::Action::Row(_)
                        | keymap::Action::Select
                )
            {
                continue;
            }
            let navigation = matches!(
                action,
                keymap::Action::NavigateUp
                    | keymap::Action::NavigateDown
                    | keymap::Action::PageUp
                    | keymap::Action::PageDown
                    | keymap::Action::Home
                    | keymap::Action::End
            );
            let query_changed = matches!(action, keymap::Action::TypeChar(_));
            let effect = self.key_effect(action, permanent);
            self.apply_effect(effect);
            // The question takes the keys that follow.
            if self.marks.asking() {
                break;
            }
            // The editor takes the keys that follow.
            if self.edit.is_some() {
                break;
            }
            if query_changed {
                self.reconcile_query();
            }
            if navigation || query_changed || matches!(action, keymap::Action::GroupTab(_)) {
                self.request_reveal(ctx);
            }
        }
        self.forget_closing_key(ctx);
    }

    /// The release of the key that closed the popup goes to another window;
    /// without this its next press would count as held.
    fn forget_closing_key(&self, ctx: &egui::Context) {
        if !self.shell.desired().popup_open {
            ctx.input_mut(|input| input.keys_down.clear());
        }
    }

    /// What the key for `action` does: the marked clips come first.
    fn key_effect(&mut self, action: keymap::Action, permanent: bool) -> popup::VmEffect {
        if let Some(effect) = self.marked_key(action) {
            return effect;
        }
        let effect = self.layout_action(action, permanent);
        // A row key, and a paste on a permanent tab, act on one row alone.
        if matches!(
            action,
            keymap::Action::Row(_) | keymap::Action::Paste | keymap::Action::PasteInto
        ) && effect != popup::VmEffect::None
        {
            self.drop_marks();
        }
        effect
    }

    /// Run what a click on a clip row asks for. `select` makes that row the
    /// selected one. The list does not scroll to it: the second click of a
    /// double click must find the row where the first one did.
    pub(super) fn click_row(
        &mut self,
        ctx: &egui::Context,
        click: Click,
        select: impl FnOnce(&mut Self),
    ) {
        let click = self.count_row_click(ctx, click);
        let setting = |key: &str, default: &str| {
            self.config
                .lock()
                .ok()
                .and_then(|config| Some(config.doc.as_ref()?.get(key)?.as_str()?.to_owned()))
                .unwrap_or_else(|| default.to_owned())
        };
        let middle = setting("popup.middle_click", "none");
        let double = setting("popup.double_click", "paste");
        if click == Click::Middle && click_action(&middle).is_none() {
            return;
        }
        // Ctrl marks one row, Shift a range; neither pastes.
        let held = ctx.input(|input| input.modifiers);
        let marking =
            matches!(click, Click::Primary { .. } | Click::Triple) && (held.command || held.shift);
        // A double-click action can move another row under the pointer.
        if !marking && click == Click::Triple && double != "paste" {
            return;
        }
        let reveal = self.sets_reveal;
        select(self);
        let permanent = self.permanent_view();
        if marking {
            self.sets_reveal = reveal;
            self.last_reveal = self.compute_reveal_key();
            self.mark_click(held.shift);
            return;
        }
        if click != Click::Middle || click_action(&middle).is_some() {
            self.drop_marks();
        }
        if click == Click::Middle {
            self.pending_click = None;
            if let Some(action) = click_action(&middle) {
                let effect = self.layout_action(action, permanent);
                self.apply_effect(effect);
            }
            self.sets_reveal = reveal;
            self.last_reveal = self.compute_reveal_key();
            return;
        }
        let paste = self.layout_action(keymap::Action::Paste, permanent);
        self.sets_reveal = reveal;
        self.last_reveal = self.compute_reveal_key();
        if click == Click::Activate || double == "paste" {
            self.pending_click = None;
            self.apply_effect(paste);
            return;
        }
        let second = click == (Click::Primary { double: true })
            && self
                .pending_click
                .as_ref()
                .is_some_and(|pending| pending.paste == paste);
        if second {
            self.pending_click = None;
            if let Some(action) = click_action(&double) {
                let effect = self.layout_action(action, permanent);
                self.apply_effect(effect);
            }
        } else {
            let now = ctx.input(|input| input.time);
            let delay = ctx.options(|options| options.input_options.max_double_click_delay);
            self.pending_click = Some(PendingClick {
                paste,
                due: now + delay,
            });
        }
    }

    /// egui also counts clicks that only close a menu; the list counts its own.
    fn count_row_click(&mut self, ctx: &egui::Context, click: Click) -> Click {
        if !matches!(click, Click::Primary { .. } | Click::Triple) {
            self.last_row_click = None;
            return click;
        }
        let (now, pos) = ctx.input(|input| (input.time, input.pointer.interact_pos()));
        let Some(pos) = pos else {
            return click;
        };
        let (delay, distance) = ctx.options(|options| {
            let input = &options.input_options;
            (input.max_double_click_delay, input.max_click_dist)
        });
        let count = self
            .last_row_click
            .as_ref()
            .filter(|last| now - last.time < delay && pos.distance(last.pos) < distance)
            .map_or(1, |last| (last.count + 1).min(3));
        self.last_row_click = Some(RowClick {
            time: now,
            pos,
            count,
        });
        if count == 3 {
            Click::Triple
        } else {
            Click::Primary { double: count == 2 }
        }
    }

    /// Paste for a click that no second click followed in time.
    fn run_due_click(&mut self, ctx: &egui::Context) {
        let Some(due) = self.pending_click.as_ref().map(|pending| pending.due) else {
            return;
        };
        let left = due - ctx.input(|input| input.time);
        if left > 0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        } else if let Some(pending) = self.pending_click.take() {
            self.apply_effect(pending.paste);
        }
    }

    /// Hand a key action to the list the popup is showing.
    fn layout_action(&mut self, action: keymap::Action, permanent: bool) -> popup::VmEffect {
        if self.sets_layout {
            self.sets_action(action)
        } else if permanent {
            self.permanent_action(action)
        } else {
            self.vm.clamp_selection();
            self.vm.on_action(action)
        }
    }

    pub(super) fn reconcile_query(&mut self) {
        if self.permanent_view() {
            if let Ok(mut config) = self.config.lock() {
                config.perm_vm.selected = 0;
            }
        } else {
            self.vm.selected = 0;
            self.reset_compact(false);
        }
    }

    fn permanent_action(&mut self, action: keymap::Action) -> popup::VmEffect {
        use keymap::Action;
        let Ok(mut config) = self.config.lock() else {
            return popup::VmEffect::None;
        };
        let vm = &mut config.perm_vm;
        let query = self.compact.effective_query(&self.vm.query);
        vm.clamp_for(query);
        match action {
            Action::NavigateUp => vm.move_selection(-1, query),
            Action::NavigateDown => vm.move_selection(1, query),
            Action::PageUp => vm.move_selection(-10, query),
            Action::PageDown => vm.move_selection(10, query),
            Action::Home => vm.home(query),
            Action::End => vm.end(query),
            Action::Paste | Action::PasteInto => {
                return vm
                    .selected_id(query)
                    .map_or(popup::VmEffect::None, popup::VmEffect::ExecPermanent)
            }
            Action::Row(n) => {
                let row = usize::from(n.saturating_sub(1));
                if row < vm.visible(query).len() {
                    vm.selected = row;
                    return vm
                        .selected_id(query)
                        .map_or(popup::VmEffect::None, popup::VmEffect::ExecPermanent);
                }
            }
            Action::Dismiss => return popup::VmEffect::Dismiss,
            Action::Refresh => return popup::VmEffect::Refresh,
            Action::GroupTab(n) => return popup::VmEffect::GroupTab(n),
            Action::TypeChar(c) => self.vm.query.push(c),
            Action::Remove
            | Action::Pin
            | Action::Edit
            | Action::Select
            | Action::Menu
            | Action::None => {}
        }
        popup::VmEffect::None
    }

    /// Paint the footer and report whether Settings was activated.
    fn render_footer(&self, ui: &mut egui::Ui) -> Footer {
        let mut footer = Footer::default();
        if let Some((enabled, acknowledged)) = self.update_settings() {
            if enabled && !acknowledged {
                footer.notice_shown = true;
                ui.label(strings::text("update.notice"));
                ui.horizontal(|ui| {
                    footer.notice_ok =
                        footer_button(ui, strings::text("update.notice_ok")).clicked();
                    footer.notice_off =
                        footer_button(ui, strings::text("update.notice_off")).clicked();
                });
                if let Some((_, message)) = &self.update_notice_error {
                    ui.colored_label(ui.visuals().error_fg_color, visible(message));
                }
            }
        }
        if let Some(release) = &self.update {
            ui.horizontal_wrapped(|ui| {
                ui.label(strings::text("update.available").replace("{version}", &release.version));
                if footer_button(ui, strings::text("update.download")).clicked() {
                    footer.download = Some(release.url.clone());
                }
            });
        }
        if let Some(error) = self.shell.error() {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let banner = self.vm.banner();
        if self.vm.banner_alert() {
            ui.colored_label(ui.visuals().error_fg_color, visible(&banner));
        } else if !banner.is_empty() {
            ui.label(visible(&banner));
        }
        let restart = self
            .config
            .lock()
            .ok()
            .and_then(|config| crate::config_model::restart_line(&config.restart_needed));
        if let Some(line) = restart {
            ui.label(line);
        }
        let extension = self
            .config
            .lock()
            .ok()
            .and_then(|config| config.extension_update);
        if let Some(update) = extension {
            ui.label(strings::text(update.text_id()));
        }
        if self.retention_failed {
            ui.label(strings::text("popup.retention_failed"));
        }
        if let Some(message) = self
            .compact
            .search_status()
            .filter(|_| !self.compact.query_is_empty(&self.vm.query))
        {
            ui.label(visible(&message));
        }
        if !self.marks.is_empty() {
            ui.label(strings::counted("popup.selected", self.marks.len()));
        }
        if let Some(name) = &self.macros.running {
            ui.label(strings::text("popup.macro_running").replace("{name}", &visible_name(name)));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(self.vm.status_line());
            if self.vm.clear_offered() {
                let clear = egui::Button::new(strings::text("popup.clear_clipboard")).small();
                footer.clear_refused = ui.add(clear.sense(egui::Sense::click_and_drag())).clicked();
            }
        });
        if self.queue_left > 0 {
            ui.horizontal(|ui| {
                ui.label(strings::counted("popup.queue_left", self.queue_left));
                footer.cancel_queue =
                    footer_button(ui, strings::text("popup.queue_cancel")).clicked();
            });
        }
        footer.settings = footer_button(ui, strings::text("config.open_config")).clicked();
        footer
    }

    fn thumbnail_slot(
        &mut self,
        ui: &mut egui::Ui,
        clip: &clipmonger_core::model::Clip,
        demand: &mut Vec<crate::thumbnail_worker::Key>,
    ) {
        if let Some(thumbs) = &mut self.thumbnails {
            let hash = clip
                .formats
                .iter()
                .any(|mime| mime == "image/png")
                .then_some(clip.content_hash.as_str());
            thumbs.slot(ui, clip.id, hash, demand);
        } else {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
            super::thumbnail_ui::placeholder(ui, rect);
        }
    }

    pub(super) fn compact_thumbnail_slot(
        &mut self,
        ui: &mut egui::Ui,
        row: &popup::CompactRow,
        demand: &mut Vec<crate::thumbnail_worker::Key>,
    ) {
        if let Some(thumbs) = &mut self.thumbnails {
            thumbs.slot(ui, row.id, row.thumbnail_hash.as_deref(), demand);
        } else {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
            super::thumbnail_ui::placeholder(ui, rect);
        }
    }

    /// Read the next history page; the list shows that it is loading.
    pub(super) fn read_next_page(&mut self) {
        self.compact.next_page();
        if let Some(thumbs) = &mut self.thumbnails {
            thumbs.revoke_visibility();
        }
        self.vm.set_compact_rows(Vec::new());
        if let Some(cmd) = self.compact.command() {
            self.send(cmd);
        }
    }

    /// Render the popup window contents.
    #[allow(clippy::too_many_lines)]
    pub(super) fn render(&mut self, ui: &mut egui::Ui) {
        self.qr.begin_frame();
        // Before any key reaches the list.
        if self.lock.locked() && !self.shell.offline() {
            self.render_locked(ui);
            return;
        }
        // The keys of a pass with a menu are the menu's, and so is the Enter
        // that it makes up for a submenu button.
        let had_menu = self.menu.is_open();
        let menu_pointer = self.menu.owns_pointer(ui.ctx());
        // Keep all clicks available to the dismissal check when a menu was
        // open. Otherwise filter before choosing between simultaneous buttons.
        let discard_clicks = if had_menu { [false; 2] } else { menu_pointer };
        if had_menu {
            self.last_row_click = None;
        }
        self.menu_input(ui.ctx());
        if self.macros.asking() {
            self.menu.close();
            self.pending_click = None;
            egui::CentralPanel::default().show(ui, |ui| self.render_confirm(ui));
            self.forget_closing_key(ui.ctx());
            self.grow_popup(ui.ctx());
            return;
        }
        if self.qr.visible() {
            self.menu.close();
            self.pending_click = None;
            egui::CentralPanel::default().show(ui, |ui| self.render_qr(ui));
            return;
        }
        // A form that is open keeps the text and the keys.
        if !had_menu && self.edit.is_none() && self.make_permanent.is_none() && !self.marks.asking()
        {
            self.keep_text_from_menu_key(ui.ctx());
        }
        let events = ui.input(|input| input.events.clone());
        // A key or a button press is the user moving, whatever it does next.
        if events.iter().any(|event| match event {
            egui::Event::Key { key, pressed, .. } => {
                *pressed && !super::popup_keys_ui::is_modifier(*key)
            }
            egui::Event::PointerButton { pressed, .. } => *pressed,
            _ => false,
        }) {
            self.drop_place();
        }
        // Also the pass that closes the editor keeps its keys from the list.
        let editing = self.edit.is_some();
        // The Escape that closes this form must not also close the popup.
        let making_permanent = self.make_permanent.is_some();
        let deleting = self.marks.asking();
        let queue_key = self.queue_key_set();
        let mut query = self.vm.query.clone();
        let mut clicked_row: Option<(usize, Click)> = Option::None;
        let mut clicked_perm_row: Option<(usize, Click)> = Option::None;
        let mut perm_tab_click: Option<Option<usize>> = None;
        let mut search_focused = false;
        let mut delete_free = false;
        let mut first_page = false;
        let mut previous_page = false;
        let mut next_page = false;
        let mut thumbnail_demand = Vec::new();
        let mut sets_clicks = super::sets_ui::SetsClicks::default();
        // What a menu entry asked for.
        let mut choice = None;
        // List content height minus the room above the footer. The room is
        // negative when what stands above the list already reaches the footer.
        let mut list_overflow: Option<f32> = None;
        if let Some(thumbs) = &mut self.thumbnails {
            thumbs.begin_frame();
        }
        if let Ok(mut config) = self.config.lock() {
            let permanent_view =
                config.perm_source.is_some() && self.compact.query_is_empty(&query);
            if config.perm_source.is_some() {
                if permanent_view && !self.shell.desired().settings_open {
                    if query != self.last_query {
                        config.perm_vm.selected = 0;
                    }
                    config
                        .perm_vm
                        .clamp_for(self.compact.effective_query(&query));
                }
                config.perm_source = (!config.perm_vm.group_names().is_empty())
                    .then_some(config.perm_vm.active_group);
            }
            if !permanent_view {
                self.vm.clamp_selection();
            }
        }
        let current = self.compute_reveal_key();
        if current != self.last_reveal || query != self.last_query || self.pending_reveal.is_some()
        {
            self.pending_reveal = current.clone();
        }
        self.last_reveal = current;
        let empty = self.vm.visible().is_empty();
        // The sets layout asks while it paints.
        let scroll = if self.sets_layout {
            super::keep_ui::Scrolled::default()
        } else {
            self.scroll_frame(!empty, empty)
        };
        let mut pending = self.pending_reveal.take();
        if let Some(reveal) = scroll.reveal {
            pending = self.last_reveal.clone().filter(|_| reveal);
        }

        let mut footer_actions = Footer::default();
        egui::CentralPanel::default().show(ui, |ui| {
            let full_rect = ui.max_rect();
            let footer_height = {
                let mut measure = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("popup_footer_measure")
                        .sizing_pass()
                        .invisible(),
                );
                self.render_footer(&mut measure);
                measure.min_size().y
            };
            // CentralPanel's min rect already spans the window, so `set_max_height`
            // cannot shrink it; the scroll areas stop at the footer instead.
            let content_bottom = full_rect.bottom() - footer_height - ui.spacing().item_spacing.y;
            // Resolve pointer focus before TextEdit consumes a batched clipboard event.
            let search_id = ui.make_persistent_id("popup_search");
            if let Some(response) = ui.ctx().read_response(search_id) {
                if response.clicked() {
                    response.request_focus();
                } else if ui.input(|input| input.pointer.any_pressed())
                    && !response.contains_pointer()
                {
                    response.surrender_focus();
                }
            }
            if !editing {
                delete_free = delete_leaves_text(ui.ctx(), search_id, &query);
                let before = query.clone();
                let field = ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .id(search_id)
                        .hint_text(strings::text("popup.search_hint")),
                );
                if std::mem::take(&mut self.focus_search) {
                    field.request_focus();
                }
                search_focused = field.has_focus();
                delete_free &= query == before;
            }
            if editing {
                let height = (content_bottom - ui.cursor().top()).max(0.0);
                self.render_editor(ui, height);
            } else if self.marks.asking() {
                self.render_delete_marked(ui);
            } else if self.make_permanent.is_some() {
                self.render_make_permanent(ui);
            } else if self.sets_layout {
                list_overflow = Some(self.render_sets(
                    ui,
                    content_bottom,
                    &mut thumbnail_demand,
                    &mut sets_clicks,
                    discard_clicks,
                ));
            } else {
                let group_names = self
                    .config
                    .lock()
                    .map(|config| config.perm_vm.group_names())
                    .unwrap_or_default();
                let perm_source = self.config.lock().map_or(None, |config| config.perm_source);
                // A search shows its own results view over every source.
                if !group_names.is_empty() && self.compact.query_is_empty(&query) {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_label(
                                perm_source.is_none(),
                                strings::text("perm.tab_history"),
                            )
                            .clicked()
                        {
                            perm_tab_click = Some(None);
                        }
                        for (index, name) in group_names.iter().enumerate() {
                            let tab =
                                ui.selectable_label(perm_source == Some(index), visible_name(name));
                            choice = self.group_menu(&tab, name).or(choice.take());
                            if tab.clicked() {
                                perm_tab_click = Some(Some(index));
                            }
                        }
                    });
                }
                if perm_source.is_some()
                    && !group_names.is_empty()
                    && self.compact.query_is_empty(&query)
                {
                    let rows: Vec<(usize, String, bool, uuid::Uuid)> = self
                        .config
                        .lock()
                        .map(|config| {
                            let visible =
                                config.perm_vm.visible(self.compact.effective_query(&query));
                            visible
                                .iter()
                                .enumerate()
                                .filter_map(|(row, &index)| {
                                    let clip = config.perm_vm.permanents.get(index)?;
                                    let name = clip.name.clone();
                                    let selected = config.perm_vm.selected == row;
                                    Some((row, name, selected, clip.id))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if rows.is_empty() {
                        ui.label(strings::text("popup.empty"));
                    }
                    let macros = self
                        .config
                        .lock()
                        .map(|config| config.perm_vm.macro_ids())
                        .unwrap_or_default();
                    let room = content_bottom - ui.cursor().top();
                    let list_height = room.max(0.0);
                    let mut area = egui::ScrollArea::vertical()
                        .animated(false)
                        .min_scrolled_height(0.0)
                        .max_height(list_height)
                        .id_salt((
                            "popup_permanents",
                            group_names.get(perm_source.unwrap_or(0)),
                        ));
                    if scroll.opening {
                        area = area.vertical_scroll_offset(0.0);
                    }
                    let permanents_area = area.show(ui, |ui| {
                        for (row, name, selected, id) in &rows {
                            let hint = strings::macro_hint(
                                macros.contains(id),
                                self.vm.row_key_hint(*row),
                            );
                            let response =
                                hinted_row(ui, *selected, hint.as_deref(), |ui, color| {
                                    row_text(ui, &visible_name(name), color);
                                });
                            if *selected
                                && pending.as_ref().is_some_and(
                                    |(source, selected, selected_id)| {
                                        source.as_ref() == group_names.get(perm_source.unwrap_or(0))
                                            && *selected == *row
                                            && selected_id == id
                                    },
                                )
                            {
                                response.scroll_to_me(None);
                            }
                            if let Some(click) = Click::of(&response, discard_clicks) {
                                clicked_perm_row = Some((*row, click));
                            }
                        }
                    });
                    list_overflow = Some(permanents_area.content_size.y - room);
                } else {
                    let count = self.vm.visible().len();
                    let searching = self.compact.searching();
                    let (result_page, result_pages) = self.compact.result_page();
                    if self.compact.uri_search_incomplete {
                        ui.label(strings::text("popup.file_search_incomplete"));
                    }
                    if self.compact.loading {
                        ui.label(strings::text(if searching {
                            "popup.searching"
                        } else {
                            "popup.loading"
                        }));
                    } else if self.compact.error {
                        let message = match self.compact.error_code.as_deref() {
                            Some("invalid_regex") => "popup.invalid_regex",
                            Some("not_ready") => "popup.history_preparing",
                            Some("metadata_too_large") => "popup.history_metadata",
                            _ => "popup.history_error",
                        };
                        if self.compact.error_code.as_deref() != Some("invalid_regex") {
                            ui.label(strings::text(message));
                        }
                    } else if count == 0 {
                        ui.label(strings::text(if searching {
                            "popup.no_results"
                        } else {
                            "popup.empty"
                        }));
                    }
                    let last_result_page = result_page >= result_pages;
                    let history_end =
                        self.compact.done && count > 0 && (!searching || last_result_page);
                    ui.horizontal(|ui| {
                        if searching {
                            previous_page = ui
                                .add_enabled(
                                    result_page > 1,
                                    egui::Button::new(strings::text("popup.previous_page")),
                                )
                                .clicked();
                            next_page = ui
                                .add_enabled(
                                    self.compact.done && !last_result_page,
                                    egui::Button::new(strings::text("popup.next_page")),
                                )
                                .clicked();
                            if self.compact.done && count > 0 {
                                ui.label(
                                    strings::text("popup.result_page")
                                        .replace("{page}", &result_page.to_string())
                                        .replace("{pages}", &result_pages.to_string()),
                                );
                            }
                        } else {
                            first_page = ui
                                .add_enabled(
                                    !self.compact.on_first_page(),
                                    egui::Button::new(strings::text("popup.first_page")),
                                )
                                .clicked();
                            next_page = ui
                                .add_enabled(
                                    !self.compact.loading
                                        && !self.compact.done
                                        && !self.compact.error,
                                    egui::Button::new(strings::text("popup.next_page")),
                                )
                                .clicked();
                        }
                    });
                    #[cfg(test)]
                    let mut history_clip = None;
                    let room = content_bottom - ui.cursor().top();
                    let list_height = room.max(0.0);
                    let mut seen = false;
                    let mut area = egui::ScrollArea::vertical()
                        .animated(false)
                        .min_scrolled_height(0.0)
                        .max_height(list_height)
                        .id_salt("popup_history");
                    if let Some(offset) = scroll.to {
                        area = area.vertical_scroll_offset(offset);
                    }
                    let history_area = area.show(ui, |ui| {
                        #[cfg(test)]
                        {
                            history_clip = Some(ui.clip_rect());
                        }
                        for row in 0..count {
                            let compact = self
                                .vm
                                .compact_rows()
                                .and_then(|rows| rows.get(row))
                                .cloned();
                            let legacy = self.vm.clip_at(row).cloned();
                            let permanent_result =
                                compact.as_ref().is_some_and(|r| r.group.is_some());
                            let Some((clip_id, pinned, preview, label)) = compact
                                .as_ref()
                                .map(|row| {
                                    let preview = row.group.as_ref().map_or_else(
                                        || row.preview.clone(),
                                        |group| format!("[{group}] {}", row.preview),
                                    );
                                    (
                                        row.id,
                                        row.pinned,
                                        preview,
                                        row.display_label(self.preview_width, self.preview_lines),
                                    )
                                })
                                .or_else(|| {
                                    legacy.as_ref().map(|clip| {
                                        (
                                            clip.id,
                                            clip.pinned,
                                            clip.preview.clone(),
                                            popup::history_row_label_cut(
                                                clip,
                                                self.preview_width,
                                                self.preview_lines,
                                            ),
                                        )
                                    })
                                })
                            else {
                                continue;
                            };
                            let selected = self.vm.selected == row;
                            let (truncated, cut) = label;
                            let number = self.marks.number(clip_id);
                            let swatch = compact.as_ref().map_or_else(
                                || legacy.as_ref().and_then(super::colour_ui::legacy_colour),
                                super::colour_ui::compact_colour,
                            );
                            let mut hint = self.vm.row_key_hint(row);
                            if permanent_result {
                                hint = self.macro_row_hint(clip_id, hint);
                            }
                            let response =
                                hinted_row(ui, selected, hint.as_deref(), |ui, color| {
                                    super::marks_ui::mark_number(ui, number, color);
                                    if let Some(row) = &compact {
                                        if row.kind == clipmonger_core::store::CompactKind::Image {
                                            self.compact_thumbnail_slot(
                                                ui,
                                                row,
                                                &mut thumbnail_demand,
                                            );
                                        }
                                    } else if let Some(clip) = &legacy {
                                        if popup::preview_kind(clip) == "popup.kind_image" {
                                            self.thumbnail_slot(ui, clip, &mut thumbnail_demand);
                                        }
                                    }
                                    if let Some(rgba) = swatch {
                                        super::colour_ui::swatch(ui, rgba, color);
                                    }
                                    if let Some(row) = &compact {
                                        file_icon(ui, row, color);
                                    }
                                    // Image rows without text show only the thumbnail.
                                    if !truncated.is_empty() {
                                        row_text(ui, &truncated, color);
                                    }
                                });
                            let image_hash = match (&compact, &legacy) {
                                (Some(row), _)
                                    if row.kind == clipmonger_core::store::CompactKind::Image =>
                                {
                                    Some(row.thumbnail_hash.clone())
                                }
                                (None, Some(clip))
                                    if popup::preview_kind(clip) == "popup.kind_image" =>
                                {
                                    Some(
                                        clip.formats
                                            .iter()
                                            .any(|mime| mime == "image/png")
                                            .then(|| clip.content_hash.clone()),
                                    )
                                }
                                _ => None,
                            };
                            let response = self.row_tooltip(
                                ui,
                                response,
                                RowTip {
                                    id: clip_id,
                                    preview: &preview,
                                    cut,
                                    image: image_hash.as_ref().and_then(Option::as_deref),
                                    swatch,
                                    row: compact.as_ref(),
                                },
                                &mut thumbnail_demand,
                            );
                            seen |= selected && ui.clip_rect().intersects(response.rect);
                            if selected
                                && pending.as_ref().is_some_and(
                                    |(source, selected, selected_id)| {
                                        source.is_none()
                                            && *selected == row
                                            && *selected_id == clip_id
                                    },
                                )
                            {
                                response.scroll_to_me(None);
                            }
                            if let Some(click) = Click::of(&response, discard_clicks) {
                                clicked_row = Some((row, click));
                            }
                            if permanent_result {
                                continue;
                            }
                            let together = number.is_some() && self.marks.len() > 1;
                            let line = Line::Clip {
                                id: clip_id,
                                marked: together,
                            };
                            choice = self
                                .line_menu(&response, line, |app, ui, marked| {
                                    if marked {
                                        return super::marks_ui::marked_menu(
                                            ui,
                                            &mut app.menu,
                                            queue_key,
                                        );
                                    }
                                    let no_text = compact.as_ref().map_or_else(
                                        || {
                                            legacy.as_ref().is_some_and(|clip| {
                                                super::qr_ui::formats_lack_text(&clip.formats)
                                            })
                                        },
                                        super::qr_ui::picture_only,
                                    );
                                    let source = compact.as_ref().map_or_else(
                                        || legacy.as_ref().and_then(|c| c.source_app.as_deref()),
                                        |row| row.facts.source_app.as_deref(),
                                    );
                                    let clip = MenuClip {
                                        id: clip_id,
                                        pinned,
                                        pin_to: !app.vm.is_pinned(clip_id),
                                        no_text,
                                        source,
                                    };
                                    app.clip_menu(ui, &clip)
                                })
                                .or(choice.take());
                        }
                        if history_end {
                            ui.weak(strings::text(if searching {
                                "popup.results_end"
                            } else {
                                "popup.history_end"
                            }));
                        }
                    });
                    self.list_scroll
                        .record(scroll, history_area.state.clamped_offset().y, seen);
                    list_overflow = Some(history_area.content_size.y - room);
                    #[cfg(test)]
                    if let Some(thumbs) = &mut self.thumbnails {
                        thumbs.history_area = Some((
                            history_area
                                .inner_rect
                                .intersect(history_clip.expect("history clip")),
                            history_area.state.clamped_offset(),
                        ));
                    }
                }
            }
            // Under the footer's buttons, which are added later and so win.
            let below = ui.clip_rect();
            let handle = ui.interact(
                egui::Rect::from_min_max(
                    egui::pos2(below.left(), full_rect.bottom() - footer_height),
                    below.max,
                ),
                ui.scope_id().with("popup_drag"),
                egui::Sense::DRAG,
            );
            let mut footer = ui.new_child(egui::UiBuilder::new().id_salt("popup_footer").max_rect(
                egui::Rect::from_min_max(
                    egui::pos2(full_rect.left(), full_rect.bottom() - footer_height),
                    full_rect.max,
                ),
            ));
            // A selectable label would take the drag for itself.
            footer.style_mut().interaction.selectable_labels = false;
            footer_actions = self.render_footer(&mut footer);
            footer_actions.drag = handle.drag_started_by(egui::PointerButton::Primary);
            if handle.hovered() || handle.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            ui.expand_to_include_rect(footer.min_rect());
        });
        if let Some(thumbs) = &mut self.thumbnails {
            thumbs.update(ui.ctx(), thumbnail_demand);
        }
        // A click outside an open menu only closes it. egui also hands it to
        // the widget beneath, and the menu's own entries are none of these.
        // Keyboard and accessibility activation has no pointer click.
        let discard_primary =
            (had_menu || menu_pointer[0]) && ui.input(|input| input.pointer.primary_clicked());
        let discard_middle = (had_menu || menu_pointer[1])
            && ui.input(|input| input.pointer.button_clicked(egui::PointerButton::Middle));
        if discard_primary || discard_middle {
            let discard_row = |click: &mut (usize, Click)| match click.1 {
                Click::Primary { .. } | Click::Triple => discard_primary,
                Click::Middle => discard_middle,
                Click::Activate => had_menu,
            };
            let rows = [
                clicked_row.take_if(discard_row).is_some(),
                clicked_perm_row.take_if(discard_row).is_some(),
                sets_clicks.activate.take_if(discard_row).is_some(),
            ];
            let mut landed = rows.contains(&true);
            if discard_primary || had_menu {
                let footer = Footer {
                    drag: footer_actions.drag,
                    notice_shown: footer_actions.notice_shown,
                    ..Footer::default()
                };
                let footer = std::mem::replace(&mut footer_actions, footer);
                let buttons = [
                    perm_tab_click.take().is_some(),
                    std::mem::take(&mut first_page),
                    std::mem::take(&mut previous_page),
                    std::mem::take(&mut next_page),
                    footer.settings,
                    footer.notice_ok,
                    footer.notice_off,
                    footer.download.is_some(),
                    footer.cancel_queue,
                    footer.clear_refused,
                ];
                landed |= buttons.contains(&true);
            }
            // egui leaves a menu with an open submenu up.
            if landed {
                self.dismiss_menu(ui.ctx());
            }
        }
        // Search results and a list still loading say nothing about the size
        // the clips need.
        if let (Some(overflow), true, false) = (
            list_overflow,
            self.compact.query_is_empty(&query),
            self.compact.loading,
        ) {
            let font = egui::TextStyle::Body.resolve(ui.style());
            let glyph = ui.fonts_mut(|fonts| fonts.glyph_width(&font, 'n'));
            #[allow(clippy::cast_precision_loss)]
            let mut width = self.preview_width as f32 * glyph + FIT_MARGIN;
            // Room for the widest row key, so previews are not cut shorter.
            let hint = (0..10)
                .filter_map(|line| self.vm.row_key_hint(line))
                .map(|hint| hint_galley(ui, &hint).size().x + HINT_GAP)
                .fold(0.0, f32::max);
            width += hint;
            let height = ui.ctx().viewport_rect().height() + overflow;
            self.popup_fit = Some((width, height));
            self.grow_popup(ui.ctx());
        }
        if first_page {
            self.reset_compact(false);
        }
        if self.compact.searching() {
            let page = self.compact.page_index();
            let target = if next_page {
                page.checked_add(1)
            } else if previous_page {
                page.checked_sub(1)
            } else {
                None
            };
            if let Some(rows) = target.and_then(|page| self.compact.turn_results(page)) {
                if let Some(thumbs) = &mut self.thumbnails {
                    thumbs.revoke_visibility();
                }
                self.vm.set_compact_rows(rows);
                self.request_reveal(ui.ctx());
            }
        } else if next_page {
            self.read_next_page();
        }
        if footer_actions.drag {
            self.start_drag(ui.ctx());
        }
        if footer_actions.clear_refused {
            self.send(ipc_bridge::UiCmd::ClearRefused);
        }
        if footer_actions.cancel_queue {
            self.send(ipc_bridge::UiCmd::QueueCancel);
        }
        if footer_actions.notice_shown {
            self.update_notice_seen = true;
        }
        if footer_actions.notice_ok || footer_actions.notice_off {
            self.acknowledge_update_notice(footer_actions.notice_off);
        }
        if let Some(url) = footer_actions.download {
            let _ = crate::opener::open(&url);
        }
        if footer_actions.settings {
            self.open_settings(None);
        }
        if query != self.vm.query {
            self.vm.query.clone_from(&query);
            self.reconcile_query();
            self.request_reveal(ui.ctx());
            // Invalid regex has no scan reply to schedule its status repaint.
            ui.ctx().request_repaint();
        }
        if let Some(tab) = perm_tab_click {
            match tab {
                None => {
                    if let Ok(mut config) = self.config.lock() {
                        config.perm_source = None;
                    }
                    if !self.compact.query_matches(&self.vm.query) {
                        self.reset_compact(false);
                    }
                    self.request_reveal(ui.ctx());
                }
                Some(index) => {
                    if let Ok(mut config) = self.config.lock() {
                        config.perm_vm.select_group(index);
                        config.perm_source = Some(config.perm_vm.active_group);
                        let q = self.compact.effective_query(&self.vm.query);
                        config.perm_vm.clamp_for(q);
                    }
                    self.request_reveal(ui.ctx());
                }
            }
        }
        // A context menu takes over from a click still waiting.
        if ui.input(|input| input.pointer.secondary_clicked()) {
            self.pending_click = None;
        }
        if ui.input(|input| input.pointer.any_click())
            && clicked_perm_row.is_none()
            && clicked_row.is_none()
            && sets_clicks.activate.is_none()
        {
            self.last_row_click = None;
        }
        if let Some((row, click)) = clicked_perm_row {
            self.click_row(ui.ctx(), click, |app| {
                if let Ok(mut config) = app.config.lock() {
                    config.perm_vm.selected = row;
                }
            });
        }
        if let Some((row, click)) = clicked_row {
            self.click_row(ui.ctx(), click, |app| app.vm.selected = row);
        }
        choice = sets_clicks.choice.take().or(choice);
        self.apply_sets_clicks(ui.ctx(), &sets_clicks);
        if let Some(choice) = choice {
            self.apply_choice(choice);
        }
        if self.edit.is_some() || self.menu_size.is_some() {
            self.grow_popup(ui.ctx());
        }
        self.end_menu_pass(ui.ctx());
        self.run_due_click(ui.ctx());
        // The form takes the keys while it is open.
        // Also the pass that closes a form keeps its keys from the list.
        if !editing
            && !making_permanent
            && !deleting
            && !self.marks.asking()
            && self.make_permanent.is_none()
            && !self.qr.visible()
        {
            if had_menu {
                // A choice may have closed the popup.
                self.forget_closing_key(ui.ctx());
            } else {
                self.handle_keys(ui.ctx(), search_focused, delete_free, &events);
            }
        }
        self.last_query.clone_from(&self.vm.query);
    }
}

#[cfg(test)]
mod hint_tests {
    use std::sync::mpsc;

    use super::hinted_row;
    use crate::app::{AppParts, PopupApp, STATUS_PERIOD};
    use crate::runner::WindowKind;
    use crate::theme::ThemeMode;

    /// WCAG contrast ratio of two opaque colours.
    fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
        fn luminance(c: egui::Color32) -> f32 {
            let lin = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        }
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// The key hint of a row and what is behind it, with the pointer on the
    /// row or away from it.
    fn hint_colours(ctx: &egui::Context, hovered: bool) -> (egui::Color32, egui::Color32) {
        let panel = ctx.global_style().visuals.panel_fill;
        let mut found = None;
        for _ in 0..3 {
            let events = hovered
                .then(|| egui::Event::PointerMoved(egui::pos2(100.0, 8.0)))
                .into_iter()
                .collect();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 200.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                hinted_row(ui, false, Some("Ctrl+2"), |ui, _| {
                    ui.label("clip");
                });
            });
            output.textures_delta.clear();
            let mut text = None;
            let mut behind = panel;
            for clipped in &output.shapes {
                match &clipped.shape {
                    egui::Shape::Text(shape) if shape.galley.job.text == "Ctrl+2" => {
                        let own = shape.galley.job.sections[0].format.color;
                        // Blended, as a translucent colour is on screen.
                        text = Some(behind.blend(shape.override_text_color.unwrap_or(own)));
                    }
                    egui::Shape::Rect(rect) if rect.fill != egui::Color32::TRANSPARENT => {
                        behind = rect.fill;
                    }
                    _ => {}
                }
            }
            found = text.map(|text| (text, behind));
        }
        found.expect("the hint is drawn")
    }

    #[test]
    fn a_key_hint_is_readable_in_every_theme() {
        for mode in ThemeMode::ALL {
            let (cmds, _) = mpsc::channel();
            let (_, events) = mpsc::channel();
            let mut app = PopupApp::new(AppParts {
                profile: "hint-rig".into(),
                cmds,
                events,
                tray: Box::new(|_, _| Vec::new()),
                hold: None,
                open: true,
                status_period: STATUS_PERIOD,
                trace: None,
                allow_foreground: Box::new(|| {}),
            });
            app.config().lock().unwrap().theme = mode;
            let ctx = egui::Context::default();
            app.apply_theme(&ctx, WindowKind::Popup);
            for hovered in [false, true] {
                let (text, behind) = hint_colours(&ctx, hovered);
                let ratio = contrast(text, behind);
                assert!(ratio >= 4.5, "{mode:?} hovered {hovered}: {ratio}");
            }
        }
    }
}
