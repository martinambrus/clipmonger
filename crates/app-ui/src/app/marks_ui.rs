//! History clips marked in the popup, to be pasted or deleted together.

use uuid::Uuid;

use crate::ipc_bridge::{UiCmd, UiEvent};
use crate::shell::Event;
use crate::{keymap, popup, strings};

use super::menu_ui::{Choice, Menu};
use super::{now_ms, HotkeyCycle, PopupApp};

/// One marked clip. Whether it is a picture without text is taken when it is
/// marked: its row is gone after the next search or refresh.
#[derive(Debug, Clone, Copy)]
struct Mark {
    id: Uuid,
    picture_only: bool,
}

/// The marks, in the order they were made.
#[derive(Debug, Default)]
pub(super) struct Marks {
    list: Vec<Mark>,
    /// The row last toggled or clicked: where a Shift+click range starts.
    anchor: Option<Uuid>,
    /// The "Delete selected" question, while it is open: the clips it names.
    question: Option<Question>,
}

#[derive(Debug)]
struct Question {
    ids: Vec<Uuid>,
    /// Give Cancel the keyboard focus on the next pass.
    focus: bool,
}

impl Marks {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn len(&self) -> usize {
        self.list.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub(super) fn asking(&self) -> bool {
        self.question.is_some()
    }

    /// The order number of `id`, from 1.
    pub(super) fn number(&self, id: Uuid) -> Option<usize> {
        self.list
            .iter()
            .position(|mark| mark.id == id)
            .map(|index| index + 1)
    }

    pub(super) fn remove(&mut self, id: Uuid) {
        self.list.retain(|mark| mark.id != id);
    }

    fn add(&mut self, mark: Mark) {
        if self.number(mark.id).is_none() {
            self.list.push(mark);
        }
    }

    fn toggle(&mut self, mark: Mark) {
        if self.number(mark.id).is_some() {
            self.remove(mark.id);
        } else {
            self.list.push(mark);
        }
    }

    fn ids(&self) -> Vec<Uuid> {
        self.list.iter().map(|mark| mark.id).collect()
    }
}

/// The order number at the start of a marked row.
pub(super) fn mark_number(ui: &mut egui::Ui, number: Option<usize>, color: egui::Color32) {
    if let Some(number) = number {
        let text = egui::RichText::new(format!("#{number}"))
            .color(color)
            .strong();
        ui.add(egui::Label::new(text).selectable(false));
    }
}

/// The context menu of a marked row when several are marked. Without a paste
/// queue hotkey nothing could paste the queue, so that entry says so.
pub(super) fn marked_menu(ui: &mut egui::Ui, menu: &mut Menu, queue_key: bool) -> Option<Choice> {
    let mut choice = None;
    let mut entry = |ui: &mut egui::Ui, id: &str, enabled: bool| {
        let button = ui.add_enabled(enabled, egui::Button::new(strings::text(id)));
        let chosen = menu.entry(id, &button);
        if chosen {
            ui.close();
        }
        chosen
    };
    if entry(ui, "popup.paste_together", true) {
        choice = Some(Choice::PasteTogether);
    }
    let queue = if queue_key {
        "popup.paste_queue"
    } else {
        "popup.paste_queue_unset"
    };
    if entry(ui, queue, queue_key) {
        choice = Some(Choice::Queue);
    }
    if entry(ui, "popup.delete_selected", true) {
        choice = Some(Choice::DeleteMarked);
    }
    choice
}

impl PopupApp {
    /// The history clips the list shows, in its order. Permanent clips are
    /// not among them, so they cannot be marked.
    fn history_lines(&self) -> Vec<Mark> {
        let compact = |row: &popup::CompactRow| {
            row.group.is_none().then(|| Mark {
                id: row.id,
                picture_only: super::qr_ui::picture_only(row),
            })
        };
        if self.sets_layout {
            let rows = self.sets.rows();
            return self
                .sets
                .items()
                .into_iter()
                .filter_map(|item| match item {
                    crate::clip_sets::Item::Pinned(row) | crate::clip_sets::Item::Clip(row) => {
                        rows.get(row).and_then(compact)
                    }
                    _ => None,
                })
                .collect();
        }
        if self.permanent_view() {
            return Vec::new();
        }
        if let Some(rows) = self.vm.compact_rows() {
            return rows.iter().filter_map(compact).collect();
        }
        (0..self.vm.visible().len())
            .filter_map(|row| self.vm.clip_at(row))
            .map(|clip| Mark {
                id: clip.id,
                picture_only: super::qr_ui::formats_lack_text(&clip.formats),
            })
            .collect()
    }

    /// The highlighted row, when it is a history clip.
    fn highlighted_line(&self) -> Option<Mark> {
        let id = if self.sets_layout {
            self.sets.selected_clip()
        } else if let Some(rows) = self.vm.compact_rows() {
            rows.get(self.vm.selected).map(|row| row.id)
        } else {
            self.vm.clip_at(self.vm.selected).map(|clip| clip.id)
        }?;
        self.history_lines().into_iter().find(|line| line.id == id)
    }

