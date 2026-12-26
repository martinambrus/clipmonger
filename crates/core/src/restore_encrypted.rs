//! Backup and restore where either side is encrypted.
//!
//! The result is encrypted if either side is. A profile that is encrypted
//! keeps its key: the archive's history is rewritten under that key inside
//! the restore stage, and nothing plain is left there when the first file of
//! the profile moves. A plain or new profile takes the archive's key, and is
//! switched the way turning encryption on is: through the conversion journal,
//! with the stub as the commit.

use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::{
    check_no_sidecars, check_nothing_in_the_way, compare, create_private, export, finish,
    inline_blobs, remove_if_there, roll_back, sync_file, ConvertError, Direction, Journal,
    Recovery, DB_SUFFIXES,
};
use crate::key_file::{self, DataKey, KeyFileError, SecretString};
#[cfg(test)]
use crate::store::check_restore_fault;
use crate::store::{
    check_components, check_database_digest, db_err, fsync_dir, preserve_aside, quick_check,
    validate_config_in_profile, validate_db_keys, PreparedRestore, RestoreFailure, Store,
};
use crate::store_files::{build_stub, plain_kind, PlainFile, ENCRYPTED_DB, KEY_FILE, PLAIN_DB};
use crate::{db_open, CoreError};

/// The history under its new key, until it takes its name in the stage.
const REKEYED: &str = "clipstore.rekey.sqlite3";
const MANIFEST: &str = "manifest.toml";
const CONFIG: &str = "config.toml";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const MAX_KEY_BYTES: u64 = 64 * 1024;

/// How the result of a restore gets to be encrypted.
pub(in crate::store) enum Keyed {
    /// The profile is encrypted and keeps its key.
    Into(DataKey),
    /// The profile is plain or new and takes the archive's key.
    Adopt(DataKey),
}

#[cfg(test)]
fn fault(step: super::Step) -> Result<(), CoreError> {
    super::check_fault(step).map_err(core_error)
}

macro_rules! fault {
    ($step:ident) => {{
        #[cfg(test)]
        {
            fault(super::Step::$step)
        }
        #[cfg(not(test))]
        {
            Ok::<(), CoreError>(())
        }
    }};
}

fn core_error(error: ConvertError) -> CoreError {
    match error {
        ConvertError::Core(error) => error,
        ConvertError::Mismatch(what) => CoreError::Corrupt {
            message: format!("the restored copy does not match the archive: {what}"),
        },
        ConvertError::DamagedPictures { .. } => CoreError::Corrupt {
            message: "external blob failed verification".to_string(),
        },
        other => unsupported(&other.to_string()),
    }
}

fn unsupported(message: &str) -> CoreError {
    CoreError::Unsupported {
        message: message.to_string(),
    }
}

fn bad(message: &str) -> CoreError {
    CoreError::Config {
        message: message.to_string(),
    }
}

/// A cleanup still owed to a conversion has to run before a restore puts
/// files there that it would take for its own.
pub(in crate::store) fn settle_journal(profile: &Path) -> Result<(), CoreError> {
    match super::recover(profile)? {
        Recovery::Nothing | Recovery::RolledBack(_) => Ok(()),
        Recovery::Finished(_, done) if done.failed.is_empty() => Ok(()),
        _ => Err(unsupported(
            "a conversion of this history is not finished; restart and try again",
        )),
    }
}

fn read_entry(src: &Path, name: &str, cap: u64) -> Result<Option<Vec<u8>>, CoreError> {
    let file = fs::File::open(src)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| crate::store::zip_err(&e))?;
    let entry = match zip.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(crate::store::zip_err(&error)),
    };
    let mut bytes = Vec::new();
    entry.take(cap + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(unsupported("zip entry exceeds size cap"));
    }
    Ok(Some(bytes))
}

