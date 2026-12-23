//! Export of clips, permanent clips and settings to a file that another
//! computer or person can import. The file is readable by anyone who gets
//! it. [`record`] is the line format both directions share, with the caps an
//! import enforces. Imports also read the database of `ArsClip`.

pub mod archive;
mod arsclip;
pub mod atomic;
pub mod export;
pub mod import;
pub(crate) mod merge;
pub mod record;
pub mod source;

use crate::CoreError;

/// Why a transfer did not happen. Never carries clip content.
#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    /// The target file exists and overwriting was not allowed.
    #[error("the file already exists")]
    TargetExists,
    /// The progress callback asked to stop.
    #[error("cancelled")]
    Cancelled,
    /// Settings have no place in a JSON Lines file.
    #[error("settings can only be exported to a ZIP file")]
    SettingsNeedZip,
    /// The settings text is larger than an import accepts.
    #[error("the settings are too large to export")]
    SettingsTooLarge,
    /// A requested permanent group does not exist.
    #[error("no permanent group named {0:?}")]
    UnknownGroup(String),
    /// The file is neither an export ZIP nor JSON Lines.
    #[error("not a Clipmonger export file")]
    NotAnExport,
    /// The file is a backup, which restores a whole profile.
    #[error("this is a backup: use Restore")]
    IsBackup,
    /// A folder or archive holds more than one `ArsClip` database.
    #[error("there are several ArsClip databases ({0}): choose one of the files")]
    SeveralDatabases(String),
    /// The file is of a format this version does not read.
    #[error("the file is of a newer format")]
    NewerFormat,
    /// The archive is damaged or holds something an export never does.
    #[error("the file is refused: {0}")]
    BadFile(&'static str),
    /// The file is not the one that was planned.
    #[error("the file changed since it was checked")]
    Changed,
    /// Large items cannot be written safely.
    #[error("the content files are in use or cannot be locked")]
    BlobLock,
    /// The store or the file system failed.
    #[error(transparent)]
    Core(#[from] CoreError),
}

impl From<std::io::Error> for TransferError {
    fn from(error: std::io::Error) -> Self {
        Self::Core(CoreError::Io(error))
    }
}
