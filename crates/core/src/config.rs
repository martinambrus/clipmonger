//! v1 config: TOML serde structs, env overrides, portable path resolution.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::CoreError;

/// Config file version. Newer files load with a warning flag, never a refusal.
pub const CONFIG_VERSION: u32 = 1;

/// The six canonical MIME ids (seg-03 S2), the default `monitor.formats`.
pub const CANONICAL_FORMATS: [&str; 6] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "text/html",
    "text/rtf",
    "image/png",
    "text/uri-list",
];

/// Map the canonical formats to per-format size classes: both plain-text
/// ids -> text, text/html -> html, text/rtf -> rtf, every image/* -> image
/// (`monitor.formats` can add picture formats), text/uri-list -> files. MIME parameters retain the base format's class;
/// the RTF and X11 text aliases use the same policy. Unknown formats have
/// no class limit.
#[must_use]
pub fn format_class(mime: &str) -> Option<&'static str> {
    match mime.split(';').next()?.trim() {
        "text/plain" | "UTF8_STRING" | "STRING" | "TEXT" => Some("text"),
        "text/html" => Some("html"),
        "text/rtf" | "application/rtf" => Some("rtf"),
        base if base.starts_with("image/") => Some("image"),
        "text/uri-list" => Some("files"),
        _ => None,
    }
}

/// Whether this format is a rich-text copy of the plain text.
#[must_use]
pub fn text_companion(mime: &str) -> bool {
    matches!(format_class(mime), Some("html" | "rtf"))
}

/// Parse a Settings or set-by-key edit: `html=1048576, image=0`.
/// Empty text clears all own limits; zero disables a class limit.
///
/// # Errors
/// Rejects unknown classes, duplicate classes and non-u64 byte counts.
pub fn parse_format_limits(text: &str) -> Result<BTreeMap<String, u64>, String> {
    let mut limits = BTreeMap::new();
    if text.trim().is_empty() {
        return Ok(limits);
    }
    for entry in text.split(',') {
        let (key, value) = entry.split_once('=').ok_or("expected class=bytes")?;
        let key = key.trim();
        if !["text", "html", "rtf", "image", "files"].contains(&key) {
            return Err(format!("unknown format class: {key}"));
        }
        let bytes = value
            .trim()
            .parse::<u64>()
            .map_err(|_| "expected non-negative byte count")?;
        if limits.insert(key.to_string(), bytes).is_some() {
            return Err(format!("duplicate format class: {key}"));
        }
    }
    Ok(limits)
}

/// Maximum number of configured capture formats.
pub const MAX_MONITOR_FORMATS: usize = 32;

fn deserialize_monitor_formats<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let formats = Vec::<String>::deserialize(deserializer)?;
    if formats.len() > MAX_MONITOR_FORMATS {
        return Err(serde::de::Error::custom(
            "monitor.formats accepts at most 32 formats",
        ));
    }
    Ok(formats)
}

fn default_formats() -> Vec<String> {
    CANONICAL_FORMATS.iter().map(ToString::to_string).collect()
}

fn default_max_bytes() -> u64 {
    16 * 1024 * 1024
}

fn default_poll_ms() -> u64 {
    500
}

fn default_primary_debounce_ms() -> u64 {
    500
}

fn default_max_items() -> u64 {
    750
}

fn default_max_store_bytes() -> u64 {
    512 * 1024 * 1024
}

fn default_dedupe_window() -> usize {
    100
}

fn default_hotkey() -> String {
    "ctrl+alt+h".to_string()
}

fn default_placement() -> String {
    "cursor".to_string()
}

fn default_preview_width() -> u32 {
    80
}

fn default_preview_lines() -> u32 {
    3
}

fn default_layout() -> String {
    "sets".to_string()
}

fn default_clips_per_set() -> u32 {
    15
}

fn default_middle_click() -> String {
    "none".to_string()
}

fn default_double_click() -> String {
    "paste".to_string()
}

fn default_true() -> bool {
    true
}

fn default_unicode_limit() -> u64 {
    65536
}

/// Minimum clipboard read time on desktops whose macro targets have no read
/// acknowledgement. macOS already waits 1,200 ms in its pasteboard backend.
pub const MIN_DELIVERY_DWELL_MS: u64 = if cfg!(any(windows, target_os = "linux")) {
    100
} else {
    0
};

/// Clipboard read time used at delivery, without rewriting the setting.
#[must_use]
pub fn effective_delivery_dwell_ms(configured: u64) -> u64 {
    #[cfg(any(windows, target_os = "linux"))]
    {
        configured.max(MIN_DELIVERY_DWELL_MS)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        configured
    }
}

fn default_delivery_dwell_ms() -> u64 {
    1000
}

fn default_paste_chords() -> Vec<PasteChord> {
    vec![PasteChord {
        app: "*".to_string(),
        chord: "ctrl+v".to_string(),
    }]
}

/// How a paste is delivered to its target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteDelivery {
    /// Write payloads to the clipboard, send Ctrl+V, optionally guarded-restore.
    #[default]
    ClipboardRestore,
    /// Type the text as synthetic Unicode keystrokes.
    UnicodeInject,
}

/// What goes between the clips that are pasted together. An enum because a
/// text setting is trimmed and could not hold a new line, space or tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteSeparator {
    #[default]
    Newline,
    BlankLine,
    Space,
    Tab,
    Comma,
    Nothing,
}

/// Delivery requested by a per-program paste rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PasteMethod {
    /// Standard paste (Command+V on macOS).
    #[default]
    #[serde(rename = "ctrl+v")]
    CtrlV,
    /// Insert from the clipboard with Shift+Insert.
    #[serde(rename = "shift+insert")]
    ShiftInsert,
    /// Terminal paste chord.
    #[serde(rename = "ctrl+shift+v")]
    CtrlShiftV,
    /// Synthetic Unicode text, subject to the configured budget.
    #[serde(rename = "type")]
    Type,
    /// Leave the content on the clipboard without input or focus changes.
    #[serde(rename = "none")]
    None,
}

impl PasteMethod {
    /// Stable config and IPC spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CtrlV => "ctrl+v",
            Self::ShiftInsert => "shift+insert",
            Self::CtrlShiftV => "ctrl+shift+v",
            Self::Type => "type",
            Self::None => "none",
        }
    }
}

