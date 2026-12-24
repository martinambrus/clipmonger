use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;
use clipmonger_core::i18n::messages;
use clipmonger_ipc::{client::Client, proto::IpcError};
use serde_json::{json, Value};

#[derive(Subcommand)]
pub(super) enum ConfigCmd {
    /// Read all stored settings, or one dotted key.
    Get { key: Option<String> },
    /// Write the settings to a file, or to stdout for `-`.
    Export {
        file: PathBuf,
        /// Replace an existing file.
        #[arg(long)]
        overwrite: bool,
    },
    /// List what a settings file would change; with --yes, apply it.
    Import {
        file: PathBuf,
        /// Apply the listed changes.
        #[arg(long)]
        yes: bool,
    },
}

pub(super) fn run(client: &Client, cmd: &ConfigCmd) -> Result<ExitCode, IpcError> {
    match cmd {
        ConfigCmd::Get { key } => {
            let value = get(client, key.as_deref())?;
            println!("{value}");
            Ok(ExitCode::SUCCESS)
        }
        ConfigCmd::Export { file, overwrite } => export(client, file, *overwrite),
        ConfigCmd::Import { file, yes } => import(client, file, *yes),
    }
}

/// The daemon has its own working folder.
pub(super) fn absolute(path: &std::path::Path) -> Result<String, IpcError> {
    std::env::current_dir()
        .map_err(|error| IpcError::new("path", error.to_string()))?
        .join(path)
        .into_os_string()
        .into_string()
        .map_err(|_| IpcError::new("path", messages::text("cli.file_name_not_text").into()))
}

fn export(client: &Client, file: &std::path::Path, overwrite: bool) -> Result<ExitCode, IpcError> {
    if file.as_os_str() == "-" {
        let reply = client.call("config.export", json!({}))?;
        let text = reply["toml"].as_str().ok_or_else(|| {
            IpcError::new(
                "bad_response",
                messages::text("cli.export_no_settings").into(),
            )
        })?;
        std::io::stdout()
            .write_all(text.as_bytes())
            .map_err(|error| IpcError::new("write", error.to_string()))?;
    } else {
        client
            .call(
                "config.export",
                json!({"path": absolute(file)?, "overwrite": overwrite}),
            )
            .map_err(|mut error| {
                if error.code == "target_exists" {
                    error.message = messages::text("cli.target_exists").into();
                }
                error
            })?;
    }
    eprintln!("{}", messages::text("cli.export_warning"));
    Ok(ExitCode::SUCCESS)
}

fn import(client: &Client, file: &std::path::Path, yes: bool) -> Result<ExitCode, IpcError> {
    let path = absolute(file)?;
    let checked = client.call("config.import", json!({"path": path}))?;
    print_plan(&checked);
    if let Some(message) = unshown(&checked).next() {
        if yes {
            return Err(IpcError::new("too_large", message));
        }
        eprintln!("{}", messages::text("cli.nothing_changed_unshown"));
        return Ok(ExitCode::from(2));
    }
    if !yes {
        eprintln!("{}", messages::text("cli.nothing_changed"));
        return Ok(ExitCode::from(2));
    }
    let applied = client.call(
        "config.import",
        json!({"path": path, "dry_run": false, "digest": checked["digest"]}),
    )?;
    let changed = rows(&applied, "changes").len();
    println!("{}", messages::counted("cli.changed_settings", changed));
    Ok(ExitCode::SUCCESS)
}

pub(super) fn rows<'a>(reply: &'a Value, list: &str) -> &'a [Value] {
    reply[list].as_array().map_or(&[], Vec::as_slice)
}

/// The words for a reason the service names with a code.
pub(super) fn reason_words(reason: &str) -> &str {
    match reason {
        "unsafe" => messages::text("cli.why_unsafe"),
        other => other,
    }
}

/// Text from a settings file must not drive the terminal.
pub(super) fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The change of a list, entry by entry.
fn print_entries(change: &Value) {
    let key = printable(change["key"].as_str().unwrap_or_default());
    let id = if change["weakens"] == true {
        "cli.list_change_weakens"
    } else {
        "cli.list_change"
    };
    println!("{}", messages::filled(id, &[("key", &key)]));
    for (side, id) in [
        ("removed", "cli.entry_removed"),
        ("added", "cli.entry_added"),
    ] {
        for entry in rows(change, side) {
            let value = &entry["value"];
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            let mut text = printable(&text);
            if let Some(at) = entry["at"].as_u64() {
                let values: [(&str, &dyn std::fmt::Display); 2] = [("entry", &text), ("at", &at)];
                text = messages::filled("cli.entry_at", &values);
            }
            println!("  {}", messages::filled(id, &[("entry", &text)]));
        }
    }
    let hidden = change["hidden"].as_u64().unwrap_or(0);
    if hidden > 0 {
        println!("  {}", messages::counted("cli.entries_hidden", hidden));
    } else if rows(change, "added").is_empty() && rows(change, "removed").is_empty() {
        println!("  {}", messages::text("cli.order_only"));
    }
}