/// The data key of an encrypted backup, `None` for a plain one. Reads the
/// archive only, so that a refusal leaves the destination as it is.
pub(in crate::store) fn backup_key(
    src: &Path,
    passphrase: Option<&SecretString>,
) -> Result<Option<DataKey>, CoreError> {
    let manifest = read_entry(src, MANIFEST, MAX_MANIFEST_BYTES)?
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
    let encrypted = manifest.is_some_and(|m| {
        m.get("schema_version").and_then(toml::Value::as_integer) == Some(2)
            && m.get("encrypted").and_then(toml::Value::as_bool) == Some(true)
    });
    if !encrypted {
        return Ok(None);
    }
    let passphrase = passphrase.ok_or(CoreError::PassphraseRequired)?;
    let sealed = read_entry(src, KEY_FILE, MAX_KEY_BYTES)?
        .ok_or_else(|| bad("restore archive missing its key file"))?;
    key_file::open_sealed(&sealed, passphrase)
        .map(Some)
        .map_err(|error| match error {
            KeyFileError::WrongPassphrase => CoreError::WrongPassphrase,
            other => bad(&format!("restore archive: {other}")),
        })
}

/// A wrong current key must be found before it would seal the restored data.
pub(in crate::store) fn check_current_key(profile: &Path, key: &DataKey) -> Result<(), CoreError> {
    let db = profile.join(ENCRYPTED_DB);
    db_open::open(&db, OpenFlags::SQLITE_OPEN_READ_ONLY, Some(key))
        .and_then(|conn| {
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
        })
        .map(drop)
        .map_err(|error| {
            if error.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase) {
                CoreError::WrongKey
            } else {
                db_err(&error)
            }
        })
}

/// As adopting a key needs: nothing of an encrypted history in the profile.
pub(in crate::store) fn check_adoptable(profile: &Path) -> Result<(), CoreError> {
    check_nothing_in_the_way(profile).map_err(core_error)
}

/// Check an extracted encrypted backup with its own key.
pub(in crate::store) fn validate_encrypted(
    incoming: &Path,
    key: &DataKey,
) -> Result<Option<&'static str>, CoreError> {
    let text =
        fs::read_to_string(incoming.join(MANIFEST)).map_err(|_| bad("restore manifest missing"))?;
    let man: toml::Value =
        toml::from_str(&text).map_err(|e| bad(&format!("restore manifest invalid: {e}")))?;
    let db = incoming.join(ENCRYPTED_DB);
    if !db.is_file() || !incoming.join(KEY_FILE).is_file() {
        return Err(bad("restore archive missing the encrypted history"));
    }
    check_database_digest(&db, &man)?;
    let probe =
        db_open::open(&db, OpenFlags::SQLITE_OPEN_READ_ONLY, Some(key)).map_err(|e| db_err(&e))?;
    let version: i64 = probe
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| db_err(&e))?;
    if version != 1 {
        return Err(bad("restore database has unsupported user_version"));
    }
    if !quick_check(&probe).unwrap_or(false) || damaged_pages(&probe)? {
        return Err(CoreError::Corrupt {
            message: "restore database failed quick_check".to_string(),
        });
    }
    validate_db_keys(&probe)?;
    validate_config_in_profile(incoming, &man)
}

fn damaged_pages(conn: &Connection) -> Result<bool, CoreError> {
    conn.prepare("PRAGMA cipher_integrity_check")
        .and_then(|mut check| check.exists([]))
        .map_err(|e| db_err(&e))
}

