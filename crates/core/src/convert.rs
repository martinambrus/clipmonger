//! Turning the encryption of a history with data on and off.
//!
//! Both directions build a full copy beside the history, compare it with the
//! source and then switch with one rename over [`PLAIN_DB`], the commit. A
//! journal that stays locked while the conversion runs says which way it
//! goes, so that [`recover`] can remove the copy (before the commit) or finish
//! the cleanup (after it) without a passphrase.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::config::DbConfig;
use rusqlite::types::Value;
use rusqlite::{params, Connection, OpenFlags};

use super::{
    blobs_root_ok, erase_abandoned_backup_copies_in, fsync_dir, is_backup_dir_name,
    is_blob_temp_name, is_restore_stage_name, owned_by_current_user, parse_blob_key, restore_lock,
    restore_stage_is_expendable, safe_blob_read, Store, BACKUP_LOCK_NAME,
};
use crate::key_file::{self, DataKey, KeyFileError, SecretString};
use crate::store_files::{
    build_stub, has_sidecar, plain_kind, PlainFile, CONVERT_JOURNAL, ENCRYPTED_DB, HOTKEY_FILE,
    KEY_FILE, PLAIN_DB,
};
use crate::{db_open, CoreError};

const ENCRYPTED_NEW: &str = "clipstore.enc.sqlite3.new";
const KEY_NEW: &str = "clipstore.key.new";
/// What [`key_file::create`] writes before it renames to [`KEY_NEW`].
const KEY_NEW_NEW: &str = "clipstore.key.new.new";
const PLAIN_NEW: &str = "clipstore.plain.new";
const STUB_NEW: &str = "clipstore.stub.new";
const JOURNAL_NEW: &str = "clipstore.convert.new";
const AUDIT_LOG: &str = "audit.log";
const AUDIT_NEW: &str = "audit.log.new";
const DB_SUFFIXES: [&str; 4] = ["", "-wal", "-shm", "-journal"];
const COMMITTED: &str = "committed";
/// Turning off only: the copy is whole and about to replace the stub.
const SWITCHING: &str = "switching";
/// The switch announced by [`SWITCHING`] was given up.
const CANCELLED: &str = "cancelled";
/// A backup folder without a lock file is from a release that made none.
const UNLOCKED_BACKUP_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const SPARE_BYTES: u64 = 64 * 1024 * 1024;

/// Which way a conversion goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Encrypt,
    Decrypt,
}

/// What a conversion is doing, for a progress display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Copying,
    Verifying,
    CleaningUp,
}

/// Called with the phase, what is done and the total.
pub type Progress<'a> = dyn FnMut(Phase, u64, u64) + 'a;

/// What turning encryption on would work with. See [`plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub blob_bytes: u64,
    pub free_bytes: u64,
    pub needed_bytes: u64,
    /// Plain `clipstore.corrupt-*` copies; those the user agrees to are
    /// passed to [`encrypt`], which deletes them.
    pub corrupt_copies: Vec<String>,
    /// Plain backup ZIPs in the profile. They are never deleted.
    pub backups: Vec<String>,
    /// Restore folders that may hold the only copy of older data.
    pub restore_stages: Vec<String>,
}

/// What the cleanup after the commit left behind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleanup {
    /// Could not be removed: the journal stays and every start tries again.
    pub failed: Vec<String>,
    /// Plain data that is left on purpose.
    pub kept: Vec<String>,
}

/// A finished conversion.
#[derive(Debug)]
pub struct Converted {
    /// The history in its new form.
    pub store: Store,
    /// The new data key, when encryption was turned on.
    pub key: Option<DataKey>,
    pub cleanup: Cleanup,
}

#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    /// Files that the conversion would overwrite, or links it would replace.
    #[error("files are in the way: {}", files.join(", "))]
    Blocked { files: Vec<String> },
    #[error("not enough free space: {needed} bytes needed, {free} free")]
    NoSpace { needed: u64, free: u64 },
    #[error("wrong passphrase")]
    WrongPassphrase,
    #[error("the key file: {0}")]
    KeyFile(KeyFileError),
    #[error("the copy does not match the history: {0}")]
    Mismatch(String),
    /// Picture files that do not hold what was stored, or cannot be read.
    #[error("{total} clips have a damaged picture file")]
    DamagedPictures {
        /// The first [`DAMAGED_LISTED`] of the clips, oldest first.
        clips: Vec<DamagedClip>,
        /// How many there are.
        total: usize,
    },
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// A clip whose picture file is damaged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamagedClip {
    pub id: String,
    pub created_ms: i64,
}

/// How many damaged clips an error names.
pub const DAMAGED_LISTED: usize = 10;

impl From<std::io::Error> for ConvertError {
    fn from(error: std::io::Error) -> Self {
        Self::Core(CoreError::Io(error))
    }
}

impl From<rusqlite::Error> for ConvertError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Core(super::db_err(&error))
    }
}

impl From<KeyFileError> for ConvertError {
    fn from(error: KeyFileError) -> Self {
        match error {
            KeyFileError::WrongPassphrase => Self::WrongPassphrase,
            other => Self::KeyFile(other),
        }
    }
}

/// A conversion that did not finish.
#[derive(Debug)]
pub struct Failure {
    pub error: ConvertError,
    /// The history as it was before. `None` when it could not be opened
    /// again, or when the switch was made and the new one could not be opened.
    pub store: Option<Box<Store>>,
}

/// What [`recover`] found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// No conversion was cut off.
    Nothing,
    /// The new copy was removed; the history is as before.
    RolledBack(Direction),
    /// The switch had been made; the cleanup ran.
    Finished(Direction, Cleanup),
    /// A conversion is running: nothing was changed.
    Busy,
    /// The journal cannot be read: nothing was changed.
    Unreadable,
    /// The files do not say which history is the good one, or the new copy
    /// could not be removed. The history stays refused.
    Unresolved(Direction),
}

