//! The per-program capture rules, edited as the JSON values the file holds:
//! whatever a control does not change survives an Apply, so a broken rule
//! from a hand-edited file is never dropped or rewritten.
use clipmonger_core::config::{PrivacyConfig, ProgramRule};
use clipmonger_platform::capture_rules;
use serde_json::{json, Map, Value};

use crate::strings;

/// Format classes a rule may leave out, with their labels.
const SKIPPABLE: [(&str, &str); 4] = [
    ("html", "config.rules_skip_html"),
    ("rtf", "config.rules_skip_rtf"),
    ("image", "config.rules_skip_image"),
    ("files", "config.rules_skip_files"),
];

/// A saved rule in the words of its controls; what no control can show, and
/// what the user typed, stays as written.
pub(super) fn words(rule: &Map<String, Value>) -> String {
    let typed = |value: &Value| {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_string)
    };
    let mut words: Vec<String> = rule.get("app").map(typed).into_iter().collect();
    match rule.get("store") {
        None | Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            words.push(strings::text("config.rules_store_nothing").to_string());
        }
        Some(other) => words.push(format!("store {other}")),
    }
    let skip: Vec<String> = as_list(rule.get("skip"))
        .iter()
        .map(|class| {
            SKIPPABLE
                .iter()
                .find(|(known, _)| class.as_str() == Some(known))
                .map_or_else(|| typed(class), |(_, id)| strings::text(id).to_string())
        })
        .collect();
    if !skip.is_empty() {
        let label = strings::text("config.rules_skip");
        words.push(format!("{label} {}", skip.join(", ")));
    }
    words.extend(
        rule.iter()
            .filter(|(name, _)| {
                !["app", "store", "skip", "ignore_patterns"].contains(&name.as_str())
            })
            .map(|(name, value)| format!("{name} {}", typed(value))),
    );
    // Last, one per line as in their box.
    let patterns: Vec<String> = as_list(rule.get("ignore_patterns"))
        .iter()
        .map(typed)
        .collect();
    if !patterns.is_empty() {
        let label = strings::text("config.rules_patterns");
        words.push(format!("{label}:\n{}", patterns.join("\n")));
    }
    words.join(", ")
}

/// The rows on screen. They outlive one pass, to hold text that cannot be
/// saved as it stands.
#[derive(Debug, Default)]
pub(super) struct RulesEditor {
    /// The list the rows show; another one from the document rebuilds them.
    seen: Option<Value>,
    rows: Vec<Row>,
    /// The row whose program field takes the keyboard at the next draw.
    focus: Option<usize>,
    /// A rule added from outside the window, not staged yet.
    added: bool,
}

#[derive(Debug)]
struct Row {
    value: Value,
    /// The pattern box, one pattern per line.
    patterns: String,
    /// Only what was typed here is checked: a file's broken parts must not
    /// block an Apply.
    app_typed: bool,
    patterns_typed: bool,
}

/// A list given as one value is a list of that value, as the service reads it.
fn as_list(value: Option<&Value>) -> Vec<Value> {
    match value {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(one) => vec![one.clone()],
    }
}

