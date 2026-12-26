//! Refusal details shared by the macOS backend and the catalog contract tests.
//!
//! IPC carries only a generic `denied` code, so these details identify which
//! catalog entry the UI can translate.

/// Secure Input refusal before any clipboard write (Type text delivery).
pub const SECURE_INPUT_DENIED: &str =
    "secure input is on (a password field or Secure Keyboard Entry)";
/// Secure Input refusal after leaving the selected clip on the clipboard.
pub const SECURE_INPUT_CLIPBOARD: &str =
    "secure input is on (a password field or Secure Keyboard Entry): press Cmd+V";
/// Paste degradation reason without Accessibility.
pub const NEEDS_ACCESSIBILITY: &str = "needs Accessibility permission: turn Clipmonger on in \
     System Settings > Privacy & Security > Accessibility (macOS 12 and older: System Preferences > \
     Security & Privacy > Privacy > Accessibility)";
/// Guidance appended only after leaving the selected clip on the clipboard.
pub const ACCESSIBILITY_CLIPBOARD_SUFFIX: &str = "; press Cmd+V to paste the selected clip";
