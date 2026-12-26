//! The Settings window: the state it shares with the popup and its egui body.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

use clipmonger_core::i18n;
use serde_json::Value;

use crate::macro_text::visible;
use crate::theme::ThemeMode;
use crate::{config_model, ipc_bridge, macro_editor, permanents, strings};

pub(crate) const DEFAULT_FONT_SCALE: f32 = 1.0;

/// State of the Settings window, shared with the popup (theme, permanents).
/// Its flags are independent pieces of window state, not a mode.
#[allow(clippy::struct_excessive_bools)]
pub struct ConfigWindowState {
    pub doc: Option<config_model::ConfigDoc>,
    pub filter: String,
    pub tab: String,
    pub edits: std::collections::HashMap<String, String>,
    pub error: String,
    pub load_notice: Option<String>,
    /// Settings the service reads only when it starts, changed since.
    pub restart_needed: Vec<String>,
    /// The GNOME extension still runs an old version.
    pub extension_update: Option<config_model::ExtensionUpdate>,
    /// The last capabilities reply.
    pub caps: Option<Value>,
    /// When a popup-hotkey change applies (from the daemon caps).
    pub hotkey_apply: config_model::HotkeyApply,
    pub version_text: String,
    pub profile: PathBuf,
    pub backup_path: String,
    pub log_lines: Vec<String>,
    /// Last `db.info` reply for the Databases tab; `None` while loading.
    pub db_info: Option<Value>,
    /// The last integrity check's `health` and `health_detail`.
    pub last_health: Option<(Value, Value)>,
    pub log_source: String,
    pub log_error: String,
    pub theme: ThemeMode,
    pub font_scale: f32,
    pub pending_apply: Vec<String>,
    pub restore_pending: bool,
    pub(crate) restore_notice: Option<String>,
    pub perm_vm: permanents::PermanentsVm,
    pub perm_source: Option<usize>,
    pub perm_group_new: String,
    pub perm_confirm_delete: Option<uuid::Uuid>,
    pub perm_editor: macro_editor::EditorState,
    /// The Databases tab is asking to confirm "Clear history".
    pub clear_history_confirm: bool,
    /// A Wayland session: no window can be docked and no pointer read.
    pub wayland: bool,
    /// The daemon runs portable, where Start on login is unavailable.
    pub autostart_portable: bool,
    /// The monitors the runner sees, for `bar.monitor`.
    pub monitor_names: Vec<String>,
    /// The daemon cannot send the keys that select a paste on this desktop.
    pub paste_select_unavailable: bool,
    /// The service cannot tell which program copied.
    pub capture_program_unknown: bool,
    /// The popup cannot tell which program it was opened over.
    pub target_program_unknown: bool,
    /// Command to bind in the desktop's own shortcut settings when the
    /// desktop does not let apps register global shortcuts (Sway,
    /// Hyprland, COSMIC): from the daemon's `caps.popup_hotkey_command`.
    pub hotkey_command: Option<String>,
    /// Command to add to the compositor's startup config where XDG
    /// autostart entries are not run: from the daemon's
    /// `caps.autostart_command`.
    pub autostart_command: Option<String>,
    /// Per-setting error text, drawn under the setting's control.
    pub field_errors: std::collections::HashMap<String, String>,
    /// Setting whose text field takes keyboard focus on the next frame.
    pub focus_field: Option<String>,
    pub(crate) key_editor: super::popup_keys_ui::KeyEditor,
    pub(super) rules: super::rules_ui::RulesEditor,
    /// Program whose rule the Privacy tab goes to, kept until it is drawn.
    pub(super) rule_focus: Option<String>,
    /// Export and import on the Databases tab.
    pub transfer: crate::transfer_panel::Panel,
    /// The reset confirmation on the Advanced tab.
    pub reset: crate::reset_panel::Panel,
    /// The Plugins tab; the menus read the same list.
    pub plugins: crate::plugin_panel::Panel,
    /// The Encryption tab, and the unlock field while the history is locked.
    pub(super) encryption: super::encryption_ui::Panel,
}

impl ConfigWindowState {
    /// Switch streams without displaying replies from the previous selection.
    pub fn select_log_source(&mut self, source: &str) {
        if matches!(source, "audit" | "daemon" | "ui") && self.log_source != source {
            self.log_source = source.to_string();
            self.log_lines.clear();
            self.log_error.clear();
        }
    }

    /// Fresh state for the profile.
    #[must_use]
    pub fn new(profile: PathBuf) -> Self {
        let backup_path = profile.join("backup.zip").display().to_string();
        Self {
            doc: None,
            filter: String::new(),
            tab: "History".to_string(),
            edits: std::collections::HashMap::new(),
            error: String::new(),
            load_notice: None,
            restart_needed: Vec::new(),
            extension_update: None,
            caps: None,
            hotkey_apply: config_model::HotkeyApply::Live,
            version_text: String::new(),
            profile,
            backup_path,
            log_lines: Vec::new(),
            db_info: None,
            last_health: None,
            log_source: "audit".to_string(),
            log_error: String::new(),
            theme: ThemeMode::default(),
            font_scale: DEFAULT_FONT_SCALE,
            pending_apply: Vec::new(),
            restore_pending: false,
            restore_notice: None,
            perm_vm: permanents::PermanentsVm::new(),
            perm_source: None,
            perm_group_new: String::new(),
            perm_confirm_delete: None,
            perm_editor: macro_editor::EditorState::default(),
            clear_history_confirm: false,
            wayland: crate::bar::wayland_session(),
            autostart_portable: false,
            monitor_names: Vec::new(),
            paste_select_unavailable: false,
            target_program_unknown: false,
            capture_program_unknown: false,
            hotkey_command: None,
            autostart_command: None,
            field_errors: std::collections::HashMap::new(),
            focus_field: None,
            key_editor: super::popup_keys_ui::KeyEditor::default(),
            rules: super::rules_ui::RulesEditor::default(),
            rule_focus: None,
            transfer: crate::transfer_panel::Panel::default(),
            reset: crate::reset_panel::Panel::default(),
            plugins: crate::plugin_panel::Panel::default(),
            encryption: super::encryption_ui::Panel::default(),
        }
    }
}

