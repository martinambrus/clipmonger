//! Config window model: settings rows, staged edits and validation.

use std::collections::HashMap;

use clipmonger_core::i18n;
use serde_json::Value;

use crate::{chord, strings};

/// Config window tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// History settings.
    History,
    /// Popup settings.
    Popup,
    /// Advanced settings.
    Advanced,
    /// Permanent clips settings.
    PermanentClips,
    /// Privacy settings.
    Privacy,
    /// Tray settings.
    Tray,
    /// Startup settings.
    Startup,
    /// General settings.
    General,
}

/// Control kind for one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Boolean toggle.
    Bool,
    /// Integer input.
    Int,
    /// Free text input.
    Text,
    /// Single chord input.
    Chord,
    /// Key chord, or empty for none.
    OptionalChord,
    /// Fixed choice input.
    Enum,
    /// List of strings.
    StringList,
    /// Map of chord strings.
    ChordMap,
    /// List of paste-chord objects.
    PasteChords,
    /// List of regular expressions, edited one per line (patterns may
    /// contain commas).
    PatternList,
    /// List of per-program capture rules.
    Rules,
}

/// One row of the settings matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    /// Dotted config key.
    pub key: &'static str,
    /// Owning tab.
    pub tab: Tab,
    /// Control kind.
    pub kind: Kind,
    /// Label string id (`config.*`).
    pub label: &'static str,
}

