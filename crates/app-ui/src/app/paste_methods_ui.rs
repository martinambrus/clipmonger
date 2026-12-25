//! The per-program paste table keeps row order visible while editing.
use crate::strings;
use clipmonger_core::config::{PasteChord, PasteMethod};
use serde_json::{Map, Value};

const CHOICES: &[PasteMethod] = &[
    PasteMethod::CtrlV,
    PasteMethod::ShiftInsert,
    PasteMethod::CtrlShiftV,
    PasteMethod::Type,
    PasteMethod::None,
];

fn label(method: PasteMethod) -> &'static str {
    match method {
        PasteMethod::CtrlV => "config.paste_ctrl_v",
        PasteMethod::ShiftInsert => "config.paste_shift_insert",
        PasteMethod::CtrlShiftV => "config.paste_ctrl_shift_v",
        PasteMethod::Type => "config.paste_type",
        PasteMethod::None => "config.paste_none",
    }
}

/// A saved row in the words of its controls; a method no control can show
/// stays as written.
pub(super) fn words(row: &Map<String, Value>) -> String {
    row.iter()
        .filter_map(|(name, value)| {
            let text = value.as_str();
            let shown = match (name.as_str(), text) {
                ("app", Some(app)) => app.to_string(),
                ("chord", Some(chord)) => chord.parse().map_or_else(
                    |_| chord.to_string(),
                    |method| strings::text(label(method)).to_string(),
                ),
                _ => format!("{name} {value}"),
            };
            (!shown.is_empty()).then_some(shown)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn editor(ui: &mut egui::Ui, current: &str) -> Option<Value> {
    let mut rows: Vec<PasteChord> = serde_json::from_str(current).unwrap_or_default();
    let changed = table(ui, &mut rows);
    changed.then(|| serde_json::to_value(rows).unwrap_or_default())
}

fn table(ui: &mut egui::Ui, rows: &mut Vec<PasteChord>) -> bool {
    let mut changed = false;
    let mut remove = None;
    for (index, row) in rows.iter_mut().enumerate() {
        ui.push_id(("paste_method", index), |ui| {
            ui.horizontal(|ui| {
                changed |= ui
                    .add(
                        egui::TextEdit::singleline(&mut row.app)
                            .hint_text(strings::text("config.paste_program"))
                            .desired_width(170.0),
                    )
                    .changed();
                let mut method = row.chord.parse().unwrap_or_default();
                let before = method;
                egui::ComboBox::from_id_salt("method")
                    .selected_text(strings::text(label(method)))
                    .show_ui(ui, |ui| {
                        for &value in CHOICES {
                            ui.selectable_value(&mut method, value, strings::text(label(value)));
                        }
                    });
                if method != before {
                    row.chord = method.as_str().into();
                    changed = true;
                }
                if ui.button(strings::text("config.paste_remove")).clicked() {
                    remove = Some(index);
                }
            });
        });
    }
    if let Some(index) = remove {
        rows.remove(index);
        changed = true;
    }
    if ui.button(strings::text("config.paste_add")).clicked() {
        rows.push(PasteChord {
            app: String::new(),
            chord: "ctrl+v".into(),
        });
        changed = true;
    }
    ui.label(strings::text("config.paste_precedence"));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    // Real egui pointer input exercises the add/remove controls without a desktop.
    #[test]
    fn add_and_remove_rows_with_pointer_input() {
        fn button_center(
            ctx: &egui::Context,
            rows: &mut Vec<PasteChord>,
            label: &str,
        ) -> egui::Pos2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    table(ui, rows);
                });
            });
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        Some(text.pos + text.galley.size() / 2.0)
                    }
                    _ => None,
                })
                .expect("button text is rendered")
        }
        fn click(ctx: &egui::Context, at: egui::Pos2, rows: &mut Vec<PasteChord>) {
            for pressed in [true, false] {
                let input = egui::RawInput {
                    events: vec![
                        egui::Event::PointerMoved(at),
                        egui::Event::PointerButton {
                            pos: at,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        table(ui, rows);
                    });
                });
                output.textures_delta.clear();
            }
        }
        let ctx = egui::Context::default();
        let mut rows = Vec::new();
        let at = button_center(&ctx, &mut rows, strings::text("config.paste_add"));
        click(&ctx, at, &mut rows);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].chord, "ctrl+v");
        let at = button_center(&ctx, &mut rows, strings::text("config.paste_remove"));
        click(&ctx, at, &mut rows);
        assert_eq!(rows, Vec::<PasteChord>::new());
    }
}
