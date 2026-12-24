//! The words for why a macro was refused or stopped. The service's own
//! sentences are English only, so every code has its text here.

use crate::strings;

/// Every code a macro can be refused or stopped with.
pub const CODES: &[(&str, &str)] = &[
    ("run_has_insert", "macro.code_run_has_insert"),
    ("needs_clip", "macro.code_needs_clip"),
    ("bad_key", "macro.code_bad_key"),
    ("too_many_keys", "macro.code_too_many_keys"),
    ("move_not_to_top", "macro.code_move_not_to_top"),
    ("bad_number", "macro.code_bad_number"),
    ("bad_run", "macro.code_bad_run"),
    ("cancelled", "macro.code_cancelled"),
    ("timeout", "macro.code_timeout"),
    ("too_large", "macro.code_too_large"),
    ("no_such_clip", "macro.code_no_such_clip"),
    ("no_clipboard", "macro.code_no_clipboard"),
    ("copy_timeout", "macro.code_copy_timeout"),
    ("copy_refused", "macro.code_copy_refused"),
    ("focus_changed", "macro.code_focus_changed"),
    ("run_failed", "macro.code_run_failed"),
    ("run_timeout", "macro.code_run_timeout"),
    ("failed", "macro.code_failed"),
    ("unavailable", "macro.code_unavailable"),
    ("unsupported", "macro.code_unsupported"),
    ("no_target", "macro.code_no_target"),
    ("paste_off", "macro.code_paste_off"),
    ("not_capturing", "macro.code_not_capturing"),
    ("programs_blocked", "macro.code_programs_blocked"),
    ("bad_scheme", "macro.code_bad_scheme"),
    ("bad_command", "macro.code_bad_command"),
    ("extension_outdated", "macro.code_extension_outdated"),
    ("not_allowed", "macro.code_not_allowed"),
    ("elevated", "macro.code_elevated"),
    ("secure_input", "macro.code_secure_input"),
    ("accessibility", "macro.code_accessibility"),
];

/// The sentence for `code`; a general one for a code this version lacks.
#[must_use]
pub fn reason(code: &str) -> &'static str {
    let id = CODES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or("macro.code_other", |(_, id)| id);
    strings::text(id)
}