/// Settings rows in display and application order.
pub const ROWS: &[Row] = &[
    Row {
        key: "monitor.formats",
        tab: Tab::History,
        kind: Kind::StringList,
        label: "config.monitor_formats",
    },
    Row {
        key: "monitor.format_limits",
        tab: Tab::History,
        kind: Kind::Text,
        label: "config.monitor_format_limits",
    },
    Row {
        key: "monitor.max_bytes",
        tab: Tab::History,
        kind: Kind::Int,
        label: "config.monitor_max_bytes",
    },
    Row {
        key: "monitor.min_len",
        tab: Tab::History,
        kind: Kind::Int,
        label: "config.monitor_min_len",
    },
    Row {
        key: "monitor.drop_blank",
        tab: Tab::History,
        kind: Kind::Bool,
        label: "config.monitor_drop_blank",
    },
    Row {
        key: "monitor.scroll_lock_toggle",
        tab: Tab::History,
        kind: Kind::Bool,
        label: "config.monitor_scroll_lock_toggle",
    },
    Row {
        key: "monitor.office_picture_split",
        tab: Tab::History,
        kind: Kind::StringList,
        label: "config.monitor_office_picture_split",
    },
    Row {
        key: "monitor.ignores",
        tab: Tab::History,
        kind: Kind::StringList,
        label: "config.monitor_ignores",
    },
    Row {
        key: "monitor.poll_ms",
        tab: Tab::Advanced,
        kind: Kind::Int,
        label: "config.monitor_poll_ms",
    },
    Row {
        key: "monitor.capture_primary",
        tab: Tab::History,
        kind: Kind::Bool,
        label: "config.monitor_capture_primary",
    },
    Row {
        key: "monitor.primary_debounce_ms",
        tab: Tab::Advanced,
        kind: Kind::Int,
        label: "config.monitor_primary_debounce_ms",
    },
    Row {
        key: "history.max_items",
        tab: Tab::History,
        kind: Kind::Int,
        label: "config.history_max_items",
    },
    Row {
        key: "history.max_images",
        tab: Tab::History,
        kind: Kind::Int,
        label: "config.history_max_images",
    },
    Row {
        key: "history.max_store_bytes",
        tab: Tab::History,
        kind: Kind::Int,
        label: "config.history_max_store_bytes",
    },
    Row {
        key: "history.max_age_days",
        tab: Tab::History,
        kind: Kind::Int,
        label: "config.history_max_age_days",
    },
    Row {
        key: "history.dedupe_window",
        tab: Tab::History,
        kind: Kind::Int,
        label: "config.history_dedupe_window",
    },
    Row {
        key: "popup.hotkey",
        tab: Tab::Popup,
        kind: Kind::Chord,
        label: "config.popup_hotkey",
    },
    Row {
        key: "popup.search_mode",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_search_mode",
    },
    Row {
        key: "popup.search_fuzzy_fallback",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_search_fuzzy_fallback",
    },
    Row {
        key: "popup.layout",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_layout",
    },
    Row {
        key: "popup.clips_per_set",
        tab: Tab::Popup,
        kind: Kind::Int,
        label: "config.popup_clips_per_set",
    },
    Row {
        key: "popup.placement",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_placement",
    },
    Row {
        key: "popup.edge_trigger",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_edge_trigger",
    },
    Row {
        key: "popup.edge_delay_ms",
        tab: Tab::Popup,
        kind: Kind::Int,
        label: "config.popup_edge_delay_ms",
    },
    Row {
        key: "popup.right_hold",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_right_hold",
    },
    Row {
        key: "popup.right_hold_delay_ms",
        tab: Tab::Popup,
        kind: Kind::Int,
        label: "config.popup_right_hold_delay_ms",
    },
    Row {
        key: "popup.preview_width",
        tab: Tab::Popup,
        kind: Kind::Int,
        label: "config.popup_preview_width",
    },
    Row {
        key: "popup.preview_lines",
        tab: Tab::Popup,
        kind: Kind::Int,
        label: "config.popup_preview_lines",
    },
    Row {
        key: "popup.dismiss_on_focus_loss",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_dismiss_on_focus_loss",
    },
    Row {
        key: "popup.auto_switch",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_auto_switch",
    },
    Row {
        key: "popup.keys.*",
        tab: Tab::Popup,
        kind: Kind::ChordMap,
        label: "config.popup_keys",
    },
    Row {
        key: "popup.middle_click",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_middle_click",
    },
    Row {
        key: "popup.double_click",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_double_click",
    },
    Row {
        key: "popup.paste_chords",
        tab: Tab::Popup,
        kind: Kind::PasteChords,
        label: "config.popup_paste_chords",
    },
    Row {
        key: "popup.unicode_limit",
        tab: Tab::Advanced,
        kind: Kind::Int,
        label: "config.popup_unicode_limit",
    },
    Row {
        key: "popup.delivery_dwell_ms",
        tab: Tab::Advanced,
        kind: Kind::Int,
        label: "config.popup_delivery_dwell_ms",
    },
    Row {
        key: "permanents.groups",
        tab: Tab::PermanentClips,
        kind: Kind::StringList,
        label: "config.permanents_groups",
    },
    Row {
        key: "popup.plain_paste_hotkey",
        tab: Tab::Popup,
        kind: Kind::OptionalChord,
        label: "config.popup_plain_paste_hotkey",
    },
    Row {
        key: "popup.ignore_next_hotkey",
        tab: Tab::Popup,
        kind: Kind::OptionalChord,
        label: "config.popup_ignore_next_hotkey",
    },
    Row {
        key: "popup.queue_hotkey",
        tab: Tab::Popup,
        kind: Kind::OptionalChord,
        label: "config.popup_queue_hotkey",
    },
    Row {
        key: "popup.hide_from_capture",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_hide_from_capture",
    },
    Row {
        key: "privacy.strict",
        tab: Tab::Privacy,
        kind: Kind::Bool,
        label: "config.privacy_strict",
    },
    Row {
        key: "privacy.denylist",
        tab: Tab::Privacy,
        kind: Kind::StringList,
        label: "config.privacy_denylist",
    },
    Row {
        key: "privacy.ignore_patterns",
        tab: Tab::Privacy,
        kind: Kind::PatternList,
        label: "config.privacy_ignore_patterns",
    },
    Row {
        key: "privacy.skip_unlisted_types",
        tab: Tab::Privacy,
        kind: Kind::Bool,
        label: "config.privacy_skip_unlisted",
    },
    Row {
        key: "privacy.rules",
        tab: Tab::Privacy,
        kind: Kind::Rules,
        label: "config.rules_title",
    },
    // After the rules: a new rule is applied before the switch needs it.
    Row {
        key: "privacy.only_listed_programs",
        tab: Tab::Privacy,
        kind: Kind::Bool,
        label: "config.privacy_only_listed",
    },
    Row {
        key: "privacy.block_programs",
        tab: Tab::Privacy,
        kind: Kind::Bool,
        label: "config.privacy_block_programs",
    },
    Row {
        key: "tray.enabled",
        tab: Tab::Tray,
        kind: Kind::Bool,
        label: "config.tray_enabled",
    },
    Row {
        key: "autostart.enabled",
        tab: Tab::Startup,
        kind: Kind::Bool,
        label: "config.autostart_enabled",
    },
    Row {
        key: "updates.check",
        tab: Tab::General,
        kind: Kind::Bool,
        label: "config.updates_check",
    },
    Row {
        key: "logging.level",
        tab: Tab::Advanced,
        kind: Kind::Enum,
        label: "config.logging_level",
    },
    Row {
        key: "popup.delivery",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_delivery",
    },
    Row {
        key: "popup.restore_clipboard",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_restore_clipboard",
    },
    Row {
        key: "popup.put_back_after_delete",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_put_back_after_delete",
    },
    Row {
        key: "popup.paste_and_select",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.popup_paste_and_select",
    },
    Row {
        key: "popup.paste_separator",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.popup_paste_separator",
    },
    Row {
        key: "ui.locale",
        tab: Tab::General,
        kind: Kind::Enum,
        label: "config.ui_locale",
    },
    Row {
        key: "ui.fallback_locale",
        tab: Tab::General,
        kind: Kind::Enum,
        label: "config.ui_fallback_locale",
    },
    Row {
        key: "ui.native_notices",
        tab: Tab::General,
        kind: Kind::Bool,
        label: "config.native_notices",
    },
    Row {
        key: "bar.enabled",
        tab: Tab::Popup,
        kind: Kind::Bool,
        label: "config.bar_enabled",
    },
    Row {
        key: "bar.items",
        tab: Tab::Popup,
        kind: Kind::Int,
        label: "config.bar_items",
    },
    Row {
        key: "bar.edge",
        tab: Tab::Popup,
        kind: Kind::Enum,
        label: "config.bar_edge",
    },
    Row {
        key: "bar.monitor",
        tab: Tab::Popup,
        kind: Kind::Text,
        label: "config.bar_monitor",
    },
    Row {
        key: "bar.opacity",
        tab: Tab::Popup,
        kind: Kind::Int,
        label: "config.bar_opacity",
    },
];

