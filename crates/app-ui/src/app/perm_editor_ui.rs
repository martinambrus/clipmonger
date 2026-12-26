//! The Permanent Clips tab: groups, clips, their order and the editor.

use clipmonger_core::model::PermanentKind;
use egui::text::{CCursor, CCursorRange};

use super::settings_ui::permanent_command;
use super::ConfigWindowState;
use crate::ipc_bridge::UiCmd;
use crate::macro_editor::{self, TestView};
use crate::macro_text::visible_name;
use crate::{permanents::PermanentDraft, strings};

/// What the keys and buttons move.
#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Groups,
    Clips,
}

pub(super) fn show(
    ui: &mut egui::Ui,
    config: &mut ConfigWindowState,
    send: &mut Vec<UiCmd>,
    export: &mut Option<String>,
) {
    ui.label(strings::text("perm.immediate_note"));
    ui.label(strings::text(if config.hotkey_command.is_some() {
        "perm.hotkey_manual"
    } else {
        "perm.hotkey_note"
    }));
    ui.label(strings::text("perm.move_keys"));
    let (group_focus, group_move) = groups(ui, config, send, export);
    let (clip_focus, clip_move) = clips(ui, config, send);
    let focused = if group_focus {
        Some(List::Groups)
    } else {
        clip_focus.then_some(List::Clips)
    };
    let by_key = focused.and_then(|list| {
        ui.input_mut(|input| {
            if input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp) {
                Some((list, true))
            } else if input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown) {
                Some((list, false))
            } else {
                None
            }
        })
    });
    let moved = group_move
        .map(|up| (List::Groups, up))
        .or_else(|| clip_move.map(|up| (List::Clips, up)))
        .or(by_key);
    if let Some((list, up)) = moved {
        // The selection is named before the move so that it follows the item.
        match list {
            List::Groups => {
                if let Some(name) = config.perm_vm.editor_group().map(|g| g.name.clone()) {
                    let clip = config.perm_vm.editor_selected();
                    config.perm_vm.select_editor_group(&name);
                    if let Some(id) = clip {
                        config.perm_vm.select_editor_clip(id);
                    }
                    send.push(UiCmd::PermGroupMove(name, up));
                }
            }
            List::Clips => {
                if let Some(id) = config.perm_vm.editor_selected() {
                    config.perm_vm.select_editor_clip(id);
                    send.push(UiCmd::PermMove(id, up));
                }
            }
        }
    }
    draft(ui, config, send);
}

/// The up and down buttons of the item at `at` of `len`.
fn move_buttons(
    ui: &mut egui::Ui,
    at: usize,
    len: usize,
    up_id: &str,
    down_id: &str,
) -> Option<bool> {
    let mut moved = None;
    if ui
        .add_enabled(at > 0, egui::Button::new(strings::text(up_id)))
        .clicked()
    {
        moved = Some(true);
    }
    if ui
        .add_enabled(at + 1 < len, egui::Button::new(strings::text(down_id)))
        .clicked()
    {
        moved = Some(false);
    }
    moved
}

/// One list row; a click also gives it the keyboard, for Alt+Up and Alt+Down.
fn row(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let response = ui.selectable_label(selected, label);
    if response.clicked() {
        response.request_focus();
    }
    response
}

fn groups(
    ui: &mut egui::Ui,
    config: &mut ConfigWindowState,
    send: &mut Vec<UiCmd>,
    export: &mut Option<String>,
) -> (bool, Option<bool>) {
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::TextEdit::singleline(&mut config.perm_group_new));
        ui.checkbox(
            &mut config.perm_editor.new_group_hidden,
            strings::text("perm.new_group_hidden"),
        );
        if ui.button(strings::text("perm.new_group")).clicked() {
            let name = config.perm_group_new.clone();
            send.push(if config.perm_editor.new_group_hidden {
                UiCmd::PermGroupCreateHidden(name)
            } else {
                UiCmd::PermGroupCreate(name)
            });
        }
    });
    let groups = config.perm_vm.group_infos().to_vec();
    let open = config.perm_vm.editor_group().cloned();
    let mut focused = false;
    for group in &groups {
        let label = if group.system {
            strings::text("perm.group_hidden").replace("{name}", &visible_name(&group.name))
        } else {
            visible_name(&group.name)
        };
        let selected = open.as_ref().is_some_and(|g| g.name == group.name);
        let response = row(ui, selected, &label);
        focused |= response.has_focus();
        if response.clicked() {
            config.perm_vm.select_editor_group(&group.name);
        }
    }
    let mut moved = None;
    if let Some(open) = open {
        let at = groups.iter().position(|g| g.name == open.name).unwrap_or(0);
        ui.horizontal_wrapped(|ui| {
            moved = move_buttons(ui, at, groups.len(), "perm.group_up", "perm.group_down");
        });
        if open.count > 0 {
            ui.label(strings::text("perm.group_not_empty"));
        }
        if ui
            .add_enabled(
                open.count == 0,
                egui::Button::new(strings::text("perm.delete_group")),
            )
            .clicked()
        {
            send.push(UiCmd::PermGroupDelete(open.name.clone()));
        }
        if ui.button(strings::text("perm.export_group")).clicked() {
            *export = Some(open.name);
        }
    }
    (focused, moved)
}