/// Remove everything in the stage's `incoming` but the files named.
fn prune(incoming: &Path, keep: &[&str]) -> Result<(), CoreError> {
    for entry in fs::read_dir(incoming)? {
        let entry = entry?;
        if keep.iter().any(|name| entry.file_name() == *name) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Turn the extracted archive into what the install moves: the history under
/// the key it will have, and nothing else that holds content.
pub(in crate::store) fn stage(
    incoming: &Path,
    keyed: &Keyed,
    backup: Option<&DataKey>,
) -> Result<(), CoreError> {
    fault!(RestoreStaged)?;
    match keyed {
        Keyed::Adopt(_) => prune(incoming, &[ENCRYPTED_DB, KEY_FILE, CONFIG]),
        Keyed::Into(current) => {
            rekey(incoming, backup, current).map_err(core_error)?;
            fault!(RestoreBuilt)?;
            prune(incoming, &[REKEYED, CONFIG])?;
            fs::rename(incoming.join(REKEYED), incoming.join(ENCRYPTED_DB))?;
            fault!(RestorePruned)
        }
    }
}

/// Copy the extracted history, encrypted with `from` or plain, into a new one
/// keyed with `to`, and compare the two.
fn rekey(incoming: &Path, from: Option<&DataKey>, to: &DataKey) -> Result<(), ConvertError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    let source = incoming.join(if from.is_some() {
        ENCRYPTED_DB
    } else {
        PLAIN_DB
    });
    let new = incoming.join(REKEYED);
    drop(create_private(&new)?);
    // No temporary file may hold what is about to be encrypted.
    let open_source = || -> Result<Connection, rusqlite::Error> {
        let conn = db_open::open(&source, flags, from)?;
        conn.execute_batch("PRAGMA temp_store=MEMORY")?;
        Ok(conn)
    };
    export(&open_source()?, &new, &to.sql_literal())?;
    let blobs = incoming.join("blobs");
    let inlined: Option<HashSet<String>> = if from.is_none() {
        Some(inline_blobs(
            &db_open::open(&new, flags, Some(to))?,
            &blobs,
        )?)
    } else {
        None
    };
    {
        let plain = open_source()?;
        let copy = db_open::open(&new, flags, Some(to))?;
        if damaged_pages(&copy)? {
            return Err(ConvertError::Mismatch("integrity".to_string()));
        }
        compare(
            &plain,
            &copy,
            inlined.as_ref().map(|keys| (blobs.as_path(), keys)),
            &mut |_, _, _| {},
        )?;
    }
    sync_file(&new)?;
    Ok(())
}

/// Put the current history aside without taking its name away, so that one
/// rename replaces it.
fn keep(original: &Path, aside: &Path) -> Result<(), CoreError> {
    if fs::hard_link(original, aside).is_err() {
        // A file system without hard links.
        fs::copy(original, aside)?;
        sync_file(aside)?;
    }
    Ok(())
}

/// Leave the current encrypted history as one file, so that no journal of it
/// can be played into the file that takes its name.
fn close_history(profile: &Path, key: &DataKey) -> Result<(), CoreError> {
    let db = profile.join(ENCRYPTED_DB);
    let conn =
        db_open::open(&db, OpenFlags::SQLITE_OPEN_READ_WRITE, Some(key)).map_err(|e| db_err(&e))?;
    single_file(&conn).map_err(|e| db_err(&e))??;
    conn.close().map_err(|(_, e)| db_err(&e))?;
    for suffix in ["-wal", "-journal"] {
        if fs::metadata(profile.join(format!("{ENCRYPTED_DB}{suffix}"))).is_ok_and(|m| m.len() > 0)
        {
            return Err(unsupported("another program has the history open"));
        }
    }
    Ok(())
}

fn single_file(conn: &Connection) -> rusqlite::Result<Result<(), CoreError>> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    Ok(if busy == 0 && mode == "delete" {
        Ok(())
    } else {
        Err(unsupported("another program has the history open"))
    })
}

fn copy_key(key: &DataKey) -> Result<DataKey, CoreError> {
    DataKey::from_vec(key.expose().to_vec()).ok_or_else(|| unsupported("not a key"))
}

fn open_keyed(profile: &Path, key: &DataKey) -> Result<Store, CoreError> {
    let db = profile.join(ENCRYPTED_DB);
    Store::open_at(profile, &db, false, Some((copy_key(key)?, false)))
}