/// Why the settings of `reply` cannot be applied: one line for each setting
/// whose change it does not show in full.
pub(super) fn unshown(reply: &Value) -> impl Iterator<Item = String> + '_ {
    rows(reply, "unshown").iter().map(|key| {
        let key = printable(key.as_str().unwrap_or_default());
        messages::filled("cli.unshown", &[("key", &key)])
    })
}

pub(super) fn print_plan(reply: &Value) {
    let text = |value: &Value| printable(value.as_str().unwrap_or_default());
    let shown = |value: &Value| {
        if value.is_null() {
            messages::text("cli.not_set").to_string()
        } else {
            printable(&value.to_string())
        }
    };
    for change in rows(reply, "changes") {
        if change.get("added").is_some() {
            print_entries(change);
            continue;
        }
        let (key, old, new) = (
            text(&change["key"]),
            shown(&change["old"]),
            shown(&change["new"]),
        );
        if change["weakens"] == true {
            let values: [(&str, &dyn std::fmt::Display); 3] =
                [("key", &key), ("old", &old), ("new", &new)];
            println!("{}", messages::filled("cli.change_weakens", &values));
        } else {
            println!("{key}: {old} -> {new}");
        }
    }
    for (list, id) in [
        ("ignored", "cli.note_ignored"),
        ("refused", "cli.note_refused"),
    ] {
        for note in rows(reply, list) {
            let (key, reason) = (text(&note["key"]), text(&note["reason"]));
            let reason = reason_words(&reason);
            let values: [(&str, &dyn std::fmt::Display); 2] = [("key", &key), ("reason", &reason)];
            println!("{}", messages::filled(id, &values));
        }
    }
    for key in rows(reply, "env_skipped") {
        let key = text(key);
        println!("{}", messages::filled("cli.env_skipped", &[("key", &key)]));
    }
    if rows(reply, "changes").is_empty() {
        println!("{}", messages::text("cli.no_change"));
    }
    if let Some(clips) = reply["removes_clips"].as_u64().filter(|clips| *clips > 0) {
        println!("{}", messages::counted("cli.removes_clips", clips));
    }
    for message in unshown(reply) {
        println!("{message}");
    }
}

pub(super) fn get(client: &Client, key: Option<&str>) -> Result<Value, IpcError> {
    let result = client.call("config.get", json!({"key":key}))?;
    let value = result
        .get("config")
        .cloned()
        .ok_or_else(|| IpcError::new("bad_response", messages::text("cli.get_no_value").into()))?;
    let Some(key) = key.filter(|key| !key.is_empty()) else {
        warn(&result);
        return Ok(value);
    };
    // Only the full reply says what went wrong while loading config.toml.
    let full = client.call("config.get", json!({}));
    if let Ok(full) = &full {
        warn(full);
    }
    // The existing IPC contract uses null for both unknown keys and nullable
    // settings. Consult the full object only when that distinction is needed.
    if value.is_null() {
        let full = full?;
        let found = key
            .split('.')
            .try_fold(&full["config"], |value, part| value.get(part));
        if found.is_none() {
            return Err(IpcError::new(
                "unknown_key",
                messages::filled("cli.unknown_key", &[("key", &key)]),
            ));
        }
    }
    Ok(value)
}

/// Say on stderr what keeps the printed settings from matching config.toml.
fn warn(reply: &Value) {
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(String::from);
    for problem in reply["load_problems"].as_array().into_iter().flatten() {
        let (Some(key), Some(reason)) = (text(problem, "key"), text(problem, "reason")) else {
            continue;
        };
        if key == "config.toml" {
            let path = text(reply, "config_path").unwrap_or_else(|| "config.toml".into());
            let id = match reply["file_fallback"].as_str() {
                Some("last_good") => "cli.config_unloaded_last_good",
                Some("nothing") => "cli.config_unloaded_nothing",
                _ => "cli.config_unloaded",
            };
            let values: [(&str, &dyn std::fmt::Display); 2] =
                [("path", &path), ("reason", &reason)];
            eprintln!("{}", messages::filled(id, &values));
        } else {
            let values: [(&str, &dyn std::fmt::Display); 2] = [("key", &key), ("reason", &reason)];
            eprintln!("{}", messages::filled("cli.config_setting", &values));
        }
    }
    let blocked = match reply["save_blocked"].as_str() {
        Some("link") => Some("cli.save_blocked_link"),
        Some("invalid") => Some("cli.save_blocked_invalid"),
        Some("read_only") => Some("cli.save_blocked_read_only"),
        Some("unwritable") => Some("cli.save_blocked_unwritable"),
        Some("unreadable") => Some("cli.save_blocked_unreadable"),
        _ => None,
    };
    if let Some(id) = blocked {
        eprintln!("{}", messages::text(id));
    }
    if let Some(name) = text(reply, "broken_backup") {
        eprintln!(
            "{}",
            messages::filled("cli.broken_backup", &[("name", &name)])
        );
    }
    if reply["warned_newer_version"] == true {
        eprintln!("{}", messages::text("cli.newer_config"));
    }
}
