//! English strings used outside the windows: daemon, command line, extension.

pub const ENTRIES: &[(&str, &str)] = &[
    ("paste.manual", "Copied — paste it yourself"),
    (
        "paste.press_ctrl_v",
        "Copied to clipboard. Press Ctrl+V to paste.",
    ),
];

#[must_use]
pub fn english(id: &str) -> Option<&'static str> {
    ENTRIES
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, value)| *value)
}
