//! The Export and Import parts of the Databases tab, and what the app does
//! with the answers.

use std::time::Instant;

use clipmonger_ipc::proto::IpcError;
use serde_json::Value;

use super::{paste_methods_ui, rules_ui, settings_ui, PopupApp};
use crate::chord::{display_chord, parse_popup_chord};
use crate::config_model::Kind;
use crate::ipc_bridge::UiCmd;
use crate::keymap::CONFIG_ACTIONS;
use crate::macro_text::{visible, visible_name};
use crate::strings;
use crate::theme::ThemeMode;
use crate::transfer_panel::{unshown_keys, Busy, Checked, Outcome, Panel, Request, POLL_EVERY};

/// Most lines of one list in a summary; the rest are counted.
const LIST_SHOWN: usize = 20;

/// Longest old or new value shown in a list of settings changes.
const VALUE_SHOWN: usize = 200;

/// Entries of a list change shown before the rest is opened, and the height
/// the opened rest takes at most.
const ENTRIES_SHOWN: usize = 5;
const ENTRIES_HEIGHT: f32 = 200.0;

impl PopupApp {
    pub(super) fn on_transfer(&mut self, request: &Request, outcome: Result<Value, IpcError>) {
        let Ok(mut config) = self.config.lock() else {
            return;
        };
        let was = config.transfer.busy.is_some();
        let followup = config.transfer.reply(request, outcome, Instant::now());
        let ended = was && config.transfer.busy.is_none();
        drop(config);
        if let Some(next) = followup.send {
            self.send(UiCmd::Transfer(next));
        }
        if let Some(keys) = followup.refresh {
            self.settings_changed(&keys);
        }
        // The counts on the Databases tab.
        if ended && matches!(request, Request::Status(_)) {
            self.send(UiCmd::DbInfo(false));
        }
    }

    /// Settings were written other than by the form: read them again, and
    /// drop what was typed over the ones that changed.
    pub(super) fn settings_changed(&mut self, keys: &[String]) {
        if let Ok(mut config) = self.config.lock() {
            for key in keys {
                let row = if key == "popup.keys" {
                    "popup.keys.*"
                } else {
                    key.as_str()
                };
                if let Some(doc) = &mut config.doc {
                    doc.unstage(row);
                }
                config.edits.remove(row);
                config.field_errors.remove(row);
                if key == "privacy.rules" {
                    config.rules = super::rules_ui::RulesEditor::default();
                }
                // A theme or a key map no longer in the file is not in the
                // reply either, so the defaults are put back here.
                if key == "ui.theme" {
                    config.theme = ThemeMode::default();
                    config.font_scale = settings_ui::DEFAULT_FONT_SCALE;
                }
            }
        }
        if keys.iter().any(|key| key.starts_with("popup.keys")) {
            let _ = self.vm.apply_keys(&std::collections::BTreeMap::new());
        }
        self.send(UiCmd::ConfigGet);
    }

    /// Open Settings at the export of `group` alone.
    pub(super) fn open_group_export(&mut self, group: &str) {
        self.open_settings(Some("databases"));
        if let Ok(mut config) = self.config.lock() {
            config.filter.clear();
            config.transfer.export_group(group);
        }
        self.send(UiCmd::DbInfo(false));
        self.feed(crate::shell::Event::ToSettings);
    }
}

/// Ask how far the job is when that is due, on whichever tab, and wake up
/// for the next question.
pub(super) fn poll(ui: &egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    send.extend(panel.poll(Instant::now()).map(UiCmd::Transfer));
    if panel.busy.is_some() {
        ui.ctx().request_repaint_after(POLL_EVERY / 2);
    }
}

fn start(panel: &mut Panel, request: Option<Request>, send: &mut Vec<UiCmd>) {
    if let Some(request) = request {
        send.extend(panel.start(request, Instant::now()).map(UiCmd::Transfer));
    }
}

/// A full-width path field.
fn path_field(ui: &mut egui::Ui, label: &str, path: &mut String) {
    ui.label(strings::text(label));
    ui.add(egui::TextEdit::singleline(path).desired_width(f32::INFINITY));
}

fn warn(ui: &mut egui::Ui, text: impl Into<String>) {
    let color = ui.visuals().warn_fg_color;
    ui.colored_label(color, text.into());
}

