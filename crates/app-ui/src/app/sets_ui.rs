//! The `sets` popup layout (`popup.layout = "sets"`, the default): loading,
//! keys and painting. The state lives in [`crate::clip_sets::ClipSets`].

use uuid::Uuid;

use crate::clip_sets::{Activation, Item};
use crate::{ipc_bridge, keymap, popup, strings};

use super::popup_ui::{hinted_row, list_row, row_text, Click};
use super::PopupApp;

/// Width of the open/closed triangle in front of a header.
const ARROW_SLOT: f32 = 14.0;

/// Whether a line holds a clip, the lines the row keys count.
fn is_clip_line(item: Item) -> bool {
    matches!(
        item,
        Item::Pinned(_) | Item::Clip(_) | Item::Permanent { .. }
    )
}

/// What one pass of the `sets` list asked for.
#[derive(Clone, Default)]
#[allow(clippy::struct_excessive_bools)] // One flag per marked-row menu entry.
pub(super) struct SetsClicks {
    /// "Paste together", "Paste one by one" and "Delete selected" of a
    /// marked row's menu.
    pub(super) paste_together: bool,
    pub(super) queue_marked: bool,
    pub(super) delete_marked: bool,
    /// A line was clicked: its index in the items, and how.
    pub activate: Option<(usize, Click)>,
    /// Pin (`true`) or unpin a clip.
    pub pin: Option<(Uuid, bool)>,
    /// Delete a clip.
    pub delete: Option<Uuid>,
    /// Open the capture rules of this program.
    pub rules: Option<String>,
    /// Open the editor for a clip.
    pub edit: Option<Uuid>,
    /// Copy a clip into a permanent group.
    pub make_permanent: Option<Uuid>,
    /// Run this macro on this clip.
    pub run_macro: Option<(Uuid, Uuid)>,
    /// A plugin's entry of a clip's menu.
    pub(super) plugin: Option<crate::plugin_menu::Pick>,
    /// Export the permanent group of this name alone.
    pub export_group: Option<String>,
    /// Show the text fetched for the context menu.
    pub show_qr: bool,
    pub paste_as: Option<(Uuid, clipmonger_core::text_transform::TextTransform)>,
}

/// Paint a small triangle, pointing down when `open`, in a slot of its own.
fn arrow(ui: &mut egui::Ui, open: bool, color: egui::Color32) {
    let size = egui::vec2(ARROW_SLOT, ui.spacing().interact_size.y);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let c = rect.center();
    let r = 4.0;
    let points = if open {
        vec![
            egui::pos2(c.x - r, c.y - r * 0.6),
            egui::pos2(c.x + r, c.y - r * 0.6),
            egui::pos2(c.x, c.y + r * 0.7),
        ]
    } else {
        vec![
            egui::pos2(c.x - r * 0.6, c.y - r),
            egui::pos2(c.x + r * 0.7, c.y),
            egui::pos2(c.x - r * 0.6, c.y + r),
        ]
    };
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        color,
        egui::Stroke::NONE,
    ));
}

/// The context menu of a permanent group, in either layout.
pub(super) fn group_menu(response: &egui::Response, group: &str, export: &mut Option<String>) {
    response.container_context_menu(|ui| {
        if ui.button(strings::text("popup.export_group")).clicked() {
            *export = Some(group.to_string());
            ui.close();
        }
    });
}

impl PopupApp {
    /// Keep the tabs layout whatever `popup.layout` says (tests of the
    /// tabs layout).
    #[doc(hidden)]
    #[must_use]
    pub fn with_tabs_layout(mut self) -> Self {
        self.layout_pin = Some(false);
        self.sets_layout = false;
        self
    }

    /// Keep the sets layout whatever `popup.layout` says.
    #[doc(hidden)]
    #[must_use]
    pub fn with_sets_layout(mut self) -> Self {
        self.layout_pin = Some(true);
        self.sets_layout = true;
        self
    }

    /// Whether the saved configuration asks for the `sets` layout (the
    /// default, also before the configuration is known).
    fn wants_sets_layout(&self) -> bool {
        self.config.lock().map_or(true, |config| {
            config
                .doc
                .as_ref()
                .and_then(|doc| doc.get("popup.layout"))
                .and_then(serde_json::Value::as_str)
                != Some("tabs")
        })
    }

    /// `popup.clips_per_set`, or the default.
    fn clips_per_set(&self) -> usize {
        self.config
            .lock()
            .ok()
            .and_then(|config| config.doc.as_ref()?.get("popup.clips_per_set")?.as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(15)
    }

    /// Once per pass: follow the layout and set-size settings and the
    /// permanent groups, and load more history when the open set needs it.
    pub(super) fn sync_sets(&mut self) {
        let wanted = self.layout_pin.unwrap_or_else(|| self.wants_sets_layout());
        if wanted != self.sets_layout {
            self.sets_layout = wanted;
            if self.shell.desired().popup_open {
                self.reset_compact(false);
            }
        }
        if !self.sets_layout {
            return;
        }
        self.sets.set_per_set(self.clips_per_set());
        let groups = self.config.lock().map_or_else(
            |_| Vec::new(),
            |mut config| {
                // The permanents live below the history, never in tabs.
                config.perm_source = None;
                config.perm_vm.clip_groups()
            },
        );
        if groups.as_slice() != self.sets.groups() {
            self.sets.set_groups(groups);
        }
        if !self.sets.searching()
            && (self.sets.rows_wanted().is_some() || self.kept.is_some())
            && !self.compact.loading
            && !self.compact.done
        {
            self.compact.next_page();
        }
    }

    /// Take rows from a compact reply: history rows add up, a finished
    /// search shows all of its matches.
    pub(super) fn feed_sets(&mut self, rows: &[popup::CompactRow]) {
        if self.compact.searching() {
            if self.compact.done {
                self.sets.reset(true);
                self.sets.extend(self.compact.all_results().to_vec(), false);
            }
            return;
        }
        self.sets.extend(rows.to_vec(), !self.compact.done);
        let total = self.compact.unpinned_total();
        self.sets.set_total(total);
        self.vm
            .set_history_total(total.map(|t| t + self.sets.pinned_count()));
    }

    /// The effect of activating the selected line.
    pub(super) fn sets_paste_effect(&mut self) -> popup::VmEffect {
        let activation = self.sets.activate_selected();
        self.activation_effect(activation)
    }

    fn activation_effect(&self, activation: Activation) -> popup::VmEffect {
        match activation {
            Activation::None => popup::VmEffect::None,
            Activation::Permanent(id) => popup::VmEffect::ExecPermanent(id),
            Activation::Paste(id) => {
                // A search lists matching permanent clips as rows too.
                let permanent = self
                    .sets
                    .rows()
                    .iter()
                    .any(|row| row.id == id && row.group.is_some());
                if permanent {
                    popup::VmEffect::ExecPermanent(id)
                } else {
                    popup::VmEffect::Paste(id)
                }
            }
        }
    }

    /// The history row of `id`, unless it is a permanent search result.
    fn sets_history_row(&self, id: Uuid) -> Option<&popup::CompactRow> {
        self.sets
            .rows()
            .iter()
            .find(|row| row.id == id && row.group.is_none())
    }

    /// Apply a popup key action to the `sets` layout.
    pub(super) fn sets_action(&mut self, action: keymap::Action) -> popup::VmEffect {
        use keymap::Action;
        match action {
            Action::NavigateUp => self.sets.move_by(-1),
            Action::NavigateDown => self.sets.move_by(1),
            Action::PageUp => self.sets.turn_set(false),
            Action::PageDown => self.sets.turn_set(true),
            Action::Home => self.sets.select_end(false),
            Action::End => self.sets.select_end(true),
            Action::Paste => {
                self.sets_reveal = true;
                return self.sets_paste_effect();
            }
            Action::PasteInto => {
                return match self.sets_action(Action::Paste) {
                    popup::VmEffect::Paste(id) => popup::VmEffect::PastePlain(id),
                    effect => effect,
                };
            }
            Action::Row(n) => {
                let items = self.sets.items();
                let line = items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| is_clip_line(**item))
                    .nth(usize::from(n.saturating_sub(1)));
                let Some((index, _)) = line else {
                    return popup::VmEffect::None;
                };
                self.sets_reveal = true;
                let activation = self.sets.activate(&items, index);
                return self.activation_effect(activation);
            }
            Action::Dismiss => return popup::VmEffect::Dismiss,
            Action::Refresh => return popup::VmEffect::Refresh,
            Action::Remove => {
                return self
                    .sets
                    .selected_clip()
                    .filter(|id| self.sets_history_row(*id).is_some())
                    .map_or(popup::VmEffect::None, popup::VmEffect::Remove);
            }
            Action::Pin => {
                if let Some(row) = self
                    .sets
                    .selected_clip()
                    .and_then(|id| self.sets_history_row(id))
                {
                    let cmd = ipc_bridge::UiCmd::PinClip(row.id, !row.pinned);
                    self.send(cmd);
                }
                return popup::VmEffect::None;
            }
            Action::GroupTab(n) => self.sets.toggle_group(usize::from(n.saturating_sub(1))),
            Action::TypeChar(c) => {
                self.vm.query.push(c);
                return popup::VmEffect::None;
            }
            Action::Edit => {
                return self
                    .sets
                    .selected_clip()
                    .filter(|id| self.sets_history_row(*id).is_some())
                    .map_or(popup::VmEffect::None, popup::VmEffect::Edit);
            }
            Action::Select | Action::None => return popup::VmEffect::None,
        }
        self.sets_reveal = true;
        popup::VmEffect::None
    }

