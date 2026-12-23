//! The layout of the export ZIP: fixed entry names and the manifest.

use serde::{Deserialize, Serialize};

/// Says what the file holds.
pub const MANIFEST_ENTRY: &str = "manifest.toml";
/// History records, one JSON object per line.
pub const HISTORY_ENTRY: &str = "history.jsonl";
/// Group and permanent records, one JSON object per line.
pub const PERMANENTS_ENTRY: &str = "permanents.jsonl";
/// Settings as TOML.
pub const SETTINGS_ENTRY: &str = "settings.toml";

/// The manifest's `format` value.
pub const FORMAT_NAME: &str = "clipmonger-export";
/// The manifest's `format_version` value.
pub const FORMAT_VERSION: u32 = 1;

/// Content of [`MANIFEST_ENTRY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub format_version: u32,
    pub app_version: String,
    pub created_ms: i64,
    /// Number of history records.
    pub history: u64,
    /// Number of permanent records.
    pub permanents: u64,
    /// Names of the exported groups.
    pub groups: Vec<String>,
    /// Whether [`SETTINGS_ENTRY`] is present.
    pub settings: bool,
    /// Whether history records name the program each clip came from.
    pub sources: bool,
}