impl PreparedRestore {
    fn check_install(&self, names: &[&str]) -> Result<(), CoreError> {
        if fs::symlink_metadata(self.profile.join(crate::store_files::CONVERT_JOURNAL)).is_ok() {
            return Err(unsupported("a conversion of this history is not finished"));
        }
        check_components(&self.profile, names)?;
        if self.has_config {
            crate::config_stage::ConfigStage::check_target(&self.profile.join(CONFIG))?;
        }
        Ok(())
    }

    /// Replace the history and settings of an encrypted profile. Its key file
    /// and passphrase stay, and so does `blobs/`, which is not its own.
    #[allow(clippy::result_large_err)]
    pub(in crate::store) fn install_into_encrypted(
        mut self,
        key: &DataKey,
    ) -> Result<Store, RestoreFailure> {
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut installed: Vec<PathBuf> = Vec::new();
        let installing = (|| {
            let wal = format!("{ENCRYPTED_DB}-wal");
            let shm = format!("{ENCRYPTED_DB}-shm");
            let mut managed = vec![ENCRYPTED_DB, wal.as_str(), shm.as_str()];
            managed.extend(self.has_config.then_some(CONFIG));
            self.check_install(&managed)?;
            close_history(&self.profile, key)?;
            fault!(RestoreClosed)?;
            let names: Vec<&str> = [ENCRYPTED_DB]
                .into_iter()
                .chain(self.has_config.then_some(CONFIG))
                .collect();
            for (index, name) in names.iter().enumerate() {
                let original = self.profile.join(name);
                if fs::symlink_metadata(&original).is_ok() {
                    crate::store::restore_point!(crate::store::RestoreFault::OldMove(index))?;
                    keep(&original, &self.old_dir.join(name))?;
                }
                let _ = index;
            }
            fault!(RestoreKept)?;
            for (index, name) in names.iter().enumerate() {
                crate::store::restore_point!(crate::store::RestoreFault::NewMove(index))?;
                let target = self.profile.join(name);
                let replaces = fs::symlink_metadata(&target).is_ok();
                fs::rename(self.incoming.join(name), &target)?;
                if replaces {
                    moved.push((self.old_dir.join(name), target));
                } else {
                    installed.push(target);
                }
                fault!(RestoreSwapped)?;
                let _ = index;
            }
            installed.push(self.profile.join(&wal));
            installed.push(self.profile.join(&shm));
            crate::store::restore_point!(crate::store::RestoreFault::NewOpen)?;
            open_keyed(&self.profile, key)
        })();
        match installing {
            Ok(store) => {
                self.retire_stage();
                Ok(store)
            }
            Err(primary) => {
                let rollback = Self::rollback_moves(&mut moved, &mut installed).and_then(|()| {
                    crate::store::restore_point!(crate::store::RestoreFault::OldOpen)?;
                    open_keyed(&self.profile, key)
                });
                match rollback {
                    Ok(store) => Err(RestoreFailure {
                        error: primary,
                        store: Some(store),
                        recovery_dir: None,
                    }),
                    Err(recovery) => Err(self.unrecovered(&primary, &recovery)),
                }
            }
        }
    }

