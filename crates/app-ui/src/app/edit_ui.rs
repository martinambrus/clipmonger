//! The "Edit clip" editor, painted in the popup in place of the list: the
//! title and plain text of one history clip.

use clipmonger_core::model::Clip;
use clipmonger_core::store::MAX_TITLE_CHARS;
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;
use uuid::Uuid;

use super::{HotkeyCycle, PopupApp};
use crate::macro_text::visible;
use crate::shell::Event;
use crate::{ipc_bridge::UiCmd, strings};

/// The smallest popup, in points, the editor asks for.
pub(super) const MIN_SIZE: (f32, f32) = (480.0, 360.0);

/// The fewest lines the text field shows on a popup that cannot grow.
const MIN_TEXT_ROWS: f32 = 3.0;

#[derive(Debug)]
pub(super) struct Editor {
    clip: Uuid,
    /// Tells the replies of this editor from those of an earlier one.
    tag: u64,
    state: State,
}

#[derive(Debug)]
enum State {
    Loading,
    /// The clip cannot be edited: why.
    Failed(String),
    Ready(Form),
}

#[derive(Debug)]
struct Form {
    /// Content hash the edit is made from.
    hash: String,
    title: String,
    loaded_title: String,
    /// The text field, or the id of the sentence saying why there is none.
    text: Result<Draft, &'static str>,
    /// Formats a new text removes, for the sentence naming them.
    other_formats: String,
    error: Option<String>,
    /// The request is out; Save waits for its answer.
    sending: bool,
    /// Give the title field the keyboard focus on the next pass.
    focus: bool,
}

/// The text as edited, with LF line ends.
#[derive(Debug)]
struct Draft {
    text: String,
    loaded: String,
    crlf: bool,
}

fn base_type(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

impl Form {
    /// The form for a `history.get` reply, or why there is none.
    fn from_reply(body: &Value) -> Result<Self, String> {
        let clip = body
            .get("clip")
            .and_then(|clip| serde_json::from_value::<Clip>(clip.clone()).ok())
            .ok_or_else(|| strings::text("popup.edit_gone").to_string())?;
        let mut formats: Vec<String> = clip.formats.iter().map(|m| base_type(m)).collect();
        let mut seen = std::collections::HashSet::new();
        formats.retain(|mime| seen.insert(mime.clone()));
        let has = |wanted: &str| formats.iter().any(|mime| mime == wanted);
        let text = if has("text/uri-list") {
            Err("popup.edit_files")
        } else if !has("text/plain") {
            Err("popup.edit_no_text")
        } else if body.get("plain_text_len").is_some() {
            Err("popup.edit_too_long")
        } else {
            match body.get("plain_text") {
                Some(Value::String(text)) => {
                    let loaded = text.replace("\r\n", "\n");
                    Ok(Draft {
                        crlf: loaded.len() != text.len(),
                        text: loaded.clone(),
                        loaded,
                    })
                }
                Some(_) => Err("popup.edit_no_text"),
                // A current service always answers for a clip it still has.
                None => return Err(strings::text("popup.qr_daemon_old").to_string()),
            }
        };
        formats.retain(|mime| mime != "text/plain");
        let title = body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok(Self {
            hash: clip.content_hash,
            title: title.to_string(),
            loaded_title: title.to_string(),
            text,
            other_formats: formats.join(", "),
            error: None,
            sending: false,
            focus: true,
        })
    }

    /// The request saving what changed, if anything did.
    fn changes(&self, clip: Uuid, tag: u64) -> Option<UiCmd> {
        let title =
            (self.title.trim() != self.loaded_title.trim()).then(|| self.title.trim().to_string());
        let text = self.text.as_ref().ok().and_then(|draft| {
            // Pasted text can bring its own CRLF.
            let text = draft.text.replace("\r\n", "\n");
            (text != draft.loaded).then(|| {
                if draft.crlf {
                    text.replace('\n', "\r\n")
                } else {
                    text
                }
            })
        });
        (title.is_some() || text.is_some()).then(|| UiCmd::EditSave {
            tag,
            clip,
            title,
            text,
            expected_hash: self.hash.clone(),
        })
    }

    /// Paint the fields into `ui`, the text field filling what is left of
    /// `height` above the buttons.
    fn fields(&mut self, ui: &mut egui::Ui, height: f32) {
        let bottom = ui.cursor().top() + height;
        let label = ui.label(strings::text("popup.edit_title"));
        let title = ui.add(
            egui::TextEdit::singleline(&mut self.title)
                .char_limit(MAX_TITLE_CHARS)
                .desired_width(f32::INFINITY),
        );
        let title = title.labelled_by(label.id);
        if std::mem::take(&mut self.focus) {
            title.request_focus();
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, visible(error));
        }
        let draft = match &mut self.text {
            Ok(draft) => draft,
            Err(why) => {
                ui.label(strings::text(why));
                return;
            }
        };
        if !self.other_formats.is_empty() {
            ui.label(
                strings::text("popup.edit_formats")
                    .replace("{formats}", &visible(&self.other_formats)),
            );
        }
        let label = ui.label(strings::text("popup.edit_text"));
        let row = ui.text_style_height(&egui::TextStyle::Body);
        let buttons = ui.spacing().interact_size.y + 2.0 * ui.spacing().item_spacing.y;
        let room = (bottom - ui.cursor().top() - buttons).max(MIN_TEXT_ROWS * row);
        egui::ScrollArea::vertical()
            .id_salt("popup_edit_text")
            .min_scrolled_height(0.0)
            .max_height(room)
            .show(ui, |ui| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let rows = ((room - ui.spacing().item_spacing.y) / row).floor() as usize;
                ui.add(
                    egui::TextEdit::multiline(&mut draft.text)
                        .desired_rows(rows)
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(label.id);
            });
    }
}