impl std::str::FromStr for PasteMethod {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ctrl+v" => Ok(Self::CtrlV),
            "shift+insert" => Ok(Self::ShiftInsert),
            "ctrl+shift+v" => Ok(Self::CtrlShiftV),
            "type" => Ok(Self::Type),
            "none" => Ok(Self::None),
            _ => Err("expected ctrl+v, shift+insert, ctrl+shift+v, type or none"),
        }
    }
}

/// One paste chord binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PasteChord {
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub chord: String,
}

/// `[monitor]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorConfig {
    #[serde(
        default = "default_formats",
        deserialize_with = "deserialize_monitor_formats"
    )]
    pub formats: Vec<String>,
    /// Per-class byte caps; absent or zero means no own limit.
    /// See [`format_class`] for the canonical MIME mapping.
    #[serde(default)]
    pub format_limits: BTreeMap<String, u64>,
    #[serde(default = "default_max_bytes")]
    pub max_bytes: u64,
    #[serde(default)]
    pub min_len: u64,
    #[serde(default = "default_true")]
    pub drop_blank: bool,
    #[serde(default)]
    pub scroll_lock_toggle: bool,
    /// App classes to ignore. Default empty; per-OS classes land with backends.
    #[serde(default)]
    pub ignores: Vec<String>,
    /// Programs whose Office copies also keep a separate picture entry.
    #[serde(default)]
    pub office_picture_split: Vec<String>,
    #[serde(default = "default_poll_ms")]
    pub poll_ms: u64,
    #[serde(default)]
    pub capture_primary: bool,
    #[serde(default = "default_primary_debounce_ms")]
    pub primary_debounce_ms: u64,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            formats: default_formats(),
            format_limits: BTreeMap::new(),
            max_bytes: default_max_bytes(),
            min_len: 0,
            drop_blank: true,
            scroll_lock_toggle: false,
            ignores: Vec::new(),
            office_picture_split: Vec::new(),
            poll_ms: default_poll_ms(),
            capture_primary: false,
            primary_debounce_ms: default_primary_debounce_ms(),
            extra: BTreeMap::new(),
        }
    }
}

impl MonitorConfig {
    /// Whether a payload exceeds its own class cap, independently of `max_bytes`.
    #[must_use]
    pub fn exceeds_format_limit(&self, mime: &str, bytes: u64) -> bool {
        format_class(mime)
            .and_then(|class| self.format_limits.get(class))
            .is_some_and(|limit| *limit > 0 && bytes > *limit)
    }

    /// Drop formats over their class caps; false means no format remains.
    pub fn filter_format_limits(&self, payloads: &mut Vec<(String, Vec<u8>)>) -> bool {
        let text_dropped = payloads.iter().any(|(mime, bytes)| {
            format_class(mime) == Some("text")
                && self.exceeds_format_limit(mime, bytes.len() as u64)
        });
        payloads.retain(|(mime, bytes)| {
            !(self.exceeds_format_limit(mime, bytes.len() as u64)
                || (text_dropped && text_companion(mime)))
        });
        !payloads.is_empty()
    }
}

/// `[history]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryConfig {
    #[serde(default = "default_max_items")]
    pub max_items: u64,
    /// Picture-only clip cap; zero keeps pictures in the ordinary item cap.
    #[serde(default)]
    pub max_images: u64,
    #[serde(default = "default_max_store_bytes")]
    pub max_store_bytes: u64,
    /// 0 = off.
    #[serde(default)]
    pub max_age_days: u64,
    #[serde(default = "default_dedupe_window")]
    pub dedupe_window: usize,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            max_items: default_max_items(),
            max_images: 0,
            max_store_bytes: default_max_store_bytes(),
            max_age_days: 0,
            dedupe_window: default_dedupe_window(),
            extra: BTreeMap::new(),
        }
    }
}

fn default_edge_trigger() -> String {
    "off".to_string()
}

fn default_edge_delay_ms() -> u32 {
    500
}

fn default_right_hold_delay_ms() -> u32 {
    400
}