    /// Header text of clip set `set`.
    fn set_header_text(&self, set: usize) -> String {
        let (first, last) = self.sets.set_range(set);
        strings::text("popup.clip_set")
            .replace("{first}", &first.to_string())
            .replace("{last}", &last.to_string())
    }

    /// Paint the `sets` list into `ui`, ending at `bottom`, and report what
    /// was clicked. Returns the list content's height minus the room for it,
    /// which is negative when what stands above the list passes `bottom`.
    #[allow(clippy::too_many_lines)]
    pub(super) fn render_sets(
        &mut self,
        ui: &mut egui::Ui,
        bottom: f32,
        demand: &mut Vec<crate::thumbnail_worker::Key>,
        clicks: &mut SetsClicks,
    ) -> f32 {
        let items = self.sets.items();
        let selected = self.sets.selected_index(&items);
        let loose = self.sets.rows().iter().any(|row| !row.pinned);
        let scroll = self.scroll_frame(loose, self.sets.rows().is_empty());
        let asked = std::mem::take(&mut self.sets_reveal);
        let reveal = scroll.reveal.unwrap_or(asked);
        let mut seen = false;
        if items.is_empty() && !self.compact.loading {
            ui.label(strings::text(if self.sets.searching() {
                "popup.no_results"
            } else {
                "popup.empty"
            }));
        }
        let macros = self
            .config
            .lock()
            .map(|config| config.perm_vm.macro_ids())
            .unwrap_or_default();
        // Measured after the empty list's line, which takes room too.
        let room = bottom - ui.cursor().top();
        let mut area = egui::ScrollArea::vertical()
            .animated(false)
            .min_scrolled_height(0.0)
            .max_height(room.max(0.0))
            .id_salt("popup_sets");
        if let Some(offset) = scroll.to {
            area = area.vertical_scroll_offset(offset);
        }
        let area = area.show(ui, |ui| {
            let mut clip_lines = 0;
            for (index, item) in items.iter().copied().enumerate() {
                let is_selected = selected == Some(index);
                let hint = if is_clip_line(item) {
                    clip_lines += 1;
                    self.vm.row_key_hint(clip_lines - 1)
                } else {
                    None
                };
                let response = match item {
                    Item::Pinned(row) | Item::Clip(row) => {
                        let Some(row) = self.sets.rows().get(row).cloned() else {
                            continue;
                        };
                        // Clips of a set sit under its header's text.
                        let indent = matches!(item, Item::Clip(_));
                        self.paint_set_clip(
                            ui,
                            &row,
                            indent,
                            is_selected,
                            hint.as_deref(),
                            demand,
                            clicks,
                        )
                    }
                    Item::SetHeader(set) => {
                        let open = set == self.sets.open_set();
                        let text = self.set_header_text(set);
                        list_row(ui, is_selected, |ui, color| {
                            arrow(ui, open, color);
                            ui.add(
                                egui::Label::new(egui::RichText::new(text).color(color).strong())
                                    .selectable(false),
                            );
                        })
                    }
                    Item::Loading => {
                        ui.weak(strings::text("popup.loading"));
                        continue;
                    }
                    Item::Separator => {
                        ui.separator();
                        continue;
                    }
                    Item::GroupHeader(group) => {
                        let open = self.sets.open_group() == Some(group);
                        let Some(entry) = self.sets.groups().get(group) else {
                            continue;
                        };
                        let text = format!("{} ({})", entry.name, entry.clips.len());
                        let response = list_row(ui, is_selected, |ui, color| {
                            arrow(ui, open, color);
                            ui.add(
                                egui::Label::new(egui::RichText::new(text).color(color).strong())
                                    .selectable(false),
                            );
                        });
                        group_menu(&response, &entry.name, &mut clicks.export_group);
                        response
                    }
                    Item::Permanent { group, clip } => {
                        let Some((id, name)) = self
                            .sets
                            .groups()
                            .get(group)
                            .and_then(|g| g.clips.get(clip))
                            .cloned()
                        else {
                            continue;
                        };
                        let hint = strings::macro_hint(macros.contains(&id), hint);
                        hinted_row(ui, is_selected, hint.as_deref(), |ui, color| {
                            ui.add_space(ARROW_SLOT);
                            row_text(ui, &name, color);
                        })
                    }
                };
                seen |= is_selected && ui.clip_rect().intersects(response.rect);
                if is_selected && reveal {
                    response.scroll_to_me(None);
                }
                if let Some(click) = Click::of(&response) {
                    clicks.activate = Some((index, click));
                }
            }
        });
        self.list_scroll
            .record(scroll, area.state.clamped_offset().y, seen);
        area.content_size.y - room
    }

    /// One history clip line: thumbnail, cut preview, hover and menu.
    #[allow(clippy::too_many_arguments)] // One line's state and its outputs.
    fn paint_set_clip(
        &mut self,
        ui: &mut egui::Ui,
        row: &popup::CompactRow,
        indent: bool,
        selected: bool,
        hint: Option<&str>,
        demand: &mut Vec<crate::thumbnail_worker::Key>,
        clicks: &mut SetsClicks,
    ) -> egui::Response {
        let preview = row.group.as_ref().map_or_else(
            || row.preview.clone(),
            |group| format!("[{group}] {}", row.preview),
        );
        let (truncated, cut) = row.display_label(self.preview_width, self.preview_lines);
        // A search lists permanent clips as rows too.
        let marked = row
            .group
            .is_some()
            .then(|| self.macro_row_hint(row.id, hint.map(str::to_owned)));
        let hint = marked.as_ref().map_or(hint, Option::as_deref);
        let image = row.kind == clipmonger_core::store::CompactKind::Image;
        let swatch = super::colour_ui::compact_colour(row);
        let number = self.marks.number(row.id);
        let response = hinted_row(ui, selected, hint, |ui, color| {
            if indent {
                ui.add_space(ARROW_SLOT);
            }
            super::marks_ui::mark_number(ui, number, color);
            if image {
                self.compact_thumbnail_slot(ui, row, demand);
            } else if let Some(rgba) = swatch {
                super::colour_ui::swatch(ui, rgba, color);
            }
            super::popup_ui::file_icon(ui, row, color);
            if !truncated.is_empty() {
                row_text(ui, &truncated, color);
            }
        });
        let response = self.row_tooltip(
            ui,
            response,
            super::popup_ui::RowTip {
                id: row.id,
                preview: &preview,
                cut,
                image: row.thumbnail_hash.as_deref().filter(|_| image),
                swatch,
                row: Some(row),
            },
            demand,
        );
        if row.group.is_none() {
            let together = number.is_some() && self.marks.len() > 1;
            let queue_key = together && self.queue_key_set();
            response.container_context_menu(|ui| {
                if together {
                    super::marks_ui::marked_menu(
                        ui,
                        queue_key,
                        &mut clicks.paste_together,
                        &mut clicks.queue_marked,
                        &mut clicks.delete_marked,
                    );
                    return;
                }
                let pin_label = strings::text(if row.pinned {
                    "popup.unpin"
                } else {
                    "popup.pin"
                });
                if ui.button(pin_label).clicked() {
                    clicks.pin = Some((row.id, !row.pinned));
                    ui.close();
                }
                if ui.button(strings::text("popup.edit")).clicked() {
                    clicks.edit = Some(row.id);
                    ui.close();
                }
                if ui.button(strings::text("popup.make_permanent")).clicked() {
                    clicks.make_permanent = Some(row.id);
                    ui.close();
                }
                clicks.run_macro = self.macro_menu(ui, row.id).or(clicks.run_macro);
                clicks.show_qr |= self.qr_menu_item(ui, row.id, super::qr_ui::picture_only(row));
                clicks.paste_as = self.paste_as_menu(ui, row.id).or(clicks.paste_as);
                let source = row.facts.source_app.as_deref();
                clicks.rules = super::rules_ui::menu_item(ui, source).or(clicks.rules.take());
                if ui.button(strings::text("popup.delete")).clicked() {
                    clicks.delete = Some(row.id);
                    ui.close();
                }
                clicks.plugin = self.plugin_menu(ui, row.id).or(clicks.plugin.take());
            });
        }
        response
    }

    /// Act on what the `sets` list reported.
    pub(super) fn apply_sets_clicks(&mut self, ctx: &egui::Context, clicks: SetsClicks) {
        if let Some((index, click)) = clicks.activate {
            self.drop_place();
            // A Ctrl or Shift click never ends in a paste, whatever it hit.
            if ctx.input(|input| input.modifiers.command || input.modifiers.shift) {
                self.cycle = super::HotkeyCycle::Off;
            }
            let items = self.sets.items();
            if items.get(index).copied().is_some_and(is_clip_line) {
                self.click_row(ctx, click, |app| app.sets.select(&items, index));
            } else if click != Click::Middle {
                // Headers open and close on a single click.
                self.pending_click = None;
                let activation = self.sets.activate(&items, index);
                let effect = self.activation_effect(activation);
                self.apply_effect(effect);
            }
        }
        if let Some((id, pinned)) = clicks.pin {
            self.send(ipc_bridge::UiCmd::PinClip(id, pinned));
        }
        if let Some(id) = clicks.delete {
            self.send(ipc_bridge::UiCmd::DeleteClip(id));
        }
        if let Some(name) = clicks.export_group {
            self.open_group_export(&name);
        }
        if clicks.show_qr {
            self.open_qr();
        }
        if let Some((id, transform)) = clicks.paste_as {
            self.pick_transformed(id, transform);
        }
        if let Some(program) = clicks.rules {
            self.open_program_rules(program);
        }
        if let Some(id) = clicks.make_permanent {
            self.open_make_permanent(id);
        }
        if let Some(id) = clicks.edit {
            self.open_editor(id);
        }
        if let Some((id, clip)) = clicks.run_macro {
            self.pick_macro(id, clip);
        }
        if let Some(pick) = clicks.plugin {
            self.pick_plugin(pick);
        }
    }
}

