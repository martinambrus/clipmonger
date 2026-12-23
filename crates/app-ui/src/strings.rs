//! Frozen v1 string catalog with a locale fallback rule.

use clipmonger_core::store::ClipFacts;

const ENTRIES: &[(&str, &str)] = &[
    ("paste.manual", "Copied — paste it yourself"),
    ("config.paste_program", "Program"),
    ("config.paste_empty_program", "Enter a program name or * before saving."),
    ("config.paste_precedence", "Specific programs first, then a * row other than Ctrl+V, then the built-in terminal rule."),
    ("config.paste_add", "Add program"),
    ("config.paste_remove", "Remove program"),
    ("config.paste_ctrl_v", "Ctrl+V"),
    ("config.paste_ctrl_shift_v", "Ctrl+Shift+V"),
    ("config.paste_shift_insert", "Shift+Insert"),
    ("config.paste_type", "Type text"),
    ("config.paste_none", "Clipboard only"),

    ("popup.colour_opaque", "#{hex} · rgb({r}, {g}, {b})"),
    ("popup.colour_alpha", "#{hex} · rgba({r}, {g}, {b}, {a})"),
    ("popup.fact_size", "Size: {size}"),
    ("popup.size_bytes", "{size} B"),
    ("popup.size_kilobytes", "{size} KB"),
    ("popup.size_megabytes", "{size} MB"),
    ("popup.fact_formats", "Formats: {formats}"),
    ("popup.format_text", "Text"),
    ("popup.format_html", "Formatted text (HTML)"),
    ("popup.format_rtf", "Formatted text (RTF)"),
    ("popup.format_png", "Picture (PNG)"),
    ("popup.format_files", "Files"),
    ("popup.fact_copied", "Copied {age}"),
    ("popup.fact_last_used", "Last used {age}"),
    ("popup.fact_source", "From {program}"),
    ("popup.fact_text", "{characters}, {lines}"),
    ("popup.characters", "{count} characters"),
    ("popup.characters_one", "{count} character"),
    ("popup.lines", "{count} lines"),
    ("popup.lines_one", "{count} line"),
    ("popup.age_now", "just now"),
    ("popup.age_minutes", "{count} min ago"),
    ("popup.age_minutes_one", "{count} min ago"),
    ("popup.age_hours", "{count} h ago"),
    ("popup.age_hours_one", "{count} h ago"),
    ("popup.age_days", "{count} days ago"),
    ("popup.age_days_one", "{count} day ago"),
    ("popup.search_hint", "Search history and permanents"),
    ("popup.empty", "Nothing here yet"),
    ("popup.loading", "Loading history…"),
    ("popup.searching", "Searching…"),
    ("popup.fuzzy_fallback", "No exact matches — showing fuzzy matches"),
    ("popup.invalid_regex", "Invalid regex"),
    ("config.popup_search_mode", "Search mode (substring, words, fuzzy, regex; regex searches the first 1 MiB of UTF-8 per part, case-insensitive unless the pattern has uppercase literals; inline flags win)"),
    ("config.popup_search_fuzzy_fallback", "Use fuzzy search when substring or words finds no matches"),
    ("popup.no_results", "No matches"),
    ("popup.results", "{count} results"),
    ("popup.results_one", "{count} result"),
    ("popup.result_page", "Page {page} of {pages}"),
    ("popup.results_end", "End of results"),
    ("popup.previous_page", "Previous page"),
    ("popup.history_error", "History is unavailable. Refresh to try again."),
    ("popup.history_preparing", "History is getting ready. Refresh to try again."),
    ("popup.file_search_incomplete", "File search may be incomplete; some files may need repair."),
    ("popup.history_metadata", "An item has too much format information to display history."),
    ("popup.first_page", "First page"),
    ("popup.next_page", "Next page"),
    ("popup.history_end", "End of history"),
    ("popup.count", "{count} items"),
    ("popup.count_one", "{count} item"),
    ("popup.paused", "Monitoring paused"),
    ("popup.skip_next_armed", "the next copy will not be stored"),
    ("popup.clear_clipboard", "Clear clipboard"),
    ("popup.clipboard_cleared", "clipboard cleared"),
    (
        "popup.clipboard_changed",
        "the clipboard already holds something else",
    ),
    (
        "popup.clipboard_not_cleared",
        "the clipboard could not be cleared",
    ),
    ("skip.private", "last copy not stored: the app marked it private"),
    ("skip.pattern", "last copy not stored: it matched a never-store pattern"),
    ("skip.strict", "last copy not stored: strict privacy keeps text only"),
    ("skip.blank", "last copy not stored: only spaces"),
    ("skip.short", "last copy not stored: shorter than the minimum length"),
    ("skip.app", "last copy not stored: copied from an ignored app"),
    ("skip.skip_next", "last copy not stored: Ignore next copy"),
    ("skip.rule", "last copy not stored: blocked by a rule for this program"),
    ("skip.allow_list", "last copy not stored: not from a listed program"),
    ("popup.degraded", "Some features limited"),
    ("popup.offline", "Connection lost. Reconnecting."),
    (
        "popup.hotkey_conflict",
        "Popup shortcut {chord} is already in use. Reassign it in Settings.",
    ),
    ("popup.paste_ok", "Pasted"),
    ("popup.paste_blocked", "Paste is not available right now"),
    ("paste.press_ctrl_v", "Copied to clipboard. Press Ctrl+V to paste."),
    ("popup.delete_confirm", "Delete this entry?"),
    ("popup.selected", "{count} selected"),
    ("popup.paste_together", "Paste together"),
    ("popup.paste_queue", "Paste one by one"),
    (
        "popup.paste_queue_unset",
        "Paste one by one (set its key in Settings)",
    ),
    ("popup.queue_left", "{count} left in the paste queue"),
    ("popup.queue_cancel", "Cancel"),
    ("popup.delete_selected", "Delete selected"),
    ("popup.delete_selected_title", "Delete {count} selected entries?"),
    ("popup.delete_selected_yes", "Delete"),
    ("popup.delete_selected_cancel", "Cancel"),
    (
        "popup.paste_together_picture",
        "A picture has no text and cannot be pasted together.",
    ),
    (
        "popup.several_daemon_old",
        "Restart Clipmonger to act on several clips: the running service is older.",
    ),
    ("popup.clip_set", "Clip set ({first}–{last})"),
    ("popup.show_qr", "Show QR code"),
    ("popup.paste_as", "Paste as"),
    (
        "popup.paste_as_daemon_old",
        "Restart Clipmonger to use Paste as: the running service is older.",
    ),
    ("popup.transform_plain", "Plain text"),
    ("popup.transform_trim", "Trimmed"),
    ("popup.transform_upper", "UPPERCASE"),
    ("popup.transform_lower", "lowercase"),
    ("popup.transform_title", "Title Case"),
    ("popup.transform_sentence", "Sentence case"),
    ("popup.transform_one_line", "One line"),
    ("popup.transform_no_blank_lines", "Without blank lines"),
    ("popup.qr_title", "QR code"),
    ("popup.qr_close", "Close"),
    ("popup.qr_loading", "Loading the clip's full text…"),
    ("popup.qr_no_text", "This clip has no plain text or file paths."),
    ("popup.qr_too_long", "QR codes support at most 2953 UTF-8 bytes."),
    ("popup.qr_error", "The clip's text is unavailable. Reopen the menu to try again."),
    (
        "popup.qr_daemon_old",
        "Restart Clipmonger to use this: the running service is older.",
    ),
    ("popup.qr_small", "There is not enough screen space for a readable QR code."),
    ("popup.make_permanent", "Make permanent…"),
    ("popup.make_permanent_title", "Make permanent"),
    ("popup.make_permanent_group", "Group"),
    ("popup.make_permanent_name", "Name"),
    ("popup.make_permanent_save", "Save"),
    ("popup.make_permanent_cancel", "Cancel"),
    ("popup.make_permanent_group_default", "Saved"),
    ("popup.edit", "Edit…"),
    ("popup.edit_heading", "Edit clip"),
    ("popup.edit_title", "Title"),
    ("popup.edit_text", "Text"),
    ("popup.edit_save", "Save"),
    ("popup.edit_cancel", "Cancel"),
    ("popup.edit_loading", "Loading the clip…"),
    ("popup.edit_gone", "This clip is no longer in the history."),
    ("popup.edit_no_text", "This clip has no plain text, so only the title can be changed."),
    ("popup.edit_files", "This clip holds files, so only the title can be changed."),
    ("popup.edit_too_long", "The text is too long to edit here, so only the title can be changed."),
    ("popup.edit_formats", "Saving new text removes these other formats: {formats}"),
    ("popup.edit_conflict", "This clip changed while you were editing. Nothing was saved."),
    ("popup.edit_save_gone", "This clip is no longer in the history. Nothing was saved."),
    ("popup.pin", "Pin entry"),
    ("popup.unpin", "Unpin entry"),
    ("popup.refresh", "Refresh"),
    ("popup.dismiss", "Dismiss"),
    ("popup.show", "Show popup"),
    ("popup.delete", "Delete entry"),
    ("popup.preview", "Preview"),
    ("tray.show", "Show popup"),
    ("tray.permanents", "Permanent clips"),
    ("tray.more", "… {count} more in Settings"),
    (
        "tray.copy_daemon_old",
        "Restart Clipmonger to copy from the tray: the running service is older.",
    ),
    ("tray.pause", "Pause monitoring"),
    ("tray.resume", "Resume monitoring"),
    ("tray.pause_1h", "Pause for one hour"),
    ("tray.skip_next", "Ignore next copy"),
    ("tray.cancel_queue", "Cancel paste queue ({count} left)"),
    ("tray.config", "Open settings"),
    ("tray.about", "About"),
    ("tray.quit", "Quit"),
    ("tray.paused_tip", "Paused"),
    ("tray.tooltip", "Clipmonger monitoring"),
    ("app.offline_banner", "Offline. Retrying."),
    ("app.error", "Something went wrong"),
    ("app.config", "Settings"),
    ("app.about", "About Clipmonger"),
    ("config.monitor_format_limits", "Maximum bytes per format class"),
    ("config.monitor_format_limits_help", "Use text=bytes, html=bytes, rtf=bytes, image=bytes, files=bytes; for example html=1048576, image=0. Zero or an omitted class has no own limit. Too-large text also drops its HTML and RTF copies. Unknown classes typed here are rejected."),
    ("skip.format_limit", "Last copy not stored: too large for its format limit"),
    ("config.monitor_formats", "Monitor formats"),
    ("config.monitor_max_bytes", "Monitor maximum bytes"),
    ("config.monitor_drop_blank", "Do not store whitespace-only copies"),
    ("config.monitor_min_len", "Monitor minimum length"),
    ("config.monitor_scroll_lock_toggle", "Toggle monitoring with Scroll Lock"),
    ("config.monitor_office_picture_split", "Office picture split programs"),
    ("config.monitor_office_picture_split_help", "Keep an Office copy with visible text as two entries: picture first, text newest. Enter program names such as excel, powerpnt or winword; for LibreOffice enter soffice on Windows and X11 (soffice alone does not match on GNOME); on macOS enter the app name, such as Microsoft Excel or LibreOffice. Leave empty to turn this off. On GNOME, install and reload the extension supplied with this version, and enter the app's window class (for example libreoffice-calc) or program file (soffice.bin). The source program must be known; native Wayland capture cannot identify it."),
    ("config.monitor_ignores", "Monitor ignored apps"),
    ("config.monitor_poll_ms", "Monitor poll interval"),
    ("config.monitor_capture_primary", "Capture primary selection"),
    ("config.monitor_primary_debounce_ms", "Primary debounce interval"),
    ("config.history_max_images", "History maximum pictures (0 = share item limit)"),
    ("config.history_max_items", "History maximum items"),
    ("config.history_max_store_bytes", "History maximum store bytes"),
    ("config.history_max_age_days", "History retention days"),
    ("config.history_dedupe_window", "History dedupe window"),
    ("config.popup_hotkey", "Popup hotkey"),
    ("config.popup_placement", "Popup placement"),
    ("config.popup_preview_width", "Popup preview width"),
    ("config.popup_preview_lines", "Popup preview lines"),
    ("config.popup_dismiss_on_focus_loss", "Dismiss popup on focus loss"),
    ("config.popup_keys", "Popup key bindings"),
    ("config.popup_paste_chords", "Paste method per program"),
    ("config.popup_unicode_limit", "Popup unicode limit"),
    ("config.popup_delivery_dwell_ms", "Popup delivery dwell"),
    ("config.permanents_groups", "Permanent clip groups"),
    (
        "config.popup_layout",
        "Popup layout (sets: pinned clips, history in sets, permanent groups below, as in ArsClip; tabs: permanent groups as tabs, history in pages)",
    ),
    (
        "config.popup_clips_per_set",
        "Clips per history set (5 to 45)",
    ),
    (
        "config.popup_plain_paste_hotkey",
        "Paste as plain text hotkey (empty: off)",
    ),
    (
        "config.popup_ignore_next_hotkey",
        "Ignore next copy hotkey (empty: off)",
    ),
    (
        "config.popup_queue_hotkey",
        "Paste one by one hotkey: pastes the next queued clip (empty: off)",
    ),
    (
        "config.popup_hide_from_capture",
        "Hide the popup from screenshots and screen sharing (not in remote desktop sessions)",
    ),
    ("config.privacy_strict", "Privacy strict mode"),
    ("config.privacy_denylist", "Privacy denylist"),
    (
        "config.privacy_ignore_patterns",
        "Never store copies matching (one regular expression per line; ^ and $ match the whole copy)",
    ),
    ("config.tray_enabled", "Tray icon enabled"),
    ("config.autostart_enabled", "Start on login"),
    ("config.updates_check", "Check for updates"),
    ("update.available", "Clipmonger {version} is available."),
    ("update.download", "Download"),
    ("update.notice", "Clipmonger checks GitHub once a day for a newer version. It never installs anything by itself."),
    ("update.notice_ok", "OK"),
    ("update.notice_off", "Turn off"),
    ("config.logging_level", "Logging level"),
    ("config.popup_delivery", "Popup paste delivery"),
    ("config.popup_restore_clipboard", "Restore clipboard after paste"),
    (
        "config.popup_put_back_after_delete",
        "Put the next clip back after deleting the newest",
    ),
    ("config.popup_paste_and_select", "Select what was pasted"),
    (
        "config.paste_select_unavailable",
        "Not available on this desktop",
    ),
    (
        "config.popup_paste_separator",
        "Between clips pasted together",
    ),
    ("separator.newline", "New line"),
    ("separator.blank_line", "Blank line"),
    ("separator.space", "Space"),
    ("separator.tab", "Tab"),
    ("separator.comma", "Comma"),
    ("separator.nothing", "Nothing"),
    ("config.title", "Settings"),
    ("config.apply", "Apply"),
    ("config.revert", "Revert"),
    ("config.filter_hint", "Filter settings"),
    ("config.tab_history", "History"),
    ("config.tab_popup", "Popup"),
    ("config.tab_tray", "Tray"),
    ("config.tab_startup", "Startup"),
    ("config.tab_privacy", "Privacy"),
    ("config.tab_advanced", "Advanced"),
    ("config.tab_permanent_clips", "Permanent Clips"),
    ("config.tab_general", "General"),
    ("config.tab_databases", "Databases"),
    ("config.tab_about", "About and Help"),
    ("config.permanents_note", "Clip management arrives with the permanents IPC step. Groups setting only."),
    (
        "config.desktop_confirms_hotkey",
        "Your desktop asks you to confirm a new shortcut",
    ),
    (
        "config.hotkey_manual",
        "This desktop does not let apps set global shortcuts. To open the popup with a key, add a shortcut in the desktop's keyboard settings or config that runs:",
    ),
    ("config.copy_command", "Copy"),
    (
        "config.autostart_manual",
        "This desktop may not start login items. If Clipmonger does not start at login, add this command to the desktop's startup config (Sway: exec, Hyprland: exec-once):",
    ),
    ("perm.copy_command", "Copy shortcut command"),
    ("config.load_problems_pending", "Some settings in config.toml were not valid: {keys}. Clipmonger uses the default for each and the safer choice for the privacy switches, and keeps the valid entries of lists.{details}"),
    ("config.load_problems_saved", "Some settings in config.toml were not valid: {keys}. Clipmonger uses the default for each and the safer choice for the privacy switches, and keeps the valid entries of lists. A copy of the original file was saved as {name} before it was changed."),
    ("config.load_unreadable_pending", "config.toml could not be read, so all settings use their defaults.{details}"),
    ("config.load_unreadable_saved", "config.toml could not be read, so all settings use their defaults.{details} A copy of the original file was saved as {name} before it was changed."),
    ("config.load_unreadable_permissions", "Changes are not saved until the file can be read; check its permissions."),
    ("config.set_unconfirmed", "Clipmonger did not confirm the change. Try again."),
    ("config.load_invalid", "Changes cannot be saved because config.toml is an invalid config target; replace it with a normal file."),
    ("config.load_link", "Changes cannot be saved because config.toml is a link."),
    ("config.load_unwritable", "Changes cannot be saved because config.toml could not be opened for writing."),
    ("config.load_read_only", "Changes cannot be saved because config.toml cannot be written; check its permissions."),
    ("config.load_backup_pending", "A copy of the original file will be saved before it is changed."),
    ("config.load_backup_saved", "The original file was saved as {name}."),
    ("config.non_atomic_note", "Apply saves each setting in order and stops at the first error."),
    ("config.theme_dark", "Dark theme"),
    ("config.theme_light", "Light theme"),
    ("config.font_scale", "Font scale"),
    ("config.profile_path", "Profile path"),
    ("config.purge_removed", "Purge removed clips"),
    ("config.clear_history", "Clear history…"),
    (
        "config.clear_history_confirm",
        "Delete every clip in the history? Pinned clips and permanent clips are kept. This cannot be undone.",
    ),
    ("config.clear_history_yes", "Clear history"),
    ("config.clear_history_no", "Cancel"),
    ("config.backup_path", "Backup file path"),
    ("config.backup_create", "Create backup"),
    ("config.backup_restore", "Restore backup"),
    ("config.db_title", "Database"),
    ("config.db_size", "Size: {db} (write log {wal}, large items {blobs})"),
    ("config.db_free", "Free space inside the file: {free}"),
    ("config.db_schema", "Schema version: {schema}"),
    ("config.db_clips", "Clips: {clips} (deleted, only a fingerprint kept for up to 7 days: {removed})"),
    ("config.db_read_only", "The database is open read-only for recovery."),
    ("config.db_health_unknown", "Health: not checked yet"),
    ("config.db_health_ok", "Health: OK"),
    ("config.db_health_corrupt", "Health: damaged ({detail}). Restore a backup."),
    ("config.db_refresh", "Refresh"),
    ("config.db_check", "Check integrity"),
    ("config.db_compact", "Compact"),
    ("config.db_compacted", "Compacted: {before} → {after}"),
    ("config.db_purged", "Purged {count} removed clips."),
    ("config.db_purged_one", "Purged {count} removed clip."),
    ("config.history_cleared", "Cleared {count} clips from the history."),
    ("config.history_cleared_one", "Cleared {count} clip from the history."),
    ("config.db_open_folder", "Open profile folder"),
    ("config.db_open_failed", "Could not open the folder: {error}"),
    ("config.db_loading", "Reading database information…"),
    ("config.backup_saved", "Backup saved:"),
    ("config.restore_done", "Backup restored."),
    ("config.restore_warning_config", "The backup's settings file could not be read, so your current settings were kept."),
    ("config.restore_warning_apply", "Starting automatically could not be applied and may have changed."),
    ("config.restore_warning_unavailable", "Starting automatically is unavailable."),
    ("config.restore_warning_portable", "Starting automatically is unavailable in portable mode."),
    ("config.restore_warning_unknown", "Starting automatically may not have been applied."),
    ("config.logs_title", "Logs"),
    ("config.logs_refresh", "Refresh logs"),
    ("config.logs_source", "Source"),
    ("config.about_version", "Version"),
    ("config.feedback_button", "Send feedback…"),
    ("config.feedback_note", "Opens a GitHub issue form in your browser with the version and system filled in. Issues are public and need a GitHub account; nothing is sent until you submit the form."),
    ("config.feedback_failed", "Could not open the browser: {error}"),
    ("config.accesskit_note", "Screen reader support: not available in this build. Keyboard operation is fully supported."),
    ("config.caps_title", "Capabilities"),
    ("config.help_title", "Help and capabilities"),
    ("config.invalid_value", "Invalid value for this setting"),
    ("config.invalid_chord", "Invalid chord for this setting"),
    ("config.invalid_enum", "Invalid choice for this setting"),
    ("config.invalid_type", "Wrong type for this setting"),
    ("config.unknown_key", "Unknown setting key"),
    ("config.invalid_list", "Invalid list for this setting"),
    (
        "config.invalid_pattern",
        "A line is not a valid regular expression, or there are more than 100",
    ),
    ("config.theme_label", "Theme"),
    ("config.open_config", "Open settings window"),
    ("config.close", "Close"),
    ("chord.reserved_windows", "Reserved by Windows"),
    ("chord.reserved_wayland", "Reserved by the compositor"),
    ("chord.reserved_generic", "Reserved by the operating system"),
    ("popup.kind_text", "Text clip"),
    ("popup.kind_image", "Image clip"),
    ("popup.kind_html", "HTML clip"),
    ("popup.kind_file", "File clip"),
    ("popup.kind_other", "Clip"),
    ("perm.name", "Name"),
    ("perm.group", "Group"),
    ("perm.hotkey", "Hotkey"),
    ("perm.body", "Text to paste"),
    ("perm.new_clip", "New permanent clip"),
    ("perm.new_group", "New group"),
    ("perm.delete_clip", "Delete permanent clip"),
    ("perm.delete_group", "Delete group"),
    ("perm.delete_confirm", "Delete this permanent clip? This cannot be undone."),
    ("perm.group_not_empty", "Group still has clips"),
    ("perm.save", "Save clip"),
    ("perm.cancel_edit", "Cancel"),
    ("perm.invalid_name", "Give the clip a name"),
    ("perm.invalid_group", "Choose or name a group"),
    ("perm.invalid_body", "Enter the text to paste"),
    ("perm.hotkey_conflict", "That hotkey is already used by another permanent clip"),
    (
        "perm.hotkey_manual",
        "This desktop does not let apps set global shortcuts. To give a clip a hotkey, select the clip, use Copy shortcut command, and add a shortcut that runs it in the desktop's keyboard settings or config.",
    ),
    ("perm.hotkey_note", "A clip's hotkey works as soon as the clip is saved. On Wayland it goes through the GNOME extension or the desktop's shortcut service, which may ask once to allow a new hotkey."),
    ("perm.immediate_note", "Permanent clips save immediately"),
    ("perm.empty_group", "No clips in this group yet"),
    ("perm.tab_history", "History"),
    ("perm.exec_failed", "Could not run that permanent clip"),
    ("config.popup_middle_click", "Middle click on a clip"),
    ("config.popup_double_click", "Double click on a clip"),
    ("action.none", "Do nothing"),
    ("action.paste", "Paste"),
    ("action.paste_into", "Paste as plain text"),
    ("action.dismiss", "Close the popup"),
    ("action.remove", "Delete"),
    ("action.edit", "Edit"),
    ("action.pin", "Pin or unpin"),
    ("action.select", "Select or unselect"),
    ("action.refresh", "Refresh"),
    ("action.navigate_up", "Move up"),
    ("action.navigate_down", "Move down"),
    ("action.page_up", "Page up"),
    ("action.page_down", "Page down"),
    ("action.home", "First item"),
    ("action.end", "Last item"),
    ("action.row", "Paste row {n}"),
    ("action.group", "Open group {n}"),
    ("keys.moving", "Moving"),
    ("keys.clip_actions", "Actions on a clip"),
    ("keys.rows", "Row keys"),
    ("keys.groups", "Groups"),
    ("keys.none", "none"),
    ("keys.change", "Change…"),
    ("keys.reset", "Reset"),
    ("keys.reset_all", "Reset all keys"),
    ("keys.capture", "Press the new key (Esc cancels)"),
    ("keys.unusable", "That key cannot be used."),
    ("keys.reserved", "{key}: {reason}. Choose another key."),
    ("keys.typing", "{key} types or edits in the search field. Use it with Ctrl or Alt."),
    ("keys.clipboard", "{key} selects, copies or pastes in the search field. Choose another key."),
    ("keys.popup_hotkey", "{key} is the popup hotkey."),
    ("keys.plain_hotkey", "{key} is the plain-paste hotkey."),
    ("keys.ignore_next_hotkey", "{key} is the ignore-next-copy hotkey."),
    ("keys.queue_hotkey", "{key} is the paste queue hotkey."),
    ("keys.used", "{key} is already used by {action}. Change that key first."),
    ("keys.broken", "The saved keys do not load in full ({reason}). The popup uses the default key for each entry that does not load. The keys below are the saved ones: fix the problem or press Reset all keys."),
];

