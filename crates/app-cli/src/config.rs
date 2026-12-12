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
    // The existing IPC contract uses null for both unknown keys and nullable
    // settings. Consult the full object only when that distinction is needed.
    if let Some(key) = key.filter(|key| !key.is_empty() && value.is_null()) {
        let full = client.call("config.get", json!({}))?;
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