/// The progress of the job under way, with its Cancel button.
fn progress(ui: &mut egui::Ui, panel: &mut Panel, export: bool, send: &mut Vec<UiCmd>) {
    let Some(busy) = panel
        .busy
        .as_ref()
        .filter(|busy| busy.request.is_export() == export)
    else {
        return;
    };
    ui.label(progress_text(busy));
    let cancellable = matches!(
        busy.request,
        Request::Export { .. } | Request::Plan { .. } | Request::Apply { .. }
    );
    let cancelling = busy.cancelling;
    if cancellable
        && ui
            .add_enabled(
                !cancelling,
                egui::Button::new(strings::text("transfer.cancel")),
            )
            .clicked()
    {
        send.extend(panel.cancel().map(UiCmd::Transfer));
    }
}

fn progress_text(busy: &Busy) -> String {
    let id = match busy.request {
        Request::Export { .. } | Request::ExportSettings { .. } => "transfer.exporting",
        Request::Plan { .. } | Request::CheckSettings { .. } => "transfer.checking",
        _ => "transfer.importing",
    };
    let mut text = strings::text(id).to_string();
    if busy.total > 0 {
        text.push(' ');
        text.push_str(
            &strings::text("transfer.progress")
                .replace("{done}", &busy.done.to_string())
                .replace("{total}", &busy.total.to_string()),
        );
    }
    text
}

/// The whole of both parts.
pub(super) fn show(
    ui: &mut egui::Ui,
    panel: &mut Panel,
    groups: &[String],
    hidden: &[String],
    encrypted: bool,
    send: &mut Vec<UiCmd>,
) {
    export_part(ui, panel, groups, hidden, encrypted, send);
    ui.separator();
    import_part(ui, panel, send);
}

fn export_part(
    ui: &mut egui::Ui,
    panel: &mut Panel,
    groups: &[String],
    hidden: &[String],
    encrypted: bool,
    send: &mut Vec<UiCmd>,
) {
    let heading = ui.strong(strings::text("transfer.export_title"));
    if std::mem::take(&mut panel.reveal) {
        heading.scroll_to_me(Some(egui::Align::TOP));
    }
    ui.checkbox(&mut panel.history, strings::text("transfer.history"));
    ui.checkbox(&mut panel.permanents, strings::text("transfer.permanents"));
    if panel.permanents {
        ui.indent("export_groups", |ui| {
            ui.checkbox(&mut panel.all_groups, strings::text("transfer.all_groups"));
            if !panel.all_groups {
                for name in groups {
                    let mut on = panel.groups.contains(name);
                    let label = if hidden.contains(name) {
                        strings::text("perm.group_hidden").replace("{name}", &visible_name(name))
                    } else {
                        visible_name(name)
                    };
                    if ui.checkbox(&mut on, label).changed() {
                        if on {
                            panel.groups.insert(name.clone());
                        } else {
                            panel.groups.remove(name);
                        }
                    }
                }
            }
        });
    }
    ui.checkbox(&mut panel.settings, strings::text("transfer.settings"));
    ui.add_enabled(
        panel.history,
        egui::Checkbox::new(&mut panel.sources, strings::text("transfer.sources")),
    );
    path_field(ui, "transfer.export_path", &mut panel.path);
    warn(
        ui,
        strings::text(if encrypted {
            "transfer.not_encrypted"
        } else {
            "transfer.readable_warning"
        }),
    );
    let idle = panel.busy.is_none();
    let export = panel.export_request(groups);
    if ui
        .add_enabled(
            idle && export.is_some(),
            egui::Button::new(strings::text("transfer.export")),
        )
        .clicked()
    {
        start(panel, export, send);
    }
    export_status(ui, panel, false, send);
    path_field(ui, "transfer.settings_path", &mut panel.settings_path);
    let settings = panel.export_settings_request();
    if ui
        .add_enabled(
            idle && settings.is_some(),
            egui::Button::new(strings::text("transfer.export_settings")),
        )
        .clicked()
    {
        start(panel, settings, send);
    }
    export_status(ui, panel, true, send);
}

/// Below the button that started it: the question about an existing file, the
/// progress and the result.
fn export_status(ui: &mut egui::Ui, panel: &mut Panel, settings: bool, send: &mut Vec<UiCmd>) {
    let ours = |request: &Request| {
        request.is_export() && matches!(request, Request::ExportSettings { .. }) == settings
    };
    if let Some(again) = panel.overwrite.clone().filter(|again| ours(again)) {
        let path = again.params()["path"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        warn(
            ui,
            strings::text("transfer.overwrite").replace("{path}", &visible(&path)),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button(strings::text("transfer.replace")).clicked() {
                start(panel, Some(again.clone()), send);
            }
            if ui.button(strings::text("transfer.keep")).clicked() {
                panel.overwrite = None;
            }
        });
    }
    if panel.busy.as_ref().is_some_and(|busy| ours(&busy.request)) {
        progress(ui, panel, true, send);
    }
    match &panel.export_outcome {
        Some((of_settings, outcome)) if *of_settings == settings => show_outcome(ui, outcome),
        _ => {}
    }
}