impl Row {
    fn new(value: Value) -> Self {
        let patterns = as_list(value.get("ignore_patterns"))
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            value,
            patterns,
            app_typed: false,
            patterns_typed: false,
        }
    }

    fn app(&self) -> &str {
        self.value.get("app").and_then(Value::as_str).unwrap_or("")
    }

    fn typed_patterns(&self) -> Vec<String> {
        self.patterns
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect()
    }

    fn no_program(&self) -> bool {
        self.app_typed && self.app().trim().is_empty()
    }

    fn bad_patterns(&self) -> bool {
        self.patterns_typed
            && clipmonger_core::ignore_patterns::validate_all(&self.typed_patterns()).is_err()
    }

    /// Why what was typed cannot be saved.
    fn error(&self) -> Option<&'static str> {
        if self.no_program() {
            Some("config.paste_empty_program")
        } else if self.bad_patterns() {
            Some("config.invalid_pattern")
        } else {
            None
        }
    }

    /// The rule as the service reads it, when it reads anything of it.
    fn privacy(&self) -> Option<PrivacyConfig> {
        serde_json::from_value(json!({"rules": [self.value]})).ok()
    }

    /// Whether this is a rule of `program`'s own, matched as captures are.
    fn names(&self, program: &str) -> bool {
        self.app().trim() != "*"
            && self.privacy().is_some_and(|privacy| {
                let rules: Vec<ProgramRule> = privacy
                    .program_rules()
                    .into_iter()
                    .map(|rule| ProgramRule {
                        store: false,
                        ..rule
                    })
                    .collect();
                capture_rules::decide(&rules, false, &[vec![program]])
                    .refusal
                    .is_some()
            })
    }

    /// What the service will make of an entry it cannot read in full.
    fn broken_note(&self) -> Option<String> {
        if !self.value.is_object() {
            return Some(strings::text("config.rules_not_rule").to_string());
        }
        if self.app().trim().is_empty() {
            return (!self.app_typed).then(|| strings::text("config.rules_no_program").to_string());
        }
        let parts = self
            .privacy()?
            .rule_problems()
            .iter()
            .map(|problem| {
                problem
                    .key
                    .trim_start_matches("privacy.rules[0]")
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(", ");
        (!parts.is_empty()).then(|| strings::text("config.rules_broken").replace("{parts}", &parts))
    }

    /// The controls of one rule. Returns whether something was changed.
    fn show(&mut self, ui: &mut egui::Ui, focus: bool) -> bool {
        if let Some(note) = self.broken_note() {
            ui.colored_label(ui.visuals().warn_fg_color, note);
        }
        let Some(mut entry) = self.value.as_object().cloned() else {
            return false;
        };
        let mut changed = false;
        let mut app = self.app().to_string();
        let program = ui.add(
            egui::TextEdit::singleline(&mut app)
                .id_salt("program")
                .hint_text(strings::text("config.rules_program"))
                .desired_width(f32::INFINITY),
        );
        if focus {
            program.request_focus();
            program.scroll_to_me(Some(egui::Align::Center));
        }
        if program.changed() {
            entry.insert("app".into(), app.into());
            self.app_typed = true;
            changed = true;
        }
        // A `store` that is not true or false stores nothing.
        let mut nothing = entry
            .get("store")
            .is_some_and(|store| store.as_bool() != Some(true));
        if ui
            .checkbox(&mut nothing, strings::text("config.rules_store_nothing"))
            .changed()
        {
            if nothing {
                entry.insert("store".into(), false.into());
            } else {
                entry.remove("store");
            }
            changed = true;
        }
        changed |= skip_boxes(ui, &mut entry);
        ui.label(strings::text("config.rules_patterns"));
        let patterns = ui.add(
            egui::TextEdit::multiline(&mut self.patterns)
                .id_salt("patterns")
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace),
        );
        if patterns.changed() {
            self.patterns_typed = true;
            let mut list: Vec<Value> = self.typed_patterns().into_iter().map(Value::from).collect();
            list.extend(
                as_list(entry.get("ignore_patterns"))
                    .into_iter()
                    .filter(|item| !item.is_string()),
            );
            if list.is_empty() {
                entry.remove("ignore_patterns");
            } else {
                entry.insert("ignore_patterns".into(), list.into());
            }
            changed = true;
        }
        if changed {
            self.value = Value::Object(entry);
        }
        if let Some(id) = self.error() {
            ui.colored_label(ui.visuals().error_fg_color, strings::text(id));
        }
        changed
    }
}

