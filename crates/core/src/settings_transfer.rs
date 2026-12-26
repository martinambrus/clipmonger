//! Settings export, import and reset: which settings travel, what an imported
//! file asks for and which changes weaken privacy. No I/O: the caller reads
//! and writes the files and validates each value as `config.set` does.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{Config, PrivacyConfig};
use crate::CoreError;

/// The settings that are exported, imported and reset, one value each.
pub const SETTINGS: &[&str] = &[
    "monitor.formats",
    "monitor.format_limits",
    "monitor.max_bytes",
    "monitor.min_len",
    "monitor.drop_blank",
    "monitor.scroll_lock_toggle",
    "monitor.ignores",
    "monitor.office_picture_split",
    "monitor.poll_ms",
    "monitor.capture_primary",
    "monitor.primary_debounce_ms",
    "history.max_items",
    "history.max_images",
    "history.max_store_bytes",
    "history.max_age_days",
    "history.dedupe_window",
    "popup.search_mode",
    "popup.search_fuzzy_fallback",
    "popup.hotkey",
    "popup.placement",
    "popup.preview_width",
    "popup.preview_lines",
    "popup.dismiss_on_focus_loss",
    "popup.keys",
    "popup.paste_chords",
    "popup.unicode_limit",
    "popup.delivery_dwell_ms",
    "popup.delivery",
    "popup.restore_clipboard",
    "popup.put_back_after_delete",
    "popup.paste_and_select",
    "popup.paste_separator",
    "popup.hide_from_capture",
    "popup.plain_paste_hotkey",
    "popup.ignore_next_hotkey",
    "popup.queue_hotkey",
    "popup.layout",
    "popup.clips_per_set",
    "popup.middle_click",
    "popup.double_click",
    "popup.auto_switch",
    "popup.edge_trigger",
    "popup.edge_delay_ms",
    "popup.right_hold",
    "popup.right_hold_delay_ms",
    "privacy.strict",
    "privacy.denylist",
    "privacy.ignore_patterns",
    "privacy.rules",
    "privacy.only_listed_programs",
    "privacy.skip_unlisted_types",
    "privacy.block_programs",
    "updates.check",
    "bar.enabled",
    "bar.items",
    "bar.edge",
    "bar.opacity",
    "ui.theme",
    "ui.locale",
    "ui.fallback_locale",
    "ui.native_notices",
    "tray.enabled",
    "logging.level",
    "permanents.groups",
];

/// Keys that belong to this computer (a `section.` entry is a whole section).
pub const MACHINE_ONLY: &[&str] = &[
    "config_version",
    "autostart.",
    "windows.",
    "plugins.",
    "updates.notice_shown",
    "bar.monitor",
];

/// Lists of what must not be stored, which a reset keeps unless asked.
pub const PRIVACY_LISTS: &[&str] = &[
    "monitor.ignores",
    "privacy.denylist",
    "privacy.ignore_patterns",
    "privacy.rules",
    "privacy.only_listed_programs",
    "privacy.block_programs",
];

/// Settings whose lowering deletes clips at the next retention run.
pub const HISTORY_LIMITS: &[&str] = &[
    "history.max_items",
    "history.max_images",
    "history.max_store_bytes",
    "history.max_age_days",
];

/// Most ignored keys named one by one, and the longest key shown.
const MAX_NOTES: usize = 100;
const MAX_NOTE_KEY: usize = 100;

const UNKNOWN: &str = "unknown setting";
const THIS_COMPUTER: &str = "belongs to one computer";

/// A key that was left out, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub key: String,
    pub reason: String,
}

impl Note {
    /// The key comes from a file anyone may have written.
    #[must_use]
    pub fn new(key: &str, reason: &str) -> Self {
        Self {
            key: clean(key, MAX_NOTE_KEY),
            reason: clean(reason, 2 * MAX_NOTE_KEY),
        }
    }
}

/// Text that is safe to show on one line.
fn clean(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect()
}

/// One setting whose value would change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub key: &'static str,
    /// `null` for a setting the file does not have.
    pub old: Value,
    pub new: Value,
    /// More can be stored or kept, or more can see it.
    pub weakens: bool,
}

/// What a settings file asks for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parsed {
    /// Known settings and their values, not yet validated.
    pub entries: Vec<(&'static str, Value)>,
    pub ignored: Vec<Note>,
    pub refused: Vec<Note>,
}

fn config_error(message: impl Into<String>) -> CoreError {
    CoreError::Config {
        message: message.into(),
    }
}