fn import_part(ui: &mut egui::Ui, panel: &mut Panel, send: &mut Vec<UiCmd>) {
    ui.strong(strings::text("transfer.import_title"));
    path_field(ui, "transfer.import_path", &mut panel.import_path);
    let check = panel.check_request();
    if ui
        .add_enabled(
            panel.busy.is_none() && check.is_some(),
            egui::Button::new(strings::text("transfer.check")),
        )
        .clicked()
    {
        start(panel, check, send);
    }
    if let Some(checked) = panel.checked.clone() {
        summary(ui, panel, &checked, send);
    }
    progress(ui, panel, false, send);
    if let Some(outcome) = &panel.import_outcome {
        let shown = ui.scope(|ui| show_outcome(ui, outcome)).response;
        if std::mem::take(&mut panel.reveal_import) {
            shown.scroll_to_me(Some(egui::Align::TOP));
        }
    }
}

/// The checked summary, with its Import and Cancel buttons.
fn summary(ui: &mut egui::Ui, panel: &mut Panel, checked: &Checked, send: &mut Vec<UiCmd>) {
    ui.separator();
    let path = checked.request.params()["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let heading = ui.label(strings::text("transfer.summary_of").replace("{path}", &visible(&path)));
    // A result takes the place of the summary it came from.
    if panel.import_outcome.is_none() && std::mem::take(&mut panel.reveal_import) {
        heading.scroll_to_me(Some(egui::Align::TOP));
    }
    let clips = matches!(checked.request, Request::Plan { .. });
    if clips {
        clip_summary(ui, &checked.reply, false);
        ui.label(strings::text("transfer.not_remembered"));
    }
    if let Some(settings) = checked.settings() {
        settings_changes(ui, settings, false);
        unshown(ui, settings, "transfer.unshown");
    }
    if clips {
        let refused = checked.reply.get("settings_error");
        if checked.settings().is_some() || refused.is_some() {
            if let Some(error) = refused {
                let message = error["message"].as_str().unwrap_or_default();
                warn(
                    ui,
                    strings::text("transfer.settings_error")
                        .replace("{message}", &visible(message)),
                );
            }
            let box_ = egui::Checkbox::new(
                &mut panel.apply_settings,
                strings::text("transfer.apply_settings"),
            );
            if ui
                .add_enabled(panel.busy.is_none() && refused.is_none(), box_)
                .changed()
            {
                let again = panel.recheck_request();
                start(panel, again, send);
            }
        }
    }
    if !checked.has_work() {
        ui.label(strings::text("transfer.nothing"));
    }
    if panel.import_path.trim() != path {
        warn(ui, strings::text("transfer.check_again"));
    }
    let import = panel.import_request();
    let label = if clips {
        "transfer.import"
    } else {
        "transfer.apply_file"
    };
    let idle = panel.busy.is_none();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                idle && import.is_some(),
                egui::Button::new(strings::text(label)),
            )
            .clicked()
        {
            start(panel, import, send);
        }
        if ui
            .add_enabled(idle, egui::Button::new(strings::text("transfer.discard")))
            .clicked()
        {
            panel.forget_check();
        }
    });
}

/// `id` with `{count}` filled in from `value`.
fn plural_line(id: &str, value: &Value) -> String {
    strings::counted(id, value.as_u64().unwrap_or(0))
}

/// The reason a record was refused, in words.
fn refusal_text(reason: &str) -> String {
    let id = match reason {
        "not_allowed" => "transfer.refused_not_allowed",
        "ignore_pattern" => "transfer.refused_ignore_pattern",
        "excluded_app" => "transfer.refused_excluded_app",
        "program_rule" => "transfer.refused_program_rule",
        "rule_pattern" => "transfer.refused_rule_pattern",
        "history_limit" => "transfer.refused_history_limit",
        "invalid" => "transfer.refused_invalid",
        cap if cap.starts_with("over_cap_") => {
            return strings::text("transfer.refused_over_cap")
                .replace("{what}", &cap["over_cap_".len()..]);
        }
        other => return other.to_string(),
    };
    strings::text(id).to_string()
}