/// Row indices the config window renders for `tab` (P-F1): the
/// Permanent Clips tab excludes the legacy `permanents.groups` row,
/// which stays in [`ROWS`] and renders under General so every row
/// still belongs to exactly one visible tab.
#[must_use]
pub fn visible_rows(tab: Tab) -> Vec<usize> {
    ROWS.iter()
        .enumerate()
        .filter(|(_, row)| applies_here(row.key))
        .filter(|(_, row)| {
            if tab == Tab::PermanentClips && row.key == "permanents.groups" {
                return false;
            }
            if tab == Tab::General && row.key == "permanents.groups" {
                return true;
            }
            row.tab == tab
        })
        .map(|(index, _)| index)
        .collect()
}

/// Whether the setting `key` means anything on this platform: Scroll Lock
/// and the primary selection do not exist on macOS (hidden there only).
#[must_use]
pub fn applies_here(key: &str) -> bool {
    let mac_only_absent = cfg!(target_os = "macos")
        && matches!(
            key,
            "monitor.scroll_lock_toggle" | "monitor.capture_primary"
        );
    // Linux desktops offer no way to keep a window out of capture.
    let capture_absent = cfg!(target_os = "linux") && key == "popup.hide_from_capture";
    // Only the GNOME extension meets copies with unlisted types.
    let gnome_absent = !cfg!(target_os = "linux") && key == "privacy.skip_unlisted_types";
    // Only Windows has a mouse hook for the right button.
    let hold_absent = !cfg!(windows) && key.starts_with("popup.right_hold");
    !(mac_only_absent || capture_absent || gnome_absent || hold_absent)
}

fn row_for(key: &str) -> Option<&'static Row> {
    ROWS.iter().find(|row| row.key == key)
}

fn lookup<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    // popup.keys.* addresses the popup.keys object itself.
    let effective: &str = if key == "popup.keys.*" {
        "popup.keys"
    } else {
        key
    };
    let mut cursor = root;
    for part in effective.split('.') {
        cursor = cursor.get(part)?;
    }
    Some(cursor)
}

fn is_int(value: &Value) -> bool {
    value.as_i64().is_some() || value.as_u64().is_some()
}

fn int_value(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
}

/// Outcome of [`validate`]: the frozen ruler extracts the error id
/// with `unwrap_or_else`, so this wrapper returns the id there while
/// `is_ok` still reports validity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateResult(Result<(), String>);

impl ValidateResult {
    /// Whether the value was valid.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.0.is_ok()
    }
    /// Whether the value was invalid.
    #[must_use]
    pub fn is_err(&self) -> bool {
        self.0.is_err()
    }
    /// Extract the error id; the fallback is never invoked for an
    /// invalid value (the ruler passes a panicking fallback).
    pub fn unwrap_or_else<F: FnOnce(String) -> String>(self, _fallback: F) -> String {
        match self.0 {
            Ok(()) => String::new(),
            Err(id) => id,
        }
    }
    /// Extract the error id, panicking when valid.
    ///
    /// # Panics
    /// Panics when the value was valid.
    #[must_use]
    pub fn unwrap_err(self) -> String {
        self.0.expect_err("invalid value")
    }
}

/// Validate one value for a known row key. The error carried by the
/// result is a strings-module id describing the failure.
#[must_use]
pub fn validate(key: &str, value: &Value) -> ValidateResult {
    ValidateResult(validate_inner(key, value))
}

/// The allowed values of an enum row, in display order; empty for other keys.
#[must_use]
pub fn enum_choices(key: &str) -> Vec<String> {
    let fixed: &[&str] = match key {
        "ui.locale" => {
            let mut choices = vec![i18n::SYSTEM.to_string()];
            choices.extend(language_choices());
            return choices;
        }
        "ui.fallback_locale" => return language_choices(),
        "popup.placement" => &["cursor", "center", "program", "last"],
        "bar.edge" => &["top", "bottom", "left", "right"],
        "popup.edge_trigger" => &[
            "off",
            "top",
            "bottom",
            "left",
            "right",
            "top_left",
            "top_right",
            "bottom_left",
            "bottom_right",
        ],
        "popup.search_mode" => &["substring", "words", "fuzzy", "regex"],
        "popup.layout" => &["sets", "tabs"],
        "popup.middle_click" | "popup.double_click" => {
            &["none", "paste", "paste_plain", "pin", "edit", "remove"]
        }
        "popup.delivery" => &["clipboard_restore", "unicode_inject"],
        "popup.paste_separator" => &["newline", "blank_line", "space", "tab", "comma", "nothing"],
        "logging.level" => &["trace", "debug", "info", "warn", "error"],
        _ => &[],
    };
    fixed.iter().map(ToString::to_string).collect()
}