/// The exported settings as TOML: the file's values, never the environment's.
///
/// # Errors
///
/// Returns [`CoreError::Config`] if a value cannot be written as TOML.
pub fn export_toml(config: &Config) -> Result<String, CoreError> {
    let mut all = toml::Table::try_from(config.without_env())
        .map_err(|error| config_error(error.to_string()))?;
    // Written when empty too, so that an import can clear the rules.
    if let Some(toml::Value::Table(privacy)) = all.get_mut("privacy") {
        privacy
            .entry("rules")
            .or_insert_with(|| toml::Value::Array(Vec::new()));
    }
    let mut out = toml::Table::new();
    for key in SETTINGS {
        let Some((section, field)) = key.split_once('.') else {
            continue;
        };
        let Some(value) = all.get(section).and_then(|table| table.get(field)) else {
            continue;
        };
        if let toml::Value::Table(table) = out
            .entry(section)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        {
            table.insert(field.to_string(), value.clone());
        }
    }
    toml::to_string(&out).map_err(|error| config_error(error.to_string()))
}

/// JSON form of a TOML value; `None` for dates and non-finite numbers, which
/// no setting holds.
fn json_value(value: toml::Value) -> Option<Value> {
    Some(match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Integer(number) => Value::from(number),
        toml::Value::Float(number) => Value::Number(serde_json::Number::from_f64(number)?),
        toml::Value::Boolean(flag) => Value::Bool(flag),
        toml::Value::Datetime(_) => return None,
        toml::Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(json_value)
                .collect::<Option<Vec<_>>>()?,
        ),
        toml::Value::Table(table) => Value::Object(
            table
                .into_iter()
                .map(|(key, value)| Some((key, json_value(value)?)))
                .collect::<Option<_>>()?,
        ),
    })
}

/// Sort the keys of a settings file into settings, ignored and refused ones.
///
/// # Errors
///
/// Returns [`CoreError::Config`] for text that is not TOML. The message holds
/// nothing of the text.
pub fn parse(text: &str) -> Result<Parsed, CoreError> {
    let table: toml::Table =
        toml::from_str(text).map_err(|_| config_error("not a settings file"))?;
    let mut parsed = Parsed::default();
    let mut unlisted = 0_usize;
    let mut ignore = |parsed: &mut Parsed, key: &str, reason: &str| {
        if parsed.ignored.len() < MAX_NOTES {
            parsed.ignored.push(Note::new(key, reason));
        } else {
            unlisted += 1;
        }
    };
    for (section, value) in table {
        let prefix = format!("{section}.");
        let machine =
            MACHINE_ONLY.contains(&section.as_str()) || MACHINE_ONLY.contains(&prefix.as_str());
        if machine {
            ignore(&mut parsed, &section, THIS_COMPUTER);
            continue;
        }
        // A dot in a name from the file must not pass for a section.
        let known =
            !section.contains('.') && SETTINGS.iter().any(|key| key.starts_with(prefix.as_str()));
        if !known {
            ignore(&mut parsed, &section, UNKNOWN);
            continue;
        }
        let toml::Value::Table(fields) = value else {
            parsed
                .refused
                .push(Note::new(&section, "expected a section"));
            continue;
        };
        for (field, value) in fields {
            let key = format!("{prefix}{field}");
            if let Some(key) = SETTINGS.iter().find(|known| **known == key) {
                match json_value(value) {
                    Some(value) => parsed.entries.push((key, value)),
                    None => parsed.refused.push(Note::new(key, "invalid value")),
                }
            } else if MACHINE_ONLY.contains(&key.as_str()) {
                ignore(&mut parsed, &key, THIS_COMPUTER);
            } else {
                ignore(&mut parsed, &key, UNKNOWN);
            }
        }
    }
    if unlisted > 0 {
        parsed
            .ignored
            .push(Note::new("...", &format!("{unlisted} more")));
    }
    Ok(parsed)
}

/// Fingerprint of an imported file, so that only the checked one is applied.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Fingerprint of what a check listed, so that a yes covers only that: the
/// changes from the values they replace, and how many clips they remove.
#[must_use]
pub fn plan_digest(changes: &[Change], removes_clips: u64) -> String {
    let listed = serde_json::to_vec(&(changes, removes_clips)).unwrap_or_default();
    digest(&listed)
}

fn json(config: &Config) -> Value {
    serde_json::to_value(config).unwrap_or(Value::Null)
}

fn lookup(config: &Value, key: &str) -> Value {
    let value = key
        .split('.')
        .try_fold(config, |value, part| value.get(part));
    match value {
        Some(value) => value.clone(),
        // Not written while empty.
        None if key == "privacy.rules" => Value::Array(Vec::new()),
        None => Value::Null,
    }
}