/// Places where a test makes a conversion fail or the process die.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Journal,
    KeyFile,
    Copy,
    Inline,
    Verify,
    Sync,
    PlaceHistory,
    PlaceKey,
    SourceJournal,
    SourceClose,
    StubWritten,
    Committed,
    Marked,
    CleanBlobs,
    CleanCorrupt,
    CleanStages,
    CleanExports,
    CleanTemp,
    CleanAudit,
    RemoveHistory,
    RemoveKey,
    RemoveHotkeys,
    RemoveJournal,
    RestoreStaged,
    RestoreBuilt,
    RestorePruned,
    RestoreClosed,
    RestoreKept,
    RestoreSwapped,
    RestoreSettled,
    RestoreKeyPlaced,
    RestoreHistoryPlaced,
    RestoreStubWritten,
    RestoreCommitted,
}

#[cfg(test)]
pub(crate) enum Fault {
    Fail(Step),
    Exit(Step),
    Run(Step, Box<dyn FnMut()>),
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAULT: std::cell::RefCell<Option<Fault>> = const { std::cell::RefCell::new(None) };
    /// `max_page_count` of the copy, to fill its disk.
    pub(crate) static PAGE_LIMIT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn check_fault(step: Step) -> Result<(), ConvertError> {
    let fault = FAULT.with(|fault| fault.borrow_mut().take());
    match fault {
        Some(Fault::Fail(at)) if at == step => {
            return Err(std::io::Error::other(format!("injected {step:?}")).into());
        }
        Some(Fault::Exit(at)) if at == step => std::process::exit(77),
        Some(Fault::Run(at, mut run)) if at == step => run(),
        other => FAULT.with(|fault| *fault.borrow_mut() = other),
    }
    Ok(())
}

macro_rules! step {
    ($step:ident) => {{
        #[cfg(test)]
        {
            check_fault(Step::$step)
        }
        #[cfg(not(test))]
        {
            Ok::<(), ConvertError>(())
        }
    }};
}

#[path = "restore_encrypted.rs"]
pub(super) mod restore_encrypted;

/// Look at what turning encryption on in `profile` would take. Writes nothing
/// and opens no database.
///
/// # Errors
///
/// [`ConvertError::Blocked`] when a file is in the way, or an I/O error.
pub fn plan(profile: &Path) -> Result<Plan, ConvertError> {
    check_nothing_in_the_way(profile)?;
    let db_bytes = size_of(&profile.join(PLAIN_DB))?;
    let wal_bytes = size_of(&profile.join(format!("{PLAIN_DB}-wal")))?;
    let blob_bytes = tree_bytes(&profile.join("blobs"))?;
    let mut backups = Vec::new();
    let mut restore_stages = Vec::new();
    for (name, path) in entries(profile)? {
        if is_restore_stage_name(&name) && !restore_stage_is_expendable(&path) {
            restore_stages.push(name);
        } else if is_backup_zip(&name, &path) {
            backups.push(name);
        }
    }
    backups.sort();
    restore_stages.sort();
    Ok(Plan {
        db_bytes,
        wal_bytes,
        blob_bytes,
        free_bytes: free_bytes(profile)?,
        needed_bytes: needed(db_bytes + wal_bytes + blob_bytes),
        corrupt_copies: corrupt_copies(profile)?,
        backups,
        restore_stages,
    })
}

/// Encrypt the plain history of `store` with a new data key that `passphrase`
/// opens. `corrupt_copies` are the damaged copies the user agreed to delete.
///
/// # Errors
///
/// A [`Failure`] with the plain history: nothing was lost or changed.
#[allow(clippy::result_large_err)]
pub fn encrypt(
    store: Store,
    passphrase: &SecretString,
    work_factor: u8,
    corrupt_copies: &[String],
    progress: &mut Progress<'_>,
) -> Result<Converted, Failure> {
    let profile = profile_of(&store);
    let journal = check_encrypt(&store, &profile)
        .and_then(|()| Journal::create(&profile, Direction::Encrypt, corrupt_copies));
    let mut journal = match journal {
        Ok(journal) => journal,
        Err(error) => return Err(failure(error, Some(store))),
    };
    let data_version = data_version(&store);
    let copied = data_version.and_then(|before| {
        let key = copy_encrypted(&store, &profile, passphrase, work_factor, progress)?;
        close_source(&store.lock(), before)?;
        Ok(key)
    });
    let key = match copied {
        Ok(copied) => copied,
        Err(error) => {
            restore_wal(&store);
            roll_back(&profile, journal);
            return Err(failure(error, Some(store)));
        }
    };
    if let Err((store, error)) = store.close() {
        restore_wal(&store);
        roll_back(&profile, journal);
        return Err(failure(error.into(), Some(store)));
    }
    let switched = step!(SourceClose)
        .and_then(|()| check_no_sidecars(&profile))
        .and_then(|()| {
            build_stub(&profile)?;
            step!(StubWritten)?;
            fs::rename(profile.join(STUB_NEW), profile.join(PLAIN_DB))?;
            Ok(())
        });
    if let Err(error) = switched {
        // Undone only if the plain history still has its name.
        if matches!(plain_kind(&profile.join(PLAIN_DB)), Ok(PlainFile::Database)) {
            roll_back(&profile, journal);
        } else {
            // Unlocked, so that the open below can settle it.
            drop(journal);
        }
        return Err(failure(error, Store::open(&profile).ok()));
    }
    let cleanup = finish(&profile, &mut journal, progress);
    drop(journal);
    let db = profile.join(ENCRYPTED_DB);
    let opened = copy_of(&key)
        .and_then(|copy| Ok(Store::open_at(&profile, &db, false, Some((copy, false)))?));
    match opened {
        Ok(store) => Ok(Converted {
            store,
            key: Some(key),
            cleanup,
        }),
        Err(error) => Err(failure(error, None)),
    }
}

/// Turn the encryption of `store` off. `passphrase` must open its key file.
///
/// # Errors
///
/// A [`Failure`] with the encrypted history: nothing was lost or changed.
#[allow(clippy::result_large_err)]
pub fn decrypt(
    store: Store,
    passphrase: &SecretString,
    progress: &mut Progress<'_>,
) -> Result<Converted, Failure> {
    let profile = profile_of(&store);
    let prepared = check_decrypt(&store, &profile, passphrase).and_then(|key| {
        let journal = Journal::create(&profile, Direction::Decrypt, &[])?;
        Ok((key, journal))
    });
    let (key, mut journal) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Err(failure(error, Some(store))),
    };
    let copied = data_version(&store).and_then(|before| {
        copy_plain(&store, &profile, progress)?;
        if data_version(&store)? != before {
            return Err(changed_underneath());
        }
        Ok(())
    });
    if let Err(error) = copied {
        roll_back(&profile, journal);
        return Err(failure(error, Some(store)));
    }
    if let Err((store, error)) = store.close() {
        roll_back(&profile, journal);
        return Err(failure(error.into(), Some(store)));
    }
    let switched = step!(SourceClose).and_then(|()| {
        journal.mark_switching()?;
        fs::rename(profile.join(PLAIN_NEW), profile.join(PLAIN_DB))?;
        Ok(())
    });
    if let Err(error) = switched {
        roll_back(&profile, journal);
        let db = profile.join(ENCRYPTED_DB);
        let again = Store::open_at(&profile, &db, false, Some((key, false))).ok();
        return Err(failure(error, again));
    }
    let cleanup = finish(&profile, &mut journal, progress);
    drop(journal);
    match Store::open_at(&profile, &profile.join(PLAIN_DB), false, None) {
        Ok(store) => Ok(Converted {
            store,
            key: None,
            cleanup,
        }),
        Err(error) => Err(failure(error.into(), None)),
    }
}

