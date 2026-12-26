//! English strings used outside the windows: daemon, command line, extension.

use std::fmt::{Display, Write as _};

pub const ENTRIES: &[(&str, &str)] = &[
    ("paste.manual", "Copied — paste it yourself"),
    (
        "paste.press_ctrl_v",
        "Copied to clipboard. Press Ctrl+V to paste.",
    ),
    ("notice.capture", "Clipmonger stopped recording the clipboard."),
    ("notice.store", "Clipmonger cannot save what you copy."),
    ("daemon.shortcut_popup", "Clipmonger popup"),
    ("daemon.shortcut_paste", "Clipmonger: paste {name}"),
    ("daemon.shortcut_macro", "Clipmonger: run {name}"),
    (
        "daemon.shortcut_ignore_next",
        "Clipmonger: ignore next copy",
    ),
    (
        "daemon.shortcut_paste_plain",
        "Clipmonger: paste as plain text",
    ),
    (
        "daemon.shortcut_paste_queued",
        "Clipmonger: paste next queued clip",
    ),
    (
        "daemon.admin_consent_install",
        "Enable Clipmonger in admin windows?\n\nYes = one-time Windows UAC prompt to install the admin helper; it then starts silently at logon.\nNo = ask again next time Clipmonger starts.",
    ),
    (
        "daemon.admin_consent_portable",
        "Enable Clipmonger in admin windows?\n\nYes = Windows UAC prompt to start the admin helper until Clipmonger exits (portable mode: nothing is installed).\nNo = ask again next time Clipmonger starts.",
    ),
    (
        "daemon.stub_preview",
        "Too large — not saved ({limit} limit): {details}",
    ),
    ("daemon.stub_over", "{mime} (over {max} B)"),
    ("daemon.stub_sized", "{mime} ({bytes} B)"),
    ("daemon.stub_unknown", "{mime} (size unknown)"),
    (
        "daemon.kwin_paste_reason",
        "Paste the clipboard item you picked",
    ),
    ("cli.daemon_down", "daemon not running"),
    (
        "extension.update_login",
        "Log out and in again to finish the update of Clipmonger's GNOME extension.",
    ),
    (
        "extension.update_install",
        "Clipmonger's GNOME extension is out of date. Update it, then log out and in again.",
    ),
    (
        "cli.clear_needs_yes",
        "clear-history deletes every clip that is not pinned; run it with --yes",
    ),
    (
        "cli.service_too_old",
        "the running Clipmonger service is older and would paste instead of copying; restart Clipmonger",
    ),
    ("cli.could_not_remove", "could not remove {path}: {error}"),
    ("cli.could_not_delete", "could not delete {path}: {error}"),
    (
        "cli.not_a_profile",
        "{path} is not a Clipmonger profile; nothing deleted",
    ),
    ("cli.agent_removed", "Removed the start-on-login agent."),
    ("cli.profile_deleted", "Deleted the profile {path}."),
    ("cli.history_kept", "Kept your history in {path}."),
    (
        "cli.stopped_drag",
        "Clipmonger is stopped. Drag Clipmonger.app from Applications to the Trash to finish.",
    ),
    (
        "cli.uninstall_elsewhere",
        "uninstall is for macOS; use the Windows uninstaller, your package manager, or install.sh --uninstall on Linux",
    ),
    ("cli.empty_stdin", "empty stdin"),
    ("cli.stdin_unreadable", "could not read stdin: {error}"),
    ("cli.stdin_failed", "stdin: {error}"),
    ("cli.input_too_large", "the input is too large"),
    ("cli.max_bytes_unavailable", "monitor.max_bytes is unavailable"),
    ("cli.file_name_not_text", "the file name is not valid text"),
    ("cli.export_no_settings", "config.export: missing settings"),
    ("cli.get_no_value", "config.get: missing config value"),
    ("cli.unknown_key", "unknown config key: {key}"),
    (
        "cli.target_exists",
        "the file already exists; use --overwrite to replace it",
    ),
    (
        "cli.export_warning",
        "warning: anyone who gets the exported file can read everything in it",
    ),
    (
        "cli.nothing_changed",
        "nothing was changed; run with --yes to apply",
    ),
    ("cli.changed_settings", "changed {count} settings"),
    ("cli.changed_settings_one", "changed {count} setting"),
    ("cli.not_set", "(not set)"),
    (
        "cli.change_weakens",
        "{key}: {old} -> {new}  [weakens privacy]",
    ),
    ("cli.list_change", "{key}:"),
    ("cli.list_change_weakens", "{key}:  [weakens privacy]"),
    ("cli.entry_added", "added: {entry}"),
    ("cli.entry_removed", "removed: {entry}"),
    ("cli.entry_at", "{entry} (position {at})"),
    ("cli.entries_hidden", "{count} more entries are not shown"),
    ("cli.entries_hidden_one", "{count} more entry is not shown"),
    ("cli.order_only", "only the order changes"),
    (
        "cli.unshown",
        "{key} is too long to show, so this file cannot be applied. Shorten it or set it by hand.",
    ),
    ("cli.nothing_changed_unshown", "nothing was changed"),
    ("cli.note_ignored", "ignored: {key} ({reason})"),
    ("cli.note_refused", "refused: {key} ({reason})"),
    ("cli.env_skipped", "skipped, set by the environment: {key}"),
    ("cli.no_change", "no setting would change"),
    ("cli.removes_clips", "applying removes {count} clips"),
    ("cli.removes_clips_one", "applying removes {count} clip"),
    (
        "cli.config_unloaded",
        "warning: {path} could not be loaded ({reason}); all settings use their defaults",
    ),
    (
        "cli.config_unloaded_last_good",
        "warning: {path} could not be loaded ({reason}); the last readable settings are in use",
    ),
    (
        "cli.config_unloaded_nothing",
        "warning: {path} could not be loaded ({reason}); no copies are stored until it is fixed",
    ),
    (
        "cli.config_setting",
        "warning: config.toml setting {key}: {reason}",
    ),
    (
        "cli.save_blocked_link",
        "warning: changes cannot be saved: config.toml is a link",
    ),
    (
        "cli.save_blocked_invalid",
        "warning: changes cannot be saved: config.toml is not a normal file",
    ),
    (
        "cli.save_blocked_read_only",
        "warning: changes cannot be saved: config.toml is read-only",
    ),
    (
        "cli.save_blocked_unwritable",
        "warning: changes cannot be saved: config.toml could not be opened for writing",
    ),
    (
        "cli.save_blocked_unreadable",
        "warning: changes cannot be saved: config.toml cannot be read",
    ),
    (
        "cli.broken_backup",
        "warning: the original config.toml was saved as {name}",
    ),
    (
        "cli.newer_config",
        "warning: config.toml was written by a newer version of Clipmonger",
    ),
    ("cli.stopping", "stopping; press Ctrl+C again to end at once"),
    ("cli.interrupted", "interrupted"),
    ("cli.interrupted_export", "interrupted; nothing was exported"),
    ("cli.interrupted_import", "interrupted; nothing was imported"),
    ("cli.output_incomplete", "the output is not complete"),
    ("cli.late_export", "Ctrl+C came too late: the export had already finished"),
    ("cli.late_import", "Ctrl+C came too late: the import had already finished"),
    ("cli.exporting", "exporting: {progress}"),
    ("cli.checking", "checking: {progress}"),
    ("cli.importing", "importing: {progress}"),
    (
        "cli.stdout_needs_jsonl",
        "only JSON Lines can be written to stdout",
    ),
    ("cli.history_clips", "{count} history clips"),
    ("cli.history_clips_one", "{count} history clip"),
    ("cli.permanent_clips", "{count} permanent clips"),
    ("cli.permanent_clips_one", "{count} permanent clip"),
    ("cli.exported", "exported {history}, {permanents}"),
    (
        "cli.exported_with_settings",
        "exported {history}, {permanents} and the settings",
    ),
    ("cli.imported", "imported {history}, {permanents}"),
    ("cli.skipped_deleted", "skipped {count}: deleted meanwhile"),
    ("cli.skipped_unreadable", "skipped {count}: unreadable"),
    (
        "cli.skipped_without_content",
        "skipped {count}: without stored content",
    ),
    (
        "cli.skipped_over_limit",
        "skipped {count}: too large to import again",
    ),
    ("cli.skipped_not_paste", "skipped {count}: not a paste clip"),
    ("cli.skipped_changed", "skipped {count}: changed during the export"),
    (
        "cli.nothing_imported",
        "nothing was imported; run with --yes to import",
    ),
    (
        "cli.nothing_imported_settings",
        "nothing was imported; without --settings the clips can be imported",
    ),
    (
        "cli.plan_history",
        "history: {new} new, {duplicate} already there, {deleted} deleted here, {refused} refused",
    ),
    (
        "cli.plan_permanents",
        "permanent clips: {new} new, {duplicate} already there, {deleted} deleted here, {refused} refused",
    ),
    ("cli.refused", "refused, {why}: {count}"),
    (
        "cli.history_limit_hint",
        "Imported clips never push out yours. Raise History maximum items (or the other history limits) first to import them.",
    ),
    ("cli.records_refused", "records refused, {why}: {count}"),
    ("cli.why_not_allowed", "not allowed"),
    ("cli.why_ignore_pattern", "ignore pattern"),
    ("cli.why_excluded_app", "excluded app"),
    ("cli.why_program_rule", "program rule"),
    ("cli.why_rule_pattern", "rule pattern"),
    ("cli.why_history_limit", "history limit"),
    ("cli.why_invalid", "invalid"),
    ("cli.why_over_cap", "over cap {what}"),
    ("cli.why_in_use", "in use"),
    ("cli.why_unsafe", "would take a typing or clipboard key"),
    ("cli.more", "and {count} more"),
    ("cli.new_group", "new group: {group}"),
    ("cli.renamed", "renamed in {group}: {from} -> {to}"),
    ("cli.hotkey_added", "hotkey added to {group}/{name}: {hotkey}"),
    (
        "cli.hotkey_dropped",
        "hotkey dropped from {group}/{name}: {hotkey} ({why})",
    ),
    ("cli.unknown_field", "unknown field ignored: {field}"),
    (
        "cli.unknown_types",
        "records of an unknown type skipped: {count}",
    ),
    ("cli.note", "note: {message}"),
    ("cli.warning", "warning: {message}"),
    (
        "cli.note_only_listed",
        "note: \"only listed programs\" does not apply to imported clips",
    ),
    (
        "cli.settings_refused",
        "settings cannot be imported: {message}",
    ),
    (
        "cli.settings_held",
        "the file holds settings; add --settings to apply them",
    ),
    ("gext.shortcut_unparseable", "Unparseable shortcut: {chord}"),
    ("gext.shortcut_in_use", "Shortcut {chord} is already in use"),
    ("gext.copied_press_ctrl_v", "Copied — press Ctrl+V"),
    (
        "gext.prefs_description",
        "History lives in the daemon; the extension only relays.",
    ),
    (
        "gext.prefs_profile_dir",
        "Profile directory (blank = default)",
    ),
    (
        "gext.prefs_denylist",
        "Denylist app ids (comma-separated)",
    ),
    ("cli.passphrase_prompt", "Passphrase: "),
    ("cli.no_passphrase", "no passphrase on stdin"),
    ("cli.wrong_passphrase", "wrong passphrase; try again in {seconds} s"),
    ("cli.try_later", "too soon after a wrong passphrase; try again in {seconds} s"),
    ("cli.locked", "the history is locked; unlock it with the unlock command"),
    ("cli.add_locked", "the history is locked; nothing was added (unlock it with the unlock command)"),
];

