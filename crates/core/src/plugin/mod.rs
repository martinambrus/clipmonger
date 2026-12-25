//! What a plugin folder is: the daemon runs third-party programs from
//! `<profile>/plugins/<id>/`, so everything about such a folder is decided here.

mod folder;
mod locale;
mod manifest;
mod permission;

use std::path::PathBuf;

pub use folder::{discover, fingerprint, inspect, install, remove, snapshot, Snapshot};
pub use locale::messages;
pub use manifest::{parse_manifest, valid_id, Manifest};
pub use permission::Permission;

/// Why a folder is not a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    BadManifest,
    UnknownCapability,
    BadId,
    IdMismatch,
    Entrypoint,
    Link,
    TooLarge,
    TooManyFiles,
    BadLocale,
    Unreadable,
}

impl Problem {
    /// The word for this in replies and listings.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::BadManifest => "bad_manifest",
            Self::UnknownCapability => "unknown_capability",
            Self::BadId => "bad_id",
            Self::IdMismatch => "id_mismatch",
            Self::Entrypoint => "entrypoint",
            Self::Link => "link",
            Self::TooLarge => "too_large",
            Self::TooManyFiles => "too_many_files",
            Self::BadLocale => "bad_locale",
            Self::Unreadable => "unreadable",
        }
    }
}

/// A folder that passed every check.
#[derive(Debug, Clone)]
pub struct Package {
    pub manifest: Manifest,
    /// Absolute.
    pub entrypoint: PathBuf,
}

/// Why [`install`] changed nothing.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("a plugin with this id is installed")]
    Exists,
    #[error("not a plugin: {}", .0.code())]
    Invalid(Problem),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<Problem> for InstallError {
    fn from(problem: Problem) -> Self {
        Self::Invalid(problem)
    }
}

/// A plugin's text made safe to show as one line: nothing that breaks the
/// line, turns its direction or is not seen, and at most `max_chars`.
#[must_use]
pub fn plain(text: &str, max_chars: usize) -> String {
    let shown: String = text.chars().filter(|&c| !unseen(c)).collect();
    let cut: String = shown.trim().chars().take(max_chars).collect();
    cut.trim_end().to_string()
}

/// Control, format and line-separator characters, and those drawn as nothing.
fn unseen(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
            | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{115f}' | '\u{1160}' | '\u{180e}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
            | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e01ef}')
}