/// The value of one setting; `null` when there is none.
#[must_use]
pub fn value_of(config: &Config, key: &str) -> Value {
    lookup(&json(config), key)
}

/// The settings among `keys` whose value differs. Both configurations are
/// file settings ([`Config::without_env`]).
#[must_use]
pub fn diff(old: &Config, new: &Config, keys: &[&'static str]) -> Vec<Change> {
    let (before, after) = (json(old), json(new));
    keys.iter()
        .filter_map(|&key| {
            let (from, to) = (lookup(&before, key), lookup(&after, key));
            (from != to).then(|| Change {
                key,
                weakens: weakens(key, &from, &to, &old.privacy, &new.privacy),
                old: from,
                new: to,
            })
        })
        .collect()
}

/// One entry a change adds to or removes from a list or a table.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    /// Its place, from 1, in a list whose order decides something.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<usize>,
    pub value: Value,
}

/// The settings whose first matching entry decides.
const ORDERED: &[&str] = &["privacy.rules", "popup.paste_chords"];
/// The settings that hold a list of names.
const NAMES: &[&str] = &[
    "monitor.formats",
    "monitor.ignores",
    "monitor.office_picture_split",
    "privacy.denylist",
    "privacy.ignore_patterns",
    "permanents.groups",
];
/// The settings that hold a value per name.
const TABLES: &[&str] = &["popup.keys", "monitor.format_limits"];
/// Above this many pairs of differing entries an ordered list is told as
/// replaced, which is as true and takes no quadratic memory.
const MOST_COMPARED: usize = 4_000_000;