/// Settle a conversion that was cut off. Needs no passphrase. Call it only
/// while no store of this profile is open.
///
/// # Errors
///
/// An I/O error when the journal cannot be looked at.
pub fn recover(profile: &Path) -> Result<Recovery, CoreError> {
    let path = profile.join(CONVERT_JOURNAL);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Recovery::Nothing),
        Err(error) => return Err(CoreError::Io(error)),
        Ok(found) if !found.is_file() => return Ok(Recovery::Unreadable),
        Ok(_) => {}
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
        return Ok(Recovery::Unreadable);
    };
    if file.try_lock().is_err() {
        return Ok(Recovery::Busy);
    }
    // The conversion that held the lock may have removed this journal.
    if !same_file::Handle::from_path(&path)
        .and_then(|now| Ok(now == same_file::Handle::from_file(file.try_clone()?)?))
        .unwrap_or(false)
    {
        return Ok(Recovery::Busy);
    }
    let Some(mut journal) = Journal::read(file) else {
        return Ok(Recovery::Unreadable);
    };
    let direction = journal.direction;
    let plain = plain_kind(&profile.join(PLAIN_DB))?;
    let new_copy = |name: &str| fs::symlink_metadata(profile.join(name)).is_ok();
    let committed = match (direction, plain) {
        // Without its two files there is no history to clean up for.
        (Direction::Encrypt, PlainFile::Stub) => new_copy(ENCRYPTED_DB) && new_copy(KEY_FILE),
        (Direction::Decrypt, PlainFile::Database) => {
            // Before the switch was announced, or while the copy still has
            // its own name, that database is not the copy.
            journal.committed || (journal.switching && !new_copy(PLAIN_NEW))
        }
        (Direction::Encrypt, PlainFile::Database) | (Direction::Decrypt, PlainFile::Stub)
            if !journal.committed =>
        {
            return Ok(rolled_back(profile, journal));
        }
        (Direction::Decrypt, PlainFile::Absent) if !journal.committed => {
            if crate::store_files::write_stub(profile).is_ok() {
                return Ok(rolled_back(profile, journal));
            }
            false
        }
        _ => false,
    };
    if !committed {
        return Ok(Recovery::Unresolved(direction));
    }
    let cleanup = finish(profile, &mut journal, &mut |_, _, _| {});
    Ok(Recovery::Finished(direction, cleanup))
}

/// The direction of a journal whose switch is recorded as made.
pub(crate) fn committed_direction(profile: &Path) -> Option<Direction> {
    let path = profile.join(CONVERT_JOURNAL);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let journal = Journal::read(File::open(path).ok()?)?;
    journal.committed.then_some(journal.direction)
}

struct Journal {
    /// Locked while this process works on the conversion.
    file: File,
    direction: Direction,
    corrupt_copies: Vec<String>,
    switching: bool,
    committed: bool,
}

