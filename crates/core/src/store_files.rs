//! The files that make up the history of a profile, and what state they are in.
//!
//! An encrypted history lives in [`ENCRYPTED_DB`] with its key in [`KEY_FILE`].
//! [`PLAIN_DB`] then holds a stub with a schema version no release reads, so
//! that an older version refuses the profile instead of starting a plaintext
//! history in it.

use std::fmt;
use std::fs;
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use rusqlite::OpenFlags;

use crate::store::convert::{self, Direction};
use crate::store::fsync_dir;
use crate::{db_open, CoreError};

/// The plaintext history, or the stub of an encrypted one.
pub const PLAIN_DB: &str = "clipstore.sqlite3";
/// The encrypted history.
pub const ENCRYPTED_DB: &str = "clipstore.enc.sqlite3";
/// The data key of the encrypted history, wrapped by the passphrase.
pub const KEY_FILE: &str = "clipstore.key";
/// The journal of a conversion that is running or was cut off.
pub const CONVERT_JOURNAL: &str = "clipstore.convert";
/// The permanent hotkeys of an encrypted history, without names.
pub const HOTKEY_FILE: &str = "clipstore.hotkeys";
/// There when the data key is also in the system keychain.
pub const KEYCHAIN_MARKER: &str = "clipstore.keychain";

const STUB_NEW: &str = "clipstore.stub.new";
/// `CLMK`.
const STUB_APPLICATION_ID: u32 = 0x434C_4D4B;
const STUB_VERSION: u32 = 999_999;
/// A stub is two pages; a history of ours is far bigger than this. Without a
/// key file nothing above it is opened: closing a file drops the locks that
/// this process's own SQLite connections hold on it.
const STUB_MAX_BYTES: u64 = 16 * 1024;
const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const HEADER_LEN: usize = 100;

/// What [`inspect`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileState {
    /// No history yet.
    Fresh,
    /// The plaintext path, a damaged file included.
    Plain {
        /// An encrypted history without its key file lies beside it.
        stray_encrypted_file: bool,
    },
    /// The encrypted history, which needs its key.
    Encrypted {
        /// The file of the stub holds something that is not a database.
        damaged_plain_file: bool,
    },
    /// The files do not belong together: nothing may be opened or created.
    Refused(RefusedReason),
}

/// Why a profile is [`ProfileState::Refused`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedReason {
    HistoryFileMissing,
    KeyFileMissing,
    KeyAndHistoryMissing,
    /// A plaintext history and an encrypted one.
    TwoHistories,
    UnfinishedConversion,
}

impl fmt::Display for RefusedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::HistoryFileMissing => "the encrypted history file is missing",
            Self::KeyFileMissing => "the key file is missing",
            Self::KeyAndHistoryMissing => "the encrypted history and its key file are missing",
            Self::TwoHistories => "there is a plain and an encrypted history",
            Self::UnfinishedConversion => "a conversion was not finished",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlainFile {
    Absent,
    Empty,
    Stub,
    Database,
    Damaged,
}

/// What [`PLAIN_DB`] is, its header read whatever its size.
pub(crate) fn plain_kind(path: &Path) -> Result<PlainFile, CoreError> {
    plain_file(path, true)
}

/// The state of the history in `profile`. The only write: the stub of an
/// encrypted history is put back when its file is absent or empty.
///
/// # Errors
///
/// Returns an I/O error when the profile cannot be looked at, or when the stub
/// cannot be written.
pub fn inspect(profile: &Path) -> Result<ProfileState, CoreError> {
    use ProfileState::{Encrypted, Fresh, Plain, Refused};
    if exists(&profile.join(CONVERT_JOURNAL))? {
        // Only a switch that was made leaves a history to open while its
        // cleanup is still owed.
        match convert::committed_direction(profile) {
            Some(Direction::Decrypt)
                if matches!(plain_kind(&profile.join(PLAIN_DB))?, PlainFile::Database) =>
            {
                return Ok(Plain {
                    stray_encrypted_file: exists(&profile.join(ENCRYPTED_DB))?,
                });
            }
            Some(_) => {}
            None => return Ok(Refused(RefusedReason::UnfinishedConversion)),
        }
    }
    let key = exists(&profile.join(KEY_FILE))?;
    let encrypted = exists(&profile.join(ENCRYPTED_DB))?;
    if key && !encrypted {
        return Ok(Refused(RefusedReason::HistoryFileMissing));
    }
    let plain = plain_file(&profile.join(PLAIN_DB), key)?;
    Ok(match (key, encrypted, plain) {
        (false, false, PlainFile::Stub) => Refused(RefusedReason::KeyAndHistoryMissing),
        (false, false, PlainFile::Absent | PlainFile::Empty) => Fresh,
        // A damaged file may be a cut-off stub: a new history there would hide
        // the encrypted one.
        (false, true, found) if !matches!(found, PlainFile::Database) => {
            Refused(RefusedReason::KeyFileMissing)
        }
        (false, _, _) => Plain {
            stray_encrypted_file: encrypted,
        },
        (true, _, PlainFile::Database) => Refused(RefusedReason::TwoHistories),
        (true, _, found) => {
            if matches!(found, PlainFile::Absent | PlainFile::Empty) && !has_sidecar(profile)? {
                write_stub(profile)?;
            }
            Encrypted {
                damaged_plain_file: matches!(found, PlainFile::Damaged),
            }
        }
    })
}