/// `[popup]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// Each boolean is an independent user preference.
#[allow(clippy::struct_excessive_bools)]
pub struct PopupConfig {
    /// Query interpretation for history, file names and permanents.
    #[serde(default)]
    pub search_mode: crate::search_matcher::SearchMode,
    /// Retry an empty substring/words result using fuzzy search.
    #[serde(default = "default_true")]
    pub search_fuzzy_fallback: bool,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_placement")]
    pub placement: String,
    #[serde(default = "default_preview_width")]
    pub preview_width: u32,
    #[serde(default = "default_preview_lines")]
    pub preview_lines: u32,
    #[serde(default = "default_true")]
    pub dismiss_on_focus_loss: bool,
    /// Chord map (seg-09 S8 keymap).
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    #[serde(default = "default_paste_chords")]
    pub paste_chords: Vec<PasteChord>,
    #[serde(default = "default_unicode_limit")]
    pub unicode_limit: u64,
    #[serde(default = "default_delivery_dwell_ms")]
    pub delivery_dwell_ms: u64,
    #[serde(default)]
    pub delivery: PasteDelivery,
    #[serde(default)]
    pub restore_clipboard: bool,
    /// After deleting the newest clip while it is on the clipboard, put the
    /// next one there instead of leaving it empty.
    #[serde(default)]
    pub put_back_after_delete: bool,
    /// After a paste of plain text that was sent as keys, select it again
    /// with Shift+Left.
    #[serde(default)]
    pub paste_and_select: bool,
    /// Separator of the clips pasted together (default a new line).
    #[serde(default)]
    pub paste_separator: PasteSeparator,
    /// Keep the popup out of screenshots, recordings and screen sharing
    /// (Windows, macOS). Off by default: the popup must stay visible over
    /// remote desktop and in product recordings; never applied inside a
    /// Windows remote session.
    #[serde(default)]
    pub hide_from_capture: bool,
    /// Global chord that pastes the newest clip as plain text, without the
    /// popup; empty (the default) binds nothing.
    #[serde(default)]
    pub plain_paste_hotkey: String,
    /// Global chord that arms "ignore next copy"; empty (the default) binds
    /// nothing.
    #[serde(default)]
    pub ignore_next_hotkey: String,
    /// Global chord that pastes the next clip of the paste queue; empty (the
    /// default) binds nothing.
    #[serde(default)]
    pub queue_hotkey: String,
    /// Popup layout: `sets` (pinned clips, history in clip sets, then the
    /// permanent groups, as in `ArsClip`) or `tabs` (permanent groups as
    /// tabs, history in pages).
    #[serde(default = "default_layout")]
    pub layout: String,
    /// Clips in one history set of the `sets` layout (5 to 45).
    #[serde(default = "default_clips_per_set")]
    pub clips_per_set: u32,
    /// Action of a middle click on a popup clip: `none` (the default),
    /// `paste`, `paste_plain`, `pin`, `edit` or `remove`.
    #[serde(default = "default_middle_click")]
    pub middle_click: String,
    /// Action of a double click on a popup clip, the same choices; with
    /// `paste` (the default) a single click pastes at once.
    #[serde(default = "default_double_click")]
    pub double_click: String,
    /// Open the popup on the permanent group last used with the program in
    /// front.
    #[serde(default)]
    pub auto_switch: bool,
    /// The screen edge or corner the pointer rests at to open the popup:
    /// `off` (the default), `top`, `bottom`, `left`, `right`, `top_left`,
    /// `top_right`, `bottom_left` or `bottom_right`; anything else is off.
    #[serde(default = "default_edge_trigger")]
    pub edge_trigger: String,
    /// How long it must rest there, in milliseconds (100 to 5000, clamped
    /// where it is used).
    #[serde(default = "default_edge_delay_ms")]
    pub edge_delay_ms: u32,
    /// Holding the right mouse button opens the popup at that spot
    /// (Windows only; off by default).
    #[serde(default)]
    pub right_hold: bool,
    /// How long the button must be held, in milliseconds (200 to 2000,
    /// clamped where it is used).
    #[serde(default = "default_right_hold_delay_ms")]
    pub right_hold_delay_ms: u32,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for PopupConfig {
    fn default() -> Self {
        Self {
            search_mode: crate::search_matcher::SearchMode::default(),
            search_fuzzy_fallback: true,
            hotkey: default_hotkey(),
            placement: default_placement(),
            preview_width: default_preview_width(),
            preview_lines: default_preview_lines(),
            dismiss_on_focus_loss: true,
            keys: BTreeMap::new(),
            paste_chords: default_paste_chords(),
            unicode_limit: default_unicode_limit(),
            delivery_dwell_ms: default_delivery_dwell_ms(),
            delivery: PasteDelivery::default(),
            restore_clipboard: false,
            put_back_after_delete: false,
            paste_and_select: false,
            paste_separator: PasteSeparator::default(),
            hide_from_capture: false,
            plain_paste_hotkey: String::new(),
            ignore_next_hotkey: String::new(),
            queue_hotkey: String::new(),
            layout: default_layout(),
            clips_per_set: default_clips_per_set(),
            middle_click: default_middle_click(),
            double_click: default_double_click(),
            auto_switch: false,
            edge_trigger: default_edge_trigger(),
            edge_delay_ms: default_edge_delay_ms(),
            right_hold: false,
            right_hold_delay_ms: default_right_hold_delay_ms(),
            extra: BTreeMap::new(),
        }
    }
}

/// `[privacy]` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Independent switches, one TOML key each.
pub struct PrivacyConfig {
    #[serde(default)]
    pub strict: bool,
    #[serde(default)]
    pub denylist: Vec<String>,
    /// Regular expressions for copies that are never stored
    /// ([`crate::ignore_patterns`]).
    #[serde(default)]
    pub ignore_patterns: Vec<String>,
    /// Rules per program, `[[privacy.rules]]`, kept as written so that a
    /// broken entry survives a save. Read them with [`Self::program_rules`].
    // Left out while empty: an empty `rules = []` in the file would make a
    // `[[privacy.rules]]` added by hand invalid TOML.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<toml::Value>,
    /// Store copies only from programs that have a rule of their own.
    #[serde(default)]
    pub only_listed_programs: bool,
    /// Leave a copy alone when GNOME never lists its formats. Off: the
    /// extension asks for the password mark and the formats by name.
    #[serde(default)]
    pub skip_unlisted_types: bool,
    /// Never let a macro start a program.
    #[serde(default)]
    pub block_programs: bool,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// One usable `[[privacy.rules]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramRule {
    /// A program name, or `*` for every program.
    pub app: String,
    /// `false` stores nothing this program copies.
    pub store: bool,
    /// Format classes ([`format_class`]) that are never stored.
    pub skip: Vec<&'static str>,
    /// Never-store patterns for this program only.
    pub ignore_patterns: Vec<String>,
}

impl PrivacyConfig {
    /// The usable rules, in list order.
    #[must_use]
    pub fn program_rules(&self) -> Vec<ProgramRule> {
        parse_program_rules(&self.rules).0
    }