#[must_use]
pub fn english(id: &str) -> Option<&'static str> {
    ENTRIES
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, value)| *value)
}

/// The text for `id` in the selected language, echoing an unknown id back.
#[must_use]
pub fn text(id: &str) -> &str {
    super::lookup(id, english(id).unwrap_or(id))
}

/// [`text`] with its `{name}` placeholders filled in, in one pass: a value
/// that holds braces stays as it is. A `count` value also picks the plural
/// form.
#[must_use]
pub fn filled(id: &str, values: &[(&str, &dyn Display)]) -> String {
    let text = match values.iter().find(|(name, _)| *name == "count") {
        Some((_, count)) => super::plural(id, &count.to_string(), english(id).unwrap_or(id)),
        None => text(id),
    };
    fill(text, values)
}

/// `id` with `{count}` filled in, in the plural form the language uses for it.
/// The English for a count of one is the `<id>_one` text, where there is one.
#[must_use]
pub fn counted(id: &str, count: impl Display) -> String {
    let count = count.to_string();
    let one = (count == "1")
        .then(|| english(&format!("{id}_one")))
        .flatten();
    let text = super::plural(id, &count, one.or_else(|| english(id)).unwrap_or(id));
    fill(text, &[("count", &count)])
}

/// [`filled`] for a text that is already at hand.
#[must_use]
pub fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let value = values.iter().find(|(name, _)| {
            rest[1..]
                .strip_prefix(name)
                .is_some_and(|after| after.starts_with('}'))
        });
        if let Some((name, value)) = value {
            let _ = write!(out, "{value}");
            rest = &rest[name.len() + 2..];
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}