fn clips(
    ui: &mut egui::Ui,
    config: &mut ConfigWindowState,
    send: &mut Vec<UiCmd>,
) -> (bool, Option<bool>) {
    ui.separator();
    let oversized = config.perm_vm.oversized;
    if oversized > 0 {
        ui.label(strings::counted("perm.oversized", oversized));
    }
    let rows: Vec<(uuid::Uuid, String)> = config
        .perm_vm
        .editor_clips()
        .iter()
        .map(|clip| {
            let mut label = clip.name.clone();
            if let Some(hotkey) = &clip.hotkey {
                label.push(' ');
                label.push_str(hotkey);
            }
            label = visible_name(&label);
            if clip.kind == PermanentKind::Macro {
                label = strings::text("perm.row_macro").replace("{name}", &label);
            }
            (clip.id, label)
        })
        .collect();
    if rows.is_empty() {
        ui.label(strings::text("perm.empty_group"));
    }
    let current = config.perm_vm.editor_selected();
    let mut focused = false;
    for (id, label) in &rows {
        let response = row(ui, current == Some(*id), label);
        focused |= response.has_focus();
        if response.clicked() {
            config.perm_vm.select_editor_clip(*id);
            config.perm_vm.begin_edit(*id);
        }
    }
    let mut moved = None;
    if let Some(id) = config.perm_vm.editor_selected() {
        let at = rows.iter().position(|(row, _)| *row == id).unwrap_or(0);
        ui.horizontal_wrapped(|ui| {
            moved = move_buttons(ui, at, rows.len(), "perm.clip_up", "perm.clip_down");
        });
    }
    if config
        .perm_vm
        .editor_selected()
        .is_some_and(|id| config.perm_vm.body_omitted.contains(&id))
    {
        ui.label(strings::text("perm.body_omitted"));
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button(strings::text("perm.new_clip")).clicked() {
            config.perm_vm.begin_new();
        }
        let Some(id) = config.perm_vm.editor_selected() else {
            return;
        };
        if ui.button(strings::text("perm.delete_clip")).clicked() {
            config.perm_confirm_delete = Some(id);
        }
        if let Some(command) = config.hotkey_command.as_deref() {
            if ui.button(strings::text("perm.copy_command")).clicked() {
                ui.ctx().copy_text(permanent_command(command, id));
            }
        }
    });
    if let Some(id) = config.perm_vm.editor_selected() {
        if config.perm_confirm_delete == Some(id) {
            ui.label(strings::text("perm.delete_confirm"));
            if ui.button(strings::text("perm.delete_clip")).clicked() {
                send.push(UiCmd::PermDelete(id));
            }
        }
    }
    (focused, moved)
}

