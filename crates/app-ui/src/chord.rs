//! Chord string parse/format and OS-reserved checks.

use crate::keymap::KeyEvent;
use crate::strings;

/// Operating system family for reserved-chord checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    /// Microsoft Windows.
    Windows,
    /// X11 session.
    X11,
    /// Wayland session.
    Wayland,
    /// Apple macOS.
    Macos,
}

/// Chord parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChordError(pub String);

impl std::fmt::Display for ChordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = strings::text("keys.chord_invalid").replace("{reason}", &self.0);
        f.write_str(&message)
    }
}
impl std::error::Error for ChordError {}

/// The error whose reason is the catalog text `id`.
fn error(id: &str) -> ChordError {
    ChordError(strings::text(id).to_string())
}

/// Like [`error`], for a reason that names what was wrong.
fn error_naming(id: &str, name: &str) -> ChordError {
    ChordError(strings::text(id).replace("{name}", name))
}

fn canonical_key(raw: &str) -> Option<String> {
    let lower = raw.to_lowercase();
    let named: &[(&str, &str)] = &[
        ("enter", "Enter"),
        ("escape", "Escape"),
        ("esc", "Escape"),
        ("delete", "Delete"),
        ("del", "Delete"),
        ("backspace", "Backspace"),
        ("tab", "Tab"),
        ("space", "Space"),
        ("home", "Home"),
        ("end", "End"),
        ("pageup", "PageUp"),
        ("pgup", "PageUp"),
        ("pagedown", "PageDown"),
        ("pgdn", "PageDown"),
        ("arrowup", "ArrowUp"),
        ("up", "ArrowUp"),
        ("arrowdown", "ArrowDown"),
        ("down", "ArrowDown"),
        ("arrowleft", "ArrowLeft"),
        ("left", "ArrowLeft"),
        ("arrowright", "ArrowRight"),
        ("right", "ArrowRight"),
        ("super", "Super"),
    ];
    for (name, canon) in named {
        if lower == *name {
            return Some((*canon).to_string());
        }
    }
    if lower.len() == 2 && lower.starts_with('f') {
        if let Ok(n) = lower[1..].parse::<u8>() {
            if (1..=24).contains(&n) {
                return Some(format!("F{n}"));
            }
        }
    }
    if lower.len() > 1 && lower.starts_with('f') {
        if let Ok(n) = lower[1..].parse::<u8>() {
            if (1..=24).contains(&n) {
                return Some(format!("F{n}"));
            }
        }
    }
    let mut chars = raw.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_alphanumeric() {
            return Some(c.to_lowercase().to_string());
        }
    }
    None
}

/// The names only a popup key may have, beyond those of a global shortcut.
/// `+` joins a chord, so it is spelled out.
const POPUP_KEYS: &[&str] = &[
    ",", ".", "/", ";", "'", "`", "-", "=", "[", "]", "\\", "{", "}", "|", ":", "?", "!", "Plus",
    "Insert",
];

fn popup_key(raw: &str) -> Option<String> {
    canonical_key(raw).or_else(|| {
        POPUP_KEYS
            .iter()
            .find(|name| raw.eq_ignore_ascii_case(name))
            .map(|name| (*name).to_string())
    })
}

/// Parse a chord such as `ctrl+alt+v` into a key event.
///
/// # Errors
/// Returns [`ChordError`] for empty input, unknown or duplicate
/// modifiers, a missing key, or an unrecognised key name.
pub fn parse_chord(input: &str) -> Result<KeyEvent, ChordError> {
    parse_with(input, canonical_key)
}

/// [`parse_chord`] for a key of the popup, which may also be a punctuation
/// key or Insert.
///
/// # Errors
/// As [`parse_chord`].
pub fn parse_popup_chord(input: &str) -> Result<KeyEvent, ChordError> {
    parse_with(input, popup_key)
}