    /// What is wrong with the entries that cannot be read in full.
    #[must_use]
    pub fn rule_problems(&self) -> Vec<ConfigLoadProblem> {
        parse_program_rules(&self.rules).1
    }
}

/// Format classes a rule may leave out; plain text is the copy itself.
pub const SKIPPABLE_CLASSES: [&str; 4] = ["html", "rtf", "image", "files"];

/// A list setting given as one value is a list of that value.
fn as_list(value: &toml::Value) -> &[toml::Value] {
    value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
}

/// Read what can be read of each entry. A broken part must never make more
/// get stored: a rule whose program is readable and whose `store` is not
/// stores nothing.
fn parse_program_rules(entries: &[toml::Value]) -> (Vec<ProgramRule>, Vec<ConfigLoadProblem>) {
    let mut rules = Vec::new();
    let mut problems = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let mut problem = |part: String, reason: &str| {
            problems.push(ConfigLoadProblem {
                key: format!("privacy.rules[{index}]{part}"),
                reason: reason.into(),
            });
        };
        let Some(app) = entry
            .get("app")
            .and_then(toml::Value::as_str)
            .filter(|app| !app.trim().is_empty())
        else {
            problem(".app".into(), "no program name; the rule is ignored");
            continue;
        };
        let store = entry.get("store").is_none_or(|value| {
            value.as_bool().unwrap_or_else(|| {
                problem(
                    ".store".into(),
                    "not true or false; nothing is stored for this program",
                );
                false
            })
        });
        let mut skip = Vec::new();
        for (n, class) in entry
            .get("skip")
            .map(as_list)
            .into_iter()
            .flatten()
            .enumerate()
        {
            match SKIPPABLE_CLASSES
                .iter()
                .find(|known| class.as_str() == Some(known))
            {
                Some(known) => skip.push(*known),
                None => problem(
                    if entry["skip"].is_array() {
                        format!(".skip[{n}]")
                    } else {
                        ".skip".into()
                    },
                    "expected html, rtf, image or files",
                ),
            }
        }
        let mut ignore_patterns = Vec::new();
        let listed = entry.get("ignore_patterns").map(as_list);
        for (n, pattern) in listed.into_iter().flatten().enumerate() {
            match pattern.as_str() {
                Some(_) if ignore_patterns.len() >= crate::ignore_patterns::MAX_PATTERNS => {
                    problem(format!(".ignore_patterns[{n}]"), "too many patterns");
                }
                Some(pattern) if crate::ignore_patterns::validate(pattern).is_ok() => {
                    ignore_patterns.push(pattern.to_string());
                }
                _ => problem(format!(".ignore_patterns[{n}]"), "invalid pattern"),
            }
        }
        if crate::ignore_patterns::validate_all(&ignore_patterns).is_err() {
            problem(
                ".ignore_patterns".into(),
                "combined pattern set exceeds limits",
            );
        }
        rules.push(ProgramRule {
            app: app.to_string(),
            store,
            skip,
            ignore_patterns,
        });
    }
    (rules, problems)
}

/// `[autostart]` section (autostart.enabled, General tab, v1, default false).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutostartConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[allow(clippy::derivable_impls)]
impl Default for AutostartConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            extra: BTreeMap::new(),
        }
    }
}

/// `[updates]` section (seg-12 §4): the update check, on by default, and
/// whether its first-run notice was acknowledged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdatesConfig {
    #[serde(default = "default_true")]
    pub check: bool,
    #[serde(default)]
    pub notice_shown: bool,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            check: true,
            notice_shown: false,
            extra: BTreeMap::new(),
        }
    }
}

/// `[plugins]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginsConfig {
    /// The switch for every plugin.
    #[serde(default = "plugins_enabled")]
    pub enabled: bool,
    /// The `[plugins.<id>]` tables, which belong to the plugins.
    #[serde(flatten)]
    pub tables: BTreeMap<String, toml::Value>,
}

fn plugins_enabled() -> bool {
    true
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            enabled: plugins_enabled(),
            tables: BTreeMap::new(),
        }
    }
}

/// `[windows]` section (Windows-only, ignored elsewhere).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowsConfig {
    /// Auto-elevate helper at logon via Scheduled Task (one-time UAC).
    /// When true the daemon installs `ClipmongerHelper` task and keeps
    /// the High IL hotkey/paste helper alive for admin windows.
    #[serde(default)]
    pub helper_auto_elevate: bool,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

#[allow(clippy::derivable_impls)]
impl Default for WindowsConfig {
    fn default() -> Self {
        Self {
            helper_auto_elevate: false,
            extra: BTreeMap::new(),
        }
    }
}

/// A rejected file setting, without its potentially private value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigLoadProblem {
    pub key: String,
    pub reason: String,
}

// Keep reading, tracking and removing each override together so a new override
// cannot accidentally become a file setting. Typed values also cover lists and
// maps without losing edits to other fields in the same section.
macro_rules! config_env_overrides {
    ($($section:ident.$field:ident: $ty:ty = $read:expr;)*) => {
        /// Values applied by the environment, used to distinguish later edits.
        #[derive(Debug, Clone, Default, PartialEq)]
        pub struct ConfigEnvOverrides {
            $($field: Option<$ty>,)*
        }

        impl ConfigEnvOverrides {
            fn apply(config: &mut Config) -> Self {
                let overrides = Self { $($field: $read,)* };
                $(if let Some(value) = &overrides.$field {
                    config.$section.$field.clone_from(value);
                })*
                overrides
            }

            fn restore_unchanged(&self, config: &mut Config, source: &Config) {
                $(if self.$field.as_ref() == Some(&config.$section.$field) {
                    config.$section.$field.clone_from(&source.$section.$field);
                })*
            }

            fn is_empty(&self) -> bool {
                true $(&& self.$field.is_none())*
            }

            fn keys(&self) -> Vec<&'static str> {
                let mut keys = Vec::new();
                $(if self.$field.is_some() {
                    keys.push(concat!(stringify!($section), ".", stringify!($field)));
                })*
                keys
            }
        }
    };
}