/// Every view string id shipped in v1.
pub const IDS: &[&str] = &[
    "popup.colour_opaque",
    "popup.colour_alpha",
    "popup.fact_size",
    "popup.size_bytes",
    "popup.size_kilobytes",
    "popup.size_megabytes",
    "popup.fact_formats",
    "popup.fact_copied",
    "popup.fact_last_used",
    "popup.fact_source",
    "popup.fact_text",
    "popup.characters",
    "popup.characters_one",
    "popup.lines",
    "popup.lines_one",
    "popup.age_now",
    "popup.age_minutes",
    "popup.age_minutes_one",
    "popup.age_hours",
    "popup.age_hours_one",
    "popup.age_days",
    "popup.age_days_one",
    "popup.search_hint",
    "popup.searching",
    "popup.fuzzy_fallback",
    "popup.invalid_regex",
    "config.popup_search_mode",
    "config.popup_search_fuzzy_fallback",
    "popup.no_results",
    "popup.results",
    "popup.results_one",
    "popup.skip_next_armed",
    "popup.clear_clipboard",
    "popup.clipboard_cleared",
    "popup.clipboard_changed",
    "popup.clipboard_not_cleared",
    "skip.private",
    "skip.pattern",
    "skip.strict",
    "skip.blank",
    "skip.short",
    "skip.app",
    "skip.skip_next",
    "popup.result_page",
    "popup.results_end",
    "popup.previous_page",
    "popup.empty",
    "popup.loading",
    "popup.history_error",
    "popup.history_preparing",
    "popup.file_search_incomplete",
    "popup.history_metadata",
    "popup.first_page",
    "popup.next_page",
    "popup.history_end",
    "popup.count",
    "popup.count_one",
    "popup.paused",
    "popup.degraded",
    "popup.offline",
    "popup.hotkey_conflict",
    "popup.paste_ok",
    "popup.paste_blocked",
    "paste.manual",
    "config.paste_program",
    "config.paste_empty_program",
    "config.paste_precedence",
    "config.paste_add",
    "config.paste_remove",
    "config.paste_ctrl_v",
    "config.paste_ctrl_shift_v",
    "config.paste_shift_insert",
    "config.paste_type",
    "config.paste_none",
    "paste.press_ctrl_v",
    "popup.delete_confirm",
    "popup.selected",
    "popup.paste_together",
    "popup.paste_queue",
    "popup.paste_queue_unset",
    "popup.queue_left",
    "popup.queue_cancel",
    "popup.delete_selected",
    "popup.delete_selected_title",
    "popup.delete_selected_yes",
    "popup.delete_selected_cancel",
    "popup.paste_together_picture",
    "popup.several_daemon_old",
    "popup.clip_set",
    "popup.show_qr",
    "popup.paste_as",
    "popup.paste_as_daemon_old",
    "popup.transform_plain",
    "popup.transform_trim",
    "popup.transform_upper",
    "popup.transform_lower",
    "popup.transform_title",
    "popup.transform_sentence",
    "popup.transform_one_line",
    "popup.transform_no_blank_lines",
    "popup.qr_title",
    "popup.qr_close",
    "popup.qr_loading",
    "popup.qr_no_text",
    "popup.qr_too_long",
    "popup.qr_error",
    "popup.qr_daemon_old",
    "popup.qr_small",
    "popup.make_permanent",
    "popup.make_permanent_title",
    "popup.make_permanent_group",
    "popup.make_permanent_name",
    "popup.make_permanent_save",
    "popup.make_permanent_cancel",
    "popup.make_permanent_group_default",
    "popup.edit",
    "popup.edit_heading",
    "popup.edit_title",
    "popup.edit_text",
    "popup.edit_save",
    "popup.edit_cancel",
    "popup.edit_loading",
    "popup.edit_gone",
    "popup.edit_no_text",
    "popup.edit_files",
    "popup.edit_too_long",
    "popup.edit_formats",
    "popup.edit_conflict",
    "popup.edit_save_gone",
    "popup.pin",
    "popup.unpin",
    "popup.refresh",
    "popup.dismiss",
    "popup.show",
    "popup.delete",
    "popup.preview",
    "tray.show",
    "tray.permanents",
    "tray.more",
    "tray.copy_daemon_old",
    "tray.pause",
    "tray.resume",
    "tray.pause_1h",
    "tray.skip_next",
    "tray.cancel_queue",
    "tray.config",
    "tray.about",
    "tray.quit",
    "tray.paused_tip",
    "tray.tooltip",
    "app.offline_banner",
    "app.error",
    "app.config",
    "app.about",
    "config.monitor_format_limits",
    "config.monitor_format_limits_help",
    "skip.format_limit",
    "config.monitor_formats",
    "config.monitor_max_bytes",
    "config.monitor_drop_blank",
    "config.monitor_min_len",
    "config.monitor_scroll_lock_toggle",
    "config.monitor_office_picture_split",
    "config.monitor_office_picture_split_help",
    "config.monitor_ignores",
    "config.monitor_poll_ms",
    "config.monitor_capture_primary",
    "config.monitor_primary_debounce_ms",
    "config.history_max_images",
    "config.history_max_items",
    "config.history_max_store_bytes",
    "config.history_max_age_days",
    "config.history_dedupe_window",
    "config.popup_hotkey",
    "config.popup_placement",
    "config.popup_preview_width",
    "config.popup_preview_lines",
    "config.popup_dismiss_on_focus_loss",
    "config.popup_keys",
    "config.popup_paste_chords",
    "config.popup_unicode_limit",
    "config.popup_delivery_dwell_ms",
    "config.permanents_groups",
    "config.popup_layout",
    "config.popup_clips_per_set",
    "config.popup_plain_paste_hotkey",
    "config.popup_ignore_next_hotkey",
    "config.popup_queue_hotkey",
    "config.popup_hide_from_capture",
    "config.privacy_strict",
    "config.privacy_denylist",
    "config.privacy_ignore_patterns",
    "config.tray_enabled",
    "config.autostart_enabled",
    "config.updates_check",
    "update.available",
    "update.download",
    "update.notice",
    "update.notice_ok",
    "update.notice_off",
    "config.logging_level",
    "config.popup_delivery",
    "config.popup_restore_clipboard",
    "config.popup_put_back_after_delete",
    "config.popup_paste_and_select",
    "config.paste_select_unavailable",
    "config.popup_paste_separator",
    "separator.newline",
    "separator.blank_line",
    "separator.space",
    "separator.tab",
    "separator.comma",
    "separator.nothing",
    "config.title",
    "config.apply",
    "config.revert",
    "config.filter_hint",
    "config.tab_history",
    "config.tab_popup",
    "config.tab_tray",
    "config.tab_startup",
    "config.tab_privacy",
    "config.tab_advanced",
    "config.tab_permanent_clips",
    "config.tab_general",
    "config.tab_databases",
    "config.tab_about",
    "config.permanents_note",
    "config.desktop_confirms_hotkey",
    "config.hotkey_manual",
    "config.copy_command",
    "config.autostart_manual",
    "config.load_problems_pending",
    "config.load_problems_saved",
    "config.load_unreadable_pending",
    "config.load_unreadable_saved",
    "config.load_unreadable_permissions",
    "config.set_unconfirmed",
    "config.load_invalid",
    "config.load_link",
    "config.load_unwritable",
    "config.load_read_only",
    "config.load_backup_pending",
    "config.load_backup_saved",
    "config.non_atomic_note",
    "config.theme_dark",
    "config.theme_light",
    "config.font_scale",
    "config.profile_path",
    "config.purge_removed",
    "config.clear_history",
    "config.clear_history_confirm",
    "config.clear_history_yes",
    "config.clear_history_no",
    "config.backup_path",
    "config.backup_create",
    "config.backup_restore",
    "config.db_title",
    "config.db_size",
    "config.db_free",
    "config.db_schema",
    "config.db_clips",
    "config.db_read_only",
    "config.db_health_unknown",
    "config.db_health_ok",
    "config.db_health_corrupt",
    "config.db_refresh",
    "config.db_check",
    "config.db_compact",
    "config.db_compacted",
    "config.db_purged",
    "config.db_purged_one",
    "config.history_cleared",
    "config.history_cleared_one",
    "config.db_open_folder",
    "config.db_open_failed",
    "config.db_loading",
    "config.backup_saved",
    "config.restore_done",
    "config.restore_warning_config",
    "config.restore_warning_apply",
    "config.restore_warning_unavailable",
    "config.restore_warning_portable",
    "config.restore_warning_unknown",
    "config.logs_title",
    "config.logs_refresh",
    "config.logs_source",
    "config.about_version",
    "config.feedback_button",
    "config.feedback_note",
    "config.feedback_failed",
    "config.accesskit_note",
    "config.caps_title",
    "config.help_title",
    "config.invalid_value",
    "config.invalid_chord",
    "config.invalid_enum",
    "config.invalid_type",
    "config.unknown_key",
    "config.invalid_list",
    "config.invalid_pattern",
    "config.theme_label",
    "config.open_config",
    "config.close",
    "chord.reserved_windows",
    "chord.reserved_wayland",
    "chord.reserved_generic",
    "popup.kind_text",
    "popup.kind_image",
    "popup.kind_html",
    "popup.kind_file",
    "popup.kind_other",
    "perm.name",
    "perm.group",
    "perm.hotkey",
    "perm.body",
    "perm.new_clip",
    "perm.new_group",
    "perm.delete_clip",
    "perm.delete_group",
    "perm.delete_confirm",
    "perm.group_not_empty",
    "perm.save",
    "perm.cancel_edit",
    "perm.invalid_name",
    "perm.invalid_group",
    "perm.invalid_body",
    "perm.hotkey_conflict",
    "perm.hotkey_manual",
    "perm.copy_command",
    "perm.hotkey_note",
    "perm.immediate_note",
    "perm.empty_group",
    "perm.tab_history",
    "perm.exec_failed",
    "config.popup_middle_click",
    "config.popup_double_click",
    "action.none",
    "action.paste",
    "action.paste_into",
    "action.dismiss",
    "action.remove",
    "action.edit",
    "action.pin",
    "action.select",
    "action.refresh",
    "action.navigate_up",
    "action.navigate_down",
    "action.page_up",
    "action.page_down",
    "action.home",
    "action.end",
    "action.row",
    "action.group",
    "keys.moving",
    "keys.clip_actions",
    "keys.rows",
    "keys.groups",
    "keys.none",
    "keys.change",
    "keys.reset",
    "keys.reset_all",
    "keys.capture",
    "keys.unusable",
    "keys.reserved",
    "keys.typing",
    "keys.clipboard",
    "keys.popup_hotkey",
    "keys.plain_hotkey",
    "keys.ignore_next_hotkey",
    "keys.queue_hotkey",
    "keys.used",
    "keys.broken",
];