impl Journal {
    fn create(
        profile: &Path,
        direction: Direction,
        corrupt_copies: &[String],
    ) -> Result<Self, ConvertError> {
        let corrupt_copies: Vec<String> = corrupt_copies
            .iter()
            .filter(|name| is_corrupt_copy(name))
            .cloned()
            .collect();
        let mut text = String::from(match direction {
            Direction::Encrypt => "encrypt\n",
            Direction::Decrypt => "decrypt\n",
        });
        for name in &corrupt_copies {
            text.push_str("corrupt ");
            text.push_str(name);
            text.push('\n');
        }
        text.push_str("end\n");
        let new = profile.join(JOURNAL_NEW);
        remove_if_there(&new)?;
        let written = (|| {
            let mut file = create_private(&new)?;
            file.lock()?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&new, profile.join(CONVERT_JOURNAL))?;
            Ok::<_, std::io::Error>(file)
        })();
        let file = match written {
            Ok(file) => file,
            Err(error) => {
                let _ = fs::remove_file(&new);
                return Err(error.into());
            }
        };
        let journal = Self {
            file,
            direction,
            corrupt_copies,
            switching: false,
            committed: false,
        };
        let synced = fsync_dir(profile)
            .map_err(ConvertError::from)
            .map(|()| step!(Journal))
            .and_then(std::convert::identity);
        match synced {
            Ok(()) => Ok(journal),
            Err(error) => {
                journal.remove(profile);
                Err(error)
            }
        }
    }

    fn read(mut file: File) -> Option<Self> {
        let mut text = String::new();
        file.seek(SeekFrom::Start(0)).ok()?;
        (&mut file).take(1 << 20).read_to_string(&mut text).ok()?;
        let mut lines = text.lines();
        let direction = match lines.next()? {
            "encrypt" => Direction::Encrypt,
            "decrypt" => Direction::Decrypt,
            _ => return None,
        };
        let mut corrupt_copies = Vec::new();
        loop {
            let line = lines.next()?;
            if line == "end" {
                break;
            }
            let name = line.strip_prefix("corrupt ")?;
            if !is_corrupt_copy(name) {
                return None;
            }
            corrupt_copies.push(name.to_string());
        }
        let marks: Vec<&str> = lines.collect();
        Some(Self {
            file,
            direction,
            corrupt_copies,
            switching: marks.contains(&SWITCHING) && !marks.contains(&CANCELLED),
            committed: marks.contains(&COMMITTED),
        })
    }

    fn mark_switching(&mut self) -> std::io::Result<()> {
        self.append(SWITCHING)?;
        self.switching = true;
        Ok(())
    }

    fn cancel_switching(&mut self) -> std::io::Result<()> {
        if self.switching {
            self.append(CANCELLED)?;
            self.switching = false;
        }
        Ok(())
    }

    fn mark_committed(&mut self) -> std::io::Result<()> {
        if !self.committed {
            self.append(COMMITTED)?;
            self.committed = true;
        }
        Ok(())
    }

    fn append(&mut self, mark: &str) -> std::io::Result<()> {
        self.file.seek(SeekFrom::End(0))?;
        // On a line of its own, also after one that was cut off.
        self.file.write_all(format!("\n{mark}\n").as_bytes())?;
        self.file.sync_all()
    }

    fn remove(self, profile: &Path) -> bool {
        // Removed while still locked: nobody acts on it in between.
        let removed = fs::remove_file(profile.join(CONVERT_JOURNAL)).is_ok();
        let _ = fsync_dir(profile);
        drop(self.file);
        removed
    }
}

fn check_encrypt(store: &Store, profile: &Path) -> Result<(), ConvertError> {
    if store.key.is_some() || store.read_only {
        return Err(unsupported(
            "only a writable plain history can be encrypted",
        ));
    }
    let plan = plan(profile)?;
    if plan.free_bytes < plan.needed_bytes {
        return Err(ConvertError::NoSpace {
            needed: plan.needed_bytes,
            free: plan.free_bytes,
        });
    }
    store.drain_compact_snapshots();
    Ok(())
}

/// Links that the switch would replace, and files the conversion would write.
fn check_nothing_in_the_way(profile: &Path) -> Result<(), ConvertError> {
    let mut files = Vec::new();
    let links = DB_SUFFIXES
        .map(|suffix| format!("{PLAIN_DB}{suffix}"))
        .into_iter()
        .chain(["blobs".to_string()]);
    for name in links {
        if fs::symlink_metadata(profile.join(&name)).is_ok_and(|m| m.file_type().is_symlink()) {
            files.push(name);
        }
    }
    let made = [ENCRYPTED_DB, ENCRYPTED_NEW]
        .into_iter()
        .flat_map(|base| DB_SUFFIXES.map(|suffix| format!("{base}{suffix}")))
        .chain([KEY_FILE, KEY_NEW, KEY_NEW_NEW, CONVERT_JOURNAL].map(String::from));
    for name in made {
        if exists(&profile.join(&name))? {
            files.push(name);
        }
    }
    if files.is_empty() {
        Ok(())
    } else {
        Err(ConvertError::Blocked { files })
    }
}

fn check_decrypt(
    store: &Store,
    profile: &Path,
    passphrase: &SecretString,
) -> Result<DataKey, ConvertError> {
    let Some(key) = store.key.as_ref().filter(|_| !store.read_only) else {
        return Err(unsupported("only an encrypted history can be decrypted"));
    };
    let opened = key_file::open(&profile.join(KEY_FILE), passphrase)?;
    if opened.expose() != key.expose() {
        return Err(unsupported("the key file is of another history"));
    }
    let mut files = Vec::new();
    for suffix in DB_SUFFIXES {
        let name = format!("{PLAIN_NEW}{suffix}");
        if exists(&profile.join(&name))? {
            files.push(name);
        }
    }
    // The switch replaces the stub and nothing else; a journal of its own
    // would be played into the file that takes its name.
    if plain_kind(&profile.join(PLAIN_DB))? != PlainFile::Stub || has_sidecar(profile)? {
        files.push(PLAIN_DB.to_string());
    }
    // A cleanup still owed to turning it on has to finish first: the new
    // journal would take its place.
    if exists(&profile.join(CONVERT_JOURNAL))? {
        match committed_direction(profile) {
            Some(Direction::Encrypt) => match recover(profile)? {
                Recovery::Finished(_, done) => files.extend(done.failed),
                _ => files.push(CONVERT_JOURNAL.to_string()),
            },
            _ => files.push(CONVERT_JOURNAL.to_string()),
        }
    }
    if !files.is_empty() {
        return Err(ConvertError::Blocked { files });
    }
    let size = size_of(&profile.join(ENCRYPTED_DB))?
        + size_of(&profile.join(format!("{ENCRYPTED_DB}-wal")))?;
    let free = free_bytes(profile)?;
    if free < needed(size) {
        return Err(ConvertError::NoSpace {
            needed: needed(size),
            free,
        });
    }
    store.drain_compact_snapshots();
    Ok(opened)
}

