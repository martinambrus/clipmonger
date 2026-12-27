//! The backend's actual refusal details must agree with the catalog's English.
//! Keep the catalog independent so rewording a backend detail fails here.

use clipmonger_app_ui::strings;
use clipmonger_platform::macos_refusals::{
    ACCESSIBILITY_CLIPBOARD_SUFFIX, NEEDS_ACCESSIBILITY, SECURE_INPUT_CLIPBOARD,
    SECURE_INPUT_DENIED,
};

fn assert_catalog(id: &str, backend: &str) {
    assert_eq!(backend, strings::english(id));
    assert_eq!(
        strings::paste_refusal(&format!("paste.execute: denied: {backend}")),
        Some(strings::text(id).to_string())
    );
}

#[test]
fn backend_secure_input_refusal_matches_the_catalog() {
    assert_catalog("paste.macos_secure_input", SECURE_INPUT_DENIED);
}

#[test]
fn backend_secure_clipboard_refusal_matches_the_catalog() {
    assert_catalog("paste.macos_secure_clipboard", SECURE_INPUT_CLIPBOARD);
}

#[test]
fn backend_accessibility_clipboard_refusal_matches_the_catalog() {
    assert_catalog(
        "paste.macos_accessibility_clipboard",
        &format!("{NEEDS_ACCESSIBILITY}{ACCESSIBILITY_CLIPBOARD_SUFFIX}"),
    );
}

#[test]
fn backend_accessibility_refusal_without_clipboard_matches_the_catalog() {
    assert_catalog("paste.macos_accessibility", NEEDS_ACCESSIBILITY);
}