/// A normalised colour value for the popup row's hover tooltip.
#[must_use]
pub fn colour_value(rgba: [u8; 4]) -> String {
    let [red, green, blue, alpha] = rgba;
    let hex = if alpha == 255 {
        format!("{red:02X}{green:02X}{blue:02X}")
    } else {
        format!("{red:02X}{green:02X}{blue:02X}{alpha:02X}")
    };
    let alpha_value = (f64::from(alpha) / 255.0 * 100.0).round() / 100.0;
    text(if alpha == 255 {
        "popup.colour_opaque"
    } else {
        "popup.colour_alpha"
    })
    .replace("{hex}", &hex)
    .replace("{r}", &red.to_string())
    .replace("{g}", &green.to_string())
    .replace("{b}", &blue.to_string())
    .replace("{a}", &alpha_value.to_string())
}

/// Keep a cut row's full text above its normalised colour value.
#[must_use]
pub fn colour_tooltip(rgba: [u8; 4], preview: &str, cut: bool) -> String {
    let value = colour_value(rgba);
    if cut {
        format!("{preview}\n{value}")
    } else {
        value
    }
}

/// The name of the popup action that `popup.keys` calls `name`.
#[must_use]
pub fn popup_action(name: &str) -> String {
    if let Some(n) = name.strip_prefix("row_") {
        text("action.row").replace("{n}", n)
    } else if let Some(n) = name.strip_prefix("group_") {
        text("action.group").replace("{n}", n)
    } else {
        text(&format!("action.{name}")).to_string()
    }
}