/// One line per refusal reason under the line `title`.
fn refusals(ui: &mut egui::Ui, title: &str, reasons: &Value) {
    let Some(reasons) = reasons.as_object().filter(|reasons| !reasons.is_empty()) else {
        return;
    };
    ui.label(strings::text(title));
    ui.indent(title, |ui| {
        for (reason, count) in reasons {
            let count = count.as_u64().unwrap_or(0);
            ui.label(format!("{}: {count}", visible(&refusal_text(reason))));
            if reason == "history_limit" && count > 0 {
                ui.label(strings::text("transfer.history_limit_hint"));
            }
        }
    });
}

/// A titled list of which only the first lines are shown.
fn list(ui: &mut egui::Ui, title: &str, lines: &[String], count: u64, shown: usize) {
    if count == 0 {
        return;
    }
    ui.label(strings::counted(title, count));
    ui.indent(title, |ui| {
        for line in lines.iter().take(shown) {
            ui.label(line);
        }
        let more = count.saturating_sub(lines.len().min(shown) as u64);
        if more > 0 {
            ui.label(strings::counted("transfer.more", more));
        }
    });
}

fn texts(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// What an import of clips does, or once `done` did.
fn clip_summary(ui: &mut egui::Ui, reply: &Value, done: bool) {
    for (title, key) in [
        ("transfer.history", "history"),
        ("transfer.permanents", "permanents"),
    ] {
        let counts = &reply[key];
        let number = |name: &str| counts[name].as_u64().unwrap_or(0).to_string();
        ui.label(
            strings::text("transfer.counts")
                .replace("{kind}", strings::text(title))
                .replace("{new}", &number("new"))
                .replace("{duplicate}", &number("duplicate"))
                .replace("{deleted}", &number("deleted")),
        );
        // An empty indent would still draw its guide line.
        let refused = &counts["refused"];
        if refused.as_object().is_some_and(|map| !map.is_empty()) {
            ui.indent(key, |ui| refusals(ui, "transfer.refused", refused));
        }
    }
    refusals(ui, "transfer.lines_refused", &reply["lines_refused"]);
    let items = |key: &str| reply[key]["items"].as_array().cloned().unwrap_or_default();
    let count = |key: &str| reply[key]["count"].as_u64().unwrap_or(0);
    // Everything quoted from the file is painted as a name is.
    let word = |value: &Value, key: &str| visible_name(value[key].as_str().unwrap_or_default());
    let quoted = |value: &Value| -> Vec<String> {
        texts(value).iter().map(|text| visible_name(text)).collect()
    };
    let renamed: Vec<String> = items("renamed")
        .iter()
        .map(|item| {
            let (group, from) = (word(item, "group"), word(item, "from"));
            format!("{group} / {from} → {}", word(item, "to"))
        })
        .collect();
    list(
        ui,
        "transfer.renamed",
        &renamed,
        count("renamed"),
        LIST_SHOWN,
    );
    let added: Vec<String> = items("hotkeys_added")
        .iter()
        .map(|item| {
            let (group, name) = (word(item, "group"), word(item, "name"));
            format!("{group} / {name}: {}", word(item, "hotkey"))
        })
        .collect();
    let title = if done {
        "transfer.hotkeys_now"
    } else {
        "transfer.hotkeys_added"
    };
    // Each one takes a key from every program, so none is left unsaid.
    list(ui, title, &added, count("hotkeys_added"), usize::MAX);
    let dropped: Vec<String> = items("hotkeys_dropped")
        .iter()
        .map(|item| {
            let why = match item["why"].as_str() {
                Some("in_use") => "transfer.hotkey_in_use",
                Some("unsafe") => "transfer.hotkey_unsafe",
                _ => "transfer.hotkey_invalid",
            };
            format!(
                "{} / {}: {} ({})",
                word(item, "group"),
                word(item, "name"),
                word(item, "hotkey"),
                strings::text(why)
            )
        })
        .collect();
    list(
        ui,
        "transfer.hotkeys_dropped",
        &dropped,
        count("hotkeys_dropped"),
        LIST_SHOWN,
    );
    let groups = quoted(&reply["new_groups"]["items"]);
    list(
        ui,
        "transfer.new_groups",
        &groups,
        count("new_groups"),
        LIST_SHOWN,
    );
    let unknown = quoted(&reply["unknown_fields"]);
    if !unknown.is_empty() {
        ui.label(strings::text("transfer.unknown_fields").replace("{names}", &unknown.join(", ")));
    }
    if reply["unknown_types"].as_u64().unwrap_or(0) > 0 {
        ui.label(plural_line(
            "transfer.unknown_types",
            &reply["unknown_types"],
        ));
    }
    for message in quoted(&reply["messages"]) {
        ui.label(message);
    }
    if reply["only_listed_programs_not_applied"] == true {
        ui.label(strings::text("transfer.only_listed"));
    }
}

/// The name a setting has on its tab, else its key.
pub(super) fn setting_name(key: &str) -> &str {
    // Set by controls above every page, so it has no row.
    if key == "ui.theme" {
        return strings::text("transfer.theme_setting");
    }
    // The switch of the Plugins tab, which has no row either.
    if key == "plugins.enabled" {
        return strings::text("plugin.use");
    }
    crate::config_model::ROWS
        .iter()
        .find(|row| row.key.strip_suffix(".*").unwrap_or(row.key) == key)
        .map_or(key, |row| strings::text(row.label))
}

/// A value that is not text; yes and no are words of the language.
fn scalar(value: &Value) -> String {
    match value {
        Value::Bool(true) => strings::text("transfer.value_true").to_string(),
        Value::Bool(false) => strings::text("transfer.value_false").to_string(),
        other => other.to_string(),
    }
}

/// The value of the setting `key` as its page would word it, in full.
fn worded_value(key: &str, value: &Value) -> String {
    let plain = |value: &Value| match value {
        Value::String(text) if !text.is_empty() => text.clone(),
        other => scalar(other),
    };
    match value {
        Value::Null => strings::text("transfer.not_set").to_string(),
        Value::String(choice) if !choice.is_empty() => {
            settings_ui::choice_label(key, choice).into_owned()
        }
        Value::Object(fields) if key == "ui.theme" && !fields.is_empty() => theme_words(fields),
        Value::Object(fields) if !fields.is_empty() => fields
            .iter()
            .map(|(name, value)| format!("{name} {}", plain(value)))
            .collect::<Vec<_>>()
            .join(", "),
        other => scalar(other),
    }
}

/// `ui.theme` in the words of the two controls that set it.
fn theme_words(theme: &serde_json::Map<String, Value>) -> String {
    let mut words = Vec::new();
    if let Some(saved) = theme.get("mode") {
        let known = ThemeMode::ALL
            .into_iter()
            .find(|mode| saved.as_str() == Some(mode.saved()));
        words.push(match known {
            Some(mode) => strings::text(mode.label_id()).to_string(),
            None => saved.as_str().map_or_else(|| scalar(saved), str::to_string),
        });
    }
    if let Some(scale) = theme.get("font_scale") {
        words.push(format!(
            "{} {}",
            strings::text("config.font_scale"),
            scalar(scale)
        ));
    }
    words.join(", ")
}

/// The start of a value that is too long for its line.
fn cut(text: &str) -> Option<String> {
    (text.chars().count() > VALUE_SHOWN).then(|| {
        let start: String = text.chars().take(VALUE_SHOWN).collect();
        format!("{start}…")
    })
}

/// The change of a setting with one value. A long one is cut on its line and
/// can be opened in full.
fn value_change(ui: &mut egui::Ui, change: &Value, done: bool) {
    let key = change["key"].as_str().unwrap_or_default();
    let old = visible(&worded_value(key, &change["old"]));
    let new = visible(&worded_value(key, &change["new"]));
    let (old_cut, new_cut) = (cut(&old), cut(&new));
    let long = old_cut.is_some() || new_cut.is_some();
    let line = format!(
        "{}: {} → {}",
        visible(setting_name(key)),
        old_cut.as_ref().unwrap_or(&old),
        new_cut.as_ref().unwrap_or(&new)
    );
    if change["weakens"] == true {
        let mark = strings::text("transfer.weakens");
        warn(ui, format!("{line} {mark}"));
    } else {
        ui.label(line);
    }
    if long {
        egui::CollapsingHeader::new(strings::text("transfer.show_full"))
            .id_salt((key, done))
            .show(ui, |ui| {
                bounded(ui, (key, done), |ui| {
                    ui.label(strings::text("transfer.old_value").replace("{value}", &old));
                    ui.label(strings::text("transfer.new_value").replace("{value}", &new));
                });
            });
    }
}

/// `add` in a box of bounded height that scrolls.
fn bounded(ui: &mut egui::Ui, salt: (&str, bool), add: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(salt)
        .max_height(ENTRIES_HEIGHT)
        // Not only what is left of the window.
        .min_scrolled_height(ENTRIES_HEIGHT)
        .show(ui, add);
}

/// An added or removed entry of the setting `key` in words, in full. What the
/// user typed stays as typed.
fn entry_text(key: &str, entry: &Value) -> String {
    let plain = |value: &Value| match value {
        Value::String(text) if !text.is_empty() => text.clone(),
        other => other.to_string(),
    };
    let kind = crate::config_model::ROWS
        .iter()
        .find(|row| row.key.strip_suffix(".*").unwrap_or(row.key) == key)
        .map(|row| row.kind);
    let value = &entry["value"];
    let text = match (kind, value) {
        (Some(Kind::ChordMap), Value::String(binding)) => key_words(binding),
        (Some(Kind::PasteChords), Value::Object(fields)) => paste_methods_ui::words(fields),
        (Some(Kind::Rules), Value::Object(fields)) => rules_ui::words(fields),
        (_, Value::Object(fields)) => fields
            .iter()
            .map(|(name, value)| format!("{name} {}", plain(value)))
            .collect::<Vec<_>>()
            .join(", "),
        (_, other) => plain(other),
    };
    match entry["at"].as_u64() {
        Some(at) => strings::text("transfer.entry_at")
            .replace("{at}", &at.to_string())
            // Last: the entry is the user's text.
            .replace("{entry}", &text),
        None => text,
    }
}

/// A `popup.keys` entry, `action = chord`, as the Keys page words both.
fn key_words(binding: &str) -> String {
    let Some((name, chord)) = binding.split_once(" = ") else {
        return binding.to_string();
    };
    let action = if CONFIG_ACTIONS.iter().any(|(known, _)| *known == name) {
        strings::popup_action(name)
    } else {
        name.to_string()
    };
    let chord =
        parse_popup_chord(chord).map_or_else(|_| chord.to_string(), |event| display_chord(&event));
    format!("{action} = {chord}")
}

/// An entry's line among those listed at once. A long one is cut, and can be
/// opened in full, as it has to be readable before the yes.
fn entry_line(ui: &mut egui::Ui, salt: (&str, bool), at: usize, line: &str) {
    let Some(short) = cut(line) else {
        ui.label(line);
        return;
    };
    ui.label(short);
    egui::CollapsingHeader::new(strings::text("transfer.show_full"))
        .id_salt((salt, at))
        .show(ui, |ui| bounded(ui, salt, |ui| drop(ui.label(line))));
}

/// The change of a list: what it adds and removes, the first entries at once
/// and all of them on demand.
fn list_change(ui: &mut egui::Ui, change: &Value, done: bool) {
    let key = change["key"].as_str().unwrap_or_default();
    let weakens = change["weakens"] == true;
    let name = format!("{}:", visible(setting_name(key)));
    if weakens {
        warn(ui, format!("{name} {}", strings::text("transfer.weakens")));
    } else {
        ui.label(name);
    }
    let lines: Vec<String> = [
        ("removed", "transfer.entry_removed"),
        ("added", "transfer.entry_added"),
    ]
    .into_iter()
    .flat_map(|(side, id)| {
        let entries = change[side].as_array().into_iter().flatten();
        entries.map(move |entry| {
            strings::text(id).replace("{entry}", &visible(&entry_text(key, entry)))
        })
    })
    .collect();
    let hidden = change["hidden"].as_u64().unwrap_or(0);
    ui.indent((key, done), |ui| {
        if lines.is_empty() && hidden == 0 {
            ui.label(strings::text("transfer.order_only"));
        }
        for (at, line) in lines.iter().take(ENTRIES_SHOWN).enumerate() {
            entry_line(ui, (key, done), at, line);
        }
        let rest = lines.get(ENTRIES_SHOWN..).unwrap_or_default();
        if !rest.is_empty() {
            let title = strings::counted("transfer.entries_more", rest.len());
            egui::CollapsingHeader::new(title)
                .id_salt((key, done))
                .show(ui, |ui| {
                    bounded(ui, (key, done), |ui| {
                        for line in rest {
                            ui.label(line);
                        }
                    });
                });
        }
        if hidden > 0 {
            warn(ui, strings::counted("transfer.hidden", hidden));
        }
    });
}

/// A list of settings changes with everything else the service says about
/// them, for an import and for a reset, before it or once `done`.
pub(super) fn settings_changes(ui: &mut egui::Ui, reply: &Value, done: bool) {
    let worded = |before: &'static str, after: &'static str| if done { after } else { before };
    let rows = |key: &str| reply[key].as_array().cloned().unwrap_or_default();
    let word = |value: &Value, key: &str| visible(value[key].as_str().unwrap_or_default());
    let changes = rows("changes");
    if changes.is_empty() {
        ui.label(strings::text(worded(
            "transfer.no_changes",
            "transfer.nothing_changed",
        )));
    } else {
        ui.label(strings::text(worded(
            "transfer.changes",
            "transfer.changed",
        )));
        ui.indent("changes", |ui| {
            for change in &changes {
                if change.get("added").is_some() {
                    list_change(ui, change, done);
                    continue;
                }
                value_change(ui, change, done);
            }
        });
    }
    if reply["removes_clips"].as_u64().unwrap_or(0) > 0 {
        warn(
            ui,
            plural_line(
                worded("transfer.removes_clips", "transfer.removed_clips"),
                &reply["removes_clips"],
            ),
        );
    }
    for kept in rows("kept") {
        let name = word(&kept, "key");
        let id = if kept["reason"] == "history_limit" {
            "reset.kept_limit"
        } else {
            "reset.kept_privacy"
        };
        ui.label(plural_line(id, &kept["removes"]).replace("{setting}", setting_name(&name)));
    }
    for key in texts(&reply["env_skipped"]) {
        ui.label(
            strings::text("transfer.env_skipped")
                .replace("{setting}", &visible(setting_name(&key))),
        );
    }
    for (list, id) in [
        ("refused", "transfer.setting_refused"),
        ("ignored", "transfer.setting_ignored"),
    ] {
        for note in rows(list) {
            let reason = match word(&note, "reason") {
                reason if reason == "unsafe" => strings::text("transfer.hotkey_unsafe").to_string(),
                reason => reason,
            };
            ui.label(
                strings::text(id)
                    .replace("{setting}", &word(&note, "key"))
                    .replace("{reason}", &reason),
            );
        }
    }
}

/// Why the settings of `reply` cannot be applied, worded by the string `id`.
pub(super) fn unshown(ui: &mut egui::Ui, reply: &Value, id: &str) {
    for key in unshown_keys(Some(reply)) {
        warn(
            ui,
            strings::text(id).replace("{setting}", &visible(setting_name(key))),
        );
    }
}

/// What an export or import ended with.
fn show_outcome(ui: &mut egui::Ui, outcome: &Outcome) {
    match outcome {
        Outcome::Failed(message) => {
            let color = ui.visuals().error_fg_color;
            ui.colored_label(
                color,
                strings::text("transfer.failed").replace("{message}", &visible(message)),
            );
        }
        Outcome::Cancelled(message) => {
            // A plain cancel has nothing to add; one after the settings
            // were applied says so.
            if message == "cancelled" {
                warn(ui, strings::text("transfer.cancelled_plain"));
            } else {
                warn(
                    ui,
                    strings::text("transfer.cancelled").replace("{message}", &visible(message)),
                );
            }
        }
        Outcome::Done(request, result) => match request {
            Request::Export { .. } => export_result(ui, request, result),
            Request::ExportSettings { path, .. } => {
                ui.label(
                    strings::text("transfer.settings_exported").replace("{path}", &visible(path)),
                );
            }
            Request::ApplySettings { .. } => {
                ui.label(strings::text("transfer.settings_imported"));
                settings_changes(ui, result, true);
            }
            _ => {
                ui.label(strings::text("transfer.imported"));
                clip_summary(ui, result, true);
                if let Some(settings) = result.get("settings") {
                    settings_changes(ui, settings, true);
                }
            }
        },
    }
}

fn export_result(ui: &mut egui::Ui, request: &Request, result: &Value) {
    let path = request.params()["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    ui.label(strings::text("transfer.exported").replace("{path}", &visible(&path)));
    let number = |value: &Value| value.as_u64().unwrap_or(0).to_string();
    ui.label(
        strings::text("transfer.exported_counts")
            .replace("{history}", &number(&result["history"]))
            .replace("{permanents}", &number(&result["permanents"]))
            .replace("{groups}", &number(&result["groups"]["count"])),
    );
    if result["settings"] == true {
        ui.label(strings::text("transfer.exported_settings"));
    }
    for (key, id) in [
        ("deleted", "transfer.skipped_deleted"),
        ("unreadable", "transfer.skipped_unreadable"),
        ("without_content", "transfer.skipped_without_content"),
        ("over_limit", "transfer.skipped_over_limit"),
        ("not_paste", "transfer.skipped_not_paste"),
        ("changed", "transfer.skipped_changed"),
    ] {
        let count = &result["skipped"][key];
        if count.as_u64().unwrap_or(0) > 0 {
            warn(ui, plural_line(id, count));
        }
    }
}

#[cfg(test)]
mod wording_tests {
    use super::{entry_text, worded_value};
    use crate::config_model::{Kind, ROWS};
    use crate::keymap::CONFIG_ACTIONS;
    use crate::strings;
    use clipmonger_core::config::{PasteMethod, SKIPPABLE_CLASSES};
    use clipmonger_core::settings_transfer::SETTINGS;
    use serde_json::{json, Value};

    fn entry(key: &str, value: &Value) -> String {
        entry_text(key, &json!({ "value": value }))
    }

    /// The words of a string id, which must have some.
    fn words(id: &str) -> String {
        assert_ne!(strings::text(id), id);
        strings::text(id).to_string()
    }

    /// Every paste method; a new one does not compile until it is here.
    fn paste_methods() -> impl Iterator<Item = PasteMethod> {
        std::iter::successors(Some(PasteMethod::CtrlV), |method| match method {
            PasteMethod::CtrlV => Some(PasteMethod::ShiftInsert),
            PasteMethod::ShiftInsert => Some(PasteMethod::CtrlShiftV),
            PasteMethod::CtrlShiftV => Some(PasteMethod::Type),
            PasteMethod::Type => Some(PasteMethod::None),
            PasteMethod::None => None,
        })
    }

    fn keys_in_words(key: &str) {
        for (name, _) in CONFIG_ACTIONS {
            let action = strings::popup_action(name);
            assert!(action != *name && !action.starts_with("action."), "{name}");
            assert_eq!(
                entry(key, &json!(format!("{name} = ctrl+shift+k"))),
                format!("{action} = Ctrl+Shift+K")
            );
        }
    }

    fn paste_chords_in_words(key: &str) {
        let shown: Vec<String> = paste_methods()
            .map(|method| entry(key, &json!({"app": "xterm", "chord": method.as_str()})))
            .collect();
        let expected: Vec<String> = [
            "config.paste_ctrl_v",
            "config.paste_shift_insert",
            "config.paste_ctrl_shift_v",
            "config.paste_type",
            "config.paste_none",
        ]
        .into_iter()
        .map(|id| format!("xterm, {}", words(id)))
        .collect();
        assert_eq!(shown, expected);
    }

    fn rules_in_words(key: &str) {
        for class in SKIPPABLE_CLASSES {
            let label = words(&format!("config.rules_skip_{class}"));
            assert_eq!(
                entry(key, &json!({"app": "firefox", "skip": [class]})),
                format!("firefox, {} {label}", words("config.rules_skip"))
            );
        }
        assert_eq!(
            entry(
                key,
                &json!({"app": "firefox", "store": false, "skip": "html",
                       "ignore_patterns": ["^skip$", "store"]})
            ),
            format!(
                "firefox, {}, {} {}, {}:\n^skip$\nstore",
                words("config.rules_store_nothing"),
                words("config.rules_skip"),
                words("config.rules_skip_html"),
                words("config.rules_patterns"),
            )
        );
    }

    #[test]
    fn every_fixed_value_in_a_list_entry_is_shown_in_its_words() {
        for &key in SETTINGS {
            let row = ROWS
                .iter()
                .find(|row| row.key.strip_suffix(".*").unwrap_or(row.key) == key);
            let Some(row) = row else {
                assert_eq!(key, "ui.theme", "a setting without a row");
                continue;
            };
            // Exhaustive: a new kind of control has to say what it shows.
            match row.kind {
                Kind::ChordMap => keys_in_words(key),
                Kind::PasteChords => paste_chords_in_words(key),
                Kind::Rules => rules_in_words(key),
                // One value, covered by the test above.
                Kind::Enum | Kind::Bool | Kind::Int | Kind::Chord | Kind::OptionalChord => {}
                // Text the user typed.
                Kind::Text | Kind::StringList | Kind::PatternList => {
                    assert_eq!(entry(key, &json!("paste = html")), "paste = html", "{key}");
                }
            }
        }
    }

    #[test]
    fn every_choice_of_a_setting_is_shown_in_its_words() {
        let mut choices = 0;
        for key in SETTINGS {
            for choice in crate::config_model::enum_choices(key) {
                choices += 1;
                assert_ne!(worded_value(key, &json!(choice)), choice, "{key}");
            }
        }
        assert!(choices > 30, "{choices}");
    }

    #[test]
    fn the_theme_is_shown_in_the_words_of_its_controls() {
        for (theme, words) in [
            (
                json!({"mode": "system", "font_scale": 1.0}),
                "Follow the system, Font scale 1.0",
            ),
            (json!({"mode": "contrast"}), "High contrast"),
            (json!({"font_scale": 1.25}), "Font scale 1.25"),
            // What a newer version saved is better shown than guessed.
            (json!({"mode": "sepia"}), "sepia"),
        ] {
            assert_eq!(worded_value("ui.theme", &theme), words);
        }
    }
}
