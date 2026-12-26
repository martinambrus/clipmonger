//! What a profile gets when it is used for the first time.

use std::path::Path;

use clipmonger_core::{
    config_stage::ConfigStage,
    runtime_log::{global_emit, Role, Severity},
    settings_transfer::NEW_PROFILE_CONFIG,
    store_files::{ENCRYPTED_DB, KEY_FILE},
};

/// What a used profile has at least one of.
const TRACES: [&str; 5] = [
    "clipstore.sqlite3",
    "config.toml",
    "config.toml.last-good",
    KEY_FILE,
    ENCRYPTED_DB,
];

/// Whether `profile` was never used. Ask before the store is opened.
#[must_use]
pub fn is_new(profile: &Path) -> bool {
    // A dangling link is the user's doing, so it counts too.
    TRACES.iter().all(|name| {
        std::fs::symlink_metadata(profile.join(name))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Save the settings a new profile starts with. A failure is logged: the
/// daemon runs as well without them.
pub fn save_settings(profile: &Path) {
    let saved = ConfigStage::create(&profile.join("config.toml"), NEW_PROFILE_CONFIG.as_bytes())
        .and_then(ConfigStage::commit);
    if let Err(error) = saved {
        let code = error.raw_os_error().unwrap_or(0).to_string();
        let _ = global_emit(
            Role::Daemon,
            Severity::Warn,
            "startup.new_profile_settings_failed",
            &[("class", "io"), ("code", &code)],
        );
    }
}