fn parse_with(input: &str, name: fn(&str) -> Option<String>) -> Result<KeyEvent, ChordError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(error("keys.chord_empty"));
    }
    let parts: Vec<&str> = trimmed.split('+').collect();
    if parts.iter().any(|p| p.trim().is_empty()) {
        return Err(error("keys.chord_empty_part"));
    }
    let (key_part, mod_parts) = parts
        .split_last()
        .ok_or_else(|| error("keys.chord_missing_key"))?;
    let mut ev = KeyEvent::new(String::new(), false, false, false);
    for part in mod_parts {
        match part.trim().to_lowercase().as_str() {
            "ctrl" | "control" => {
                if ev.ctrl {
                    return Err(error("keys.chord_duplicate_ctrl"));
                }
                ev.ctrl = true;
            }
            "alt" => {
                if ev.alt {
                    return Err(error("keys.chord_duplicate_alt"));
                }
                ev.alt = true;
            }
            "shift" => {
                if ev.shift {
                    return Err(error("keys.chord_duplicate_shift"));
                }
                ev.shift = true;
            }
            "super" | "win" | "meta" | "cmd" | "command" => {
                if ev.super_key {
                    return Err(error("keys.chord_duplicate_super"));
                }
                ev.super_key = true;
            }
            other => return Err(error_naming("keys.chord_unknown_modifier", other)),
        }
    }
    let key_raw = key_part.trim();
    // A lone modifier is not a chord (except Super key event used by reserved check is constructed manually).
    if matches!(
        key_raw.to_lowercase().as_str(),
        "ctrl" | "control" | "alt" | "shift" | "hyper"
    ) {
        return Err(error("keys.chord_modifier_only"));
    }
    if key_raw.to_lowercase() == "hyper" {
        return Err(error_naming("keys.chord_unknown_modifier", "hyper"));
    }
    ev.key = name(key_raw).ok_or_else(|| error_naming("keys.chord_unknown_key", key_raw))?;
    Ok(ev)
}

/// Format an event in canonical form: modifiers in ctrl, alt, shift,
/// super order, joined with `+`.
#[must_use]
pub fn format_chord(event: &KeyEvent) -> String {
    let mut parts: Vec<String> = Vec::new();
    if event.ctrl {
        parts.push("ctrl".to_string());
    }
    if event.alt {
        parts.push("alt".to_string());
    }
    if event.shift {
        parts.push("shift".to_string());
    }
    if event.super_key {
        parts.push("super".to_string());
    }
    let key = popup_key(&event.key).unwrap_or_else(|| event.key.clone());
    parts.push(key);
    parts.join("+")
}

/// A chord as a person reads it: `Ctrl+1`, `Alt+Shift+F2`, `Super+K`
/// (`Cmd` for super on macOS).
#[must_use]
pub fn display_chord(event: &KeyEvent) -> String {
    let logo = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Super"
    };
    let mut parts: Vec<String> = [
        (event.ctrl, "Ctrl"),
        (event.alt, "Alt"),
        (event.shift, "Shift"),
        (event.super_key, logo),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .map(|(_, name)| name.to_string())
    .collect();
    let key = popup_key(&event.key).unwrap_or_else(|| event.key.clone());
    parts.push(if key.chars().count() == 1 {
        key.to_uppercase()
    } else {
        key
    });
    parts.join("+")
}

/// Reason id when the chord is OS-reserved, else `None`.
#[must_use]
pub fn reserved_reason(event: &KeyEvent, os: Os) -> Option<&'static str> {
    let key_lower = event.key.to_lowercase();
    // Super alone is reserved on Wayland/GNOME (and generally unbindable).
    if key_lower == "super" {
        return Some(match os {
            Os::Wayland => "chord.reserved_wayland",
            _ => "chord.reserved_generic",
        });
    }
    match os {
        Os::Windows => {
            if event.super_key
                && (key_lower == "l" || key_lower == "d" || key_lower == "e" || key_lower == "tab")
            {
                return Some("chord.reserved_windows");
            }
            if event.alt && !event.ctrl && !event.super_key && key_lower == "tab" {
                return Some("chord.reserved_windows");
            }
            if event.ctrl && event.alt && key_lower == "delete" {
                return Some("chord.reserved_windows");
            }
            None
        }
        Os::Wayland => {
            if event.super_key && key_lower == "tab" {
                return Some("chord.reserved_wayland");
            }
            None
        }
        Os::X11 | Os::Macos => None,
    }
}