/// One rendered settings row: group heading id (first row of a filtered
/// group only), key, kind, label, current text, dirty.
type SettingsRow<'a> = (
    Option<&'a str>,
    String,
    config_model::Kind,
    String,
    String,
    bool,
);

/// Settings tabs in display order, with their heading string ids.
const SETTINGS_TABS: &[(config_model::Tab, &str)] = &[
    (config_model::Tab::History, "config.tab_history"),
    (config_model::Tab::Popup, "config.tab_popup"),
    (config_model::Tab::Tray, "config.tab_tray"),
    (config_model::Tab::Startup, "config.tab_startup"),
    (config_model::Tab::Privacy, "config.tab_privacy"),
    (config_model::Tab::Advanced, "config.tab_advanced"),
    (
        config_model::Tab::PermanentClips,
        "config.tab_permanent_clips",
    ),
    (config_model::Tab::General, "config.tab_general"),
];

/// The text shown for one choice of an enum setting.
pub(super) fn choice_label<'a>(key: &str, choice: &'a str) -> Cow<'a, str> {
    let id = match (key, choice) {
        ("ui.locale", i18n::SYSTEM) => "locale.system",
        ("ui.locale" | "ui.fallback_locale", _) => return language_name(choice),
        ("popup.search_mode", "substring") => "search_mode.substring",
        ("popup.search_mode", "words") => "search_mode.words",
        ("popup.search_mode", "fuzzy") => "search_mode.fuzzy",
        ("popup.search_mode", "regex") => "search_mode.regex",
        ("popup.layout", "sets") => "layout.sets",
        ("popup.layout", "tabs") => "layout.tabs",
        ("bar.edge" | "popup.edge_trigger", "top") => "bar_edge.top",
        ("bar.edge" | "popup.edge_trigger", "bottom") => "bar_edge.bottom",
        ("bar.edge" | "popup.edge_trigger", "left") => "bar_edge.left",
        ("bar.edge" | "popup.edge_trigger", "right") => "bar_edge.right",
        ("popup.edge_trigger", "off") => "edge_trigger.off",
        ("popup.edge_trigger", "top_left") => "edge_trigger.top_left",
        ("popup.edge_trigger", "top_right") => "edge_trigger.top_right",
        ("popup.edge_trigger", "bottom_left") => "edge_trigger.bottom_left",
        ("popup.edge_trigger", "bottom_right") => "edge_trigger.bottom_right",
        ("popup.placement", "cursor") => "placement.cursor",
        ("popup.placement", "center") => "placement.center",
        ("popup.placement", "program") => "placement.program",
        ("popup.placement", "last") => "placement.last",
        ("popup.delivery", "clipboard_restore") => "delivery.clipboard",
        ("popup.delivery", "unicode_inject") => "delivery.type",
        ("logging.level", "trace") => "log_level.trace",
        ("logging.level", "debug") => "log_level.debug",
        ("logging.level", "info") => "log_level.info",
        ("logging.level", "warn") => "log_level.warn",
        ("logging.level", "error") => "log_level.error",
        ("popup.paste_separator", "newline") => "separator.newline",
        ("popup.paste_separator", "blank_line") => "separator.blank_line",
        ("popup.paste_separator", "space") => "separator.space",
        ("popup.paste_separator", "tab") => "separator.tab",
        ("popup.paste_separator", "comma") => "separator.comma",
        ("popup.paste_separator", "nothing") => "separator.nothing",
        ("popup.middle_click" | "popup.double_click", "none") => "action.none",
        ("popup.middle_click" | "popup.double_click", "paste") => "action.paste",
        ("popup.middle_click" | "popup.double_click", "paste_plain") => "action.paste_into",
        ("popup.middle_click" | "popup.double_click", "pin") => "action.pin",
        ("popup.middle_click" | "popup.double_click", "edit") => "action.edit",
        ("popup.middle_click" | "popup.double_click", "remove") => "action.remove",
        _ => return choice.into(),
    };
    strings::text(id).into()
}

/// A language's name in that language, else its tag.
fn language_name(tag: &str) -> Cow<'_, str> {
    if tag == i18n::ENGLISH {
        return "English".into();
    }
    i18n::languages()
        .into_iter()
        .find(|language| language.tag.eq_ignore_ascii_case(tag))
        .map_or(tag.into(), |language| {
            if language.draft {
                strings::text("locale.draft")
                    .replace("{name}", &language.name)
                    .into()
            } else {
                language.name.into()
            }
        })
}