config_env_overrides! {
    monitor.format_limits: BTreeMap<String, u64> =
        env_str("CLIPMONGER_MONITOR_FORMAT_LIMITS").and_then(|v| parse_format_limits(&v).ok());
    monitor.max_bytes: u64 = env_str("CLIPMONGER_MONITOR_MAX_BYTES").and_then(|v| v.parse().ok());
    monitor.min_len: u64 = env_str("CLIPMONGER_MONITOR_MIN_LEN").and_then(|v| v.parse().ok());
    monitor.drop_blank: bool = env_str("CLIPMONGER_MONITOR_DROP_BLANK").and_then(|v| v.parse().ok());
    monitor.scroll_lock_toggle: bool =
        env_str("CLIPMONGER_MONITOR_SCROLL_LOCK_TOGGLE").and_then(|v| v.parse().ok());
    monitor.poll_ms: u64 = env_str("CLIPMONGER_MONITOR_POLL_MS").and_then(|v| v.parse().ok());
    monitor.primary_debounce_ms: u64 =
        env_str("CLIPMONGER_MONITOR_PRIMARY_DEBOUNCE_MS").and_then(|v| v.parse().ok());
    monitor.capture_primary: bool =
        env_str("CLIPMONGER_MONITOR_CAPTURE_PRIMARY").and_then(|v| v.parse().ok());
    monitor.formats: Vec<String> = env_monitor_formats();
    monitor.office_picture_split: Vec<String> = env_list("CLIPMONGER_MONITOR_OFFICE_PICTURE_SPLIT");
    monitor.ignores: Vec<String> = env_list("CLIPMONGER_MONITOR_IGNORES");
    history.max_images: u64 = env_str("CLIPMONGER_HISTORY_MAX_IMAGES").and_then(|v| v.parse().ok());
    history.max_items: u64 = env_str("CLIPMONGER_HISTORY_MAX_ITEMS").and_then(|v| v.parse().ok());
    history.max_store_bytes: u64 =
        env_str("CLIPMONGER_HISTORY_MAX_STORE_BYTES").and_then(|v| v.parse().ok());
    history.max_age_days: u64 = env_str("CLIPMONGER_HISTORY_MAX_AGE_DAYS").and_then(|v| v.parse().ok());
    history.dedupe_window: usize =
        env_str("CLIPMONGER_HISTORY_DEDUPE_WINDOW").and_then(|v| v.parse().ok());
    popup.hotkey: String = env_str("CLIPMONGER_POPUP_HOTKEY");
    popup.placement: String = env_str("CLIPMONGER_POPUP_PLACEMENT");
    popup.preview_width: u32 = env_str("CLIPMONGER_POPUP_PREVIEW_WIDTH").and_then(|v| v.parse().ok());
    popup.preview_lines: u32 = env_str("CLIPMONGER_POPUP_PREVIEW_LINES").and_then(|v| v.parse().ok());
    popup.dismiss_on_focus_loss: bool =
        env_str("CLIPMONGER_POPUP_DISMISS_ON_FOCUS_LOSS").and_then(|v| v.parse().ok());
    popup.unicode_limit: u64 = env_str("CLIPMONGER_POPUP_UNICODE_LIMIT").and_then(|v| v.parse().ok());
    popup.delivery_dwell_ms: u64 =
        env_str("CLIPMONGER_POPUP_DELIVERY_DWELL_MS").and_then(|v| v.parse().ok());
    privacy.strict: bool = env_str("CLIPMONGER_PRIVACY_STRICT").and_then(|v| v.parse().ok());
    privacy.denylist: Vec<String> = env_list("CLIPMONGER_PRIVACY_DENYLIST");
    autostart.enabled: bool = env_str("CLIPMONGER_AUTOSTART_ENABLED").and_then(|v| v.parse().ok());
}

/// What the daemon runs on while config.toml cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFallback {
    /// The copy of the last readable config.toml.
    LastGood,
    /// No such copy, so the privacy settings are unknown.
    Nothing,
}

impl FileFallback {
    /// The name used in IPC replies.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LastGood => "last_good",
            Self::Nothing => "nothing",
        }
    }
}

/// `[bar]` section: the clipboard bar, a strip with the last clips docked to
/// a screen edge. Off by default. Values out of range are clamped where they
/// are used, so a hand-edited file never loses the rest of the section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarConfig {
    #[serde(default)]
    pub enabled: bool,
    /// How many clips it shows (1 to 20).
    #[serde(default = "default_bar_items")]
    pub items: u32,
    /// `top`, `bottom`, `left` or `right`.
    #[serde(default = "default_bar_edge")]
    pub edge: String,
    /// The monitor's name; empty is the main screen.
    #[serde(default)]
    pub monitor: String,
    /// Percent (30 to 100).
    #[serde(default = "default_bar_opacity")]
    pub opacity: u32,
    /// Unknown keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

fn default_bar_items() -> u32 {
    5
}

fn default_bar_edge() -> String {
    "bottom".to_string()
}

fn default_bar_opacity() -> u32 {
    100
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            items: default_bar_items(),
            edge: default_bar_edge(),
            monitor: String::new(),
            opacity: default_bar_opacity(),
            extra: BTreeMap::new(),
        }
    }
}

/// Top-level config. Unknown root keys (e.g. future `[tray]`, `[ui]`
/// sections) survive in `extra`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    #[serde(default)]
    pub monitor: MonitorConfig,
    #[serde(default)]
    pub history: HistoryConfig,
    #[serde(default)]
    pub popup: PopupConfig,
    #[serde(default)]
    pub privacy: PrivacyConfig,
    #[serde(default)]
    pub autostart: AutostartConfig,
    #[serde(default)]
    pub windows: WindowsConfig,
    #[serde(default)]
    pub updates: UpdatesConfig,
    #[serde(default)]
    pub bar: BarConfig,
    #[serde(default)]
    pub plugins: PluginsConfig,
    /// Unknown root-level keys preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
    /// Set by `load` when the file is newer than this code. Skipped in TOML.
    #[serde(skip, default)]
    pub warned_newer_version: bool,
    /// Problems from the original file, retained for the daemon's status channel.
    #[serde(skip)]
    pub load_problems: Vec<ConfigLoadProblem>,
    /// Set while these settings stand in for an unreadable file.
    #[serde(skip)]
    pub file_fallback: Option<FileFallback>,
    /// File settings as loaded, before process-local environment overrides.
    /// Only the overridden keys are kept current here; other fields can be
    /// stale after in-place edits, so read the file view through
    /// `without_env()`, never from this field directly.
    #[serde(skip)]
    pub env_source: Option<Box<Self>>,
    /// Applied environment values, skipped when serializing settings.
    #[serde(skip)]
    pub env_overrides: ConfigEnvOverrides,
}

fn default_config_version() -> u32 {
    CONFIG_VERSION
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            monitor: MonitorConfig::default(),
            history: HistoryConfig::default(),
            popup: PopupConfig::default(),
            privacy: PrivacyConfig::default(),
            autostart: AutostartConfig::default(),
            windows: WindowsConfig::default(),
            updates: UpdatesConfig::default(),
            bar: BarConfig::default(),
            plugins: PluginsConfig::default(),
            extra: BTreeMap::new(),
            warned_newer_version: false,
            load_problems: Vec::new(),
            file_fallback: None,
            env_source: None,
            env_overrides: ConfigEnvOverrides::default(),
        }
    }
}