/// English and every language there is a catalog for.
fn language_choices() -> Vec<String> {
    let mut choices = vec![i18n::ENGLISH.to_string()];
    choices.extend(
        i18n::languages()
            .into_iter()
            .map(|language| language.tag)
            .filter(|tag| {
                !tag.eq_ignore_ascii_case(i18n::ENGLISH) && !tag.eq_ignore_ascii_case(i18n::PSEUDO)
            }),
    );
    choices
}

/// What an enum row stands for while its key is absent and has no default in
/// the configuration.
#[must_use]
pub fn enum_default(key: &str) -> Option<&'static str> {
    match key {
        "ui.locale" => Some(i18n::SYSTEM),
        "ui.fallback_locale" => Some(i18n::ENGLISH),
        "logging.level" => Some("info"),
        _ => None,
    }
}

/// Whether a yes/no row is ticked for the value text `current`, which is empty
/// while the key is absent.
#[must_use]
pub fn ticked(key: &str, current: &str) -> bool {
    current == "true" || (current.is_empty() && key == "ui.native_notices")
}

/// The smallest and largest value an integer setting takes.
fn int_bounds(key: &str) -> (i64, i64) {
    match key {
        "history.max_items"
        | "popup.preview_width"
        | "popup.preview_lines"
        | "monitor.max_bytes"
        | "history.max_store_bytes"
        | "popup.unicode_limit"
        | "monitor.poll_ms" => (1, i64::MAX),
        "popup.delivery_dwell_ms" => (
            i64::try_from(clipmonger_core::config::MIN_DELIVERY_DWELL_MS).unwrap_or(i64::MAX),
            i64::MAX,
        ),
        "popup.clips_per_set" => (5, 45),
        "popup.edge_delay_ms" => (100, 5000),
        "popup.right_hold_delay_ms" => (200, 2000),
        "bar.items" => (1, i64::from(crate::bar_layout::MAX_ITEMS)),
        "bar.opacity" => (i64::from(crate::bar_layout::MIN_OPACITY), 100),
        _ => (0, i64::MAX),
    }
}

/// The shown value and range of a bounded integer editor.
#[must_use]
pub fn integer_field(key: &str, current: &str) -> (i64, std::ops::RangeInclusive<i64>) {
    let (min, max) = int_bounds(key);
    let stored = current.trim().parse::<i64>().unwrap_or(min);
    (stored.clamp(min, max), min..=max)
}

/// A pattern list: strings, each a usable regular expression, at most
/// [`clipmonger_core::ignore_patterns::MAX_PATTERNS`] of them.
fn validate_patterns(value: &Value) -> Result<(), String> {
    let Some(list) = value.as_array() else {
        return Err("config.invalid_type".to_string());
    };
    let patterns: Option<Vec<String>> = list
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect();
    let patterns = patterns.ok_or_else(|| "config.invalid_list".to_string())?;
    clipmonger_core::ignore_patterns::validate_all(&patterns)
        .map_err(|_| "config.invalid_pattern".to_string())
}

fn validate_paste_chords(value: &Value) -> Result<(), String> {
    let Some(list) = value.as_array() else {
        return Err("config.invalid_type".to_string());
    };
    for item in list {
        let Some(obj) = item.as_object() else {
            return Err("config.invalid_type".to_string());
        };
        let Some(chord_text) = obj.get("chord").and_then(Value::as_str) else {
            return Err("config.invalid_chord".to_string());
        };
        let Some(app) = obj.get("app").and_then(Value::as_str) else {
            return Err("config.invalid_type".to_string());
        };
        if app.trim().is_empty() {
            return Err("config.paste_empty_program".to_string());
        }
        chord_text
            .parse::<clipmonger_core::config::PasteMethod>()
            .map_err(|_| "config.invalid_chord".to_string())?;
    }
    Ok(())
}