/// What a stored screen name is called; the empty one is the main screen.
fn monitor_label(name: &str) -> String {
    if name.is_empty() {
        strings::text("bar.main_screen").to_string()
    } else {
        // Windows names screens as devices: \\.\DISPLAY1.
        name.trim_start_matches(r"\\.\").to_string()
    }
}

/// The screens to put the bar on: the main one, those the runner sees, and
/// the stored one while it is unplugged. The new choice, if one was made.
fn monitor_combo(ui: &mut egui::Ui, stored: &str, names: &[String]) -> Option<String> {
    let absent = (!stored.is_empty() && !names.iter().any(|name| name == stored))
        .then(|| stored.to_string());
    let mut picked = stored.to_string();
    egui::ComboBox::from_id_salt("cfg_bar_monitor")
        .selected_text(monitor_label(stored))
        .show_ui(ui, |ui| {
            for name in std::iter::once(String::new())
                .chain(names.iter().cloned())
                .chain(absent)
            {
                let text = monitor_label(&name);
                ui.selectable_value(&mut picked, name, text);
            }
        });
    (picked != stored).then_some(picked)
}

/// Render the action row identically for measurement and interaction.
fn config_actions(ui: &mut egui::Ui, dirty: bool) -> (bool, bool) {
    ui.horizontal(|ui| {
        let apply = ui
            .add_enabled(dirty, egui::Button::new(strings::text("config.apply")))
            .clicked();
        let revert = ui
            .add_enabled(dirty, egui::Button::new(strings::text("config.revert")))
            .clicked();
        (apply, revert)
    })
    .inner
}

/// Render the Settings window body.
#[allow(clippy::too_many_lines)]
pub fn render_config_viewport(
    ui: &mut egui::Ui,
    state: &Arc<Mutex<ConfigWindowState>>,
    cmds: &mpsc::Sender<ipc_bridge::UiCmd>,
) {
    let Ok(mut config) = state.lock() else {
        return;
    };
    let mut do_apply = false;
    let mut do_revert = false;
    let mut do_purge = false;
    let mut do_clear = false;
    let mut do_backup = false;
    let mut db_cmd: Option<ipc_bridge::UiCmd> = None;
    let mut do_restore = false;
    let mut restore_with: Option<crate::secret::Secret> = None;
    let mut do_logs = false;
    let mut stage_edits: Vec<(String, Value)> = Vec::new();
    let mut invalid_edits: Vec<String> = Vec::new();
    let mut theme_changed = false;
    // Settings whose new value cannot be saved and says so itself.
    let mut unstage: Vec<String> = Vec::new();
    let mut perm_export: Option<String> = None;
    let mut panel_cmds: Vec<ipc_bridge::UiCmd> = Vec::new();
    let send = |cmd: ipc_bridge::UiCmd| {
        let _ = cmds.send(cmd);
    };
    // A new key being captured takes the key presses before any widget can.
    let hotkeys = config
        .doc
        .as_ref()
        .map(super::popup_keys_ui::Hotkeys::from_doc)
        .unwrap_or_default();
    let keys = config
        .doc
        .as_ref()
        .map(super::popup_keys_ui::saved_keys)
        .unwrap_or_default();
    if let Some(value) = config.key_editor.capture(ui, &keys, &hotkeys) {
        stage_edits.push(("popup.keys.*".to_string(), value));
    }
    super::transfer_ui::poll(ui, &mut config.transfer, &mut panel_cmds);
    egui::CentralPanel::default().show(ui, |ui| {
        if config.restore_pending {
            ui.disable();
        }
        ui.add(
            egui::TextEdit::singleline(&mut config.filter)
                .hint_text(strings::text("config.filter_hint")),
        );
        // A filter searches the settings of every tab, grouped by tab.
        let filtering = !config.filter.is_empty();
        let filter_lc = config.filter.to_lowercase();
        let tabs: &[(&str, &str)] = &[
            ("History", "config.tab_history"),
            ("Popup", "config.tab_popup"),
            ("Tray", "config.tab_tray"),
            ("Startup", "config.tab_startup"),
            ("Privacy", "config.tab_privacy"),
            ("encryption", "config.tab_encryption"),
            ("Advanced", "config.tab_advanced"),
            ("PermanentClips", "config.tab_permanent_clips"),
            ("General", "config.tab_general"),
            ("databases", "config.tab_databases"),
            ("plugins", "config.tab_plugins"),
            ("about", "config.tab_about"),
        ];
        ui.horizontal_wrapped(|ui| {
            for (name, label) in tabs {
                if ui
                    .selectable_label(!filtering && config.tab == *name, strings::text(label))
                    .clicked()
                {
                    config.tab = (*name).to_string();
                    if *name == "databases" {
                        db_cmd = Some(ipc_bridge::UiCmd::DbInfo(false));
                    }
                    if *name == "plugins" {
                        config.plugins.opened();
                        panel_cmds.extend(super::plugin_ui::refresh(&mut config));
                    }
                    config.filter.clear();
                }
            }
        });
        if let Some(update) = config.extension_update {
            ui.label(strings::text(update.text_id()));
            ui.separator();
        }
        if let Some(notice) = &config.load_notice {
            ui.label(visible(notice));
            ui.separator();
        }
        if !config.error.is_empty() {
            ui.label(visible(&config.error));
            ui.separator();
        }
        // Nothing typed stays on a tab that was left.
        let ConfigWindowState {
            encryption, tab, ..
        } = &mut *config;
        encryption.left_behind(tab);
        super::encryption_ui::banner(ui, &mut config, &mut panel_cmds);
        if config.tab == "encryption" && !filtering {
            egui::ScrollArea::vertical()
                .id_salt("encryption_body")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let now = super::now_ms();
                    super::encryption_ui::tab(ui, &mut config.encryption, now, &mut panel_cmds);
                });
        } else if config.tab == "databases" && !filtering {
            egui::ScrollArea::vertical()
                .id_salt("databases_body")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.label(strings::text("config.profile_path"));
                    ui.label(visible(&config.profile.display().to_string()));
                    ui.separator();
                    ui.strong(strings::text("config.db_title"));
                    if let Some(cmd) = database_info(ui, &mut config) {
                        db_cmd = Some(cmd);
                    }
                    ui.separator();
                    if ui.button(strings::text("config.purge_removed")).clicked() {
                        do_purge = true;
                    }
                    if config.clear_history_confirm {
                        ui.label(strings::text("config.clear_history_confirm"));
                        ui.horizontal(|ui| {
                            if ui
                                .button(strings::text("config.clear_history_yes"))
                                .clicked()
                            {
                                do_clear = true;
                                config.clear_history_confirm = false;
                            }
                            if ui
                                .button(strings::text("config.clear_history_no"))
                                .clicked()
                            {
                                config.clear_history_confirm = false;
                            }
                        });
                    } else if ui.button(strings::text("config.clear_history")).clicked() {
                        config.clear_history_confirm = true;
                    }
                    ui.label(strings::text("config.backup_path"));
                    ui.add(
                        egui::TextEdit::singleline(&mut config.backup_path)
                            .desired_width(f32::INFINITY),
                    );
                    if config.encryption.encrypted() {
                        ui.label(strings::text("encryption.backup_note"));
                    }
                    if ui.button(strings::text("config.backup_create")).clicked() {
                        do_backup = true;
                    }
                    if ui
                        .add_enabled(
                            !config.restore_pending,
                            egui::Button::new(strings::text("config.backup_restore")),
                        )
                        .clicked()
                    {
                        do_restore = true;
                        config.encryption.forget_restore();
                        let path = config.backup_path.clone();
                        config.encryption.restore_path = path;
                    }
                    if let Some(typed) =
                        super::encryption_ui::restore_prompt(ui, &mut config.encryption)
                    {
                        do_restore = true;
                        restore_with = Some(typed);
                    }
                    ui.separator();
                    let infos = config.perm_vm.group_infos();
                    let groups: Vec<String> = infos.iter().map(|g| g.name.clone()).collect();
                    let hidden: Vec<String> = infos
                        .iter()
                        .filter(|g| g.system)
                        .map(|g| g.name.clone())
                        .collect();
                    let encrypted = config.encryption.encrypted();
                    super::transfer_ui::show(
                        ui,
                        &mut config.transfer,
                        &groups,
                        &hidden,
                        encrypted,
                        &mut panel_cmds,
                    );
                });
        } else if config.tab == "plugins" && !filtering {
            egui::ScrollArea::vertical()
                .id_salt("plugins_body")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    super::plugin_ui::show(ui, &mut config.plugins, &mut panel_cmds);
                });
        } else if config.tab == "about" && !filtering {
            ui.label(strings::text("config.help_title"));
            ui.label(strings::text("config.about_version"));
            ui.label(&config.version_text);
            if ui.button(strings::text("config.feedback_button")).clicked() {
                let url = crate::feedback::feedback_url(&config.version_text);
                if let Err(error) = crate::opener::open(&url) {
                    config.error =
                        strings::text("config.feedback_failed").replace("{error}", &error);
                }
            }
            ui.label(strings::text("config.feedback_note"));
            ui.label(strings::text("config.accesskit_note"));
            ui.label(strings::text("config.caps_title"));
            if let Some(caps) = &config.caps {
                super::caps_ui::show(ui, caps);
            }
            ui.label(strings::text("config.logs_title"));
            ui.horizontal(|ui| {
                ui.label(strings::text("config.logs_source"));
                for src in ["audit", "daemon", "ui"] {
                    let selected = config.log_source == src;
                    if ui.selectable_label(selected, src).clicked() && !selected {
                        config.select_log_source(src);
                        do_logs = true;
                    }
                }
                if ui.button(strings::text("config.logs_refresh")).clicked() {
                    do_logs = true;
                }
            });
            if config.log_source == "ui" {
                if let Some(error) = clipmonger_core::runtime_log::global_status(
                    clipmonger_core::runtime_log::Role::Ui,
                ) {
                    ui.label(
                        strings::text("config.logs_ui_sink").replace("{error}", &visible(&error)),
                    );
                }
            }
            if !config.log_error.is_empty() {
                ui.label(
                    strings::text("config.logs_error")
                        .replace("{source}", &config.log_source)
                        .replace("{error}", &visible(&config.log_error)),
                );
            } else if !config.log_lines.is_empty() {
                ui.label(
                    strings::counted("config.logs_count", config.log_lines.len())
                        .replace("{source}", &config.log_source),
                );
            }
            for line in &config.log_lines {
                ui.label(visible(line));
            }
        } else {
            // Keep config actions in view even when the permanent editor is long.
            // Measure the actual buttons without interaction, as the popup does.
            let dirty = config
                .doc
                .as_ref()
                .is_some_and(|doc| !doc.dirty_keys().is_empty());
            let full_rect = ui.available_rect_before_wrap();
            let action_height = {
                let mut measure = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("config_actions_measure")
                        .sizing_pass()
                        .invisible(),
                );
                config_actions(&mut measure, dirty);
                measure.min_size().y
            };
            let body_height =
                (full_rect.height() - action_height - ui.spacing().item_spacing.y).max(0.0);
            egui::ScrollArea::vertical()
                .id_salt("config_body")
                .max_height(body_height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let matches = |id: &str| {
                        !filtering || strings::text(id).to_lowercase().contains(&filter_lc)
                    };
                    // Theme controls persist through the ui.theme extra key.
                    if std::iter::once("config.theme_label")
                        .chain(ThemeMode::ALL.map(ThemeMode::label_id))
                        .any(matches)
                    {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(strings::text("config.theme_label"));
                            for mode in ThemeMode::ALL {
                                let label = strings::text(mode.label_id());
                                theme_changed |=
                                    ui.radio_value(&mut config.theme, mode, label).changed();
                            }
                        });
                    }
                    if matches("config.font_scale") {
                        let scale = egui::Slider::new(&mut config.font_scale, 0.8..=1.6)
                            .text(strings::text("config.font_scale"));
                        if ui.add(scale).changed() {
                            theme_changed = true;
                        }
                    }
                    if filtering && matches("plugin.use") {
                        super::plugin_ui::switch(ui, &config.plugins, &mut panel_cmds);
                    }
                    ui.label(strings::text("config.non_atomic_note"));
                    if config.tab == "PermanentClips" && !filtering {
                        super::perm_editor_ui::show(
                            ui,
                            &mut config,
                            &mut panel_cmds,
                            &mut perm_export,
                        );
                    }
                    let Some(doc) = &config.doc else {
                        ui.label(strings::text("popup.offline"));
                        return;
                    };
                    let filtered = config_model::filter_rows(&config.filter);
                    let active_tab = match config.tab.as_str() {
                        "History" => Some(config_model::Tab::History),
                        "Popup" => Some(config_model::Tab::Popup),
                        "Advanced" => Some(config_model::Tab::Advanced),
                        "PermanentClips" => Some(config_model::Tab::PermanentClips),
                        "Privacy" => Some(config_model::Tab::Privacy),
                        "Tray" => Some(config_model::Tab::Tray),
                        "Startup" => Some(config_model::Tab::Startup),
                        "General" => Some(config_model::Tab::General),
                        _ => None,
                    };
                    let filtered_set: std::collections::HashSet<usize> =
                        filtered.into_iter().collect();
                    let tab_rows = |tab: config_model::Tab| {
                        config_model::visible_rows(tab)
                            .into_iter()
                            .filter(|idx| filtered_set.contains(idx))
                            .collect::<Vec<_>>()
                    };
                    // (tab heading id, row indices); headings only while filtering.
                    let groups: Vec<(Option<&str>, Vec<usize>)> = if filtering {
                        SETTINGS_TABS
                            .iter()
                            .map(|(tab, label)| (Some(*label), tab_rows(*tab)))
                            .filter(|(_, rows)| !rows.is_empty())
                            .collect()
                    } else if let Some(tab) = active_tab {
                        vec![(None, tab_rows(tab))]
                    } else {
                        Vec::new()
                    };
                    let mut rows: Vec<SettingsRow<'_>> = Vec::new();
                    for (index, heading) in groups.iter().flat_map(|(heading, rows)| {
                        rows.iter()
                            .enumerate()
                            .map(move |(n, index)| (*index, heading.filter(|_| n == 0)))
                    }) {
                        let row = config_model::ROWS[index];
                        let saved = doc.get(row.key);
                        let staged = doc.staged(row.key);
                        let current = staged.or(saved);
                        let text = current.map_or_else(String::new, |value| {
                            config_model::value_text(row.kind, value)
                        });
                        rows.push((
                            heading,
                            row.key.to_string(),
                            row.kind,
                            strings::text(row.label).to_string(),
                            text,
                            doc.is_dirty(row.key),
                        ));
                        if row.key == "popup.hotkey" {}
                    }
                    // Once, on a page that shows one of them.
                    if rows
                        .iter()
                        .any(|row| config.restart_needed.contains(&row.1))
                    {
                        if let Some(line) = config_model::restart_line(&config.restart_needed) {
                            ui.label(line);
                        }
                    }
                    let focus_field = config.focus_field.take();
                    let wayland = config.wayland;
                    for (heading, key, kind, label, current, _dirty) in &rows {
                        if let Some(heading) = heading {
                            ui.heading(strings::text(heading));
                        }
                        // Neither can a Wayland program read the pointer.
                        let edge = key.starts_with("popup.edge_");
                        if wayland && (edge || key.starts_with("bar.")) {
                            // Greyed: the sentence under the first row says why.
                            ui.add_enabled_ui(false, |ui| {
                                if *kind == config_model::Kind::Bool {
                                    let mut flag = config_model::ticked(key, current);
                                    ui.checkbox(&mut flag, label.as_str());
                                } else {
                                    ui.label(label);
                                    let mut text = if key == "bar.monitor" {
                                        monitor_label(current)
                                    } else {
                                        choice_label(key, current).into_owned()
                                    };
                                    ui.text_edit_singleline(&mut text);
                                }
                            });
                            if key == "bar.enabled" {
                                ui.label(strings::text("config.bar_wayland"));
                            }
                            if key == "popup.edge_trigger" {
                                ui.label(strings::text("config.edge_wayland"));
                            }
                            continue;
                        }
                        // The key list is a section headed by its label.
                        // A yes/no setting's checkbox carries its name.
                        if !matches!(
                            kind,
                            config_model::Kind::ChordMap | config_model::Kind::Bool
                        ) {
                            ui.label(label);
                        }
                        if *kind == config_model::Kind::Bool {
                            let mut flag = config_model::ticked(key, current);
                            let portable = key == "autostart.enabled" && config.autostart_portable;
                            let no_select =
                                key == "popup.paste_and_select" && config.paste_select_unavailable;
                            if ui
                                .add_enabled(
                                    !portable && !no_select,
                                    egui::Checkbox::new(&mut flag, label.as_str()),
                                )
                                .changed()
                            {
                                stage_edits.push((key.clone(), Value::Bool(flag)));
                            }
                            if portable {
                                ui.label(strings::text("config.restore_warning_portable"));
                            }
                            if no_select {
                                ui.label(strings::text("config.paste_select_unavailable"));
                            }
                            if key == "popup.auto_switch" && config.target_program_unknown {
                                ui.label(strings::text("config.auto_switch_unavailable"));
                            }
                            if key == "autostart.enabled" {
                                if let Some(command) = config.autostart_command.clone() {
                                    manual_hotkey_hint(ui, "config.autostart_manual", &command);
                                }
                            }
                        } else if key == "popup.delivery_dwell_ms" {
                            let (before, range) = config_model::integer_field(key, current);
                            let mut dwell = before;
                            let response = ui.add(egui::DragValue::new(&mut dwell).range(range));
                            // Merely showing the runtime floor must not stage it.
                            if dwell != before {
                                stage_edits.push((key.clone(), Value::from(dwell)));
                            }
                            if focus_field.as_deref() == Some(key.as_str()) {
                                response.request_focus();
                            }
                        } else if key == "bar.opacity" {
                            let stored = current.trim().parse().unwrap_or(100);
                            // Compared with the clamped value, so that showing
                            // a value out of range does not stage a change.
                            let before = crate::bar_layout::clamp_opacity(stored);
                            let mut percent = before;
                            let min = u8::try_from(crate::bar_layout::MIN_OPACITY);
                            let range = min.unwrap_or(0)..=100;
                            ui.add(egui::Slider::new(&mut percent, range));
                            if percent != before {
                                stage_edits.push((key.clone(), Value::from(percent)));
                            }
                        } else if key == "bar.monitor" {
                            if let Some(name) = monitor_combo(ui, current, &config.monitor_names) {
                                stage_edits.push((key.clone(), Value::String(name)));
                            }
                        } else if *kind == config_model::Kind::ChordMap {
                            let keys = config
                                .doc
                                .as_ref()
                                .map(super::popup_keys_ui::saved_keys)
                                .unwrap_or_default();
                            super::popup_keys_ui::broken_notice(ui, &keys);
                            // A filter has its own open state, so that the
                            // section closes again with the filter.
                            egui::CollapsingHeader::new(label.as_str())
                                .id_salt(("popup_keys", filtering))
                                .open(filtering.then_some(true))
                                .show(ui, |ui| {
                                    if let Some(value) = config.key_editor.show(ui, &keys) {
                                        stage_edits.push((key.clone(), value));
                                    }
                                });
                        } else if *kind == config_model::Kind::PasteChords {
                            let draft = config
                                .edits
                                .entry(key.clone())
                                .or_insert_with(|| current.clone());
                            if let Some(value) = super::paste_methods_ui::editor(ui, draft) {
                                *draft = value.to_string();
                                stage_edits.push((key.clone(), value));
                            }
                        } else if *kind == config_model::Kind::Rules {
                            let list = serde_json::from_str(current)
                                .unwrap_or_else(|_| Value::Array(Vec::new()));
                            if config.capture_program_unknown {
                                ui.label(strings::text("config.capture_program_unknown"));
                                let only_listed = config.doc.as_ref().is_some_and(|doc| {
                                    let key = "privacy.only_listed_programs";
                                    doc.staged(key).or_else(|| doc.get(key))
                                        == Some(&Value::Bool(true))
                                });
                                if only_listed {
                                    ui.label(strings::text(
                                        "config.capture_program_unknown_listed",
                                    ));
                                }
                            }
                            config.rules.sync(&list);
                            if let Some(program) = config.rule_focus.take() {
                                config.rules.focus(&program);
                            }
                            match config.rules.show(ui) {
                                Some(Ok(value)) => stage_edits.push((key.clone(), value)),
                                Some(Err(())) => unstage.push(key.clone()),
                                None => {}
                            }
                        } else if *kind == config_model::Kind::Enum {
                            let shown = match config_model::enum_default(key) {
                                Some(default) if current.is_empty() => default,
                                _ => current.as_str(),
                            };
                            let mut picked = shown.to_string();
                            egui::ComboBox::from_id_salt(("cfg_enum", key.as_str()))
                                .selected_text(choice_label(key, shown))
                                .show_ui(ui, |ui| {
                                    for choice in config_model::enum_choices(key) {
                                        let label = choice_label(key, &choice).into_owned();
                                        ui.selectable_value(&mut picked, choice, label);
                                    }
                                });
                            if picked != shown {
                                stage_edits.push((key.clone(), Value::String(picked)));
                            }
                        } else {
                            let entry = config
                                .edits
                                .entry(key.clone())
                                .or_insert_with(|| current.clone());
                            // A stable id keeps focus when rows above change.
                            let edit = if *kind == config_model::Kind::PatternList {
                                egui::TextEdit::multiline(entry)
                                    .desired_rows(3)
                                    .font(egui::TextStyle::Monospace)
                            } else {
                                egui::TextEdit::singleline(entry)
                            };
                            let response = ui.add(edit.id_salt(("cfg", key.as_str())));
                            if response.changed() {
                                match config_model::parse_edit(*kind, entry) {
                                    Some(value) => stage_edits.push((key.clone(), value)),
                                    None => invalid_edits.push(key.clone()),
                                }
                            }
                            if focus_field.as_deref() == Some(key.as_str()) {
                                response.request_focus();
                            }
                        }
                        if key == "popup.placement" {
                            ui.label(strings::text("config.popup_placement_drag_help"));
                            if cfg!(target_os = "linux") {
                                ui.label(strings::text("config.popup_placement_help"));
                            }
                        }
                        if key == "popup.right_hold_delay_ms" {
                            ui.label(strings::text("config.popup_right_hold_help"));
                        }
                        if key == "monitor.office_picture_split" {
                            ui.label(strings::text("config.monitor_office_picture_split_help"));
                        }
                        if key == "privacy.skip_unlisted_types" {
                            ui.label(strings::text("config.privacy_skip_unlisted_help"));
                        }
                        if key == "privacy.only_listed_programs" {
                            ui.label(strings::text("config.privacy_only_listed_help"));
                        }
                        if key == "monitor.format_limits" {
                            ui.label(strings::text("config.monitor_format_limits_help"));
                        }
                        if let Some(error) = config.field_errors.get(key) {
                            ui.colored_label(ui.visuals().error_fg_color, visible(error));
                        }
                        if key == "popup.hotkey"
                            && config.hotkey_apply == config_model::HotkeyApply::DesktopConfirms
                        {
                            ui.label(strings::text("config.desktop_confirms_hotkey"));
                        }
                        if key == "popup.hotkey" {
                            if let Some(command) = config.hotkey_command.clone() {
                                manual_hotkey_hint(ui, "config.hotkey_manual", &command);
                            }
                        }
                    }
                    if config.tab == "Advanced" && !filtering {
                        super::reset_ui::show(
                            ui,
                            &mut config.reset,
                            SETTINGS_TABS,
                            &mut panel_cmds,
                        );
                    }
                });
            let mut actions =
                ui.new_child(egui::UiBuilder::new().id_salt("config_actions").max_rect(
                    egui::Rect::from_min_max(
                        egui::pos2(full_rect.left(), full_rect.bottom() - action_height),
                        full_rect.max,
                    ),
                ));
            (do_apply, do_revert) = config_actions(&mut actions, dirty);
            ui.expand_to_include_rect(actions.min_rect());
        }
    });
    if let Some(name) = perm_export {
        config.tab = "databases".to_string();
        config.filter.clear();
        config.transfer.export_group(&name);
        db_cmd = Some(ipc_bridge::UiCmd::DbInfo(false));
    }
    for cmd in panel_cmds {
        send(cmd);
    }
    if theme_changed && !config.restore_pending && !do_restore {
        let mode = config.theme.saved();
        send(ipc_bridge::UiCmd::ConfigSet(
            "ui.theme".to_string(),
            serde_json::json!({ "mode": mode, "font_scale": config.font_scale }),
        ));
    }
    let accept_edits = !config.restore_pending && !do_restore;
    for (key, value) in stage_edits.into_iter().filter(|_| accept_edits) {
        if let Some(doc) = &mut config.doc {
            match doc.stage(&key, value) {
                Ok(()) => {
                    config.error.clear();
                    config.field_errors.remove(&key);
                }
                Err(id) => {
                    // A rejected value must not leave an older one staged.
                    doc.unstage(&key);
                    config
                        .field_errors
                        .insert(key, strings::text(&id).to_string());
                }
            }
        }
    }
    for key in unstage.into_iter().filter(|_| accept_edits) {
        if let Some(doc) = &mut config.doc {
            doc.unstage(&key);
            config.field_errors.remove(&key);
        }
    }
    for key in invalid_edits.into_iter().filter(|_| accept_edits) {
        if let Some(doc) = &mut config.doc {
            doc.unstage(&key);
        }
        config
            .field_errors
            .insert(key, strings::text("config.invalid_value").to_string());
    }
    if do_purge {
        send(ipc_bridge::UiCmd::PurgeRemoved);
    }
    if do_clear {
        send(ipc_bridge::UiCmd::ClearHistory);
    }
    if let Some(cmd) = db_cmd {
        if matches!(cmd, ipc_bridge::UiCmd::DbInfo(_)) {
            config.db_info = None;
        }
        send(cmd);
    }
    if do_backup {
        send(ipc_bridge::UiCmd::BackupCreate(config.backup_path.clone()));
    }
    if do_restore && !config.restore_pending {
        config.restore_pending = true;
        config.restore_notice = None;
        config.pending_apply.clear();
        config.edits.clear();
        config.field_errors.clear();
        config.rules = super::rules_ui::RulesEditor::default();
        config.doc = None;
        let path = config.encryption.restore_path.clone();
        send(match restore_with.take() {
            Some(typed) => ipc_bridge::UiCmd::BackupRestoreEncrypted(path, typed),
            None => ipc_bridge::UiCmd::BackupRestore(path),
        });
    }
    if do_logs {
        let src = config.log_source.clone();
        if src == "audit" {
            send(ipc_bridge::UiCmd::LogsTail(100));
        } else {
            send(ipc_bridge::UiCmd::LogsTailSource {
                lines: 100,
                source: src,
            });
        }
    }
    if do_revert && !config.restore_pending {
        if let Some(doc) = &mut config.doc {
            doc.revert();
        }
        config.edits.clear();
        config.field_errors.clear();
        config.rules = super::rules_ui::RulesEditor::default();
    }
    if do_apply && !config.restore_pending {
        if let Some(doc) = config.doc.as_ref() {
            let pending = doc.dirty_keys();
            let plan = doc.apply_plan();
            config.pending_apply = pending;
            for (key, value) in plan {
                let wire_key = if key == "popup.keys.*" {
                    "popup.keys".to_string()
                } else {
                    key
                };
                send(ipc_bridge::UiCmd::ConfigSet(wire_key, value));
            }
            // popup.keys live-applies in the Config event handler on reload.
            send(ipc_bridge::UiCmd::ConfigGet);
        }
    }
}