/// Resolved profile directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl Config {
    /// Load valid settings, defaulting only rejected keys. Unknown keys survive.
    /// Invalid TOML uses all defaults; a missing file is a clean default load.
    /// Environment overrides apply after file validation.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] if the configuration schema cannot be serialized.
    pub fn load(path: &Path) -> Result<Self, CoreError> {
        let mut problems = Vec::new();
        let mut cfg = match std::fs::read(path) {
            Ok(bytes) => Self::load_bytes(&bytes, &mut problems)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => {
                problems.push(ConfigLoadProblem {
                    key: "config.toml".into(),
                    reason: "unreadable".into(),
                });
                Self::default()
            }
        };
        cfg.warned_newer_version = cfg.config_version > CONFIG_VERSION;
        for problem in &problems {
            let event = if problem.reason == "unsupported paste method" {
                "paste.method_invalid"
            } else {
                "config.value_invalid"
            };
            let _ = crate::runtime_log::global_emit(
                crate::runtime_log::Role::Daemon,
                crate::runtime_log::Severity::Warn,
                event,
                &[("key", &problem.key)],
            );
        }
        cfg.load_problems = problems;
        cfg.apply_env();
        if cfg
            .monitor
            .format_limits
            .keys()
            .any(|key| !["text", "html", "rtf", "image", "files"].contains(&key.as_str()))
        {
            use crate::runtime_log::{global_emit, Role, Severity};
            if global_emit(
                Role::Daemon,
                Severity::Warn,
                "config.unknown_format_class",
                &[],
            )
            .is_err()
            {
                eprintln!("config: warning: unknown monitor.format_limits classes are preserved and ignored");
            }
        }
        Ok(cfg)
    }

    /// Whether `bytes` would load as a file, without loading or logging.
    #[must_use]
    pub fn is_toml_table(bytes: &[u8]) -> bool {
        std::str::from_utf8(bytes).is_ok_and(|text| text.parse::<toml::Table>().is_ok())
    }

    fn load_bytes(bytes: &[u8], problems: &mut Vec<ConfigLoadProblem>) -> Result<Self, CoreError> {
        let parsed = std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok());
        let Some(mut table) = parsed else {
            problems.push(ConfigLoadProblem {
                key: "config.toml".into(),
                reason: "invalid TOML".into(),
            });
            return Ok(Self::default());
        };
        let defaults = toml::Value::try_from(Self::default()).map_err(|e| CoreError::Config {
            message: e.to_string(),
        })?;
        sanitize_table(&mut table, defaults.as_table().unwrap(), &[], problems);
        sanitize_native_notices(&mut table, problems);
        toml::Value::Table(table)
            .try_into()
            .map_err(|e: toml::de::Error| CoreError::Config {
                message: e.to_string(),
            })
    }

    /// Serialize using the same format as the saved configuration.
    ///
    /// # Errors
    ///
    /// Returns `CoreError::Config` if TOML serialization fails.
    pub fn to_toml(&self) -> Result<String, CoreError> {
        toml::to_string(&self.without_env()).map_err(|e| CoreError::Config {
            message: e.to_string(),
        })
    }

    /// Atomically save TOML with user-only (0600) file permissions on Unix.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Config`] when serialization fails, or
    /// [`CoreError::Io`] when the file cannot be written.
    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let text = self.to_toml()?;
        crate::config_stage::ConfigStage::create(path, text.as_bytes())?.commit()?;
        Ok(())
    }

    /// Return the file settings without process-local environment overrides.
    #[must_use]
    pub fn without_env(&self) -> Self {
        let mut file = self.clone();
        if let Some(source) = file.env_source.take() {
            // A different current value is an intentional edit, even when the
            // field was originally controlled by the environment.
            self.env_overrides.restore_unchanged(&mut file, &source);
        }
        file.env_overrides = ConfigEnvOverrides::default();
        file
    }

    /// The dotted keys whose value the environment decides.
    #[must_use]
    pub fn env_overridden_keys(&self) -> Vec<&'static str> {
        self.env_overrides.keys()
    }

    /// Apply `CLIPMONGER_<SECTION>_<KEY>` overrides (scalars + comma lists).
    pub fn apply_env(&mut self) {
        let original = self.without_env();
        *self = original.clone();
        self.env_overrides = ConfigEnvOverrides::apply(self);
        if !self.env_overrides.is_empty() {
            self.env_source = Some(Box::new(original));
        }
    }

    /// Resolve config/data/cache dirs. Portable mode puts all three beside
    /// the binary (`exe_dir`); otherwise the OS dirs via `directories`.
    #[must_use]
    pub fn resolve_paths(portable: bool, exe_dir: &Path) -> AppPaths {
        if portable {
            return AppPaths {
                config_dir: exe_dir.to_path_buf(),
                data_dir: exe_dir.to_path_buf(),
                cache_dir: exe_dir.to_path_buf(),
            };
        }
        let base = directories::BaseDirs::new();
        let config_dir = base
            .as_ref()
            .and_then(|b| {
                b.config_dir()
                    .to_str()
                    .map(|_| b.config_dir().join("clipmonger"))
            })
            .unwrap_or_else(|| exe_dir.to_path_buf());
        let data_dir = base
            .as_ref()
            .and_then(|b| {
                b.data_dir()
                    .to_str()
                    .map(|_| b.data_dir().join("clipmonger"))
            })
            .unwrap_or_else(|| exe_dir.to_path_buf());
        let cache_dir = base
            .as_ref()
            .and_then(|b| {
                b.cache_dir()
                    .to_str()
                    .map(|_| b.cache_dir().join("clipmonger"))
            })
            .unwrap_or_else(|| exe_dir.to_path_buf());
        AppPaths {
            config_dir,
            data_dir,
            cache_dir,
        }
    }
}

// Validate isolated keys through the real serde schema so new typed fields
// inherit this policy without maintaining a second list of accepted types.
fn valid_setting(path: &[String], value: &toml::Value) -> bool {
    let mut root = value.clone();
    for key in path.iter().rev() {
        root = toml::Value::Table(toml::Table::from_iter([(key.clone(), root)]));
    }
    root.try_into::<Config>().is_ok()
}

