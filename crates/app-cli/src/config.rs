use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;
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
        .map_err(|_| IpcError::new("path", "the file name is not valid text".into()))
}

fn export(client: &Client, file: &std::path::Path, overwrite: bool) -> Result<ExitCode, IpcError> {
    if file.as_os_str() == "-" {
        let reply = client.call("config.export", json!({}))?;
        let text = reply["toml"].as_str().ok_or_else(|| {
            IpcError::new("bad_response", "config.export: missing settings".into())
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
                    error.message = "the file already exists; use --overwrite to replace it".into();
                }
                error
            })?;
    }
    eprintln!("warning: anyone who gets the exported file can read everything in it");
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
        eprintln!("nothing was changed");
        return Ok(ExitCode::from(2));
    }
    if !yes {
        eprintln!("nothing was changed; run with --yes to apply");
        return Ok(ExitCode::from(2));
    }
    let applied = client.call(
        "config.import",
        json!({"path": path, "dry_run": false, "digest": checked["digest"]}),
    )?;
    println!("changed {} settings", rows(&applied, "changes").len());
    Ok(ExitCode::SUCCESS)
}

pub(super) fn rows<'a>(reply: &'a Value, list: &str) -> &'a [Value] {
    reply[list].as_array().map_or(&[], Vec::as_slice)
}

/// The words for a reason the service names with a code.
pub(super) fn reason_words(reason: &str) -> &str {
    match reason {
        "unsafe" => "would take a typing or clipboard key",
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
fn print_entries(change: &Value, mark: &str) {
    let key = printable(change["key"].as_str().unwrap_or_default());
    println!("{key}:{mark}");
    for side in ["removed", "added"] {
        for entry in rows(change, side) {
            let value = &entry["value"];
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            let place = entry["at"]
                .as_u64()
                .map_or_else(String::new, |at| format!(" (position {at})"));
            println!("  {side}: {}{place}", printable(&text));
        }
    }
    let hidden = change["hidden"].as_u64().unwrap_or(0);
    if hidden > 0 {
        println!("  {hidden} more entries are not shown");
    } else if rows(change, "added").is_empty() && rows(change, "removed").is_empty() {
        println!("  only the order changes");
    }
}

/// Why the settings of `reply` cannot be applied: one line for each setting
/// whose change it does not show in full.
pub(super) fn unshown(reply: &Value) -> impl Iterator<Item = String> + '_ {
    rows(reply, "unshown").iter().map(|key| {
        format!(
            "{} is too long to show, so this file cannot be applied. \
             Shorten it or set it by hand.",
            printable(key.as_str().unwrap_or_default())
        )
    })
}

pub(super) fn print_plan(reply: &Value) {
    let text = |value: &Value| printable(value.as_str().unwrap_or_default());
    let shown = |value: &Value| {
        if value.is_null() {
            "(not set)".to_string()
        } else {
            printable(&value.to_string())
        }
    };
    for change in rows(reply, "changes") {
        let mark = if change["weakens"] == true {
            "  [weakens privacy]"
        } else {
            ""
        };
        if change.get("added").is_some() {
            print_entries(change, mark);
            continue;
        }
        println!(
            "{}: {} -> {}{mark}",
            text(&change["key"]),
            shown(&change["old"]),
            shown(&change["new"])
        );
    }
    for (list, what) in [("ignored", "ignored"), ("refused", "refused")] {
        for note in rows(reply, list) {
            let reason = text(&note["reason"]);
            let reason = reason_words(&reason);
            println!("{what}: {} ({reason})", text(&note["key"]));
        }
    }
    for key in rows(reply, "env_skipped") {
        println!("skipped, set by the environment: {}", text(key));
    }
    if rows(reply, "changes").is_empty() {
        println!("no setting would change");
    }
    if let Some(clips) = reply["removes_clips"].as_u64().filter(|clips| *clips > 0) {
        println!("applying removes {clips} clips");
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
        .ok_or_else(|| IpcError::new("bad_response", "config.get: missing config value".into()))?;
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
                format!("unknown config key: {key}"),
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
            let effect = match reply["file_fallback"].as_str() {
                Some("last_good") => "the last readable settings are in use",
                Some("nothing") => "no copies are stored until it is fixed",
                _ => "all settings use their defaults",
            };
            let path = text(reply, "config_path").unwrap_or_else(|| "config.toml".into());
            eprintln!("warning: {path} could not be loaded ({reason}); {effect}");
        } else {
            eprintln!("warning: config.toml setting {key}: {reason}");
        }
    }
    let blocked = match reply["save_blocked"].as_str() {
        Some("link") => Some("config.toml is a link"),
        Some("invalid") => Some("config.toml is not a normal file"),
        Some("read_only") => Some("config.toml is read-only"),
        Some("unwritable") => Some("config.toml could not be opened for writing"),
        Some("unreadable") => Some("config.toml cannot be read"),
        _ => None,
    };
    if let Some(why) = blocked {
        eprintln!("warning: changes cannot be saved: {why}");
    }
    if let Some(name) = text(reply, "broken_backup") {
        eprintln!("warning: the original config.toml was saved as {name}");
    }
    if reply["warned_newer_version"] == true {
        eprintln!("warning: config.toml was written by a newer version of Clipmonger");
    }
}