/// Make the key file and the encrypted copy, compare it and move both into
/// place. The write lock of the source is held meanwhile.
fn copy_encrypted(
    store: &Store,
    profile: &Path,
    passphrase: &SecretString,
    work_factor: u8,
    progress: &mut Progress<'_>,
) -> Result<DataKey, ConvertError> {
    let source = store.lock();
    let _held = super::write_tx(&source)?;
    let key = DataKey::generate()?;
    key_file::create(&profile.join(KEY_NEW), passphrase, &key, work_factor)?;
    step!(KeyFile)?;
    let new = profile.join(ENCRYPTED_NEW);
    drop(create_private(&new)?);
    progress(Phase::Copying, 0, 1);
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    export(
        &db_open::open(&store.db_path, flags, None)?,
        &new,
        &key.sql_literal(),
    )?;
    step!(Copy)?;
    let blobs = profile.join("blobs");
    let inlined = inline_blobs(&db_open::open(&new, flags, Some(&key))?, &blobs)?;
    step!(Inline)?;
    progress(Phase::Copying, 1, 1);
    {
        let plain = db_open::open(&store.db_path, flags, None)?;
        let copy = db_open::open(&new, flags, Some(&key))?;
        let damaged = copy.prepare("PRAGMA cipher_integrity_check")?.exists([])?;
        if damaged {
            return Err(ConvertError::Mismatch("integrity".to_string()));
        }
        compare(&plain, &copy, Some((&blobs, &inlined)), progress)?;
    }
    step!(Verify)?;
    sync_file(&new)?;
    step!(Sync)?;
    fs::rename(&new, profile.join(ENCRYPTED_DB))?;
    step!(PlaceHistory)?;
    fs::rename(profile.join(KEY_NEW), profile.join(KEY_FILE))?;
    fsync_dir(profile)?;
    step!(PlaceKey)?;
    Ok(key)
}

fn copy_plain(
    store: &Store,
    profile: &Path,
    progress: &mut Progress<'_>,
) -> Result<(), ConvertError> {
    let source = store.lock();
    let _held = super::write_tx(&source)?;
    let new = profile.join(PLAIN_NEW);
    drop(create_private(&new)?);
    progress(Phase::Copying, 0, 1);
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    export(&store.connect(flags)?, &new, "")?;
    step!(Copy)?;
    progress(Phase::Copying, 1, 1);
    compare(
        &store.connect(flags)?,
        &db_open::open(&new, flags, None)?,
        None,
        progress,
    )?;
    step!(Verify)?;
    sync_file(&new)?;
    step!(Sync)?;
    Ok(())
}

/// Copy the whole of `source` into the empty database `to`, keyed with `key`.
fn export(source: &Connection, to: &Path, key: &str) -> Result<(), ConvertError> {
    source.execute_batch("PRAGMA foreign_keys=OFF")?;
    // Cast, so that a path that is not UTF-8 keeps its bytes.
    source.execute(
        "ATTACH DATABASE CAST(?1 AS TEXT) AS target KEY ?2",
        params![to.as_os_str().as_encoded_bytes(), key],
    )?;
    #[cfg(test)]
    if let Some(pages) = PAGE_LIMIT.get() {
        source.query_row(&format!("PRAGMA target.max_page_count={pages}"), [], |_| {
            Ok(())
        })?;
    }
    source.query_row("SELECT sqlcipher_export('target')", [], |_| Ok(()))?;
    source.execute_batch("PRAGMA target.user_version=1; DETACH DATABASE target")?;
    Ok(())
}