fn sanitize_table(
    table: &mut toml::Table,
    defaults: &toml::Table,
    path: &[String],
    problems: &mut Vec<ConfigLoadProblem>,
) {
    table.retain(|key, value| {
        // Not in the defaults, because an empty list is not written.
        if path == ["privacy"] && key == "rules" {
            // Every entry is kept, broken ones too: they are reported here
            // and judged when read.
            if !value.is_array() {
                *value = toml::Value::Array(vec![value.clone()]);
            }
            if let Some(entries) = value.as_array() {
                problems.extend(parse_program_rules(entries).1);
            }
            return true;
        }
        let Some(default) = defaults.get(key) else {
            return true;
        };
        let mut path = path.to_vec();
        path.push(key.to_string());
        if path == ["monitor", "formats"] {
            if let Some(formats) = value.as_array_mut() {
                if formats.len() > MAX_MONITOR_FORMATS {
                    formats.truncate(MAX_MONITOR_FORMATS);
                    problems.push(ConfigLoadProblem {
                        key: "monitor.formats".into(),
                        reason: "monitor.formats keeps the first 32 formats".into(),
                    });
                }
            }
        }
        if path == ["popup", "paste_chords"] {
            if let Some(entries) = value.as_array_mut() {
                sanitize_paste_chords(entries, problems);
                return true;
            }
        }
        if matches!(
            path.join(".").as_str(),
            "privacy.denylist" | "privacy.ignore_patterns" | "monitor.ignores"
        ) {
            if value.is_str() {
                *value = toml::Value::Array(vec![value.clone()]);
            }
            if let Some(entries) = value.as_array_mut() {
                sanitize_privacy_list(entries, &path.join("."), problems);
                return true;
            }
        }
        if let (Some(children), Some(schema)) = (value.as_table_mut(), default.as_table()) {
            if schema.is_empty() {
                children.retain(|key, value| {
                    let mut entry_path = path.clone();
                    entry_path.push(key.to_string());
                    keep_setting(&entry_path, value, problems)
                });
            } else {
                sanitize_table(children, schema, &path, problems);
            }
            return true;
        }
        if keep_setting(&path, value, problems) {
            return true;
        }
        if let Some(fallback) = safer_fallback(&path.join(".")) {
            *value = fallback;
            return true;
        }
        false
    });
}

/// `[ui]` is not part of the schema, so its yes/no setting is checked here.
fn sanitize_native_notices(table: &mut toml::Table, problems: &mut Vec<ConfigLoadProblem>) {
    let Some(ui) = table.get_mut("ui").and_then(toml::Value::as_table_mut) else {
        return;
    };
    if ui
        .get("native_notices")
        .is_some_and(|value| !value.is_bool())
    {
        ui.remove("native_notices");
        problems.push(ConfigLoadProblem {
            key: "ui.native_notices".into(),
            reason: "invalid type or value".into(),
        });
    }
}

fn safer_fallback(path: &str) -> Option<toml::Value> {
    let (key, enabled) = match path {
        "privacy.strict"
        | "privacy.only_listed_programs"
        | "privacy.skip_unlisted_types"
        | "privacy.block_programs"
        | "popup.hide_from_capture" => return Some(toml::Value::Boolean(true)),
        "updates.check" | "plugins.enabled" => return Some(toml::Value::Boolean(false)),
        "privacy" => {
            return Some(toml::Value::Table(toml::Table::from_iter(
                ["strict", "block_programs"].map(|key| (key.into(), toml::Value::Boolean(true))),
            )))
        }
        "popup" => ("hide_from_capture", true),
        "updates" => ("check", false),
        "plugins" => ("enabled", false),
        _ => return None,
    };
    Some(toml::Value::Table(toml::Table::from_iter([(
        key.into(),
        toml::Value::Boolean(enabled),
    )])))
}

fn keep_setting(
    path: &[String],
    value: &toml::Value,
    problems: &mut Vec<ConfigLoadProblem>,
) -> bool {
    if valid_setting(path, value) {
        return true;
    }
    problems.push(ConfigLoadProblem {
        key: path.join("."),
        reason: if path == ["monitor", "formats"]
            && value
                .as_array()
                .is_some_and(|formats| formats.len() > MAX_MONITOR_FORMATS)
        {
            "at most 32 formats".into()
        } else {
            "invalid type or value".into()
        },
    });
    false
}

fn sanitize_privacy_list(
    entries: &mut Vec<toml::Value>,
    path: &str,
    problems: &mut Vec<ConfigLoadProblem>,
) {
    let mut index = 0;
    let mut kept = 0;
    entries.retain(|entry| {
        let key = format!("{path}[{index}]");
        index += 1;
        let reason = match entry.as_str() {
            Some(_)
                if path == "privacy.ignore_patterns"
                    && kept >= crate::ignore_patterns::MAX_PATTERNS =>
            {
                "too many patterns"
            }
            Some(pattern)
                if path == "privacy.ignore_patterns"
                    && crate::ignore_patterns::validate(pattern).is_err() =>
            {
                "invalid pattern"
            }
            Some(_) => {
                kept += 1;
                return true;
            }
            None => "invalid type or value",
        };
        problems.push(ConfigLoadProblem {
            key,
            reason: reason.into(),
        });
        false
    });
    if path == "privacy.ignore_patterns" {
        let patterns: Vec<_> = entries
            .iter()
            .filter_map(toml::Value::as_str)
            .map(str::to_owned)
            .collect();
        if crate::ignore_patterns::validate_all(&patterns).is_err() {
            problems.push(ConfigLoadProblem {
                key: path.into(),
                reason: "combined pattern set exceeds limits".into(),
            });
        }
    }
}

fn sanitize_paste_chords(entries: &mut Vec<toml::Value>, problems: &mut Vec<ConfigLoadProblem>) {
    let mut index = 0;
    entries.retain(|entry| {
        let key = format!("popup.paste_chords[{index}]");
        index += 1;
        let reason = match entry.clone().try_into::<PasteChord>() {
            Ok(entry) if entry.chord.parse::<PasteMethod>().is_ok() => return true,
            Ok(_) => "unsupported paste method",
            Err(_) => "invalid paste rule",
        };
        problems.push(ConfigLoadProblem {
            key,
            reason: reason.into(),
        });
        false
    });
}

fn env_str(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string())
}

fn env_monitor_formats() -> Option<Vec<String>> {
    let mut formats = env_list("CLIPMONGER_MONITOR_FORMATS")?;
    if formats.len() > MAX_MONITOR_FORMATS {
        formats.truncate(MAX_MONITOR_FORMATS);
        if crate::runtime_log::global_emit(
            crate::runtime_log::Role::Daemon,
            crate::runtime_log::Severity::Warn,
            "config.monitor_formats_truncated",
            &[("count", "32"), ("operation", "environment")],
        )
        .is_err()
        {
            eprintln!("config: warning: monitor.formats keeps the first 32 formats");
        }
    }
    Some(formats)
}