    /// Give a plain or new profile the archive's history, key file and
    /// passphrase. The stub over the plain history is the commit: before it
    /// the old history is whole, after it the plain data is cleaned away.
    #[allow(clippy::result_large_err)]
    pub(in crate::store) fn install_adopting(
        mut self,
        key: &DataKey,
    ) -> Result<Store, RestoreFailure> {
        let profile = self.profile.clone();
        let reopen = |error: CoreError| RestoreFailure {
            error,
            store: Store::open(&profile).ok(),
            recovery_dir: None,
        };
        let mut managed = vec![
            PLAIN_DB,
            "clipstore.sqlite3-wal",
            "clipstore.sqlite3-shm",
            "blobs",
        ];
        managed.extend(self.has_config.then_some(CONFIG));
        let ready = (|| {
            self.check_install(&managed)?;
            check_adoptable(&profile)?;
            settle_plain_source(&profile)?;
            fault!(RestoreSettled)?;
            Journal::create(&profile, Direction::Encrypt, &[]).map_err(core_error)
        })();
        let mut journal = match ready {
            Ok(journal) => journal,
            Err(error) => return Err(reopen(error)),
        };
        let switched = (|| {
            fs::rename(self.incoming.join(KEY_FILE), profile.join(KEY_FILE))?;
            fault!(RestoreKeyPlaced)?;
            fs::rename(self.incoming.join(ENCRYPTED_DB), profile.join(ENCRYPTED_DB))?;
            fsync_dir(&profile)?;
            fault!(RestoreHistoryPlaced)?;
            build_stub(&profile)?;
            check_no_sidecars(&profile).map_err(core_error)?;
            fault!(RestoreStubWritten)?;
            fs::rename(profile.join(super::STUB_NEW), profile.join(PLAIN_DB))?;
            Ok::<(), CoreError>(())
        })();
        if let Err(error) = switched {
            // Undone only if the plain history still has its name.
            if matches!(plain_kind(&profile.join(PLAIN_DB)), Ok(PlainFile::Database)) {
                roll_back(&profile, journal);
            } else {
                drop(journal);
            }
            return Err(reopen(error));
        }
        // The switch is made: nothing from here on can take it back.
        let settings = fault!(RestoreCommitted).and_then(|()| {
            if self.has_config {
                fs::rename(self.incoming.join(CONFIG), profile.join(CONFIG))?;
            }
            Ok(())
        });
        // The cleanup needs the restore lock for itself.
        self.cleanup = false;
        let _ = fs::remove_dir_all(&self.stage_root);
        let _ = self.lock.unlock();
        finish(&profile, &mut journal, &mut |_, _, _| {});
        drop(journal);
        let store = open_keyed(&profile, key).map_err(|error| RestoreFailure {
            error,
            store: None,
            recovery_dir: None,
        })?;
        match settings {
            Ok(()) => Ok(store),
            Err(error) => Err(RestoreFailure {
                error: unsupported(&format!(
                    "the history was restored, but its settings were not: {error}"
                )),
                store: Some(store),
                recovery_dir: None,
            }),
        }
    }
}

/// Leave the plain history as one file that the stub can replace. A profile
/// without one gets an empty one first: the recovery of a cut-off switch takes
/// a missing file for a history that someone removed.
fn settle_plain_source(profile: &Path) -> Result<(), CoreError> {
    let db = profile.join(PLAIN_DB);
    let healthy = match plain_kind(&db)? {
        PlainFile::Database => {
            let closed =
                db_open::open(&db, OpenFlags::SQLITE_OPEN_READ_WRITE, None).and_then(|conn| {
                    single_file(&conn)
                        .and_then(|done| conn.close().map(|()| done).map_err(|(_, e)| e))
                });
            match closed {
                Ok(done) => {
                    done?;
                    true
                }
                Err(error)
                    if matches!(
                        error.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::NotADatabase
                                | rusqlite::ErrorCode::DatabaseCorrupt
                        )
                    ) =>
                {
                    false
                }
                Err(error) => return Err(db_err(&error)),
            }
        }
        PlainFile::Damaged => false,
        PlainFile::Absent | PlainFile::Empty => return new_empty_history(profile),
        PlainFile::Stub => return Err(unsupported("the history is already encrypted")),
    };
    if healthy {
        return check_no_sidecars(profile).map_err(core_error);
    }
    // What cannot be read is kept beside the restored history.
    preserve_aside(profile, &db)?;
    for suffix in DB_SUFFIXES {
        remove_if_there(&profile.join(format!("{PLAIN_DB}{suffix}")))?;
    }
    new_empty_history(profile)
}

fn new_empty_history(profile: &Path) -> Result<(), CoreError> {
    match fs::remove_file(profile.join(PLAIN_DB)) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    Store::open(profile)?.close().map_err(|(_, error)| error)?;
    check_no_sidecars(profile).map_err(core_error)
}
