//! Typed errors for `clipmonger-core`. Never carry clip payloads.

use thiserror::Error;

/// Backend failure kind (seg-02 S5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BackendKind {
    Unavailable,
    Denied,
    Timeout,
    TooLarge,
    Unsupported,
    Io,
    Internal,
}

/// Core error type.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Backend-mapped failure. `message` holds metadata only, never payloads.
    #[error("backend {backend} {kind:?}: {message}")]
    Backend {
        backend: String,
        kind: BackendKind,
        message: String,
    },
    /// Newer schema opened by older code: clean refusal, zero writes.
    #[error("downgrade refused: found schema {found}, code supports {expected}")]
    DowngradeRefused { found: i64, expected: i64 },
    /// Migration failure: rolled back into read-only recovery.
    #[error("migration to version {version} failed: {message}")]
    MigrationFailed { version: u32, message: String },
    /// Verified corruption: DB preserved aside, never silently dropped.
    #[error("corrupt store: {message}")]
    Corrupt { message: String },
    /// Payload over the applicable cap; stored as metadata-only stub.
    #[error("too large: {message}")]
    TooLarge { message: String },
    /// Format or operation not supported on this backend.
    #[error("unsupported: {message}")]
    Unsupported { message: String },
    /// Config parse/validation failure.
    #[error("config: {message}")]
    Config { message: String },
    /// The history is encrypted and no key was given.
    #[error("the history is encrypted and locked")]
    Locked,
    /// The files of the profile do not belong together: nothing was changed.
    #[error("the history was not opened: {reason}")]
    Refused {
        reason: crate::store_files::RefusedReason,
    },
    /// The key does not open the encrypted history.
    #[error("wrong key or damaged history")]
    WrongKey,
    /// An encrypted backup was to be restored without its passphrase.
    #[error("the backup is encrypted and needs its passphrase")]
    PassphraseRequired,
    /// The passphrase does not open the backup.
    #[error("wrong passphrase")]
    WrongPassphrase,
    /// I/O failure.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl CoreError {
    /// Machine-readable code for IPC serialization.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Backend { .. } => "backend",
            Self::DowngradeRefused { .. } => "downgrade_refused",
            Self::MigrationFailed { .. } => "migration_failed",
            Self::Corrupt { .. } => "corrupt",
            Self::TooLarge { .. } => "too_large",
            Self::Unsupported { .. } => "unsupported",
            Self::Config { .. } => "config",
            Self::Locked => "locked",
            Self::Refused { .. } => "history_refused",
            Self::WrongKey => "wrong_key",
            Self::PassphraseRequired => "passphrase_required",
            Self::WrongPassphrase => "wrong_passphrase",
            Self::Io(_) => "io",
        }
    }
}