/// The entries `change` adds and removes, for a setting that holds many
/// values; `None` for one that holds one, or a value of another shape.
#[must_use]
pub fn list_diff(change: &Change) -> Option<(Vec<Entry>, Vec<Entry>)> {
    let ordered = ORDERED.contains(&change.key);
    let table = TABLES.contains(&change.key);
    if !(ordered || table || NAMES.contains(&change.key)) {
        return None;
    }
    let entries = |value: &Value| -> Option<Vec<Value>> {
        match value {
            Value::Null => Some(Vec::new()),
            Value::Array(items) if !table => Some(items.clone()),
            Value::Object(fields) if table => Some(
                fields
                    .iter()
                    .map(|(name, value)| {
                        let value = match value {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        Value::from(format!("{name} = {value}"))
                    })
                    .collect(),
            ),
            _ => None,
        }
    };
    let (old, new) = (entries(&change.old)?, entries(&change.new)?);
    Some(if ordered {
        moved(&old, &new)
    } else {
        (missing(&new, &old), missing(&old, &new))
    })
}

/// The entries of `list` that `other` does not hold as often.
fn missing(list: &[Value], other: &[Value]) -> Vec<Entry> {
    let mut left: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for value in other {
        *left.entry(value.to_string()).or_default() += 1;
    }
    list.iter()
        .filter(|value| match left.get_mut(&value.to_string()) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .map(|value| Entry {
            at: None,
            value: value.clone(),
        })
        .collect()
}

/// The entries to add and remove to turn `old` into `new` without moving any
/// other: a moved one is in both, with its two places.
fn moved(old: &[Value], new: &[Value]) -> (Vec<Entry>, Vec<Entry>) {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a = &old[start..old.len() - end];
    let b = &new[start..new.len() - end];
    let mut kept = (vec![false; a.len()], vec![false; b.len()]);
    if a.len().saturating_mul(b.len()) <= MOST_COMPARED {
        // The longest common subsequence, from the ends.
        let width = b.len() + 1;
        let mut common = vec![0_usize; (a.len() + 1) * width];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                common[i * width + j] = if a[i] == b[j] {
                    common[(i + 1) * width + j + 1] + 1
                } else {
                    common[(i + 1) * width + j].max(common[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                (kept.0[i], kept.1[j]) = (true, true);
                (i, j) = (i + 1, j + 1);
            } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    let entries = |list: &[Value], kept: &[bool]| -> Vec<Entry> {
        list.iter()
            .zip(kept)
            .enumerate()
            .filter(|(_, (_, kept))| !**kept)
            .map(|(index, (value, _))| Entry {
                at: Some(start + index + 1),
                value: value.clone(),
            })
            .collect()
    };
    (entries(b, &kept.1), entries(a, &kept.0))
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Whether `to` holds something `from` does not.
fn adds(from: &Value, to: &Value) -> bool {
    items(to).iter().any(|item| !items(from).contains(item))
}

/// A limit of 0 is no limit.
fn cap(value: &Value) -> u64 {
    match value.as_u64() {
        Some(0) | None => u64::MAX,
        Some(limit) => limit,
    }
}

fn weakens(key: &str, from: &Value, to: &Value, old: &PrivacyConfig, new: &PrivacyConfig) -> bool {
    match key {
        "privacy.strict"
        | "privacy.only_listed_programs"
        | "privacy.skip_unlisted_types"
        | "privacy.block_programs"
        | "popup.hide_from_capture" => from == &Value::Bool(true),
        "monitor.capture_primary" => to == &Value::Bool(true),
        "privacy.denylist" | "privacy.ignore_patterns" | "monitor.ignores" => adds(to, from),
        "privacy.rules" => rules_weaken(old, new),
        "history.max_items"
        | "history.max_images"
        | "history.max_store_bytes"
        | "history.max_age_days" => cap(to) > cap(from),
        "monitor.max_bytes" => to.as_u64() > from.as_u64(),
        "monitor.format_limits" => from.as_object().is_some_and(|limits| {
            limits.iter().any(|(class, limit)| {
                limit.as_u64() > Some(0) && cap(to.get(class).unwrap_or(&Value::Null)) > cap(limit)
            })
        }),
        "monitor.formats" => adds(from, to),
        _ => false,
    }
}

/// Only rules added at the end can be known to restrict: the first matching
/// rule decides, so an earlier one still applies to every program it did.
/// With only listed programs stored, a new rule that names one lists it, and
/// it is then stored unless that rule is the one that decides and refuses.
fn rules_weaken(old: &PrivacyConfig, new: &PrivacyConfig) -> bool {
    if !new.rules.starts_with(&old.rules) {
        return true;
    }
    if !(old.only_listed_programs && new.only_listed_programs) {
        return false;
    }
    let for_all = old
        .program_rules()
        .iter()
        .any(|rule| rule.app.trim() == "*");
    let added = PrivacyConfig {
        rules: new.rules[old.rules.len()..].to_vec(),
        ..PrivacyConfig::default()
    };
    added
        .program_rules()
        .iter()
        .any(|rule| rule.app.trim() != "*" && (rule.store || for_all))
}

/// What a reset is to do, before the caller looks at the environment and at
/// the history.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResetPlan {
    /// Settings and their defaults; `None` leaves the file without the key.
    pub targets: Vec<(&'static str, Option<Value>)>,
    /// Privacy lists that were asked for and are kept.
    pub privacy_kept: Vec<&'static str>,
    pub ignored: Vec<Note>,
}

/// The `config.toml` a new profile starts with: only what differs from the
/// defaults, so that a later change of a default still reaches it.
pub const NEW_PROFILE_CONFIG: &str = "[ui.theme]\nmode = \"system\"\nfont_scale = 1.0\n";

/// The `ui.theme` a new profile starts with and a reset puts back. A profile
/// without the key stays dark, so it is not among `Config::default`.
#[must_use]
pub fn new_profile_theme() -> Value {
    serde_json::json!({ "mode": "system", "font_scale": 1.0 })
}

/// Plan the reset of `keys`, or of every setting for `None`.
#[must_use]
pub fn reset_plan(keys: Option<&[String]>, privacy_lists: bool) -> ResetPlan {
    let mut plan = ResetPlan::default();
    let mut chosen: Vec<&'static str> = Vec::new();
    match keys {
        None => chosen.extend_from_slice(SETTINGS),
        Some(keys) => {
            for key in keys {
                // The Settings window calls the popup key map `popup.keys.*`.
                let name = key.strip_suffix(".*").unwrap_or(key);
                match SETTINGS.iter().find(|known| **known == name) {
                    Some(known) if !chosen.contains(known) => chosen.push(known),
                    Some(_) => {}
                    None => plan.ignored.push(Note::new(key, "not reset")),
                }
            }
        }
    }
    let defaults = json(&Config::default());
    for key in chosen {
        if !privacy_lists && PRIVACY_LISTS.contains(&key) {
            plan.privacy_kept.push(key);
            continue;
        }
        let default = if key == "ui.theme" {
            new_profile_theme()
        } else {
            lookup(&defaults, key)
        };
        plan.targets
            .push((key, (!default.is_null()).then_some(default)));
    }
    plan
}

/// Take a setting without a default out of the file.
pub fn remove(config: &mut Config, key: &str) {
    let Some((section, field)) = key.split_once('.') else {
        return;
    };
    if let Some(toml::Value::Table(table)) = config.extra.get_mut(section) {
        table.remove(field);
        if table.is_empty() {
            config.extra.remove(section);
        }
    }
}

#[cfg(test)]
#[path = "settings_transfer_tests.rs"]
mod tests;
