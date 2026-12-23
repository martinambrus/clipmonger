use clap::Subcommand;
use clipmonger_ipc::{client::Client, proto::IpcError};
use serde_json::{json, Value};

#[derive(Subcommand)]
pub(super) enum ConfigCmd {
    /// Read all stored settings, or one dotted key.
    Get { key: Option<String> },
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
            eprintln!(
                "warning: config.toml could not be loaded ({reason}); \
                 all settings use their defaults"
            );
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