fn validate_inner(key: &str, value: &Value) -> Result<(), String> {
    let row = row_for(key).ok_or_else(|| "config.unknown_key".to_string())?;
    match row.kind {
        Kind::Bool => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err("config.invalid_type".to_string())
            }
        }
        Kind::Int => {
            if !is_int(value) {
                return Err("config.invalid_type".to_string());
            }
            let n = int_value(value).unwrap_or(-1);
            let (min, max) = int_bounds(key);
            if n < min || n > max {
                Err("config.invalid_value".to_string())
            } else {
                Ok(())
            }
        }
        Kind::Text if key == "monitor.format_limits" => {
            let Some(text) = value.as_str() else {
                return Err("config.invalid_type".to_string());
            };
            clipmonger_core::config::parse_format_limits(text)
                .map(|_| ())
                .map_err(|_| "config.invalid_value".to_string())
        }
        Kind::Text => {
            if value.is_string() {
                Ok(())
            } else {
                Err("config.invalid_type".to_string())
            }
        }
        Kind::OptionalChord if value.as_str().is_some_and(|text| text.trim().is_empty()) => Ok(()),
        Kind::Chord | Kind::OptionalChord => {
            let Some(text) = value.as_str() else {
                return Err("config.invalid_type".to_string());
            };
            chord::parse_chord(text)
                .map(|_| ())
                .map_err(|_| "config.invalid_chord".to_string())
        }
        Kind::Enum => {
            let Some(text) = value.as_str() else {
                return Err("config.invalid_type".to_string());
            };
            let known = match key {
                // A saved language need not be installed here.
                "ui.locale" => text == i18n::SYSTEM || i18n::valid_tag(text),
                "ui.fallback_locale" => i18n::valid_tag(text),
                _ => enum_choices(key).iter().any(|choice| choice == text),
            };
            if known {
                Ok(())
            } else {
                Err("config.invalid_enum".to_string())
            }
        }
        Kind::StringList => {
            let Some(list) = value.as_array() else {
                return Err("config.invalid_type".to_string());
            };
            if list.iter().all(Value::is_string) {
                Ok(())
            } else {
                Err("config.invalid_list".to_string())
            }
        }
        Kind::PatternList => validate_patterns(value),
        Kind::ChordMap => {
            let Some(map) = value.as_object() else {
                return Err("config.invalid_type".to_string());
            };
            for chord_value in map.values() {
                let Some(text) = chord_value.as_str() else {
                    return Err("config.invalid_type".to_string());
                };
                chord::parse_popup_chord(text).map_err(|_| "config.invalid_chord".to_string())?;
            }
            Ok(())
        }
        Kind::PasteChords => validate_paste_chords(value),
        // Entries are kept as written, broken ones too; the editor checks
        // what was typed.
        Kind::Rules if value.is_array() => Ok(()),
        Kind::Rules => Err("config.invalid_type".to_string()),
    }
}

/// Filter row indices by key or label text, case-insensitively.
#[must_use]
pub fn filter_rows(query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return (0..ROWS.len()).collect();
    }
    ROWS.iter()
        .enumerate()
        .filter(|(_, row)| {
            row.key.to_lowercase().contains(&q)
                || strings::text(row.label).to_lowercase().contains(&q)
                || row.kind == Kind::ChordMap && names_a_popup_action(&q)
        })
        .map(|(index, _)| index)
        .collect()
}

/// Whether `q`, in lower case, is part of the name of a popup action.
fn names_a_popup_action(q: &str) -> bool {
    crate::keymap::CONFIG_ACTIONS
        .iter()
        .any(|(name, _)| name.contains(q) || strings::popup_action(name).to_lowercase().contains(q))
}

/// Text form of a config value for an edit field; `parse_edit` reads it
/// back unchanged (string lists as comma-separated text).
#[must_use]
pub fn value_text(kind: Kind, value: &Value) -> String {
    match value {
        Value::Object(map) if kind == Kind::Text => map
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join(", "),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) if kind == Kind::StringList => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        Value::Array(items) if kind == Kind::PatternList => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// Parse an edit field back into a value for one row kind.
#[must_use]
pub fn parse_edit(kind: Kind, text: &str) -> Option<Value> {
    match kind {
        Kind::Bool => text.parse::<bool>().ok().map(Value::from),
        Kind::Int => text.trim().parse::<i64>().ok().map(Value::from),
        Kind::Text | Kind::Chord | Kind::OptionalChord | Kind::Enum => {
            Some(Value::String(text.trim().to_string()))
        }
        Kind::StringList => Some(Value::Array(
            text.split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| Value::String(part.to_string()))
                .collect(),
        )),
        Kind::PatternList => Some(Value::Array(
            text.lines()
                .map(|line| line.trim_end_matches('\r'))
                .filter(|line| !line.trim().is_empty())
                .map(|line| Value::String(line.to_string()))
                .collect(),
        )),
        Kind::ChordMap | Kind::PasteChords | Kind::Rules => serde_json::from_str(text).ok(),
    }
}

/// The warning for an unreadable config.toml; `using` is what the daemon
/// runs on instead, as named in its replies.
#[must_use]
pub fn settings_file_warning(path: &str, using: &str) -> Option<String> {
    let id = match using {
        "last_good" => "settings_file.last_good",
        "nothing" => "settings_file.nothing",
        _ => return None,
    };
    Some(strings::text(id).replace("{path}", path))
}

/// What finishes an update of the GNOME extension that is still running its
/// old code, as `status` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionUpdate {
    /// The installed copy is current; the next login loads it.
    Login,
    /// The installed copy is old too.
    Install,
}

impl ExtensionUpdate {
    /// The state a `status` reply names, if any.
    #[must_use]
    pub fn from_status(reply: &Value) -> Option<Self> {
        match reply["extension_update"]["action"].as_str()? {
            "login" => Some(Self::Login),
            "install" => Some(Self::Install),
            _ => None,
        }
    }

    /// The catalog id of the words for it, shared with the service.
    #[must_use]
    pub fn text_id(self) -> &'static str {
        match self {
            Self::Login => "extension.update_login",
            Self::Install => "extension.update_install",
        }
    }
}