fn draft(ui: &mut egui::Ui, config: &mut ConfigWindowState, send: &mut Vec<UiCmd>) {
    let Some(draft) = &mut config.perm_vm.draft else {
        return;
    };
    let editor = &mut config.perm_editor;
    ui.separator();
    ui.label(strings::text("perm.name"));
    ui.add(egui::TextEdit::singleline(&mut draft.name));
    ui.label(strings::text("perm.group"));
    ui.add(egui::TextEdit::singleline(&mut draft.group));
    ui.label(strings::text("perm.hotkey"));
    ui.add(egui::TextEdit::singleline(&mut draft.hotkey));
    ui.horizontal(|ui| {
        ui.label(strings::text("perm.kind"));
        ui.radio_value(
            &mut draft.kind,
            PermanentKind::Paste,
            strings::text("perm.kind_paste"),
        );
        ui.radio_value(
            &mut draft.kind,
            PermanentKind::Macro,
            strings::text("perm.kind_macro"),
        );
    });
    let body_id = egui::Id::unique(("perm_body", draft.id));
    if draft.kind == PermanentKind::Macro {
        ui.label(strings::text("macro.help"));
        let script_id = egui::Id::unique(("perm_script", draft.id));
        if ui.available_width() >= SIDE_BY_SIDE {
            ui.columns(2, |columns| {
                macro_text_pane(&mut columns[0], draft, body_id);
                script_pane(&mut columns[1], draft, script_id);
            });
        } else {
            macro_text_pane(ui, draft, body_id);
            script_pane(ui, draft, script_id);
        }
        test_pane(ui, draft, editor, send);
    } else {
        ui.label(strings::text("perm.body"));
        ui.add(
            egui::TextEdit::multiline(&mut draft.body)
                .id(body_id)
                .desired_width(f32::INFINITY),
        );
    }
    let save = ui.button(strings::text("perm.save")).clicked();
    if ui.button(strings::text("perm.cancel_edit")).clicked() {
        config.perm_vm.draft = None;
    } else if save {
        self::save(config, send);
    }
}

/// The narrowest page on which the script stands beside the macro text.
const SIDE_BY_SIDE: f32 = 640.0;

fn code_edit(ui: &mut egui::Ui, text: &mut String, id: egui::Id, rows: usize) {
    ui.add(
        egui::TextEdit::multiline(text)
            .id(id)
            .code_editor()
            .desired_rows(rows)
            .desired_width(f32::INFINITY),
    );
}

/// One entry of an insert menu; true when it is picked.
fn insert_entry(ui: &mut egui::Ui, text: &str, description: &str) -> egui::Response {
    let label = strings::text("macro.insert_entry")
        .replace("{description}", strings::text(description))
        .replace("{command}", text);
    ui.add(egui::Button::new(label).wrap_mode(egui::TextWrapMode::Extend))
}

fn examples_menu(
    ui: &mut egui::Ui,
    title: &str,
    examples: &[(&str, &str)],
    insert: &mut Option<String>,
) {
    ui.menu_button(strings::text(title), |ui| {
        for (name, source) in examples {
            if ui.button(strings::text(name)).clicked() {
                *insert = Some(strings::text(source).to_string());
                ui.close();
            }
        }
    });
}

fn macro_text_pane(ui: &mut egui::Ui, draft: &mut PermanentDraft, body_id: egui::Id) {
    ui.label(strings::text("perm.macro_body"));
    code_edit(ui, &mut draft.body, body_id, 4);
    let mut insert: Option<String> = None;
    ui.horizontal_wrapped(|ui| {
        ui.menu_button(strings::text("macro.insert"), |ui| {
            for (section, commands) in macro_editor::INSERTS {
                ui.menu_button(strings::text(section), |ui| {
                    egui::ScrollArea::vertical()
                        // The longest section is taller than a popup usually gets.
                        .min_scrolled_height(520.0)
                        .max_height(520.0)
                        .show(ui, |ui| {
                            for (command, description) in *commands {
                                let entry = insert_entry(ui, command, description);
                                let entry = if command.starts_with("[KEY=") {
                                    entry.on_hover_text(strings::text("macro.key_help"))
                                } else {
                                    entry
                                };
                                if entry.clicked() {
                                    insert = Some((*command).to_string());
                                    ui.close();
                                }
                            }
                        });
                });
            }
        });
        examples_menu(ui, "macro.examples", macro_editor::EXAMPLES, &mut insert);
    });
    if let Some(text) = insert {
        insert_at_cursor(ui.ctx(), body_id, &mut draft.body, &text);
    }
    ui.strong(strings::text("macro.check_title"));
    let lines = macro_editor::check(&draft.body);
    let unused = draft.js.trim().is_empty() && macro_editor::declares_commands(&draft.body);
    if lines.is_empty() && !unused {
        ui.label(strings::text("macro.check_ok"));
    }
    for line in lines {
        ui.label(line.text());
    }
    if unused {
        ui.label(strings::text("macro.note_declared"));
    }
    if macro_editor::starts_programs(&draft.body) {
        ui.checkbox(&mut draft.run_in_shell, strings::text("macro.run_shell"));
        ui.label(strings::text("macro.run_stdin"));
        ui.label(strings::text("macro.run_limits"));
        ui.label(strings::text("macro.run_asks"));
    }
}

