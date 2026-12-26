//! The service's capabilities in words, for About and help.

use serde_json::Value;

use crate::macro_text::visible;
use crate::strings;

/// The features that have a level, in the order shown.
const FEATURES: [(&str, &str); 5] = [
    ("monitor", "config.caps_monitor"),
    ("transfer", "config.caps_transfer"),
    ("hotkey", "config.caps_hotkey"),
    ("paste", "config.caps_paste"),
    ("tray", "config.caps_tray"),
];

/// One readable line for each thing `caps` says.
fn lines(caps: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    for (key, name) in FEATURES {
        let Some(level) = caps[key]["level"].as_str() else {
            continue;
        };
        let level = match level {
            "full" => strings::text("config.caps_full"),
            "degraded" => strings::text("config.caps_limited"),
            "unavailable" => strings::text("config.caps_unavailable"),
            newer => newer,
        };
        let reason = caps[key]["reason"].as_str().unwrap_or_default();
        let id = if reason.is_empty() {
            "config.caps_line"
        } else {
            "config.caps_line_reason"
        };
        lines.push(
            strings::text(id)
                .replace("{feature}", strings::text(name))
                .replace("{level}", level)
                // Last: it is the service's own text.
                .replace("{reason}", reason),
        );
    }
    for (key, id) in [
        ("autostart", "config.caps_autostart"),
        ("primary_selection", "config.caps_primary"),
    ] {
        if let Some(yes) = caps[key].as_bool() {
            let answer = if yes {
                "config.caps_yes"
            } else {
                "config.caps_no"
            };
            lines.push(strings::text(id).replace("{answer}", strings::text(answer)));
        }
    }
    // Systems without GNOME report false as well, so only true says anything.
    if caps["extension_connected"] == true {
        lines.push(strings::text("config.caps_extension").to_string());
    }
    let notes = caps["notes"].as_array().into_iter().flatten();
    lines.extend(
        notes
            .filter_map(Value::as_str)
            .map(|note| strings::text("config.caps_note").replace("{note}", note)),
    );
    lines
}

/// The lines, and a button that copies everything for a bug report.
pub(super) fn show(ui: &mut egui::Ui, caps: &Value) {
    for line in lines(caps) {
        ui.label(visible(&line));
    }
    if ui.button(strings::text("config.caps_copy")).clicked() {
        ui.ctx().copy_text(format!("{caps:#}"));
    }
}