/// The "Make permanent…" form: which clip, and the group and name typed.
#[derive(Debug)]
pub(super) struct MakePermanent {
    clip: Uuid,
    group: String,
    name: String,
    error: Option<String>,
    /// The request is out; Save waits for its answer.
    sending: bool,
    /// Give the name field the keyboard focus on the next pass.
    focus: bool,
}

/// The longest default name taken from a clip's preview, in characters.
const DEFAULT_NAME_CHARS: usize = 40;

impl PopupApp {
    /// Open the form for `clip`: the name defaults to the title or the
    /// preview's first line, the group to the first permanent group.
    pub(super) fn open_make_permanent(&mut self, clip: Uuid) {
        let preview = self
            .sets
            .rows()
            .iter()
            .find(|row| row.id == clip)
            .or_else(|| {
                self.vm
                    .compact_rows()
                    .and_then(|rows| rows.iter().find(|row| row.id == clip))
            })
            .map(|row| row.title.clone().unwrap_or_else(|| row.preview.clone()))
            .unwrap_or_default();
        let name: String = preview
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .chars()
            .take(DEFAULT_NAME_CHARS)
            .collect();
        let group = self
            .config
            .lock()
            .ok()
            .and_then(|config| config.perm_vm.group_names().into_iter().next())
            .unwrap_or_else(|| strings::text("popup.make_permanent_group_default").to_string());
        self.make_permanent = Some(MakePermanent {
            clip,
            group,
            name,
            error: None,
            sending: false,
            focus: true,
        });
    }

    /// The daemon answered the form's request.
    pub(super) fn make_permanent_done(&mut self, error: Option<String>) {
        match error {
            None => {
                self.make_permanent = None;
                self.send(ipc_bridge::UiCmd::ListPermanents);
                self.send(ipc_bridge::UiCmd::PermGroups);
            }
            Some(message) => {
                if let Some(form) = &mut self.make_permanent {
                    form.error = Some(message);
                    form.sending = false;
                }
            }
        }
    }