/// Move every payload that has a file into the database. Returns the keys of
/// those files. A missing file leaves its reference as it is.
fn inline_blobs(copy: &Connection, blobs: &Path) -> Result<HashSet<String>, ConvertError> {
    // The content does not change, so nothing derived from it must.
    copy.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    copy.execute_batch("PRAGMA foreign_keys=OFF")?;
    let external: Vec<(i64, String, Option<String>, String, i64)> = copy
        .prepare(
            "SELECT p.rowid, p.blob_key, b.sha256, c.id, c.created_ms FROM clip_payloads p \
             JOIN clips c ON c.id=p.clip_id \
             LEFT JOIN clip_blobs b ON b.blob_key=p.blob_key \
             WHERE p.external=1 AND p.blob_key IS NOT NULL ORDER BY c.created_ms, c.id",
        )?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut inlined = HashSet::new();
    let mut damaged: Vec<DamagedClip> = Vec::new();
    let tx = super::write_tx(copy)?;
    for (row, key, sha, id, created_ms) in external {
        let Some(sha) = sha else {
            // Nothing says what the file must hold, and the cleanup would
            // remove it.
            if parse_blob_key(&key).is_some() && exists(&blobs.join(&key))? {
                return Err(ConvertError::Mismatch("clip_blobs".to_string()));
            }
            continue;
        };
        let bytes = match blob_bytes(blobs, &key, &sha) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            // All of them are looked at, so that the user learns of each.
            Err(ConvertError::Core(CoreError::Corrupt { .. } | CoreError::Io(_))) => {
                let clip = DamagedClip { id, created_ms };
                // A clip's rows follow each other.
                if damaged.last() != Some(&clip) {
                    damaged.push(clip);
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        tx.execute(
            "UPDATE clip_payloads SET external=0, data=?1, blob_key=NULL WHERE rowid=?2",
            params![bytes, row],
        )?;
        inlined.insert(key);
    }
    if !damaged.is_empty() {
        let total = damaged.len();
        damaged.truncate(DAMAGED_LISTED);
        return Err(ConvertError::DamagedPictures {
            clips: damaged,
            total,
        });
    }
    for key in &inlined {
        tx.execute(
            "DELETE FROM clip_blobs WHERE blob_key=?1 \
             AND NOT EXISTS(SELECT 1 FROM clip_payloads WHERE blob_key=?1)",
            params![key],
        )?;
    }
    tx.commit()?;
    Ok(inlined)
}

/// The verified content of a blob file, `None` when there is no such file.
fn blob_bytes(blobs: &Path, key: &str, sha: &str) -> Result<Option<Vec<u8>>, ConvertError> {
    if parse_blob_key(key).is_none() || !exists(&blobs.join(key))? {
        return Ok(None);
    }
    Ok(Some(safe_blob_read(blobs, key, sha)?))
}

/// Compare every table of `copy` with `source`, row by row. With `inlined`,
/// the payloads of those blob files are expected inside the copy.
fn compare(
    source: &Connection,
    copy: &Connection,
    inlined: Option<(&Path, &HashSet<String>)>,
    progress: &mut Progress<'_>,
) -> Result<(), ConvertError> {
    let check: String = copy.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(ConvertError::Mismatch("check".to_string()));
    }
    let names = |conn: &Connection, filter: &str| -> Result<Vec<String>, rusqlite::Error> {
        conn.prepare(&format!(
            "SELECT name FROM sqlite_master {filter} ORDER BY name"
        ))?
        .query_map([], |r| r.get(0))?
        .collect()
    };
    if names(source, "")? != names(copy, "")? {
        return Err(ConvertError::Mismatch("schema".to_string()));
    }
    let tables = names(source, "WHERE type='table' AND rootpage>0")?;
    let total = tables.len() as u64;
    for (done, table) in tables.iter().enumerate() {
        progress(Phase::Verifying, done as u64, total);
        compare_table(source, copy, table, inlined)?;
    }
    progress(Phase::Verifying, total, total);
    Ok(())
}

fn compare_table(
    source: &Connection,
    copy: &Connection,
    table: &str,
    inlined: Option<(&Path, &HashSet<String>)>,
) -> Result<(), ConvertError> {
    let differs = || ConvertError::Mismatch(table.to_string());
    let quoted = format!("\"{}\"", table.replace('"', "\"\""));
    let by_rowid = format!("SELECT * FROM {quoted} ORDER BY rowid");
    let query = if source.prepare(&by_rowid).is_ok() {
        by_rowid
    } else {
        let columns = source
            .prepare(&format!("SELECT * FROM {quoted}"))?
            .column_count();
        let order: Vec<String> = (1..=columns).map(|n| n.to_string()).collect();
        format!("SELECT * FROM {quoted} ORDER BY {}", order.join(","))
    };
    let mut left = source.prepare(&query)?;
    let mut right = copy.prepare(&query)?;
    let names: Vec<String> = left.column_names().map(String::from).collect();
    if !names.iter().eq(right.column_names()) {
        return Err(differs());
    }
    let column = |name: &str| names.iter().position(|n| n == name);
    let mut left = left.query([])?;
    let mut right = right.query([])?;
    let row = |rows: &mut rusqlite::Rows<'_>| -> Result<Option<Vec<Value>>, rusqlite::Error> {
        rows.next()?
            .map(|row| (0..names.len()).map(|n| row.get(n)).collect())
            .transpose()
    };
    loop {
        let mut expected = row(&mut left)?;
        if let (Some((blobs, inlined)), Some(key_at)) = (inlined, column("blob_key")) {
            if table == "clip_blobs" {
                // The rows of inlined files are gone from the copy.
                while matches!(&expected, Some(found)
                    if matches!(&found[key_at], Value::Text(key) if inlined.contains(key)))
                {
                    expected = row(&mut left)?;
                }
            } else if table == "clip_payloads" {
                if let Some(found) = &mut expected {
                    expect_inline(source, blobs, inlined, &column, found)?;
                }
            }
        }
        let found = row(&mut right)?;
        if expected != found {
            return Err(differs());
        }
        if expected.is_none() {
            return Ok(());
        }
    }
}

/// Turn a payload row of the source into what the copy must hold.
fn expect_inline(
    source: &Connection,
    blobs: &Path,
    inlined: &HashSet<String>,
    column: &dyn Fn(&str) -> Option<usize>,
    row: &mut [Value],
) -> Result<(), ConvertError> {
    let (Some(external), Some(data), Some(key)) =
        (column("external"), column("data"), column("blob_key"))
    else {
        return Err(ConvertError::Mismatch("clip_payloads".to_string()));
    };
    let Value::Text(name) = row[key].clone() else {
        return Ok(());
    };
    if row[external] != Value::Integer(1) || !inlined.contains(&name) {
        return Ok(());
    }
    let sha: String = source.query_row(
        "SELECT sha256 FROM clip_blobs WHERE blob_key=?1",
        params![name],
        |r| r.get(0),
    )?;
    row[data] = Value::Blob(safe_blob_read(blobs, &name, &sha)?);
    row[external] = Value::Integer(0);
    row[key] = Value::Null;
    Ok(())
}

fn data_version(store: &Store) -> Result<i64, ConvertError> {
    Ok(store
        .lock()
        .query_row("PRAGMA data_version", [], |r| r.get(0))?)
}

fn changed_underneath() -> ConvertError {
    unsupported("the history was changed by another program")
}

/// Leave the plain source as a single file without a WAL.
fn close_source(source: &Connection, before: i64) -> Result<(), ConvertError> {
    let busy: i64 = source.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    // Read before leaving WAL mode, which by itself can move the number.
    let now: i64 = source.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    let mode: String = source.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if busy != 0 || mode != "delete" {
        return Err(unsupported("another program has the history open"));
    }
    if now != before {
        return Err(changed_underneath());
    }
    step!(SourceJournal)
}

fn restore_wal(store: &Store) {
    let _ = store
        .lock()
        .query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()));
}

fn check_no_sidecars(profile: &Path) -> Result<(), ConvertError> {
    let mut files = Vec::new();
    for suffix in &DB_SUFFIXES[1..] {
        let name = format!("{PLAIN_DB}{suffix}");
        if exists(&profile.join(&name))? {
            files.push(name);
        }
    }
    if files.is_empty() {
        Ok(())
    } else {
        Err(ConvertError::Blocked { files })
    }
}

/// Remove the new copy of a conversion that did not reach its switch, then its
/// journal. A file that stays keeps the journal for [`recover`].
fn roll_back(profile: &Path, mut journal: Journal) -> bool {
    // Once the copy is gone, an announced switch would pass for a made one.
    if journal.cancel_switching().is_err() {
        return false;
    }
    let (databases, files): (&[&str], &[&str]) = match journal.direction {
        Direction::Encrypt => (
            &[ENCRYPTED_NEW, ENCRYPTED_DB],
            &[KEY_NEW_NEW, KEY_NEW, KEY_FILE, STUB_NEW],
        ),
        Direction::Decrypt => (&[PLAIN_NEW], &[]),
    };
    let mut removed = true;
    for base in databases {
        for suffix in DB_SUFFIXES {
            removed &= remove_if_there(&profile.join(format!("{base}{suffix}"))).is_ok();
        }
    }
    for name in files {
        removed &= remove_if_there(&profile.join(name)).is_ok();
    }
    removed && fsync_dir(profile).is_ok() && journal.remove(profile)
}