/// The settings the service needs a restart for, as its replies list them.
#[must_use]
pub fn restart_needed(reply: &Value) -> Vec<String> {
    reply["restart_needed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|key| key.as_str().map(ToString::to_string))
        .collect()
}

/// The line naming `keys` by their labels, if any has a row.
#[must_use]
pub fn restart_line(keys: &[String]) -> Option<String> {
    let names = keys
        .iter()
        .filter_map(|key| ROWS.iter().find(|row| row.key == key))
        .map(|row| strings::text(row.label))
        .collect::<Vec<_>>()
        .join(", ");
    (!names.is_empty())
        .then(|| strings::text("config.restart_needed").replace("{settings}", &names))
}

/// Settings notice from the daemon's existing full config reply.
#[must_use]
pub fn config_load_notice(snapshot: &Value) -> Option<String> {
    let blocked = match snapshot.get("save_blocked").and_then(Value::as_str) {
        Some("link") => Some(strings::text("config.load_link")),
        Some("invalid") => Some(strings::text("config.load_invalid")),
        Some("read_only") => Some(strings::text("config.load_read_only")),
        Some("unwritable") => Some(strings::text("config.load_unwritable")),
        Some("unreadable") => Some(strings::text("config.load_unreadable_permissions")),
        _ => None,
    };
    let using = snapshot["file_fallback"].as_str().unwrap_or_default();
    let path = snapshot["config_path"].as_str().unwrap_or_default();
    if let Some(mut notice) = settings_file_warning(path, using) {
        let backup = snapshot["broken_backup"].as_str().map_or_else(
            || {
                blocked
                    .is_none()
                    .then(|| strings::text("config.load_backup_pending").to_string())
            },
            |name| Some(strings::text("config.load_backup_saved").replace("{name}", name)),
        );
        let replace = (blocked.is_none() && using == "nothing")
            .then(|| strings::text("settings_file.replace"));
        for part in [blocked, backup.as_deref(), replace].into_iter().flatten() {
            notice.push(' ');
            notice.push_str(part);
        }
        return Some(notice);
    }
    let keys = snapshot
        .get("load_problems")?
        .as_array()?
        .iter()
        .filter_map(|problem| problem.get("key")?.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if keys.is_empty() {
        let backup = snapshot
            .get("broken_backup")
            .and_then(Value::as_str)
            .map(|name| strings::text("config.load_backup_saved").replace("{name}", name));
        return match (blocked, backup) {
            (Some(message), Some(backup)) => Some(format!("{message} {backup}")),
            (Some(message), None) => Some(message.to_string()),
            (None, backup) => backup,
        };
    }
    let file_problem = snapshot["load_problems"]
        .as_array()?
        .iter()
        .find(|problem| problem["key"] == "config.toml");
    let (id, name) = snapshot
        .get("broken_backup")
        .and_then(Value::as_str)
        .map_or(("config.load_problems_pending", ""), |name| {
            ("config.load_problems_saved", name)
        });
    let details = if let Some(message) = blocked {
        format!(" {message}")
    } else if file_problem.is_some_and(|p| p["reason"] == "unreadable") {
        format!(" {}", strings::text("config.load_unreadable_permissions"))
    } else if name.is_empty() {
        format!(" {}", strings::text("config.load_backup_pending"))
    } else {
        String::new()
    };
    let id = if blocked.is_some() {
        if file_problem.is_some() {
            "config.load_unreadable_pending"
        } else {
            "config.load_problems_pending"
        }
    } else {
        match (file_problem.is_some(), id) {
            (true, "config.load_problems_saved") => "config.load_unreadable_saved",
            (true, _) => "config.load_unreadable_pending",
            _ => id,
        }
    };
    let mut notice = strings::text(id)
        .replace("{name}", name)
        .replace("{keys}", &keys)
        .replace("{details}", &details);
    if blocked.is_some() && !name.is_empty() {
        notice.push(' ');
        notice.push_str(&strings::text("config.load_backup_saved").replace("{name}", name));
    }
    Some(notice)
}

/// Staged config document: saved snapshot plus pending edits.
#[derive(Debug, Clone, Default)]
pub struct ConfigDoc {
    saved: Value,
    staged: HashMap<String, Value>,
}

impl ConfigDoc {
    /// Build from a daemon `config.get` reply (`{"config": {..}}`).
    #[must_use]
    pub fn from_snapshot(snapshot: &Value) -> Self {
        let inner = snapshot
            .get("config")
            .cloned()
            .unwrap_or_else(|| snapshot.clone());
        Self {
            saved: inner,
            staged: HashMap::new(),
        }
    }

    /// Saved value for a dotted key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        lookup(&self.saved, key)
    }

    /// Staged value for a key, if an edit is pending.
    #[must_use]
    pub fn staged(&self, key: &str) -> Option<&Value> {
        self.staged.get(key)
    }

    /// Stage one edit after validation; staging the saved value
    /// clears the dirty flag for that key.
    ///
    /// # Errors
    /// Returns the validation string id for an invalid value.
    pub fn stage(&mut self, key: &str, value: Value) -> Result<(), String> {
        validate_inner(key, &value)?;
        let comparable = if key == "monitor.format_limits" {
            clipmonger_core::config::parse_format_limits(value.as_str().unwrap_or_default())
                .ok()
                .and_then(|limits| serde_json::to_value(limits).ok())
        } else {
            Some(value.clone())
        };
        // An empty list of rules is not written, so it reads back as absent.
        let no_rules = Value::Array(Vec::new());
        let saved = self
            .get(key)
            .or_else(|| (key == "privacy.rules").then_some(&no_rules));
        if saved == comparable.as_ref() {
            self.staged.remove(key);
        } else {
            self.staged.insert(key.to_string(), value);
        }
        Ok(())
    }

    /// Whether a key has a pending edit.
    #[must_use]
    pub fn is_dirty(&self, key: &str) -> bool {
        self.staged.contains_key(key)
    }

    /// Dirty keys in ROWS order.
    #[must_use]
    pub fn dirty_keys(&self) -> Vec<String> {
        ROWS.iter()
            .filter(|row| self.staged.contains_key(row.key))
            .map(|row| row.key.to_string())
            .collect()
    }

    /// Ordered `config.set` plan for dirty rows (U1-F1, not atomic).
    #[must_use]
    pub fn apply_plan(&self) -> Vec<(String, Value)> {
        ROWS.iter()
            .filter_map(|row| {
                self.staged
                    .get(row.key)
                    .map(|value| (row.key.to_string(), value.clone()))
            })
            .collect()
    }

    /// Take over the edits pending in `old`, an earlier snapshot. One that
    /// matches the saved value by now is no longer pending.
    pub fn carry_staged(&mut self, old: &Self) {
        for (key, value) in &old.staged {
            // It was valid when it was staged.
            let _ = self.stage(key, value.clone());
        }
    }

    /// Drop the staged edit for one key.
    pub fn unstage(&mut self, key: &str) {
        self.staged.remove(key);
    }

    /// Drop all staged edits.
    pub fn revert(&mut self) {
        self.staged.clear();
    }

    /// Record a value the app saved outside the Settings rows (for example
    /// `updates.notice_shown`), so it reads back before the next reply.
    pub fn set_saved(&mut self, key: &str, value: Value) {
        set_dotted(&mut self.saved, key, value);
    }

    /// Mark one key clean after a successful Apply step.
    pub fn mark_applied(&mut self, key: &str) {
        if let Some(value) = self.staged.remove(key) {
            // Record into the saved snapshot on a best-effort basis for
            // top-level dotted paths used by the window.
            set_dotted(&mut self.saved, key, value);
        }
    }
}

fn set_dotted(root: &mut Value, key: &str, value: Value) {
    let effective: &str = if key == "popup.keys.*" {
        "popup.keys"
    } else {
        key
    };
    let parts: Vec<&str> = effective.split('.').collect();
    let mut cursor = root;
    for (idx, part) in parts.iter().enumerate() {
        if idx + 1 == parts.len() {
            if let Some(obj) = cursor.as_object_mut() {
                obj.insert((*part).to_string(), value);
            }
            return;
        }
        if !cursor.get(part).is_some_and(Value::is_object) {
            if let Some(obj) = cursor.as_object_mut() {
                obj.insert((*part).to_string(), Value::Object(serde_json::Map::new()));
            } else {
                return;
            }
        }
        let Some(next) = cursor.get_mut(part) else {
            return;
        };
        cursor = next;
    }
}

/// When a `popup.hotkey` change takes effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HotkeyApply {
    /// The daemon (Windows, X11) or the GNOME extension rebinds at once.
    #[default]
    Live,
    /// The Wayland `GlobalShortcuts` portal rebinds live, and the desktop
    /// asks the user to confirm the new shortcut.
    DesktopConfirms,
}