/// The lines of a history row's tooltip, for what is known about the clip.
#[must_use]
pub fn clip_facts(facts: &ClipFacts, last_used_ms: i64, now_ms: i64) -> String {
    let mut lines = Vec::new();
    if let Some(bytes) = facts.bytes {
        lines.push(text("popup.fact_size").replace("{size}", &size(bytes)));
    }
    if !facts.formats.is_empty() {
        let mut names: Vec<&str> = Vec::new();
        for mime in &facts.formats {
            let name = format_name(mime);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        lines.push(text("popup.fact_formats").replace("{formats}", &names.join(", ")));
    }
    if let Some(created) = facts.created_ms {
        lines.push(text("popup.fact_copied").replace("{age}", &age(created, now_ms)));
    }
    lines.push(text("popup.fact_last_used").replace("{age}", &age(last_used_ms, now_ms)));
    if let Some(program) = &facts.source_app {
        lines.push(text("popup.fact_source").replace("{program}", program));
    }
    if let (Some(chars), Some(count)) = (facts.chars, facts.lines) {
        lines.push(
            text("popup.fact_text")
                .replace("{characters}", &counted("popup.characters", chars))
                .replace("{lines}", &counted("popup.lines", count)),
        );
    }
    lines.join("\n")
}

/// The plain words for a stored format, or its own name for one without.
/// Text may carry any charset, and Linux programs have older names for it.
fn format_name(mime: &str) -> &str {
    let id = match mime.split(';').next().unwrap_or(mime).trim() {
        "text/plain" | "UTF8_STRING" | "STRING" | "TEXT" => "popup.format_text",
        "text/html" => "popup.format_html",
        "text/rtf" | "application/rtf" => "popup.format_rtf",
        "image/png" => "popup.format_png",
        "text/uri-list" | "x-special/gnome-copied-files" => "popup.format_files",
        _ => return mime,
    };
    text(id)
}

/// A size in B, KB or MB of 1024, with one decimal above bytes.
#[allow(clippy::cast_precision_loss)] // One decimal is shown.
fn size(bytes: u64) -> String {
    let (id, size) = if bytes < 1024 {
        ("popup.size_bytes", bytes.to_string())
    } else if bytes < 1024 * 1024 {
        (
            "popup.size_kilobytes",
            format!("{:.1}", bytes as f64 / 1024.0),
        )
    } else {
        let megabytes = bytes as f64 / (1024.0 * 1024.0);
        ("popup.size_megabytes", format!("{megabytes:.1}"))
    };
    text(id).replace("{size}", &size)
}

/// How long before `now_ms` the time `then_ms` was, in whole units.
fn age(then_ms: i64, now_ms: i64) -> String {
    let minutes = now_ms.saturating_sub(then_ms).max(0) / 60_000;
    match minutes {
        0 => text("popup.age_now").to_string(),
        1..60 => counted("popup.age_minutes", minutes),
        60..1440 => counted("popup.age_hours", minutes / 60),
        _ => counted("popup.age_days", minutes / 1440),
    }
}

/// Look up the English text for an id, echoing unknown ids back.
#[must_use]
pub fn text(id: &str) -> &str {
    for (known, value) in ENTRIES {
        if *known == id {
            return value;
        }
    }
    id
}

/// `id` with `{count}` filled in; a count of one uses the `<id>_one` text.
#[must_use]
pub fn counted<N: std::fmt::Display>(id: &str, count: N) -> String {
    let count = count.to_string();
    let message = if count == "1" {
        text(&format!("{id}_one")).to_owned()
    } else {
        text(id).to_owned()
    };
    message.replace("{count}", &count)
}

#[cfg(test)]
mod tests {
    #[test]
    fn clip_facts_use_whole_ages_and_singular_forms() {
        let facts = super::ClipFacts {
            bytes: Some(3 * 1024 * 1024 / 2),
            created_ms: Some(0),
            chars: Some(1),
            lines: Some(2),
            ..super::ClipFacts::default()
        };
        assert_eq!(
            super::clip_facts(&facts, 86_400_000 - 1, 86_400_000),
            "Size: 1.5 MB\nCopied 1 day ago\nLast used just now\n1 character, 2 lines"
        );
        for (ago, age) in [
            (-5, "just now"),
            (59_999, "just now"),
            (60_000, "1 min ago"),
            (3_599_999, "59 min ago"),
            (3_600_000, "1 h ago"),
            (86_399_999, "23 h ago"),
            (2 * 86_400_000, "2 days ago"),
        ] {
            assert_eq!(super::age(0, ago), age, "{ago}");
        }
        for (bytes, shown) in [(1023, "1023 B"), (1024, "1.0 KB"), (1_048_576, "1.0 MB")] {
            assert_eq!(super::size(bytes), shown);
        }
    }

    #[test]
    fn clip_facts_name_the_formats_in_plain_words_once() {
        let formats = [
            "text/plain;charset=utf-8",
            "text/plain",
            "text/plain;charset=UTF-16LE",
            "UTF8_STRING",
            "STRING",
            "TEXT",
            "text/html",
            "text/rtf",
            "application/rtf",
            "image/png",
            "text/uri-list",
            "x-special/gnome-copied-files",
            "x-os/FooBar",
        ];
        let facts = super::ClipFacts {
            formats: formats.iter().map(ToString::to_string).collect(),
            ..super::ClipFacts::default()
        };
        assert_eq!(
            super::clip_facts(&facts, 0, 0),
            "Formats: Text, Formatted text (HTML), Formatted text (RTF), Picture (PNG), \
             Files, x-os/FooBar\nLast used just now"
        );
    }

    #[test]
    fn office_picture_split_help_names_the_gnome_window_class_and_program_file() {
        let message = super::text("config.monitor_office_picture_split_help");
        assert!(message.contains("window class"));
        assert!(message.contains("libreoffice-calc"));
        assert!(message.contains("soffice.bin"));
        assert!(message.contains("soffice on Windows and X11"));
        assert!(message.contains("soffice alone does not match on GNOME"));
        assert!(!message.contains("desktop id"));
    }

    #[test]
    fn file_search_status_does_not_promise_background_progress() {
        let message = super::text("popup.file_search_incomplete").to_lowercase();
        assert!(message.contains("incomplete") && message.contains("repair"));
        assert!(!message.contains("continues"));
    }
}