fn rolled_back(profile: &Path, journal: Journal) -> Recovery {
    let direction = journal.direction;
    if roll_back(profile, journal) {
        Recovery::RolledBack(direction)
    } else {
        Recovery::Unresolved(direction)
    }
}

/// Everything after the switch. Can run any number of times.
fn finish(profile: &Path, journal: &mut Journal, progress: &mut Progress<'_>) -> Cleanup {
    let mut cleanup = Cleanup::default();
    progress(Phase::CleaningUp, 0, 1);
    // Nothing old goes before the switch is on the disk.
    let durable = step!(Committed).and_then(|()| {
        fsync_dir(profile)?;
        journal.mark_committed()?;
        step!(Marked)
    });
    if durable.is_err() {
        cleanup.failed.push(CONVERT_JOURNAL.to_string());
        return cleanup;
    }
    match journal.direction {
        Direction::Encrypt => remove_plain_traces(profile, &journal.corrupt_copies, &mut cleanup),
        Direction::Decrypt => remove_encrypted_files(profile, &mut cleanup),
    }
    if cleanup.failed.is_empty() {
        let removed = step!(RemoveJournal).is_ok()
            && fsync_dir(profile).is_ok()
            && remove_if_there(&profile.join(CONVERT_JOURNAL)).is_ok();
        if !removed {
            cleanup.failed.push(CONVERT_JOURNAL.to_string());
        }
        let _ = fsync_dir(profile);
    }
    cleanup.failed.sort();
    cleanup.kept.sort();
    progress(Phase::CleaningUp, 1, 1);
    cleanup
}

fn remove_encrypted_files(profile: &Path, cleanup: &mut Cleanup) {
    let mut remove = |ready: Result<(), ConvertError>, name: String| {
        if ready.is_err() || remove_if_there(&profile.join(&name)).is_err() {
            cleanup.failed.push(name);
        }
    };
    for suffix in DB_SUFFIXES {
        remove(step!(RemoveHistory), format!("{ENCRYPTED_DB}{suffix}"));
    }
    // With what a cut-off passphrase change left, which would block turning
    // encryption on again.
    for name in [KEY_FILE, KEY_NEW, KEY_NEW_NEW] {
        remove(step!(RemoveKey), name.to_string());
    }
    remove(step!(RemoveHotkeys), HOTKEY_FILE.to_string());
}

fn remove_plain_traces(profile: &Path, approved: &[String], cleanup: &mut Cleanup) {
    if step!(CleanBlobs).is_err() || remove_blobs(profile, cleanup).is_err() {
        cleanup.failed.push("blobs".to_string());
    }
    let ready = step!(CleanCorrupt).is_ok();
    for name in approved {
        for suffix in DB_SUFFIXES {
            let file = format!("{name}{suffix}");
            if !ready || remove_if_there(&profile.join(&file)).is_err() {
                cleanup.failed.push(file);
            }
        }
    }
    if step!(CleanStages).is_err() || remove_restore_stages(profile, cleanup).is_err() {
        cleanup.failed.push("restore folders".to_string());
    }
    if step!(CleanExports).is_err() || remove_export_temps(profile, cleanup).is_err() {
        cleanup.failed.push("export leftovers".to_string());
    }
    let temp = std::env::temp_dir();
    if step!(CleanTemp).is_err() || remove_backup_copies(&temp, cleanup).is_err() {
        cleanup.failed.push(temp.display().to_string());
    }
    if step!(CleanAudit).is_err() || scrub_audit(profile, cleanup).is_err() {
        cleanup.failed.push(AUDIT_LOG.to_string());
    }
    // What stays is named, so that the user knows of it.
    for name in corrupt_copies(profile).unwrap_or_default() {
        if !approved.contains(&name) {
            cleanup.kept.push(name);
        }
    }
    for (name, path) in entries(profile).unwrap_or_default() {
        if is_backup_zip(&name, &path) {
            cleanup.kept.push(name);
        }
    }
}

/// The blob files and the quarantine folders; `blobs/` itself stays.
fn remove_blobs(profile: &Path, cleanup: &mut Cleanup) -> Result<(), CoreError> {
    let blobs = profile.join("blobs");
    blobs_root_ok(&blobs)?;
    if !exists(&blobs)? {
        return Ok(());
    }
    for (name, path) in entries(&blobs)? {
        let kind = fs::symlink_metadata(&path)?.file_type();
        let removed = if kind.is_dir() && name.starts_with("orphan-") {
            fs::remove_dir_all(&path)
        } else if !kind.is_dir() && (parse_blob_key(&name).is_some() || is_blob_temp_name(&name)) {
            fs::remove_file(&path)
        } else {
            cleanup.kept.push(format!("blobs/{name}"));
            continue;
        };
        if removed.is_err() {
            cleanup.failed.push(format!("blobs/{name}"));
        }
    }
    fsync_dir(&blobs)?;
    Ok(())
}

fn remove_restore_stages(profile: &Path, cleanup: &mut Cleanup) -> Result<(), CoreError> {
    let stages: Vec<(String, PathBuf)> = entries(profile)?
        .into_iter()
        .filter(|(name, path)| {
            is_restore_stage_name(name) && fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
        })
        .collect();
    if stages.is_empty() {
        return Ok(());
    }
    let lock = restore_lock(profile)?;
    lock.try_lock()
        .map_err(|_| CoreError::Io(ErrorKind::WouldBlock.into()))?;
    for (name, path) in stages {
        if !restore_stage_is_expendable(&path) {
            cleanup.kept.push(name);
        } else if fs::remove_dir_all(&path).is_err() {
            cleanup.failed.push(name);
        }
    }
    Ok(())
}