/// When a `popup.hotkey` change applies, from a `caps.get` reply:
/// [`HotkeyApply::DesktopConfirms`] only while the portal owns the chord (a
/// live Wayland portal hotkey without the GNOME extension).
#[must_use]
pub fn hotkey_apply(caps: &Value) -> HotkeyApply {
    // The portal holds the chord only when the Wayland hotkey is live: a
    // desktop without the portal (GNOME before 48) reports it degraded.
    let wayland = caps
        .pointer("/backends/wayland/hotkey/level")
        .and_then(Value::as_str)
        == Some("full");
    let extension = caps
        .get("extension_connected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if wayland && !extension {
        HotkeyApply::DesktopConfirms
    } else {
        HotkeyApply::Live
    }
}

#[cfg(test)]
mod hotkey_note_tests {

    #[test]
    fn ignore_patterns_edit_one_per_line_and_keep_commas() {
        use super::{parse_edit, validate, value_text, Kind};
        let text = "^\\d{1,3}$\r\n\n  \nghp_[A-Za-z0-9]{36}\n";
        let value = parse_edit(Kind::PatternList, text).unwrap();
        assert_eq!(
            value,
            serde_json::json!(["^\\d{1,3}$", "ghp_[A-Za-z0-9]{36}"])
        );
        assert_eq!(
            value_text(Kind::PatternList, &value),
            "^\\d{1,3}$\nghp_[A-Za-z0-9]{36}"
        );
        assert!(validate("privacy.ignore_patterns", &value).is_ok());
        let bad = serde_json::json!(["ok", "(unclosed"]);
        assert_eq!(
            validate("privacy.ignore_patterns", &bad).unwrap_err(),
            "config.invalid_pattern"
        );
    }
    #[test]
    fn hotkey_restart_note_only_for_the_wayland_portal() {
        use super::{hotkey_apply, HotkeyApply};
        use serde_json::json;
        let needs = |caps: &serde_json::Value| hotkey_apply(caps) == HotkeyApply::DesktopConfirms;
        let live = json!({"hotkey": {"level": "full"}});
        let portal =
            json!({"backends": {"wayland": live, "x11": {}}, "extension_connected": false});
        let gnome = json!({"backends": {"wayland": live, "x11": {}}, "extension_connected": true});
        let no_portal = json!({"backends": {"wayland": {"hotkey": {"level": "degraded"}}}, "extension_connected": false});
        let x11 = json!({"backends": {"x11": {}}, "extension_connected": false});
        let windows = json!({"backends": {"windows": {}}, "extension_connected": false});
        assert!(needs(&portal));
        assert!(!needs(&gnome));
        assert!(
            !needs(&no_portal),
            "GNOME 46 has no portal: nothing confirms"
        );
        assert!(!needs(&x11));
        assert!(!needs(&windows));
        assert!(!needs(&json!({})), "unknown caps: no note");
    }
}