fn exists(path: &Path) -> Result<bool, CoreError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(CoreError::Io(error)),
    }
}

/// Whether a WAL or journal with content lies beside [`PLAIN_DB`]: SQLite would
/// apply it to whatever takes that name.
pub(crate) fn has_sidecar(profile: &Path) -> Result<bool, CoreError> {
    for suffix in ["-wal", "-journal"] {
        match fs::symlink_metadata(profile.join(format!("{PLAIN_DB}{suffix}"))) {
            Ok(found) if found.len() > 0 => return Ok(true),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(CoreError::Io(error)),
        }
    }
    Ok(false)
}

/// What [`PLAIN_DB`] is, told from its header without SQLite.
fn plain_file(path: &Path, key: bool) -> Result<PlainFile, CoreError> {
    if !exists(path)? {
        return Ok(PlainFile::Absent);
    }
    // Only a plain file is opened: a pipe would wait for ever.
    let Some(found) = fs::metadata(path).ok().filter(fs::Metadata::is_file) else {
        return Ok(PlainFile::Damaged);
    };
    if found.len() == 0 {
        return Ok(PlainFile::Empty);
    }
    if !key && found.len() > STUB_MAX_BYTES {
        return Ok(PlainFile::Database);
    }
    let mut header = [0; HEADER_LEN];
    let read = fs::File::open(path).and_then(|mut file| file.read_exact(&mut header));
    if read.is_err() || !header.starts_with(SQLITE_MAGIC) {
        return Ok(PlainFile::Damaged);
    }
    let number = |at: usize| {
        u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    Ok(
        if number(68) == STUB_APPLICATION_ID && number(60) == STUB_VERSION {
            PlainFile::Stub
        } else {
            PlainFile::Database
        },
    )
}

/// Put the stub at [`PLAIN_DB`], where there is nothing or an empty file.
pub(crate) fn write_stub(profile: &Path) -> Result<(), CoreError> {
    let new = build_stub(profile)?;
    let target = profile.join(PLAIN_DB);
    match fs::symlink_metadata(&target) {
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Ok(found) if found.is_file() && found.len() == 0 => {}
        Ok(_) => {
            let _ = fs::remove_file(&new);
            return Err(CoreError::Io(ErrorKind::AlreadyExists.into()));
        }
        Err(error) => return Err(CoreError::Io(error)),
    }
    fs::rename(&new, &target).map_err(CoreError::Io)?;
    fsync_dir(profile).map_err(CoreError::Io)
}

/// A finished, synced stub under its temporary name.
pub(crate) fn build_stub(profile: &Path) -> Result<PathBuf, CoreError> {
    let new = profile.join(STUB_NEW);
    match fs::remove_file(&new) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(CoreError::Io(error)),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    drop(options.open(&new).map_err(CoreError::Io)?);
    // SQLite's text is not passed on: it can name paths.
    let failed = |_: rusqlite::Error| CoreError::Io(std::io::Error::other("stub not written"));
    let conn = db_open::open(&new, OpenFlags::SQLITE_OPEN_READ_WRITE, None).map_err(failed)?;
    conn.execute_batch(&format!(
        "PRAGMA journal_mode=DELETE;
         BEGIN;
         PRAGMA application_id={STUB_APPLICATION_ID};
         PRAGMA user_version={STUB_VERSION};
         CREATE TABLE note(text TEXT NOT NULL);
         INSERT INTO note VALUES('The clipboard history of this profile is encrypted.');
         COMMIT;"
    ))
    .map_err(failed)?;
    conn.close().map_err(|(_, error)| failed(error))?;
    fs::OpenOptions::new()
        .write(true)
        .open(&new)
        .and_then(|file| file.sync_all())
        .map_err(CoreError::Io)?;
    Ok(new)
}