fn remove_export_temps(profile: &Path, cleanup: &mut Cleanup) -> Result<(), CoreError> {
    for (name, path) in entries(profile)? {
        let temp = Path::new(&name).extension().is_some_and(|e| e == "tmp");
        if name.starts_with(".cm-export-") && temp && remove_if_there(&path).is_err() {
            cleanup.failed.push(name);
        }
    }
    Ok(())
}

/// Database copies that killed backups left in the temporary folder.
fn remove_backup_copies(temp: &Path, cleanup: &mut Cleanup) -> Result<(), CoreError> {
    if !exists(temp)? {
        return Ok(());
    }
    erase_abandoned_backup_copies_in(temp);
    for (name, path) in entries(temp)? {
        if !is_backup_dir_name(&name) {
            continue;
        }
        // Gone meanwhile: nothing to remove.
        let Ok(found) = fs::symlink_metadata(&path) else {
            continue;
        };
        let old = found
            .modified()
            .ok()
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|age| age > UNLOCKED_BACKUP_AGE);
        if found.is_dir()
            && owned_by_current_user(&found)
            && old
            && !exists(&path.join(BACKUP_LOCK_NAME))?
            && fs::remove_dir_all(&path).is_err()
        {
            cleanup.failed.push(path.display().to_string());
        }
    }
    Ok(())
}

/// Take the content hashes out of the audit log.
fn scrub_audit(profile: &Path, cleanup: &mut Cleanup) -> Result<(), CoreError> {
    let path = profile.join(AUDIT_LOG);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(CoreError::Io(error)),
        Ok(found) if !found.is_file() => {
            cleanup.kept.push(AUDIT_LOG.to_string());
            return Ok(());
        }
        Ok(_) => {}
    }
    let text = fs::read(&path)?;
    let text = String::from_utf8_lossy(&text);
    if !text.contains("\"op_hash\"") {
        return Ok(());
    }
    let mut clean = String::with_capacity(text.len());
    for line in text.lines() {
        if line.contains("\"op_hash\"") {
            // A cut-off line cannot be edited, so it goes.
            let Ok(serde_json::Value::Object(mut event)) = serde_json::from_str(line) else {
                continue;
            };
            event.remove("op_hash");
            clean.push_str(&serde_json::Value::Object(event).to_string());
        } else {
            clean.push_str(line);
        }
        clean.push('\n');
    }
    let new = profile.join(AUDIT_NEW);
    remove_if_there(&new)?;
    let mut file = create_private(&new)?;
    file.write_all(clean.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&new, &path)?;
    fsync_dir(profile)?;
    Ok(())
}

fn profile_of(store: &Store) -> PathBuf {
    store
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

#[allow(clippy::result_large_err)]
fn failure(error: ConvertError, store: Option<Store>) -> Failure {
    Failure {
        error,
        store: store.map(Box::new),
    }
}

fn unsupported(message: &str) -> ConvertError {
    ConvertError::Core(super::unsupported(message))
}

fn copy_of(key: &DataKey) -> Result<DataKey, ConvertError> {
    DataKey::from_vec(key.expose().to_vec()).ok_or_else(|| unsupported("not a key"))
}

fn exists(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn create_private(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn sync_file(path: &Path) -> std::io::Result<()> {
    OpenOptions::new().write(true).open(path)?.sync_all()
}

/// The entries of a folder whose names are UTF-8, as all of ours are.
fn entries(folder: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if let Ok(name) = entry.file_name().into_string() {
            found.push((name, entry.path()));
        }
    }
    Ok(found)
}

fn is_corrupt_copy(name: &str) -> bool {
    name.strip_prefix("clipstore.corrupt-")
        .and_then(|rest| rest.strip_suffix(".sqlite3"))
        .is_some_and(|stamp| stamp.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
}

fn corrupt_copies(profile: &Path) -> std::io::Result<Vec<String>> {
    let mut names: Vec<String> = entries(profile)?
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| is_corrupt_copy(name))
        .collect();
    names.sort();
    Ok(names)
}

fn is_backup_zip(name: &str, path: &Path) -> bool {
    if !name.to_ascii_lowercase().ends_with(".zip")
        || !fs::metadata(path).is_ok_and(|m| m.is_file())
    {
        return false;
    }
    File::open(path)
        .ok()
        .and_then(|file| zip::ZipArchive::new(file).ok())
        .is_some_and(|zip| zip.index_for_name(PLAIN_DB).is_some())
}

/// The size of a file, zero when there is none.
fn size_of(path: &Path) -> std::io::Result<u64> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(found.len()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

/// The size of the files below `folder`, links not followed.
fn tree_bytes(folder: &Path) -> std::io::Result<u64> {
    if !fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
        return Ok(0);
    }
    let mut total = 0;
    for (_, path) in entries(folder)? {
        total += if fs::symlink_metadata(&path)?.is_dir() {
            tree_bytes(&path)?
        } else {
            size_of(&path)?
        };
    }
    Ok(total)
}

fn needed(bytes: u64) -> u64 {
    bytes.saturating_add(bytes / 5).saturating_add(SPARE_BYTES)
}

#[cfg(unix)]
#[allow(unsafe_code)] // std has no way to ask for the free space.
fn free_bytes(folder: &Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(ErrorKind::InvalidInput))?;
    let mut found = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a C string and `found` is as large as the call writes.
    if unsafe { libc::statvfs(path.as_ptr(), found.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so it filled the structure.
    let found = unsafe { found.assume_init() };
    #[allow(clippy::unnecessary_cast, clippy::cast_lossless)] // The types differ between systems.
    let free = (found.f_bavail as u64).saturating_mul(found.f_frsize as u64);
    Ok(free)
}

#[cfg(windows)]
#[allow(unsafe_code)] // std has no way to ask for the free space.
fn free_bytes(folder: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: `path` ends in zero; the two pointers not wanted may be null.
    let done = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &raw mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(free)
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod tests;