fn skip_boxes(ui: &mut egui::Ui, entry: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    let mut skip = as_list(entry.get("skip"));
    ui.horizontal(|ui| {
        ui.label(strings::text("config.rules_skip"));
        for (class, label) in SKIPPABLE {
            let mut on = skip.iter().any(|item| item.as_str() == Some(class));
            if ui.checkbox(&mut on, strings::text(label)).changed() {
                if on {
                    skip.push(class.into());
                } else {
                    skip.retain(|item| item.as_str() != Some(class));
                }
                changed = true;
            }
        }
    });
    if changed {
        if skip.is_empty() {
            entry.remove("skip");
        } else {
            entry.insert("skip".into(), skip.into());
        }
    }
    changed
}

/// The context menu item of a clip copied from `program`; returns the
/// program when it is picked.
pub(super) fn menu_item(
    ui: &mut egui::Ui,
    menu: &mut super::menu_ui::Menu,
    program: Option<&str>,
) -> Option<String> {
    let program = program.filter(|program| !program.trim().is_empty())?;
    let label = strings::text("popup.program_rules")
        .replace("{program}", &crate::macro_text::visible(program));
    if !menu.entry("popup.program_rules", &ui.button(label)) {
        return None;
    }
    ui.close();
    Some(program.to_string())
}

impl RulesEditor {
    /// Show `list`, the staged or else the saved rules. Rows holding text
    /// that cannot be saved stay until it is fixed or reverted.
    pub(super) fn sync(&mut self, list: &Value) {
        if self.rows.iter().any(|row| row.error().is_some()) || self.seen.as_ref() == Some(list) {
            return;
        }
        self.rows = as_list(Some(list)).into_iter().map(Row::new).collect();
        self.seen = Some(list.clone());
    }

    /// Go to `program`'s own rule. Without one, add a rule for it above the
    /// first `*` rule, which would otherwise decide for it.
    pub(super) fn focus(&mut self, program: &str) {
        let index = self
            .rows
            .iter()
            .position(|row| row.names(program))
            .unwrap_or_else(|| {
                let at = self
                    .rows
                    .iter()
                    .position(|row| row.app().trim() == "*")
                    .unwrap_or(self.rows.len());
                self.rows.insert(at, Row::new(json!({"app": program})));
                self.added = true;
                at
            });
        self.focus = Some(index);
    }

    /// Draw the rules. After a change: the list to stage, or `Err` while it
    /// holds something that cannot be saved.
    pub(super) fn show(&mut self, ui: &mut egui::Ui) -> Option<Result<Value, ()>> {
        ui.label(strings::text("config.rules_help"));
        let mut changed = std::mem::take(&mut self.added);
        let focus = self.focus.take();
        let mut swap = None;
        let mut remove = None;
        let count = self.rows.len();
        for (index, row) in self.rows.iter_mut().enumerate() {
            ui.push_id(("rule", index), |ui| {
                ui.group(|ui| {
                    changed |= row.show(ui, focus == Some(index));
                    ui.horizontal(|ui| {
                        let up = egui::Button::new(strings::text("config.rules_up"));
                        if ui.add_enabled(index > 0, up).clicked() {
                            swap = Some((index - 1, index));
                        }
                        let down = egui::Button::new(strings::text("config.rules_down"));
                        if ui.add_enabled(index + 1 < count, down).clicked() {
                            swap = Some((index, index + 1));
                        }
                        if ui.button(strings::text("config.rules_remove")).clicked() {
                            remove = Some(index);
                        }
                    });
                });
            });
        }
        if let Some((a, b)) = swap {
            self.rows.swap(a, b);
            changed = true;
        }
        if let Some(index) = remove {
            self.rows.remove(index);
            changed = true;
        }
        if ui.button(strings::text("config.rules_add")).clicked() {
            self.rows.push(Row {
                app_typed: true,
                ..Row::new(json!({"app": ""}))
            });
            changed = true;
        }
        if !changed {
            return None;
        }
        if self.rows.iter().any(|row| row.error().is_some()) {
            return Some(Err(()));
        }
        let list = Value::Array(self.rows.iter().map(|row| row.value.clone()).collect());
        self.seen = Some(list.clone());
        Some(Ok(list))
    }
}