fn script_pane(ui: &mut egui::Ui, draft: &mut PermanentDraft, script_id: egui::Id) {
    ui.label(strings::text("macro.script_label"));
    code_edit(ui, &mut draft.js, script_id, 8);
    ui.label(strings::text("macro.script_help"));
    let mut insert: Option<String> = None;
    ui.horizontal_wrapped(|ui| {
        ui.menu_button(strings::text("macro.script_insert"), |ui| {
            for (call, description) in macro_editor::SCRIPT_INSERTS {
                if insert_entry(ui, call, description).clicked() {
                    insert = Some((*call).to_string());
                    ui.close();
                }
            }
        });
        examples_menu(
            ui,
            "macro.script_examples",
            macro_editor::SCRIPT_EXAMPLES,
            &mut insert,
        );
    });
    if let Some(text) = insert {
        insert_at_cursor(ui.ctx(), script_id, &mut draft.js, &text);
    }
    if !draft.js.trim().is_empty() {
        ui.checkbox(&mut draft.js_on, strings::text("macro.script_run"));
        if !draft.js_on {
            ui.label(strings::text("macro.script_off_note"));
        }
    }
}

fn test_pane(
    ui: &mut egui::Ui,
    draft: &PermanentDraft,
    editor: &mut macro_editor::EditorState,
    send: &mut Vec<UiCmd>,
) {
    let (body, js, shell) = (&draft.body, &draft.js, draft.run_in_shell);
    if ui
        .add_enabled(
            !body.is_empty() || !js.trim().is_empty(),
            egui::Button::new(strings::text("macro.test")),
        )
        .clicked()
    {
        send.push(editor.test(body, js, shell));
    }
    if editor.testing(body, js, shell) {
        ui.label(strings::text("macro.test_running"));
    }
    if let Some(result) = editor.result_for(body, js, shell) {
        ui.separator();
        match result {
            Ok(view) => test_view(ui, view),
            Err(message) => {
                ui.label(message);
            }
        }
        ui.separator();
    }
}

fn test_view(ui: &mut egui::Ui, view: &TestView) {
    ui.strong(strings::text("macro.test_title"));
    if let Some(outcome) = &view.outcome {
        ui.label(outcome);
    }
    if view.steps.is_empty() {
        return;
    }
    if view.text.is_empty() {
        ui.label(strings::text("macro.test_no_text"));
    } else {
        ui.label(strings::text("macro.test_text"));
        ui.monospace(&view.text);
    }
    if view.newest_clip {
        ui.label(strings::text("macro.test_newest_clip"));
    }
    if view.output_missing {
        ui.label(strings::text("macro.test_output_note"));
    }
    if view.script_output_missing {
        ui.label(strings::text("macro.test_script_output_note"));
    }
    ui.label(strings::text("macro.test_steps"));
    for (number, step) in (1..).zip(&view.steps) {
        ui.horizontal(|ui| {
            ui.label(number.to_string());
            ui.add(egui::Label::new(step).wrap());
        });
    }
}

fn insert_at_cursor(ctx: &egui::Context, id: egui::Id, body: &mut String, text: &str) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    let selection = state
        .cursor
        .char_range()
        .map(|range| (range.primary.index.into(), range.secondary.index.into()));
    let after = macro_editor::insert_at(body, selection, text);
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(after))));
    state.store(ctx, id);
    ctx.memory_mut(|memory| memory.request_focus(id));
}

fn save(config: &mut ConfigWindowState, send: &mut Vec<UiCmd>) {
    match config.perm_vm.validate_draft() {
        Ok(params) => {
            config.error.clear();
            match config.perm_vm.draft.as_ref().and_then(|d| d.id) {
                Some(id) => {
                    if let Some(clip) = config.perm_vm.updated_clip(id, params) {
                        send.push(UiCmd::PermUpdate(clip));
                    }
                }
                None => send.push(UiCmd::PermCreate(params)),
            }
        }
        Err(id) => config.error = strings::text(id).to_string(),
    }
}