/// Comma-separated list env value; `None` when unset.
fn env_list(key: &str) -> Option<Vec<String>> {
    std::env::var(key).ok().map(|v| {
        v.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_monitor_format_file_reports_the_count_and_keeps_other_settings() {
        let config = format!(
            "[monitor]\nmax_bytes=123\nformats=[{}]\n",
            (0..33)
                .map(|i| format!("'application/x-{i}'"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut problems = Vec::new();
        let loaded = Config::load_bytes(config.as_bytes(), &mut problems).unwrap();
        assert_eq!(loaded.monitor.max_bytes, 123);
        assert_eq!(
            loaded.monitor.formats,
            (0..32)
                .map(|i| format!("application/x-{i}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(problems[0].key, "monitor.formats");
        assert_eq!(
            problems[0].reason,
            "monitor.formats keeps the first 32 formats"
        );
    }

    #[test]
    fn monitor_formats_rejects_more_than_32_names() {
        let mut config = serde_json::to_value(Config::default()).unwrap();
        config["monitor"]["formats"] = serde_json::json!((0..33)
            .map(|i| format!("application/x-{i}"))
            .collect::<Vec<_>>());
        let error = serde_json::from_value::<Config>(config).unwrap_err();
        assert!(error.to_string().contains("at most 32"), "{error}");
    }

    #[test]
    fn popup_search_defaults_and_modes_round_trip() {
        use crate::search_matcher::SearchMode;
        let defaults = Config::default();
        assert_eq!(defaults.popup.search_mode, SearchMode::Substring);
        assert!(defaults.popup.search_fuzzy_fallback);
        for mode in ["substring", "words", "fuzzy", "regex"] {
            let config: Config = toml::from_str(&format!(
                "[popup]\nsearch_mode = '{mode}'\nsearch_fuzzy_fallback = false"
            ))
            .unwrap();
            assert!(!config.popup.search_fuzzy_fallback);
            let back: Config = toml::from_str(&config.to_toml().unwrap()).unwrap();
            assert_eq!(back.popup.search_mode, config.popup.search_mode);
        }
        assert!(toml::from_str::<Config>("[popup]\nsearch_mode = 'unknown'").is_err());
    }

    #[test]
    fn drop_blank_defaults_on_and_roundtrips() {
        for input in ["", "[monitor]\n"] {
            let config: Config = toml::from_str(input).unwrap();
            assert_eq!(
                serde_json::to_value(config).unwrap()["monitor"]["drop_blank"],
                true
            );
        }
        assert_eq!(
            serde_json::to_value(Config::default()).unwrap()["monitor"]["drop_blank"],
            true
        );
        let config: Config = toml::from_str("[monitor]\ndrop_blank = false\n").unwrap();
        let back: Config = toml::from_str(&config.to_toml().unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(back).unwrap()["monitor"]["drop_blank"],
            false
        );
    }

    #[test]
    fn scroll_lock_toggle_defaults_off_and_roundtrips() {
        let default = serde_json::to_value(Config::default()).unwrap();
        assert_eq!(default["monitor"]["scroll_lock_toggle"], false);
        let config: Config = toml::from_str("[monitor]\nscroll_lock_toggle = true\n").unwrap();
        let rendered = serde_json::to_value(config).unwrap();
        assert_eq!(rendered["monitor"]["scroll_lock_toggle"], true);
    }

    #[test]
    fn delivery_defaults_to_clipboard_restore() {
        assert_eq!(
            Config::default().popup.delivery,
            PasteDelivery::ClipboardRestore
        );
        assert_eq!(PasteDelivery::default(), PasteDelivery::ClipboardRestore);
        let cfg: Config = toml::from_str("[popup]\n").unwrap();
        assert_eq!(cfg.popup.delivery, PasteDelivery::ClipboardRestore);
    }

    #[test]
    fn restore_clipboard_defaults_off() {
        assert!(!PopupConfig::default().restore_clipboard);
        assert!(!Config::default().popup.restore_clipboard);
    }

    #[test]
    fn restore_clipboard_missing_key_defaults_off() {
        for text in ["", "[popup]\n", "[popup]\nhotkey = 'ctrl+shift+x'\n"] {
            let cfg: Config = toml::from_str(text).unwrap();
            assert!(!cfg.popup.restore_clipboard, "config: {text:?}");
            assert_eq!(cfg.popup.delivery, PasteDelivery::ClipboardRestore);
        }
    }

    #[test]
    fn restore_clipboard_explicit_preference_roundtrips() {
        for restore in [true, false] {
            let cfg: Config =
                toml::from_str(&format!("[popup]\nrestore_clipboard = {restore}\n")).unwrap();
            assert_eq!(cfg.popup.restore_clipboard, restore);
            let rendered = cfg.to_toml().unwrap();
            assert!(rendered.contains(&format!("restore_clipboard = {restore}")));
            let back: Config = toml::from_str(&rendered).unwrap();
            assert_eq!(back.popup.restore_clipboard, restore);
            assert_eq!(
                serde_json::to_value(&back).unwrap()["popup"]["restore_clipboard"],
                restore
            );
        }
    }

    #[test]
    fn delivery_toml_roundtrip_both_variants() {
        for (delivery, text) in [
            (PasteDelivery::ClipboardRestore, "clipboard_restore"),
            (PasteDelivery::UnicodeInject, "unicode_inject"),
        ] {
            let mut cfg = Config::default();
            cfg.popup.delivery = delivery;
            let rendered = toml::to_string(&cfg).unwrap();
            assert!(
                rendered.contains(&format!("delivery = \"{text}\"")),
                "{rendered}"
            );
            let back: Config = toml::from_str(&rendered).unwrap();
            assert_eq!(back.popup.delivery, delivery);
        }
    }

    #[test]
    fn delivery_unknown_value_is_config_error() {
        let parsed: Result<Config, _> = toml::from_str("[popup]\ndelivery = \"bogus\"\n");
        assert!(parsed.is_err());
    }
}