#[cfg(test)]
mod settings_file_tests {
    use super::config_load_notice;
    use serde_json::json;

    fn snapshot(using: &str) -> serde_json::Value {
        json!({
            "file_fallback": using,
            "config_path": "/p/config.toml",
            "load_problems": [{"key": "config.toml", "reason": "invalid TOML"}],
            "broken_backup": null,
            "save_blocked": null,
        })
    }

    #[test]
    fn notice_says_the_last_readable_settings_are_in_use() {
        assert_eq!(
            config_load_notice(&snapshot("last_good")).unwrap(),
            "Clipmonger cannot read /p/config.toml. It uses your last readable settings until \
             the file is fixed. A copy of the original file will be saved before it is changed."
        );
    }

    #[test]
    fn notice_says_nothing_is_stored_and_what_a_change_does() {
        assert_eq!(
            config_load_notice(&snapshot("nothing")).unwrap(),
            "Clipmonger cannot read /p/config.toml. No copies are stored until the file is \
             fixed. A copy of the original file will be saved before it is changed. Changing a \
             setting here replaces the file and starts storing copies again."
        );
        let mut blocked = snapshot("nothing");
        blocked["save_blocked"] = json!("unreadable");
        assert_eq!(
            config_load_notice(&blocked).unwrap(),
            "Clipmonger cannot read /p/config.toml. No copies are stored until the file is \
             fixed. Changes are not saved until the file can be read; check its permissions."
        );
    }
}

#[cfg(test)]
mod enum_default_tests {
    #[test]
    fn placement_over_the_window_is_a_choice() {
        let choices = super::enum_choices("popup.placement");
        assert_eq!(choices, ["cursor", "center", "program", "last"]);
    }

    #[test]
    fn an_unset_logging_level_reads_as_the_normal_one() {
        assert_eq!(super::enum_default("logging.level"), Some("info"));
    }
}

#[cfg(test)]
mod ticked_tests {
    #[test]
    fn native_notices_are_ticked_until_turned_off() {
        assert!(super::ticked("ui.native_notices", ""));
        assert!(!super::ticked("ui.native_notices", "false"));
        assert!(!super::ticked("tray.enabled", ""));
        assert!(super::ticked("tray.enabled", "true"));
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod dwell_floor_tests {
    use super::*;

    #[test]
    fn delivery_dwell_settings_range_starts_at_the_runtime_floor() {
        assert_eq!(int_bounds("popup.delivery_dwell_ms").0, 100);
        assert!(validate_inner("popup.delivery_dwell_ms", &Value::from(99)).is_err());
        assert!(validate_inner("popup.delivery_dwell_ms", &Value::from(100)).is_ok());
    }
}

#[cfg(test)]
mod dwell_field_tests {
    use super::*;

    #[test]
    fn delivery_dwell_field_shows_the_runtime_floor_without_staging_it() {
        let floor = clipmonger_core::config::MIN_DELIVERY_DWELL_MS;
        for stored in [0_u64, 45, 99, 100, 245] {
            let mut doc = ConfigDoc::from_snapshot(
                &serde_json::json!({"popup":{"delivery_dwell_ms":stored},"history":{"max_items":10}}),
            );
            let saved = doc.get("popup.delivery_dwell_ms").unwrap();
            let text = value_text(Kind::Int, saved);
            let (shown, range) = integer_field("popup.delivery_dwell_ms", &text);
            assert_eq!(
                u64::try_from(shown).unwrap(),
                clipmonger_core::config::effective_delivery_dwell_ms(stored)
            );
            assert_eq!(u64::try_from(*range.start()).unwrap(), floor);
            assert!(range.contains(&shown));
            assert_eq!(*saved, Value::from(stored));
            assert_eq!(doc.apply_plan(), []);
            doc.stage("history.max_items", Value::from(20)).unwrap();
            assert_eq!(
                doc.apply_plan(),
                vec![("history.max_items".into(), Value::from(20))]
            );
        }
    }
}