    /// Ctrl+click or the Select key: toggle the highlighted row. Shift+click:
    /// mark from the anchor to it.
    pub(super) fn mark_click(&mut self, range: bool) {
        self.pending_click = None;
        // Releasing Ctrl or Shift must not paste after hotkey cycling.
        self.cycle = HotkeyCycle::Off;
        let Some(line) = self.highlighted_line() else {
            return;
        };
        if !range {
            self.marks.toggle(line);
            self.marks.anchor = Some(line.id);
            return;
        }
        let lines = self.history_lines();
        let at = |id| lines.iter().position(|other| other.id == id);
        let (Some(to), from) = (at(line.id), self.marks.anchor.and_then(at)) else {
            return;
        };
        let from = from.unwrap_or(to);
        for &other in &lines[from.min(to)..=from.max(to)] {
            self.marks.add(other);
        }
        // An anchor that is gone from the list gives way to this row.
        if self.marks.anchor.and_then(at).is_none() {
            self.marks.anchor = Some(line.id);
        }
    }

    /// A click or row key that acts on one row ends the marking.
    pub(super) fn drop_marks(&mut self) {
        self.marks.clear();
        self.marks.anchor = self.highlighted_line().map(|line| line.id);
    }

    /// What a key does because clips are marked; `None` when it does what it
    /// does without marks.
    pub(super) fn marked_key(&mut self, action: keymap::Action) -> Option<popup::VmEffect> {
        use keymap::Action;
        if action == Action::Select {
            self.mark_click(false);
            return Some(popup::VmEffect::None);
        }
        let first = *self.marks.list.first()?;
        // On a permanent tab the marked rows are out of sight: these keys
        // are for the highlighted permanent clip.
        if self.permanent_view()
            && matches!(action, Action::Paste | Action::PasteInto | Action::Remove)
        {
            return None;
        }
        let several = self.marks.len() > 1;
        match action {
            Action::Paste | Action::PasteInto if several => self.paste_marked(),
            Action::Paste => return Some(popup::VmEffect::Paste(first.id)),
            Action::PasteInto if first.picture_only => {
                return Some(popup::VmEffect::Paste(first.id))
            }
            Action::PasteInto => return Some(popup::VmEffect::PastePlain(first.id)),
            Action::Dismiss => {
                self.marks.clear();
                // A held Escape must not go on to close the popup.
                self.qr.hold_escape();
            }
            Action::Remove if several => self.ask_delete_marked(),
            _ => return None,
        }
        Some(popup::VmEffect::None)
    }

    /// Paste the texts of the marked clips as one, in marking order.
    pub(super) fn paste_marked(&mut self) {
        if self.marks.list.iter().any(|mark| mark.picture_only) {
            let why = strings::text("popup.paste_together_picture").to_string();
            self.feed(Event::Bridge(UiEvent::Error(why)));
            return;
        }
        self.feed(Event::PickMany {
            ids: self.marks.ids(),
            picked_ms: now_ms(),
        });
    }

    /// Whether the saved configuration has a paste queue hotkey.
    pub(super) fn queue_key_set(&self) -> bool {
        self.config.lock().is_ok_and(|config| {
            config
                .doc
                .as_ref()
                .and_then(|doc| doc.get("popup.queue_hotkey"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|chord| !chord.trim().is_empty())
        })
    }

    /// Queue the marked clips. The popup closes once the service has them.
    pub(super) fn queue_marked(&mut self) {
        self.pending_click = None;
        self.send(UiCmd::QueueStart(self.marks.ids()));
    }

    pub(super) fn ask_delete_marked(&mut self) {
        self.pending_click = None;
        self.marks.question = Some(Question {
            ids: self.marks.ids(),
            focus: true,
        });
    }

    /// Paint the "Delete selected" question in place of the list. Escape or
    /// Cancel closes it.
    pub(super) fn render_delete_marked(&mut self, ui: &mut egui::Ui) {
        let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
        let Some(question) = &mut self.marks.question else {
            return;
        };
        let mut delete = false;
        let mut cancel = escape;
        ui.strong(strings::counted(
            "popup.delete_selected_title",
            question.ids.len(),
        ));
        ui.horizontal(|ui| {
            delete = ui
                .button(strings::text("popup.delete_selected_yes"))
                .clicked();
            let keep = ui.button(strings::text("popup.delete_selected_cancel"));
            if std::mem::take(&mut question.focus) {
                keep.request_focus();
            }
            cancel |= keep.clicked();
        });
        if delete {
            let ids = std::mem::take(&mut question.ids);
            self.send(UiCmd::DeleteClips(ids));
        }
        if delete || cancel {
            self.marks.question = None;
            self.focus_search = true;
            if escape {
                self.qr.hold_escape();
            }
        }
    }
}