/// A note that this desktop binds global shortcuts only in its own
/// settings, with the command to bind (selectable, plus a copy button).
fn manual_hotkey_hint(ui: &mut egui::Ui, note: &str, command: &str) {
    ui.label(strings::text(note));
    ui.horizontal(|ui| {
        // The button first, from the right: the field takes what it leaves,
        // however long the button's word is.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(strings::text("config.copy_command")).clicked() {
                ui.ctx().copy_text(command.to_string());
            }
            let mut text = command.to_string();
            ui.add(
                egui::TextEdit::singleline(&mut text)
                    .code_editor()
                    .desired_width(f32::INFINITY),
            );
        });
    });
}

/// The shortcut command for one permanent clip, from the popup command.
pub(super) fn permanent_command(popup_command: &str, id: uuid::Uuid) -> String {
    popup_command.replace(" show-popup", &format!(" exec-permanent {id}"))
}

/// The Databases tab's diagnostics and their buttons. Returns the request a
/// button asks for; "Open profile folder" is handled here.
fn database_info(ui: &mut egui::Ui, config: &mut ConfigWindowState) -> Option<ipc_bridge::UiCmd> {
    use crate::opener::human_bytes;
    let size = |key: &str| {
        human_bytes(
            config
                .db_info
                .as_ref()
                .and_then(|info| info.get(key))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
    };
    match &config.db_info {
        None => {
            ui.label(strings::text("config.db_loading"));
        }
        Some(info) => {
            let number = |key: &str| info.get(key).and_then(Value::as_u64).unwrap_or(0);
            ui.label(
                strings::text("config.db_size")
                    .replace("{db}", &size("db_bytes"))
                    .replace("{wal}", &size("wal_bytes"))
                    .replace("{blobs}", &size("blob_bytes")),
            );
            ui.label(strings::text("config.db_free").replace("{free}", &size("free_bytes")));
            ui.label(
                strings::text("config.db_schema")
                    .replace("{schema}", &number("schema").to_string()),
            );
            ui.label(
                strings::text("config.db_clips")
                    .replace("{clips}", &number("clips").to_string())
                    .replace("{removed}", &number("removed").to_string()),
            );
            if info.get("read_only").and_then(Value::as_bool) == Some(true) {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    strings::text("config.db_read_only"),
                );
            }
            match info.get("health").and_then(Value::as_str) {
                Some("ok") => {
                    ui.label(strings::text("config.db_health_ok"));
                }
                Some(_) => {
                    let detail = info
                        .get("health_detail")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        strings::text("config.db_health_corrupt")
                            .replace("{detail}", &visible(detail)),
                    );
                }
                None => {
                    ui.label(strings::text("config.db_health_unknown"));
                }
            }
        }
    }
    let mut cmd = None;
    ui.horizontal_wrapped(|ui| {
        let idle = config.db_info.is_some();
        if ui
            .add_enabled(idle, egui::Button::new(strings::text("config.db_refresh")))
            .clicked()
        {
            cmd = Some(ipc_bridge::UiCmd::DbInfo(false));
        }
        if ui
            .add_enabled(idle, egui::Button::new(strings::text("config.db_check")))
            .clicked()
        {
            cmd = Some(ipc_bridge::UiCmd::DbInfo(true));
        }
        if ui
            .add_enabled(idle, egui::Button::new(strings::text("config.db_compact")))
            .clicked()
        {
            cmd = Some(ipc_bridge::UiCmd::DbCompact);
        }
        if ui.button(strings::text("config.db_open_folder")).clicked() {
            if let Err(error) = crate::opener::open(&config.profile.display().to_string()) {
                config.error = strings::text("config.db_open_failed").replace("{error}", &error);
            }
        }
    });
    cmd
}

#[cfg(test)]
mod manual_hotkey_tests {
    #[test]
    fn permanent_command_swaps_the_subcommand() {
        let id = uuid::Uuid::nil();
        assert_eq!(
            super::permanent_command("/opt/c/clipmonger-cli --profile-dir /p show-popup", id),
            format!("/opt/c/clipmonger-cli --profile-dir /p exec-permanent {id}")
        );
    }
}

#[cfg(test)]
mod choice_label_tests {
    use crate::config_model::{enum_choices, Kind, ROWS};

    #[test]
    fn every_enum_choice_is_shown_in_words() {
        let mut raw = Vec::new();
        for row in ROWS.iter().filter(|row| row.kind == Kind::Enum) {
            let choices = enum_choices(row.key);
            assert!(!choices.is_empty(), "{} has no choices", row.key);
            for choice in &choices {
                let label = super::choice_label(row.key, choice);
                // A missing string comes back as its dotted id.
                if label == choice.as_str() || label.contains('.') {
                    raw.push(format!("{}={choice}", row.key));
                }
            }
        }
        assert!(raw.is_empty(), "shown as stored values: {raw:?}");
    }
}