    /// Paint the form in place of the list. Escape or Cancel closes it;
    /// Enter in a field or Save sends it.
    pub(super) fn render_make_permanent(&mut self, ui: &mut egui::Ui) {
        let groups = self
            .config
            .lock()
            .map(|config| config.perm_vm.group_names())
            .unwrap_or_default();
        let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
        let Some(form) = &mut self.make_permanent else {
            return;
        };
        let mut save = false;
        let mut cancel = escape;
        ui.strong(strings::text("popup.make_permanent_title"));
        egui::Grid::new("make_permanent_form")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(strings::text("popup.make_permanent_group"));
                let group = ui.text_edit_singleline(&mut form.group);
                save |= group.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.end_row();
                ui.label(strings::text("popup.make_permanent_name"));
                let name = ui.text_edit_singleline(&mut form.name);
                if std::mem::take(&mut form.focus) {
                    name.request_focus();
                }
                save |= name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.end_row();
            });
        if !groups.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for name in &groups {
                    if ui.selectable_label(form.group == *name, name).clicked() {
                        form.group.clone_from(name);
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            let ready =
                !form.sending && !form.group.trim().is_empty() && !form.name.trim().is_empty();
            save &= ready;
            if ui
                .add_enabled(
                    ready,
                    egui::Button::new(strings::text("popup.make_permanent_save")),
                )
                .clicked()
            {
                save = true;
            }
            if ui
                .button(strings::text("popup.make_permanent_cancel"))
                .clicked()
            {
                cancel = true;
            }
        });
        if let Some(error) = &form.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if cancel {
            self.make_permanent = None;
            if escape {
                self.qr.hold_escape();
            }
        } else if save {
            form.sending = true;
            form.error = None;
            let cmd = ipc_bridge::UiCmd::PermFromClip(
                form.clip,
                form.group.trim().to_string(),
                form.name.trim().to_string(),
            );
            self.send(cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::super::{AppParts, PopupApp, STATUS_PERIOD};
    use crate::clip_sets::Item;
    use crate::ipc_bridge::{CompactRequest, UiCmd, UiEvent};
    use crate::runner::App as _;
    use crate::{keymap, popup};

    fn rig() -> (PopupApp, mpsc::Receiver<UiCmd>) {
        let (cmds, cmd_rx) = mpsc::channel();
        let (_events_tx, events) = mpsc::channel();
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("sets-rig"),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: true,
            status_period: STATUS_PERIOD,
            trace: None,
            allow_foreground: Box::new(|| {}),
        })
        .with_sets_layout();
        (app, cmd_rx)
    }

    fn compact_request(rx: &mpsc::Receiver<UiCmd>) -> CompactRequest {
        // The latest request is the live one; earlier ones are stale.
        std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(10)).ok())
            .filter_map(|cmd| match cmd {
                UiCmd::CompactHistory(tag) => Some(tag),
                _ => None,
            })
            .last()
            .expect("a history.compact request")
    }

    fn row(n: u128, pinned: bool) -> serde_json::Value {
        serde_json::json!({
            "id": uuid::Uuid::from_u128(n).to_string(), "pinned": pinned,
            "last_used_ms": 1, "preview": format!("clip {n}"),
            "preview_truncated": false, "kind": "text", "thumbnail_hash": null
        })
    }

    fn reply(
        tag: &CompactRequest,
        rows: &[serde_json::Value],
        done: bool,
        total: Option<u64>,
    ) -> UiEvent {
        let mut body = serde_json::json!({
            "owner": tag.params.owner, "generation": tag.params.generation,
            "rows": rows, "cursor": if done { serde_json::Value::Null } else { "next".into() },
            "done": done, "bytes_read": 0, "candidates": 1
        });
        if let Some(total) = total {
            body["unpinned_total"] = total.into();
        }
        UiEvent::CompactHistory(tag.clone(), Ok(body))
    }

    fn has_red_swatch(shape: &egui::Shape) -> bool {
        match shape {
            egui::Shape::Rect(rect) => {
                rect.fill == egui::Color32::RED
                    && (rect.rect.width() - rect.rect.height()).abs() < f32::EPSILON
                    && rect.rect.width() > 5.0
            }
            egui::Shape::Vec(shapes) => shapes.iter().any(has_red_swatch),
            _ => false,
        }
    }

    #[test]
    fn colour_rows_in_both_layouts_parse_raw_complete_text() {
        for tabs in [false, true] {
            for (raw, kind, capped, expected) in [
                ("#ff0000".to_owned(), "text", false, true),
                (" \t#ff0000 ".to_owned(), "text", false, true),
                ("rgb(255, 0, 0)".to_owned(), "html", false, true),
                ("#ff0000 extra".to_owned(), "text", false, false),
                ("#ff0000\n".to_owned(), "text", false, true),
                ("\r\n#ff0000\r\n".to_owned(), "text", false, true),
                ("#ff0000\n#000000".to_owned(), "text", false, false),
                ("#ff0000".to_owned(), "text", true, false),
                (format!("{}#ff0000", " ".repeat(193)), "text", false, false),
                ("#ff0000".to_owned(), "file", false, false),
                ("#ff0000".to_owned(), "image", false, false),
            ] {
                let (mut app, rx) = rig();
                if tabs {
                    app = app.with_tabs_layout();
                }
                // The raw colour remains recognisable even when the visible label is cut.
                app.preview_width = 4;
                let first = compact_request(&rx);
                let mut item = row(1, false);
                item["preview"] = raw.clone().into();
                item["kind"] = kind.into();
                item["preview_truncated"] = capped.into();
                app.on_bridge(reply(&first, &[item], true, Some(1)));
                let ctx = egui::Context::default();
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    app.ui(ui, crate::runner::WindowKind::Popup);
                });
                output.textures_delta.clear();
                assert_eq!(
                    output.shapes.iter().any(|s| has_red_swatch(&s.shape)),
                    expected,
                    "tabs={tabs}, raw={raw:?}, kind={kind}, capped={capped}"
                );
                assert_eq!(app.vm.compact_rows().unwrap()[0].preview, raw);
            }
        }
    }

    #[test]
    fn colour_permanent_search_rows_draw_no_swatch_in_both_layouts() {
        for tabs in [false, true] {
            let (mut app, rx) = rig();
            if tabs {
                app = app.with_tabs_layout();
            }
            let first = compact_request(&rx);
            let mut item = row(1, false);
            item["preview"] = "#ff0000".into();
            app.on_bridge(reply(&first, &[item], true, Some(1)));
            let mut rows = app.vm.compact_rows().unwrap().to_vec();
            rows[0].group = Some("Design".into());
            app.vm.set_compact_rows(rows.clone());
            app.sets.reset(true);
            app.sets.extend(rows, false);
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                app.ui(ui, crate::runner::WindowKind::Popup);
            });
            output.textures_delta.clear();
            let labels = whitespace_labels(&output.shapes);
            assert!(labels.iter().any(|label| label == "[Design] #ff0000"));
            assert!(
                !output.shapes.iter().any(|s| has_red_swatch(&s.shape)),
                "tabs={tabs}"
            );
        }
    }

    #[test]
    fn colour_hover_keeps_full_text_when_cut_in_both_layouts() {
        let raw = "rgba(255, 0, 0, 0.5)";
        let value = "#FF000080 · rgba(255, 0, 0, 0.5)";
        for tabs in [false, true] {
            for width in [4, 512] {
                let (mut app, rx) = rig();
                if tabs {
                    app = app.with_tabs_layout();
                }
                app.preview_width = width;
                let first = compact_request(&rx);
                let mut item = row(1, false);
                item["preview"] = raw.into();
                app.on_bridge(reply(&first, &[item], true, Some(1)));
                let ctx = egui::Context::default();
                ctx.all_styles_mut(|style| style.interaction.tooltip_delay = 0.0);
                let mut position = None;
                let mut labels = Vec::new();
                for time in [0.0, 0.5, 1.0, 1.5] {
                    let mut input = egui::RawInput {
                        time: Some(time),
                        ..Default::default()
                    };
                    if let Some(position) = position {
                        input.events.push(egui::Event::PointerMoved(position));
                    }
                    let mut output = ctx.run_ui(input, |ui| {
                        app.ui(ui, crate::runner::WindowKind::Popup);
                    });
                    output.textures_delta.clear();
                    if position.is_none() {
                        position = output.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Text(text) if text.galley.text().starts_with("rgb") => {
                                Some(text.pos + text.galley.size() / 2.0)
                            }
                            _ => None,
                        });
                        assert!(position.is_some(), "colour row was rendered");
                    }
                    labels = whitespace_labels(&output.shapes);
                }
                let expected = if width == 4 {
                    format!("{raw}\n{value}")
                } else {
                    value.to_owned()
                };
                assert!(
                    labels.contains(&expected),
                    "tabs={tabs}, width={width}: {labels:?}"
                );
            }
        }
    }

    #[test]
    fn colour_legacy_rows_use_complete_text_and_keep_paste_contents() {
        for (raw, full, expected) in [
            ("#ff0000", "#ff0000", true),
            (" \t#ff0000 ", " \t#ff0000 ", true),
            ("#ff0000", "#ff0000 extra", false),
        ] {
            let (app, _rx) = rig();
            let mut app = app.with_tabs_layout();
            app.vm
                .set_clips(vec![serde_json::from_value(serde_json::json!({
                    "id": uuid::Uuid::from_u128(1), "created_ms": 1,
                    "source_os": "test", "preview": raw, "search_text": full,
                    "formats": ["text/plain"], "rev": {"wall_ms": 1, "dev": "test"}
                }))
                .unwrap()]);
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                app.ui(ui, crate::runner::WindowKind::Popup);
            });
            output.textures_delta.clear();
            assert_eq!(
                output.shapes.iter().any(|s| has_red_swatch(&s.shape)),
                expected
            );
            assert_eq!(app.vm.clips()[0].preview, raw);
            assert_eq!(app.vm.clips()[0].search_text, full);
        }
    }

    #[test]
    fn whitespace_rows_in_both_layouts_preserve_preview() {
        fn has_label(shape: &egui::Shape, label: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.text() == label,
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_label(shape, label)),
                _ => false,
            }
        }
        for tabs in [false, true] {
            let (mut app, rx) = rig();
            if tabs {
                app = app.with_tabs_layout();
            }
            let first = compact_request(&rx);
            let raw = " \tfoo bar \n";
            let mut item = row(1, false);
            item["preview"] = raw.into();
            app.on_bridge(reply(&first, &[item], true, Some(1)));
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                app.ui(ui, crate::runner::WindowKind::Popup);
            });
            output.textures_delta.clear();
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|shape| has_label(&shape.shape, "·→foo bar·↵")),
                "tabs={tabs}"
            );
            assert_eq!(app.vm.compact_rows().unwrap()[0].preview, raw);
        }
    }

    #[test]
    fn whitespace_legacy_rows_render_marks_and_hide_blank_picture_text() {
        let (app, _rx) = rig();
        let mut app = app.with_tabs_layout();
        app.preview_width = 512;
        let capped = format!(" {} ", "x".repeat(198));
        let cases = [
            (" \tfoo bar \n", " \tfoo bar \n", vec!["text/plain"]),
            (" \t\n\u{200b}\u{feff}", "", vec!["image/png", "text/plain"]),
            (" picture ", " picture ", vec!["image/png", "text/plain"]),
            (
                capped.as_str(),
                &format!("{capped}rest"),
                vec!["text/plain"],
            ),
        ];
        let clips = cases
            .iter()
            .enumerate()
            .map(|(index, (preview, full, formats))| {
                serde_json::from_value(serde_json::json!({
                    "id": uuid::Uuid::from_u128(index as u128 + 1),
                    "created_ms": 1, "source_os": "test", "preview": preview,
                    "search_text": full, "formats": formats,
                    "rev": {"wall_ms": 1, "dev": "test"}
                }))
                .unwrap()
            })
            .collect();
        app.vm.set_clips(clips);
        assert!(app.vm.compact_rows().is_none());
        assert_eq!(app.vm.visible().len(), 4);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.ui(ui, crate::runner::WindowKind::Popup);
        });
        output.textures_delta.clear();
        let labels = whitespace_labels(&output.shapes);
        for expected in [
            "·→foo bar·↵".to_owned(),
            "·picture·".to_owned(),
            format!("·{}", &capped[1..]),
        ] {
            assert!(
                labels.contains(&expected),
                "missing {expected:?}: {labels:?}"
            );
        }
        assert!(
            !labels.iter().any(|label| label.starts_with("·→↵")),
            "{labels:?}"
        );
        for (clip, (preview, full, _)) in app.vm.clips().iter().zip(cases) {
            assert_eq!(clip.preview, preview);
            assert_eq!(clip.search_text, full);
        }
    }

    fn whitespace_labels(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn collect(shape: &egui::Shape, labels: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => labels.push(text.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, labels);
                    }
                }
                _ => {}
            }
        }
        let mut labels = Vec::new();
        for shape in shapes {
            collect(&shape.shape, &mut labels);
        }
        labels
    }

    fn whitespace_compact_row_labels(
        tabs: bool,
        item: serde_json::Value,
        group: Option<&str>,
        width: u32,
    ) -> Vec<String> {
        let (mut app, rx) = rig();
        if tabs {
            app = app.with_tabs_layout();
        }
        app.preview_width = width;
        let first = compact_request(&rx);
        app.on_bridge(reply(&first, &[item], true, Some(1)));
        if let Some(group) = group {
            let mut rows = app.vm.compact_rows().unwrap().to_vec();
            rows[0].group = Some(group.to_owned());
            app.vm.set_compact_rows(rows.clone());
            app.sets.reset(true);
            app.sets.extend(rows, false);
        }
        let raw = app.vm.compact_rows().unwrap()[0].preview.clone();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.ui(ui, crate::runner::WindowKind::Popup);
        });
        output.textures_delta.clear();
        assert_eq!(app.vm.compact_rows().unwrap()[0].preview, raw);
        whitespace_labels(&output.shapes)
    }

    #[test]
    fn whitespace_permanent_search_rows_mark_preview_before_prefix() {
        for tabs in [false, true] {
            let mut item = row(1, false);
            item["preview"] = " \tfoo ".into();
            let labels = whitespace_compact_row_labels(tabs, item.clone(), Some("Group"), 80);
            assert!(
                labels.iter().any(|label| label == "[Group] ·→foo·"),
                "tabs={tabs}: {labels:?}"
            );
            let labels = whitespace_compact_row_labels(tabs, item, Some("Group"), 12);
            assert!(
                labels.iter().any(|label| label == "[Group] ·→f…"),
                "tabs={tabs}: {labels:?}"
            );
        }
    }

    #[test]
    fn whitespace_picture_rows_show_only_thumbnail_for_blank_text() {
        for tabs in [false, true] {
            let mut item = row(1, false);
            item["preview"] = " \t\n".into();
            item["kind"] = "image".into();
            item["thumbnail_hash"] = "a".repeat(64).into();
            let labels = whitespace_compact_row_labels(tabs, item.clone(), None, 80);
            assert!(
                !labels.iter().any(|label| label == "·→↵"),
                "tabs={tabs}: {labels:?}"
            );
            item["preview"] = " foo ".into();
            let labels = whitespace_compact_row_labels(tabs, item, None, 80);
            assert!(
                labels.iter().any(|label| label == "·foo·"),
                "tabs={tabs}: {labels:?}"
            );
        }
    }

    #[test]
    fn whitespace_capped_rows_do_not_mark_a_false_end() {
        for tabs in [false, true] {
            for truncated in [false, true] {
                let mut item = row(1, false);
                let raw = if truncated {
                    " short ".to_string()
                } else {
                    format!(" {} ", "x".repeat(198))
                };
                item["preview"] = raw.clone().into();
                item["preview_truncated"] = truncated.into();
                let labels = whitespace_compact_row_labels(tabs, item, None, 512);
                let expected = format!("·{}", &raw[1..]);
                assert!(
                    labels.contains(&expected),
                    "tabs={tabs}, truncated={truncated}: {labels:?}"
                );
            }
        }
    }

    #[test]
    fn sets_layout_shows_no_loading_line_for_an_invalid_regex() {
        let (mut app, _rx) = rig();
        app.on_bridge(UiEvent::Config(
            serde_json::json!({"popup":{"search_mode":"regex"}}),
        ));
        app.vm.query = "(a".into();
        app.reset_compact(false);
        app.sync_sets();
        assert!(app.compact.error, "an invalid pattern is never scanned");
        assert!(
            !app.sets.items().contains(&Item::Loading),
            "{:?}",
            app.sets.items()
        );
    }

    #[test]
    fn sets_layout_lists_pinned_first_and_loads_the_open_set() {
        // Opening the popup sent the first request.
        let (mut app, rx) = rig();
        let first = compact_request(&rx);
        assert!(
            first.params.pinned_first,
            "the sets layout asks for pinned rows first"
        );
        let mut rows = vec![row(1, true), row(2, true)];
        rows.extend((101..104).map(|n| row(n, false)));
        app.on_bridge(reply(&first, &rows, false, Some(20)));
        assert_eq!(app.sets.pinned_count(), 2);
        assert_eq!(app.sets.set_count(), 2, "20 clips in sets of 15");
        assert!(
            app.vm.status_line().starts_with("22 "),
            "{}",
            app.vm.status_line()
        );
        app.sync_sets();
        let more = app.compact.command().expect("the open set is not full yet");
        let UiCmd::CompactHistory(more) = more else {
            panic!("expected a compact request");
        };
        app.on_bridge(reply(
            &more,
            &(104..121).map(|n| row(n, false)).collect::<Vec<_>>(),
            true,
            None,
        ));
        let items = app.sets.items();
        assert_eq!(items[0], Item::Pinned(0));
        assert_eq!(items[3], Item::SetHeader(0));
        assert_eq!(
            items
                .iter()
                .filter(|item| matches!(item, Item::Clip(_)))
                .count(),
            15
        );
        assert_eq!(
            app.sets_action(keymap::Action::Paste),
            popup::VmEffect::Paste(uuid::Uuid::from_u128(101)),
            "Enter pastes the newest clip"
        );
        app.sets_action(keymap::Action::PageDown);
        assert_eq!(app.sets.open_set(), 1);
        assert_eq!(
            app.sets.selected_clip(),
            Some(uuid::Uuid::from_u128(116)),
            "set 2 starts at the 16th clip"
        );
    }

    /// Render the sets layout to `$CLIPMONGER_SNAPSHOT_DIR/sets-layout.png`
    /// for a look (`cargo test -p clipmonger-app-ui sets_layout_snapshot
    /// -- --ignored`).
    #[test]
    #[ignore = "writes a picture for manual review"]
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn sets_layout_snapshot() {
        let Ok(dir) = std::env::var("CLIPMONGER_SNAPSHOT_DIR") else {
            return;
        };
        let (mut app, rx) = rig();
        let first = compact_request(&rx);
        let mut rows = vec![row(1, true), row(2, true)];
        rows.extend((101..121).map(|n| row(n, false)));
        app.on_bridge(reply(&first, &rows, true, Some(20)));
        if let Ok(mut config) = app.config.lock() {
            config.perm_vm.apply_groups(&serde_json::json!({"groups": [
                {"name": "Work", "system": false, "count": 2},
                {"name": "Personal", "system": false, "count": 1}
            ]}));
            config.perm_vm.apply_list(&serde_json::json!({"permanents": [
                {"id": uuid::Uuid::from_u128(900).to_string(), "group": "Work", "name": "Signature", "kind": "Paste", "body": "x", "rev": {"wall_ms": 1, "dev": "d", "ctr": 1}},
                {"id": uuid::Uuid::from_u128(901).to_string(), "group": "Work", "name": "Address", "kind": "Paste", "body": "x", "rev": {"wall_ms": 1, "dev": "d", "ctr": 1}},
                {"id": uuid::Uuid::from_u128(902).to_string(), "group": "Personal", "name": "Bank", "kind": "Paste", "body": "x", "rev": {"wall_ms": 1, "dev": "d", "ctr": 1}}
            ]}));
        }
        let ctx = egui::Context::default();
        let mut raster = crate::runner::render::Rasterizer::new();
        let (width, height) = (480usize, 900usize);
        let mut pixels = vec![0u32; width * height];
        for pass in 0..3 {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width as f32, height as f32),
                )),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .focused = Some(true);
            let output = ctx.run_ui(input, |ui| {
                app.logic(ui.ctx(), crate::runner::WindowKind::Popup);
                app.ui(ui, crate::runner::WindowKind::Popup);
            });
            if pass == 1 {
                app.sets.toggle_group(0);
            }
            let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
            raster.hold(output.textures_delta);
            pixels.fill(0);
            assert!(raster.paint(
                &mut pixels,
                width as u32,
                height as u32,
                output.pixels_per_point,
                egui::Color32::BLACK,
                &primitives
            ));
        }
        let rgba: Vec<u8> = pixels
            .iter()
            .flat_map(|p| {
                let [a, r, g, b] = p.to_be_bytes();
                [r, g, b, if a == 0 { 255 } else { a }]
            })
            .collect();
        image::save_buffer(
            std::path::Path::new(&dir).join("sets-layout.png"),
            &rgba,
            width as u32,
            height as u32,
            image::ColorType::Rgba8,
        )
        .unwrap();
    }

    #[test]
    fn escape_closes_the_make_permanent_form_and_then_the_popup() {
        let (mut app, _cmds) = rig();
        let ctx = egui::Context::default();
        let frame = |app: &mut PopupApp, escape: Option<bool>| {
            let events = escape
                .map(|pressed| egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .into_iter()
                .collect();
            let raw = egui::RawInput {
                events,
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                app.logic(ui.ctx(), crate::runner::WindowKind::Popup);
                app.ui(ui, crate::runner::WindowKind::Popup);
            });
            output.textures_delta.clear();
        };
        frame(&mut app, None);
        app.open_make_permanent(uuid::Uuid::from_u128(7));
        frame(&mut app, None);
        frame(&mut app, None);
        frame(&mut app, Some(true));
        assert!(app.make_permanent.is_none(), "the form closes");
        assert!(app.shell.desired().popup_open, "the popup stays");
        // The key is still held and repeats.
        frame(&mut app, Some(true));
        assert!(app.shell.desired().popup_open);
        frame(&mut app, Some(false));
        frame(&mut app, Some(true));
        assert!(!app.shell.desired().popup_open, "a second press closes it");
    }

    #[test]
    fn make_permanent_form_defaults_and_answers() {
        // Opening the popup sent the first request.
        let (mut app, rx) = rig();
        let first = compact_request(&rx);
        app.on_bridge(reply(&first, &[row(7, false)], true, Some(1)));
        app.open_make_permanent(uuid::Uuid::from_u128(7));
        let form = app.make_permanent.as_ref().expect("form open");
        assert_eq!(form.name, "clip 7");
        assert_ne!(form.group, "");
        app.make_permanent_done(Some("no text".into()));
        assert_eq!(
            app.make_permanent.as_ref().and_then(|f| f.error.as_deref()),
            Some("no text")
        );
        while rx.try_recv().is_ok() {}
        app.make_permanent_done(None);
        assert!(app.make_permanent.is_none());
        let sent: Vec<UiCmd> = rx.try_iter().collect();
        assert!(sent.iter().any(|cmd| matches!(cmd, UiCmd::ListPermanents)));
    }

    /// The popup with one pinned clip (1), clips 2 to 21 of 40 loaded and the
    /// second set open with clip 19 selected.
    fn browsing() -> (PopupApp, mpsc::Receiver<UiCmd>) {
        let (mut app, rx) = rig();
        let first = compact_request(&rx);
        let mut rows = vec![row(1, true)];
        rows.extend((2..=21).map(|n| row(n, false)));
        app.on_bridge(reply(&first, &rows, false, Some(40)));
        app.sets.open_set_at(1);
        let items = app.sets.items();
        let line = items
            .iter()
            .position(|item| matches!(item, Item::Clip(row) if app.sets.rows()[*row].id == id(19)))
            .unwrap();
        app.sets.select(&items, line);
        while rx.try_recv().is_ok() {}
        (app, rx)
    }

    fn id(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    fn pushed(ids: &[uuid::Uuid]) -> UiEvent {
        crate::push::push_event("history.changed", serde_json::json!({ "deleted": ids }))
            .expect("a history event")
    }

    fn selected_row(app: &PopupApp) -> uuid::Uuid {
        match app.sets.selected() {
            Some(Item::Clip(row) | Item::Pinned(row)) => app.sets.rows()[row].id,
            other => panic!("a clip is selected, not {other:?}"),
        }
    }

    #[test]
    fn a_delete_in_the_popup_updates_the_count() {
        let (mut app, _rx) = browsing();
        assert!(app.vm.status_line().starts_with("41 "));
        app.on_bridge(UiEvent::Deleted(id(19)));
        assert!(
            app.vm.status_line().starts_with("40 "),
            "{}",
            app.vm.status_line()
        );
        app.on_bridge(UiEvent::Deleted(id(1)));
        assert!(
            app.vm.status_line().starts_with("39 "),
            "a pinned clip: {}",
            app.vm.status_line()
        );
        assert_eq!(app.sets.set_count(), 3, "39 clips that are not pinned");
    }

    #[test]
    fn a_pushed_delete_keeps_the_open_set_and_the_selection() {
        for push_first in [true, false] {
            let (mut app, rx) = browsing();
            let mut events = [pushed(&[id(19)]), UiEvent::Deleted(id(19))];
            if !push_first {
                events.reverse();
            }
            for event in events {
                app.on_bridge(event);
            }
            assert_eq!(app.sets.open_set(), 1);
            assert_eq!(selected_row(&app), id(20));
            assert!(app.vm.status_line().starts_with("40 "));
            assert!(
                !rx.try_iter()
                    .any(|cmd| matches!(cmd, UiCmd::ListHistory | UiCmd::CompactHistory(_))),
                "nothing is listed again"
            );

            // One deleted elsewhere that is not loaded yet, told of twice.
            app.on_bridge(pushed(&[id(35)]));
            app.on_bridge(pushed(&[id(35)]));
            assert!(
                app.vm.status_line().starts_with("39 "),
                "{}",
                app.vm.status_line()
            );
            assert_eq!(selected_row(&app), id(20));
        }
    }

    #[test]
    fn a_pushed_delete_keeps_the_search_and_the_selected_row() {
        let (app, rx) = rig();
        let mut app = app.with_tabs_layout();
        let first = compact_request(&rx);
        app.on_bridge(reply(&first, &[row(9, false)], true, Some(1)));
        app.vm.query = "clip".into();
        app.reset_compact(false);
        let search = compact_request(&rx);
        let rows: Vec<_> = (1..=4).map(|n| row(n, false)).collect();
        app.on_bridge(reply(&search, &rows, true, None));
        app.vm.selected = 2;
        app.on_bridge(pushed(&[id(1)]));
        assert_eq!(app.vm.query, "clip");
        let listed = app.vm.compact_rows().expect("the results stay");
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[app.vm.selected].id, id(3), "the same clip");
        assert!(app.vm.status_line().starts_with("3 "));
    }

    /// The next page of the running scan, asked for and not yet answered.
    fn next_request(app: &mut PopupApp) -> CompactRequest {
        app.compact.next_page();
        match app.compact.command() {
            Some(UiCmd::CompactHistory(tag)) => tag,
            _ => panic!("a next page is asked for"),
        }
    }

    fn loaded(app: &PopupApp) -> Vec<uuid::Uuid> {
        app.sets.rows().iter().map(|row| row.id).collect()
    }

    fn listed(app: &PopupApp) -> Vec<uuid::Uuid> {
        let rows = app.vm.compact_rows().expect("rows are listed");
        rows.iter().map(|row| row.id).collect()
    }

    #[test]
    fn a_page_asked_for_before_a_delete_does_not_bring_the_clip_back() {
        let (mut app, _rx) = browsing();
        let page = next_request(&mut app);
        app.on_bridge(UiEvent::Deleted(id(25)));
        let rows: Vec<_> = (22..=31).map(|n| row(n, false)).collect();
        app.on_bridge(reply(&page, &rows, false, None));
        assert!(!loaded(&app).contains(&id(25)));
        assert!(loaded(&app).contains(&id(26)));
        assert!(app.vm.status_line().starts_with("40 "));
        assert_eq!(selected_row(&app), id(19));
        // The scan's snapshot keeps the clip for every later page as well.
        let page = next_request(&mut app);
        app.on_bridge(reply(&page, &[row(25, false), row(32, false)], true, None));
        assert!(!loaded(&app).contains(&id(25)));
        assert!(app.vm.status_line().starts_with("40 "));
    }

    #[test]
    fn a_first_page_asked_for_before_a_delete_is_listed_again_with_a_true_count() {
        let (mut app, rx) = rig();
        let first = compact_request(&rx);
        app.on_bridge(pushed(&[id(30)]));
        // The answer to the old request still counts the clip.
        app.on_bridge(reply(&first, &[row(2, false)], false, Some(40)));
        let again = app.compact.command();
        let again = match again {
            Some(UiCmd::CompactHistory(tag)) => tag,
            _ => compact_request(&rx),
        };
        app.on_bridge(reply(&again, &[row(2, false)], false, Some(39)));
        assert_eq!(loaded(&app), [id(2)]);
        assert!(
            app.vm.status_line().starts_with("39 "),
            "{}",
            app.vm.status_line()
        );
    }

    #[test]
    fn a_history_page_in_the_tabs_layout_leaves_a_deleted_clip_out() {
        let (app, rx) = rig();
        let mut app = app.with_tabs_layout();
        let first = compact_request(&rx);
        app.on_bridge(reply(&first, &[row(1, false), row(2, false)], false, None));
        let page = next_request(&mut app);
        app.on_bridge(UiEvent::DeletedMany(vec![id(3)]));
        app.on_bridge(reply(&page, &[row(3, false), row(4, false)], true, None));
        assert_eq!(listed(&app), [id(4)]);
    }

    #[test]
    fn a_search_chunk_asked_for_before_a_delete_leaves_the_clip_out() {
        for tabs in [false, true] {
            let (mut app, rx) = rig();
            if tabs {
                app = app.with_tabs_layout();
            }
            let first = compact_request(&rx);
            app.on_bridge(reply(&first, &[row(9, false)], true, Some(1)));
            app.vm.query = "clip".into();
            app.reset_compact(false);
            let search = compact_request(&rx);
            app.on_bridge(pushed(&[id(2)]));
            app.on_bridge(reply(&search, &[row(1, false), row(2, false)], true, None));
            assert_eq!(listed(&app), [id(1)], "tabs {tabs}");
            assert!(app.vm.status_line().starts_with("1 "), "tabs {tabs}");
        }
    }

    #[test]
    fn a_deleted_clip_that_comes_back_is_shown_again() {
        for restored in [false, true] {
            let (mut app, rx) = browsing();
            app.on_bridge(UiEvent::Deleted(id(19)));
            // Nothing is in flight, so the next listing is all newer.
            if restored {
                app.on_bridge(UiEvent::RestoreDone { warning: None });
            } else {
                app.reset_compact(false);
            }
            let again = compact_request(&rx);
            app.on_bridge(reply(&again, &[row(19, false)], true, Some(1)));
            assert_eq!(loaded(&app), [id(19)], "restored {restored}");
        }
    }

    #[test]
    fn a_current_clip_asked_for_before_a_delete_is_asked_for_again() {
        // Opening the popup asked for the current clip.
        let (mut app, rx) = rig();
        let asked = |rx: &mpsc::Receiver<UiCmd>| {
            rx.try_iter()
                .filter_map(|cmd| match cmd {
                    UiCmd::CompactCurrent(tag) => Some(tag),
                    _ => None,
                })
                .last()
        };
        let old = asked(&rx).expect("the current clip is asked for");
        app.on_bridge(UiEvent::Deleted(id(7)));
        app.on_bridge(UiEvent::CompactCurrent(
            old,
            Ok(serde_json::json!({ "clips": [] })),
        ));
        assert!(asked(&rx).is_some_and(|new| new != old));
    }

    /// The popup on the history `ids` (newest first), all of it loaded.
    fn open_on(ids: &[u128], tabs: bool) -> (PopupApp, mpsc::Receiver<UiCmd>) {
        let (mut app, rx) = rig();
        if tabs {
            app = app.with_tabs_layout();
        }
        let first = compact_request(&rx);
        app.on_bridge(reply(&first, &plain(ids), true, Some(ids.len() as u64)));
        (app, rx)
    }

    fn plain(ids: &[u128]) -> Vec<serde_json::Value> {
        ids.iter().map(|&n| row(n, false)).collect()
    }

    /// Clip 100 captured on top of clips 1 to `last`.
    fn newer(last: u128) -> Vec<u128> {
        std::iter::once(100).chain(1..=last).collect()
    }

    /// The daemon says the history changed; the answer to the new listing.
    fn push_and_answer(app: &mut PopupApp, rx: &mpsc::Receiver<UiCmd>, ids: &[u128]) {
        app.on_bridge(UiEvent::HistoryChanged);
        let again = compact_request(rx);
        app.on_bridge(reply(&again, &plain(ids), true, Some(ids.len() as u64)));
    }

    /// Select clip `n` of set `set` with the keys' own moves.
    fn walk_to(app: &mut PopupApp, set: usize, n: u128) {
        app.sets.open_set_at(set);
        while app.sets.selected_clip() != Some(id(n)) {
            app.sets_action(keymap::Action::NavigateDown);
        }
    }

    /// The request that waited for a late reply to be taken.
    fn follow_up(app: &mut PopupApp) -> CompactRequest {
        match app.compact.command() {
            Some(UiCmd::CompactHistory(tag)) => tag,
            _ => panic!("a request waits to be sent"),
        }
    }

    fn listed_selection(app: &PopupApp) -> uuid::Uuid {
        listed(app)[app.vm.selected]
    }

    fn press(app: &mut PopupApp, key: egui::Key) {
        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..egui::RawInput::default()
        };
        let mut output = egui::Context::default().run_ui(raw, |ui| {
            app.ui(ui, crate::runner::WindowKind::Popup);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn a_push_keeps_the_selected_clip_and_opens_the_set_it_moved_to() {
        let (mut app, rx) = open_on(&(1..=40).collect::<Vec<_>>(), false);
        walk_to(&mut app, 1, 30);
        push_and_answer(&mut app, &rx, &newer(40));
        assert_eq!(selected_row(&app), id(30));
        assert_eq!(app.sets.open_set(), 2, "it is the 31st clip now");
    }

    #[test]
    fn a_push_loads_rows_until_the_selected_clip_is_there() {
        let (mut app, rx) = open_on(&(1..=40).collect::<Vec<_>>(), false);
        walk_to(&mut app, 1, 30);
        app.on_bridge(UiEvent::HistoryChanged);
        let again = compact_request(&rx);
        let ids = newer(40);
        app.on_bridge(reply(&again, &plain(&ids[..20]), false, Some(41)));
        app.sync_sets();
        let Some(UiCmd::CompactHistory(more)) = app.compact.command() else {
            panic!("more rows are asked for");
        };
        app.on_bridge(reply(&more, &plain(&ids[20..]), true, None));
        assert_eq!(selected_row(&app), id(30));
        assert_eq!(app.sets.open_set(), 2);
    }

    #[test]
    fn a_push_that_removes_the_selected_clip_selects_its_neighbour() {
        for (selected, set, neighbour) in [(17, 1, 18), (40, 2, 39)] {
            let (mut app, rx) = open_on(&(1..=40).collect::<Vec<_>>(), false);
            walk_to(&mut app, set, selected);
            let left: Vec<_> = (1..=40).filter(|&n| n != selected).collect();
            push_and_answer(&mut app, &rx, &left);
            assert_eq!(selected_row(&app), id(neighbour), "removed {selected}");
            assert_eq!(app.sets.open_set(), set, "removed {selected}");
        }
    }

    #[test]
    fn a_push_keeps_a_selected_set_header() {
        let (mut app, rx) = open_on(&(1..=40).collect::<Vec<_>>(), false);
        let items = app.sets.items();
        let header = items
            .iter()
            .position(|item| *item == Item::SetHeader(2))
            .unwrap();
        app.sets.activate(&items, header);
        push_and_answer(&mut app, &rx, &newer(40));
        assert_eq!(app.sets.open_set(), 2);
        assert_eq!(app.sets.selected(), Some(Item::SetHeader(2)));
    }

    #[test]
    fn a_push_keeps_the_selected_row_of_the_tabs_layout() {
        let (mut app, rx) = open_on(&[1, 2, 3, 4, 5], true);
        app.vm.selected = 2;
        push_and_answer(&mut app, &rx, &newer(5));
        assert_eq!(listed_selection(&app), id(3));
        // A second push before the first one's rows keeps it just the same.
        app.on_bridge(UiEvent::HistoryChanged);
        let late = compact_request(&rx);
        app.on_bridge(UiEvent::HistoryChanged);
        app.on_bridge(reply(&late, &plain(&newer(5)), true, Some(6)));
        let again = follow_up(&mut app);
        app.on_bridge(reply(&again, &plain(&newer(5)), true, Some(6)));
        assert_eq!(listed_selection(&app), id(3), "two pushes");
    }

    #[test]
    fn a_push_that_removes_the_selected_row_of_the_tabs_layout_selects_its_neighbour() {
        for (row, neighbour) in [(2, 4), (4, 4)] {
            let (mut app, rx) = open_on(&[1, 2, 3, 4, 5], true);
            app.vm.selected = row;
            let gone = row as u128 + 1;
            let left: Vec<_> = (1..=5).filter(|&n| n != gone).collect();
            push_and_answer(&mut app, &rx, &left);
            assert_eq!(listed_selection(&app), id(neighbour), "row {row}");
        }
    }

    #[test]
    fn a_push_returns_to_the_history_page_of_the_tabs_layout() {
        // Clip 8 is on the second page; after the push it is still there, or
        // has moved to the third.
        for moved in [false, true] {
            let (app, rx) = rig();
            let mut app = app.with_tabs_layout();
            let first = compact_request(&rx);
            app.on_bridge(reply(&first, &plain(&[1, 2, 3]), false, None));
            let page = next_request(&mut app);
            app.on_bridge(reply(&page, &plain(&[7, 8, 9]), false, None));
            app.vm.selected = 1;
            app.on_bridge(UiEvent::HistoryChanged);
            let again = compact_request(&rx);
            app.on_bridge(reply(&again, &plain(&[100, 1, 2]), false, None));
            let page = compact_request(&rx);
            if moved {
                app.on_bridge(reply(&page, &plain(&[3, 4, 7]), false, None));
                let third = compact_request(&rx);
                app.on_bridge(reply(&third, &plain(&[8, 9, 10]), true, None));
            } else {
                app.on_bridge(reply(&page, &plain(&[3, 8, 9]), false, None));
            }
            assert_eq!(listed_selection(&app), id(8), "moved {moved}");
            assert_eq!(app.compact.page_index(), 1 + u64::from(moved));
        }
    }

    #[test]
    fn removing_the_last_row_of_a_page_selects_the_row_above() {
        // Removed, or pushed to the next page by a new clip.
        for removed in [true, false] {
            let (app, rx) = rig();
            let mut app = app.with_tabs_layout();
            let first = compact_request(&rx);
            app.on_bridge(reply(&first, &plain(&[1, 2, 3]), false, None));
            let page = next_request(&mut app);
            app.on_bridge(reply(&page, &plain(&[7, 8, 9]), false, None));
            app.vm.selected = 2;
            app.on_bridge(UiEvent::HistoryChanged);
            let again = compact_request(&rx);
            let top: &[u128] = if removed { &[1, 2, 3] } else { &[100, 1, 2] };
            app.on_bridge(reply(&again, &plain(top), false, None));
            let page = compact_request(&rx);
            let next: &[u128] = if removed { &[7, 8, 10] } else { &[3, 7, 8] };
            app.on_bridge(reply(&page, &plain(next), false, None));
            if !removed {
                let third = compact_request(&rx);
                app.on_bridge(reply(&third, &plain(&[9, 10, 11]), true, None));
            }
            let expected = if removed { id(8) } else { id(9) };
            assert_eq!(listed_selection(&app), expected, "removed {removed}");
            assert_eq!(app.compact.page_index(), 1 + u64::from(!removed));
        }
    }

    #[test]
    fn removing_the_only_row_of_a_later_page_selects_the_last_row_above() {
        // The new listing ends with the first page, or with one more step
        // that finds nothing.
        for empty_step in [false, true] {
            let (app, rx) = rig();
            let mut app = app.with_tabs_layout();
            let first = compact_request(&rx);
            app.on_bridge(reply(&first, &plain(&[1, 2, 3]), false, None));
            let page = next_request(&mut app);
            app.on_bridge(reply(&page, &plain(&[7]), true, None));
            app.vm.selected = 0;
            app.on_bridge(UiEvent::HistoryChanged);
            let again = compact_request(&rx);
            app.on_bridge(reply(&again, &plain(&[1, 2, 3]), !empty_step, None));
            if empty_step {
                let page = compact_request(&rx);
                app.on_bridge(reply(&page, &[], true, None));
                let anew = compact_request(&rx);
                app.on_bridge(reply(&anew, &plain(&[1, 2, 3]), false, None));
            }
            assert_eq!(app.compact.page_index(), 0, "empty step {empty_step}");
            assert_eq!(listed_selection(&app), id(3), "empty step {empty_step}");
        }
    }

    #[test]
    fn deleting_the_only_row_of_a_later_page_shows_the_page_before() {
        let (app, rx) = rig();
        let mut app = app.with_tabs_layout();
        let first = compact_request(&rx);
        app.on_bridge(reply(&first, &plain(&[1, 2, 3]), false, None));
        let page = next_request(&mut app);
        app.on_bridge(reply(&page, &plain(&[4, 5, 6]), false, None));
        let page = next_request(&mut app);
        app.on_bridge(reply(&page, &plain(&[7]), true, None));
        app.vm.selected = 0;
        // The page is empty before the daemon's news of it arrives.
        app.on_bridge(UiEvent::Deleted(id(7)));
        app.on_bridge(UiEvent::HistoryChanged);
        let again = compact_request(&rx);
        app.on_bridge(reply(&again, &plain(&[1, 2, 3]), false, None));
        // The second page is read again only if the place was remembered.
        let second = rx.try_iter().find_map(|cmd| match cmd {
            UiCmd::CompactHistory(tag) => Some(tag),
            _ => None,
        });
        if let Some(page) = second {
            app.on_bridge(reply(&page, &plain(&[4, 5, 6]), true, None));
        }
        assert_eq!(app.compact.page_index(), 1);
        assert_eq!(listed_selection(&app), id(6));
    }

    /// Clips `ids`, those in `again` copied once more since they were read.
    fn copied(ids: &[u128], again: &[u128]) -> Vec<serde_json::Value> {
        ids.iter()
            .map(|&n| {
                let mut clip = row(n, false);
                if again.contains(&n) {
                    clip["last_used_ms"] = 2.into();
                }
                clip
            })
            .collect()
    }

    #[test]
    fn a_clip_from_below_copied_again_does_not_take_the_selection() {
        // The selected row of page 2, the clips copied again, and the three
        // pages listed afterwards.
        type Case = (usize, &'static [u128], [&'static [u128]; 3]);
        let cases: [Case; 4] = [
            // The next one below: the selection stays on its page.
            (1, &[9], [&[9, 1, 2], &[3, 7, 8], &[10, 11]]),
            // It moves on to the next page.
            (1, &[9], [&[9, 1, 2], &[3, 100, 7], &[8, 10, 11]]),
            // Several news at once.
            (0, &[8, 9], [&[9, 8, 100], &[1, 2, 3], &[7, 10, 11]]),
            // Pins today's behaviour: from the page after, below the last row.
            (2, &[10], [&[10, 1, 2], &[3, 7, 8], &[9, 11]]),
        ];
        for (selected, again, pages) in cases {
            let (app, rx) = rig();
            let mut app = app.with_tabs_layout();
            let first = compact_request(&rx);
            app.on_bridge(reply(&first, &plain(&[1, 2, 3]), false, None));
            let page = next_request(&mut app);
            app.on_bridge(reply(&page, &plain(&[7, 8, 9]), false, None));
            app.vm.selected = selected;
            let kept = listed_selection(&app);
            app.on_bridge(UiEvent::HistoryChanged);
            for (number, ids) in pages.iter().enumerate() {
                let Some(asked) = std::iter::from_fn(|| rx.try_recv().ok())
                    .filter_map(|cmd| match cmd {
                        UiCmd::CompactHistory(tag) => Some(tag),
                        _ => None,
                    })
                    .last()
                else {
                    break;
                };
                app.on_bridge(reply(&asked, &copied(ids, again), number == 2, None));
            }
            assert_eq!(listed_selection(&app), kept, "{pages:?}");
        }
    }

    #[test]
    fn a_push_returns_to_the_selected_search_result() {
        let (mut app, rx) = open_on(&[9], true);
        app.vm.query = "clip".into();
        app.reset_compact(false);
        let search = compact_request(&rx);
        let ids: Vec<u128> = (1..=40).collect();
        app.on_bridge(reply(&search, &plain(&ids), true, None));
        let rows = app.compact.turn_results(1).expect("a second page");
        app.vm.set_compact_rows(rows);
        app.vm.selected = 2;
        let kept = listed_selection(&app);
        push_and_answer(&mut app, &rx, &newer(40));
        assert_eq!(listed_selection(&app), kept);
        assert_eq!(app.compact.page_index(), 1);
    }

    #[test]
    fn a_listing_dropped_by_the_daemon_still_returns_to_the_selection() {
        let (mut app, rx) = open_on(&(1..=40).collect::<Vec<_>>(), false);
        walk_to(&mut app, 1, 30);
        app.on_bridge(UiEvent::HistoryChanged);
        let again = compact_request(&rx);
        let ids = newer(40);
        app.on_bridge(reply(&again, &plain(&ids[..20]), false, Some(41)));
        app.sync_sets();
        let Some(UiCmd::CompactHistory(more)) = app.compact.command() else {
            panic!("more rows are asked for");
        };
        app.on_bridge(UiEvent::CompactHistory(
            more,
            Err(clipmonger_ipc::proto::IpcError::new(
                "stale_cursor",
                "gone".into(),
            )),
        ));
        let anew = compact_request(&rx);
        app.on_bridge(reply(&anew, &plain(&ids), true, Some(41)));
        assert_eq!(selected_row(&app), id(30));
    }

    // Holds without the remembered place too: it must not override the user.
    #[test]
    fn a_key_press_before_the_rows_wins_over_the_remembered_selection() {
        for tabs in [false, true] {
            let (mut app, rx) = open_on(&[1, 2, 3, 4, 5], tabs);
            if tabs {
                app.vm.selected = 2;
            } else {
                walk_to(&mut app, 0, 3);
            }
            app.on_bridge(UiEvent::HistoryChanged);
            let again = compact_request(&rx);
            press(&mut app, egui::Key::ArrowDown);
            app.on_bridge(reply(&again, &plain(&newer(5)), true, Some(6)));
            if tabs {
                assert_eq!(app.vm.selected, 0);
            } else {
                // The key found nothing to move to on the list still loading.
                assert_eq!(selected_row(&app), id(100));
            }
        }
    }

    #[test]
    fn a_key_press_while_later_pages_are_read_shows_the_first_page() {
        let (app, rx) = rig();
        let mut app = app.with_tabs_layout();
        let first = compact_request(&rx);
        app.on_bridge(reply(&first, &plain(&[1, 2, 3]), false, None));
        let page = next_request(&mut app);
        app.on_bridge(reply(&page, &plain(&[7, 8, 9]), false, None));
        app.on_bridge(UiEvent::HistoryChanged);
        let again = compact_request(&rx);
        app.on_bridge(reply(&again, &plain(&[100, 1, 2]), false, None));
        let late = compact_request(&rx);
        press(&mut app, egui::Key::ArrowDown);
        app.on_bridge(reply(&late, &plain(&[3, 8, 9]), false, None));
        let anew = follow_up(&mut app);
        app.on_bridge(reply(&anew, &plain(&[100, 1, 2]), false, None));
        assert_eq!(app.compact.page_index(), 0);
        assert_eq!(listed_selection(&app), id(100));
    }

    // Pins today's behaviour: only a push keeps the place.
    #[test]
    fn a_new_opening_or_query_selects_the_newest_clip() {
        let (mut app, rx) = open_on(&[1, 2, 3, 4, 5], false);
        walk_to(&mut app, 0, 3);
        app.on_bridge(UiEvent::HistoryChanged);
        // The query changes before the push is answered.
        let late = compact_request(&rx);
        app.vm.query = "clip".into();
        app.reset_compact(false);
        app.on_bridge(reply(&late, &plain(&[1, 2, 3]), true, Some(3)));
        let search = follow_up(&mut app);
        app.on_bridge(reply(&search, &plain(&[1, 2, 3]), true, None));
        assert_eq!(app.sets.selected_clip(), Some(id(1)), "a new query");
        app.sets_action(keymap::Action::NavigateDown);
        app.on_bridge(UiEvent::HistoryChanged);
        let late = compact_request(&rx);
        app.feed(crate::shell::Event::Dismiss);
        app.vm.query.clear();
        app.feed(crate::shell::Event::TrayToggle);
        app.on_bridge(reply(&late, &plain(&[1, 2, 3]), true, Some(3)));
        let opened = follow_up(&mut app);
        app.on_bridge(reply(&opened, &plain(&[1, 2, 3]), true, Some(3)));
        assert_eq!(app.sets.selected_clip(), Some(id(1)), "a new opening");
    }

    // Pins today's behaviour: a new listing leaves the marks alone.
    #[test]
    fn a_push_keeps_the_marked_clips() {
        for tabs in [false, true] {
            let (mut app, rx) = open_on(&[1, 2, 3], tabs);
            app.mark_click(false);
            assert_eq!(app.marks.len(), 1, "tabs {tabs}");
            push_and_answer(&mut app, &rx, &newer(3));
            assert_eq!(app.marks.len(), 1, "tabs {tabs}");
            assert!(app.marks.number(id(1)).is_some(), "tabs {tabs}");
        }
    }

    /// One frame of a popup too low for its list; returns whether `text` shows.
    fn low_frame(
        app: &mut PopupApp,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        text: &str,
    ) -> bool {
        fn find(shape: &egui::Shape, clip: egui::Rect, text: &str) -> bool {
            match shape {
                egui::Shape::Text(t) => {
                    t.galley.text() == text
                        && clip.contains_rect(t.galley.rect.translate(t.pos.to_vec2()))
                }
                egui::Shape::Vec(shapes) => shapes.iter().any(|s| find(s, clip, text)),
                _ => false,
            }
        }
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 300.0));
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .focused = Some(true);
        let mut output = ctx.run_ui(input, |ui| {
            app.logic(ui.ctx(), crate::runner::WindowKind::Popup);
            app.ui(ui, crate::runner::WindowKind::Popup);
        });
        output.textures_delta.clear();
        output
            .shapes
            .iter()
            .any(|s| find(&s.shape, s.clip_rect.intersect(screen), text))
    }

    #[test]
    fn every_opening_shows_the_selected_newest_clip() {
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let wheel = || {
            vec![
                egui::Event::PointerMoved(egui::pos2(200.0, 150.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    source: egui::MouseWheelSource::Unknown,
                    delta: egui::vec2(0.0, -4000.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let rows: Vec<_> = (101..121).map(|n| row(n, false)).collect();
        // Scrolled by `End` or the wheel; rows arriving before or after the
        // first frame of the next opening.
        for (tabs, end, frame_first) in [
            (false, true, true),
            (false, true, false),
            (false, false, true),
            (false, false, false),
            (true, false, true),
            (true, false, false),
        ] {
            let case = format!("tabs {tabs} end {end} frame_first {frame_first}");
            let (mut app, rx) = rig();
            if tabs {
                app = app.with_tabs_layout();
            }
            let first = compact_request(&rx);
            app.on_bridge(reply(&first, &rows, true, Some(20)));
            if let Ok(mut config) = app.config.lock() {
                config.perm_vm.apply_groups(&serde_json::json!({"groups": [
                    {"name": "Work", "system": false, "count": 0}
                ]}));
            }
            let ctx = egui::Context::default();
            let shows = |app: &mut PopupApp, events| low_frame(app, &ctx, events, "clip 101");
            for _ in 0..3 {
                shows(&mut app, Vec::new());
            }
            assert!(shows(&mut app, Vec::new()), "{case}: first opening");
            shows(
                &mut app,
                if end {
                    vec![key(egui::Key::End)]
                } else {
                    wheel()
                },
            );
            for _ in 0..30 {
                shows(&mut app, Vec::new());
            }
            assert!(!shows(&mut app, Vec::new()), "{case}: not scrolled away");
            app.feed(crate::shell::Event::Dismiss);
            shows(&mut app, Vec::new());
            app.feed(crate::shell::Event::TrayToggle);
            if frame_first {
                shows(&mut app, Vec::new());
            }
            let opened = compact_request(&rx);
            app.on_bridge(reply(&opened, &rows, true, Some(20)));
            for _ in 0..3 {
                shows(&mut app, Vec::new());
            }
            assert!(shows(&mut app, Vec::new()), "{case}: opened again");
        }
    }

    #[test]
    fn a_history_change_does_not_scroll_the_open_list() {
        for tabs in [false, true] {
            let rows: Vec<_> = (101..121).map(|n| row(n, false)).collect();
            let (mut app, rx) = rig();
            if tabs {
                app = app.with_tabs_layout();
            }
            let first = compact_request(&rx);
            app.on_bridge(reply(&first, &rows, true, Some(20)));
            let ctx = egui::Context::default();
            let shows = |app: &mut PopupApp, events| low_frame(app, &ctx, events, "clip 101");
            for _ in 0..3 {
                shows(&mut app, Vec::new());
            }
            shows(
                &mut app,
                vec![
                    egui::Event::PointerMoved(egui::pos2(200.0, 150.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        source: egui::MouseWheelSource::Unknown,
                        delta: egui::vec2(0.0, -4000.0),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            for _ in 0..30 {
                shows(&mut app, Vec::new());
            }
            app.on_bridge(UiEvent::HistoryChanged);
            shows(&mut app, Vec::new());
            let again = compact_request(&rx);
            app.on_bridge(reply(&again, &rows, true, Some(20)));
            for _ in 0..3 {
                assert!(!shows(&mut app, Vec::new()), "tabs {tabs}: the list moved");
            }
        }
    }
}