/// What to tell the user about a refused save.
fn save_error(error: IpcError) -> String {
    match error.code.as_str() {
        "conflict" => strings::text("popup.edit_conflict").to_string(),
        "not_found" => strings::text("popup.edit_save_gone").to_string(),
        "unknown_method" => strings::text("popup.qr_daemon_old").to_string(),
        _ => error.message,
    }
}

impl PopupApp {
    /// Open the editor for a history clip and ask for its contents.
    pub(super) fn open_editor(&mut self, clip: Uuid) {
        self.edit_tag = self.edit_tag.wrapping_add(1);
        self.edit = Some(Editor {
            clip,
            tag: self.edit_tag,
            state: State::Loading,
        });
        self.pending_click = None;
        self.make_permanent = None;
        self.cycle = HotkeyCycle::Off;
        self.send(UiCmd::EditLoad(clip, self.edit_tag));
    }

    fn close_editor(&mut self) {
        self.edit = None;
        self.focus_search = true;
    }

    /// The `history.get` reply for the editor.
    pub(super) fn editor_loaded(&mut self, tag: u64, outcome: Result<Value, IpcError>) {
        if let Some(editor) = self.edit.as_mut().filter(|editor| editor.tag == tag) {
            editor.state = match outcome
                .map_err(|error| error.message)
                .and_then(|body| Form::from_reply(&body))
            {
                Ok(form) => State::Ready(form),
                Err(message) => State::Failed(message),
            };
        }
    }

    /// The `history.update` reply for the editor.
    pub(super) fn editor_saved(&mut self, tag: u64, outcome: Result<(), IpcError>) {
        let Some(editor) = self.edit.as_mut().filter(|editor| editor.tag == tag) else {
            return;
        };
        match outcome {
            Ok(()) => {
                self.close_editor();
                self.feed(Event::Refresh);
            }
            Err(error) => {
                if let State::Ready(form) = &mut editor.state {
                    form.error = Some(save_error(error));
                    form.sending = false;
                }
            }
        }
    }

    /// Paint the editor in place of the list, at most `height` tall. Escape
    /// or Cancel closes it; Ctrl+Enter or Save sends what changed.
    pub(super) fn render_editor(&mut self, ui: &mut egui::Ui, height: f32) {
        let (escape, shortcut) = ui.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)
                    || input.consume_key(egui::Modifiers::CTRL, egui::Key::Enter),
            )
        });
        if escape {
            // Held on, it must not go on to close the popup.
            self.qr.hold_escape();
        }
        let Some(editor) = &mut self.edit else {
            return;
        };
        let mut save = shortcut;
        let mut cancel = escape;
        egui::ScrollArea::vertical()
            .id_salt("popup_edit")
            .min_scrolled_height(0.0)
            .max_height(height)
            .show(ui, |ui| {
                let top = ui.cursor().top();
                ui.strong(strings::text("popup.edit_heading"));
                let ready = match &mut editor.state {
                    State::Loading => {
                        ui.label(strings::text("popup.edit_loading"));
                        None
                    }
                    State::Failed(message) => {
                        ui.label(visible(message));
                        None
                    }
                    State::Ready(form) => {
                        let left = height - (ui.cursor().top() - top);
                        form.fields(ui, left);
                        Some(!form.sending)
                    }
                };
                ui.horizontal(|ui| {
                    if let Some(ready) = ready {
                        let button = egui::Button::new(strings::text("popup.edit_save"));
                        save |= ui.add_enabled(ready, button).clicked();
                    }
                    cancel |= ui.button(strings::text("popup.edit_cancel")).clicked();
                });
            });
        if cancel {
            self.close_editor();
        } else if save {
            let State::Ready(form) = &mut editor.state else {
                return;
            };
            if form.sending {
                return;
            }
            if let Some(cmd) = form.changes(editor.clip, editor.tag) {
                form.sending = true;
                form.error = None;
                self.send(cmd);
            } else {
                self.close_editor();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;

    use super::super::{AppParts, PopupApp, STATUS_PERIOD};
    use crate::placement::Rect;

    #[test]
    fn the_editor_asks_for_room_up_to_the_work_area() {
        let (cmds, _commands) = mpsc::channel();
        let (_events, events) = mpsc::channel();
        let mut app = PopupApp::new(AppParts {
            profile: PathBuf::from("edit-rig"),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: true,
            status_period: STATUS_PERIOD,
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        // Wide enough for the list only up to its share of the monitor.
        let work = Rect {
            x: 0,
            y: 0,
            w: 1280,
            h: 720,
        };
        app.popup_fit = Some((400.0, 200.0));
        assert_eq!(app.wanted_size(work, 1.0, None, (400.0, 200.0)), (384, 200));
        app.open_editor(uuid::Uuid::from_u128(1));
        assert_eq!(app.wanted_size(work, 1.0, None, (400.0, 200.0)), (480, 360));
        assert_eq!(
            app.wanted_size(work, 3.0, None, (400.0, 200.0)),
            (1280, 720)
        );
        app.popup_fit = None;
        assert_eq!(app.wanted_fit(1.0), Some(super::MIN_SIZE));
    }
}
