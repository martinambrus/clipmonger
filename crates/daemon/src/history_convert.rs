//! Turning encryption on and off in a running daemon, and changing its
//! passphrase.
//!
//! A conversion runs on a thread of its own, with the history locked as far as
//! everything else can tell: core takes the store, and no other connection to
//! its file may stay open over the switch.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::SystemTime;

use clipmonger_core::convert::{self, ConvertError, Converted, Direction, Phase, Recovery};
use clipmonger_core::key_file::{self, DataKey, ExposeSecret as _, KeyFileError, SecretString};
use clipmonger_core::store_files::{self, CONVERT_JOURNAL, ENCRYPTED_DB, KEY_FILE};
use clipmonger_core::{CoreError, Store};
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use super::{keychain_marked, lock, locked_error, side_rows, take_passphrase, try_later};
use crate::DaemonState;

/// The longest new passphrase, in bytes.
const MAX_PASSPHRASE: usize = 1024;

#[derive(Default)]
pub(super) struct Conversions {
    /// The state a conversion thread works on, set by [`EncryptionJobs::start`].
    owner: OnceLock<Weak<DaemonState>>,
    status: Mutex<Status>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// A restore is replacing the history.
    restoring: AtomicBool,
    #[cfg(test)]
    work_factor: std::sync::atomic::AtomicU8,
    #[cfg(test)]
    hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
    #[cfg(test)]
    temp: Mutex<Option<std::path::PathBuf>>,
}

#[derive(Default)]
struct Status {
    running: Option<Running>,
    /// How the last conversion ended.
    last: Option<Value>,
}

#[derive(Clone, Copy)]
struct Running {
    direction: Direction,
    phase: &'static str,
    done: u64,
    total: u64,
}

struct Job {
    direction: Direction,
    passphrase: SecretString,
    /// Damaged plain copies the user agreed to delete.
    remove_corrupt: Vec<String>,
}

/// Lets the daemon convert its history; dropping it waits for the conversion
/// that runs, so that the copies held meanwhile are saved.
pub struct EncryptionJobs {
    state: Weak<DaemonState>,
}

impl EncryptionJobs {
    #[must_use]
    pub fn start(state: &Arc<DaemonState>) -> Self {
        let weak = Arc::downgrade(state);
        let _ = state.history_lock.conversions.owner.set(weak.clone());
        Self { state: weak }
    }
}

impl Drop for EncryptionJobs {
    fn drop(&mut self) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let worker = lock(&state.history_lock.conversions.worker).take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

/// Held by a restore while it replaces the history.
pub(crate) struct Restoring<'a>(&'a AtomicBool);

impl Drop for Restoring<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Whether audit lines of `profile` must not say what was pasted: their hashes
/// would tell what an encrypted history holds.
pub(crate) fn audit_without_hashes(profile: &Path) -> bool {
    [KEY_FILE, ENCRYPTED_DB, CONVERT_JOURNAL]
        .iter()
        .any(|name| !absent(&profile.join(name)))
}

/// Known not to be there: an error does not count.
fn absent(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

pub(super) fn converting_error() -> IpcError {
    let mut error = IpcError::new("busy", "encryption is being turned on or off".into());
    error.retryable = true;
    error
}

fn restoring_error() -> IpcError {
    let mut error = IpcError::new("busy", "a backup is being restored".into());
    error.retryable = true;
    error
}

fn unsupported(message: &str) -> IpcError {
    IpcError::new("unsupported", message.into())
}

fn new_passphrase(params: &mut Value, name: &str) -> Result<SecretString, IpcError> {
    let passphrase = take_passphrase(params, name)?;
    if passphrase.expose_secret().len() > MAX_PASSPHRASE {
        return Err(IpcError::new("bad_params", "passphrase too long".into()));
    }
    Ok(passphrase)
}

fn key_file_error(error: &KeyFileError) -> IpcError {
    let code = match error {
        KeyFileError::WrongPassphrase => "wrong_passphrase",
        _ => "key_file",
    };
    // These texts are fixed; an I/O cause is left out.
    IpcError::new(code, error.to_string())
}

fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Encrypt => "encrypt",
        Direction::Decrypt => "decrypt",
    }
}

/// A fixed code and text: the error's own can name paths.
fn failed(error: &ConvertError) -> Value {
    match error {
        ConvertError::Blocked { files } => json!({
            "error": "blocked", "message": "files are in the way", "files": files,
        }),
        ConvertError::NoSpace { needed, free } => json!({
            "error": "no_space", "message": "not enough free space",
            "needed": needed, "free": free,
        }),
        ConvertError::WrongPassphrase => json!({
            "error": "wrong_passphrase", "message": "wrong passphrase",
        }),
        ConvertError::KeyFile(error) => json!({
            "error": "key_file", "message": error.to_string(),
        }),
        ConvertError::Mismatch(_) => json!({
            "error": "mismatch", "message": "the copy does not match the history",
        }),
        ConvertError::DamagedPictures { clips, total } => json!({
            "error": "damaged_picture", "message": "picture files are damaged",
            "count": total,
            "clips": clips
                .iter()
                .map(|clip| json!({"id": clip.id, "created_ms": clip.created_ms}))
                .collect::<Vec<_>>(),
        }),
        ConvertError::Core(error) => json!({
            "error": error.code(), "message": "the conversion failed",
        }),
    }
}

fn failure_report(direction: Direction, mut report: Value) -> Value {
    report["direction"] = json!(direction_name(direction));
    report["ok"] = json!(false);
    report
}

fn success_report(direction: Direction, cleanup: &convert::Cleanup) -> Value {
    json!({
        "direction": direction_name(direction),
        "ok": true,
        "failed": cleanup.failed,
        "kept": cleanup.kept,
    })
}

impl DaemonState {
    pub(super) fn converting(&self) -> bool {
        lock(&self.history_lock.conversions.status)
            .running
            .is_some()
    }

    /// `converting` and `last` of `encryption.status`.
    pub(super) fn conversion_status(&self) -> (Value, Value) {
        let status = lock(&self.history_lock.conversions.status);
        let running = status.running.map_or(Value::Null, |running| {
            json!({
                "direction": direction_name(running.direction),
                "phase": running.phase,
                "done": running.done,
                "total": running.total,
            })
        });
        (running, status.last.clone().unwrap_or(Value::Null))
    }

    /// Keep what [`convert::recover`] did at startup for `encryption.status`.
    pub fn note_recovery(&self, recovery: &Result<Recovery, CoreError>) {
        let unsettled = |code: &str| json!({"ok": false, "error": code, "message": "a conversion could not be settled"});
        let report = match recovery {
            Ok(Recovery::Nothing | Recovery::Busy) => return,
            Ok(Recovery::Finished(direction, cleanup)) => success_report(*direction, cleanup),
            Ok(Recovery::RolledBack(direction)) => failure_report(
                *direction,
                json!({"error": "interrupted", "message": "the conversion was cut off and undone"}),
            ),
            Ok(Recovery::Unresolved(direction)) => {
                failure_report(*direction, unsettled("unresolved"))
            }
            Ok(Recovery::Unreadable) => unsettled("journal_unreadable"),
            Err(error) => unsettled(error.code()),
        };
        lock(&self.history_lock.conversions.status).last = Some(report);
    }

    /// Refuses a restore of a history that is locked or being converted.
    pub(crate) fn begin_restore(&self) -> Result<Restoring<'_>, IpcError> {
        // A conversion claims its turn under the same lock, so that the two
        // cannot both go on.
        let status = lock(&self.history_lock.conversions.status);
        if status.running.is_some() || self.history_locked() {
            return Err(locked_error());
        }
        let restoring = &self.history_lock.conversions.restoring;
        restoring.store(true, Ordering::SeqCst);
        Ok(Restoring(restoring))
    }

    /// `backup.restore`: the passphrase of an encrypted backup is moved out of
    /// the request.
    pub(crate) fn restore_backup(&self, mut params: Value) -> Result<Value, IpcError> {
        let passphrase = match params.get_mut("passphrase").map(Value::take) {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => (!text.is_empty()).then(|| SecretString::from(text)),
            Some(_) => {
                return Err(IpcError::new(
                    "bad_params",
                    "passphrase must be a string".into(),
                ))
            }
        };
        let result = self.handle_backup_restore(&params, passphrase.as_ref());
        if result.is_ok() {
            self.notify_permanents_changed();
        }
        result
    }

    /// The key of the history being served, `None` for a plain one.
    pub(crate) fn served_key(&self) -> Option<DataKey> {
        self.store_read().ok()?.as_ref()?.data_key()
    }

    /// Before a restore into a plain profile, which may give it a key: a
    /// keychain marker left from before must not apply to that one.
    pub(crate) fn ready_keychain_for_restore(&self) -> Result<(), IpcError> {
        if self.drop_stale_keychain_use() {
            return Ok(());
        }
        Err(IpcError::new(
            "io",
            "the keychain marker could not be removed".into(),
        ))
    }

    /// Match what the daemon knows to what a restore left behind. The caller
    /// holds `profile_op` and the store lock, so this takes neither
    /// `attempt` nor `capture_ingest`.
    pub(crate) fn take_over_restored(&self, store: Option<&Store>) {
        let was_encrypted = lock(&self.history_lock.info).encrypted;
        let Some(store) = store else {
            if let Some(profile) = self.config_profile() {
                self.read_history_state(&profile);
            }
            // An encrypted history that did not open waits for its passphrase.
            if lock(&self.history_lock.info).encrypted {
                self.forget_clip_data();
                self.history_lock.locked.store(true, Ordering::SeqCst);
                self.notify_lock_changed();
            }
            return;
        };
        let key = store.data_key();
        let encrypted = key.is_some();
        self.read_converted_state(encrypted);
        lock(&self.history_lock.info).key = key;
        if encrypted {
            self.write_side_list(store);
        } else {
            self.remove_side_list();
        }
        if encrypted && !was_encrypted {
            crate::temp_sweep::sweep_every_leftover_copy(&self.temp_folder(), SystemTime::now());
            self.notify_lock_changed();
        }
    }

    #[cfg_attr(not(test), allow(clippy::unused_self))]
    fn work_factor(&self) -> u8 {
        #[cfg(test)]
        {
            let set = self
                .history_lock
                .conversions
                .work_factor
                .load(Ordering::SeqCst);
            if set != 0 {
                return set;
            }
        }
        key_file::WORK_FACTOR
    }

    #[cfg(test)]
    pub(crate) fn set_work_factor(&self, factor: u8) {
        self.history_lock
            .conversions
            .work_factor
            .store(factor, Ordering::SeqCst);
    }

    /// The state between a conversion saying it runs and the history being
    /// marked locked.
    #[cfg(test)]
    pub(crate) fn announce_conversion(&self) {
        lock(&self.history_lock.conversions.status).running = Some(Running {
            direction: Direction::Encrypt,
            phase: "starting",
            done: 0,
            total: 0,
        });
    }

    #[cfg(test)]
    pub(crate) fn set_conversion_hook(&self, hook: Box<dyn FnMut() + Send>) {
        *lock(&self.history_lock.conversions.hook) = Some(hook);
    }

    /// The history must be open and `encrypted` or not. The caller holds
    /// `attempt`.
    fn check_open(&self, encrypted: bool) -> Result<(), IpcError> {
        if self.converting() {
            return Err(converting_error());
        }
        if self.history_locked() {
            return Err(locked_error());
        }
        match (lock(&self.history_lock.info).encrypted, encrypted) {
            (true, false) => Err(unsupported("the history is already encrypted")),
            (false, true) => Err(unsupported("the history is not encrypted")),
            _ => Ok(()),
        }
    }

    /// `encryption.plan`: what turning encryption on would work with.
    pub(super) fn plan_encryption(&self) -> Result<Value, IpcError> {
        let _attempt = lock(&self.history_lock.attempt);
        self.check_open(false)?;
        let profile = self
            .config_profile()
            .ok_or_else(|| IpcError::new("internal", "no profile dir".into()))?;
        Ok(match convert::plan(&profile) {
            Ok(plan) => {
                let refusal = (plan.free_bytes < plan.needed_bytes).then(|| {
                    failed(&ConvertError::NoSpace {
                        needed: plan.needed_bytes,
                        free: plan.free_bytes,
                    })
                });
                json!({
                    "db_bytes": plan.db_bytes,
                    "wal_bytes": plan.wal_bytes,
                    "blob_bytes": plan.blob_bytes,
                    "free_bytes": plan.free_bytes,
                    "needed_bytes": plan.needed_bytes,
                    "corrupt_copies": plan.corrupt_copies,
                    "backups": plan.backups,
                    "restore_stages": plan.restore_stages,
                    "refusal": refusal,
                })
            }
            Err(error) => json!({"refusal": failed(&error)}),
        })
    }

    pub(super) fn enable_encryption(&self, mut params: Value) -> Result<Value, IpcError> {
        let passphrase = new_passphrase(&mut params, "passphrase")?;
        let bad = || {
            IpcError::new(
                "bad_params",
                "remove_corrupt must be a list of names".into(),
            )
        };
        let remove_corrupt = match params.get("remove_corrupt") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(names)) => names
                .iter()
                .map(|name| name.as_str().map(str::to_string).ok_or_else(bad))
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(bad()),
        };
        let _attempt = lock(&self.history_lock.attempt);
        self.check_open(false)?;
        self.start_conversion(Job {
            direction: Direction::Encrypt,
            passphrase,
            remove_corrupt,
        })
    }

    pub(super) fn disable_encryption(&self, mut params: Value) -> Result<Value, IpcError> {
        let passphrase = take_passphrase(&mut params, "passphrase")?;
        let _attempt = lock(&self.history_lock.attempt);
        self.check_open(true)?;
        // Before anything is stopped or locked for it.
        let profile = self
            .config_profile()
            .ok_or_else(|| IpcError::new("internal", "no profile dir".into()))?;
        self.with_passphrase(|| key_file::open(&profile.join(KEY_FILE), &passphrase))?;
        self.start_conversion(Job {
            direction: Direction::Decrypt,
            passphrase,
            remove_corrupt: Vec::new(),
        })
    }

    pub(super) fn change_passphrase(&self, mut params: Value) -> Result<Value, IpcError> {
        let old = take_passphrase(&mut params, "old");
        let new = new_passphrase(&mut params, "new");
        let (old, new) = (old?, new?);
        let _attempt = lock(&self.history_lock.attempt);
        self.check_open(true)?;
        let profile = self
            .config_profile()
            .ok_or_else(|| IpcError::new("internal", "no profile dir".into()))?;
        self.with_passphrase(|| {
            key_file::change_passphrase(&profile.join(KEY_FILE), &old, &new, self.work_factor())
        })?;
        Ok(json!({"changed": true}))
    }

    /// Run `check` on a passphrase of the user's, with the pause that unlocking
    /// has after a wrong one. The caller holds `attempt`.
    fn with_passphrase<T>(
        &self,
        check: impl FnOnce() -> Result<T, KeyFileError>,
    ) -> Result<T, IpcError> {
        let wait = self.pause_left();
        if wait > 0 {
            let mut error = IpcError::new("try_later", try_later(wait));
            error.retryable = true;
            return Err(error);
        }
        let used = check();
        match &used {
            Ok(_) => self.passphrase_accepted(),
            Err(KeyFileError::WrongPassphrase) => {
                self.note_wrong_passphrase();
            }
            Err(_) => {}
        }
        used.map_err(|error| key_file_error(&error))
    }

    /// Lock the history and hand it to a thread. The caller holds `attempt`.
    fn start_conversion(&self, job: Job) -> Result<Value, IpcError> {
        if self.transfer.running() {
            return Err(crate::transfer_jobs::busy());
        }
        let conversions = &self.history_lock.conversions;
        let state = conversions
            .owner
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| IpcError::new("unavailable", "no conversions here".into()))?;
        // The permanent hotkeys stay bound meanwhile.
        if let Ok(guard) = self.store_read() {
            if let Some(rows) = guard.as_ref().and_then(side_rows) {
                lock(&self.history_lock.info).side = rows;
            }
        }
        {
            let mut status = lock(&conversions.status);
            if conversions.restoring.load(Ordering::SeqCst) {
                return Err(restoring_error());
            }
            status.running = Some(Running {
                direction: job.direction,
                phase: "starting",
                done: 0,
                total: 0,
            });
        }
        {
            let _ingest = self.lock_capture_ingest();
            self.history_lock.locked.store(true, Ordering::SeqCst);
            self.forget_plugin_history();
        }
        let spawned = std::thread::Builder::new()
            .name("encryption".into())
            .spawn(move || state.run_conversion(&job));
        match spawned {
            Ok(worker) => *lock(&conversions.worker) = Some(worker),
            Err(error) => {
                eprintln!("daemon: conversion not started: {error}");
                lock(&conversions.status).running = None;
                self.history_lock.locked.store(false, Ordering::SeqCst);
                self.store_held_now();
                return Err(IpcError::new(
                    "internal",
                    "the conversion did not start".into(),
                ));
            }
        }
        self.notify_history_changed();
        self.notify_lock_changed();
        Ok(json!({"started": true}))
    }

    fn run_conversion(&self, job: &Job) {
        let direction = job.direction;
        if catch_unwind(AssertUnwindSafe(|| self.convert(job))).is_err() {
            self.stay_locked(failure_report(
                direction,
                json!({"error": "internal", "message": "the conversion failed"}),
            ));
        }
        crate::sweep_leftover_copies(&self.temp_folder(), SystemTime::now());
    }

    /// Where transfers leave their copies.
    #[cfg_attr(not(test), allow(clippy::unused_self))]
    fn temp_folder(&self) -> std::path::PathBuf {
        #[cfg(test)]
        {
            // Tests share the real one: none may be swept unasked.
            lock(&self.history_lock.conversions.temp)
                .clone()
                .unwrap_or_else(|| std::env::temp_dir().join("cm-no-sweep"))
        }
        #[cfg(not(test))]
        std::env::temp_dir()
    }

    #[cfg(test)]
    pub(crate) fn set_temp_folder(&self, folder: std::path::PathBuf) {
        *lock(&self.history_lock.conversions.temp) = Some(folder);
    }

    fn convert(&self, job: &Job) {
        // Without `profile_op`: a macro and a job may be waiting for it.
        self.macros.cancel_and_wait();
        self.transfer.cancel_and_forget();
        self.end_paste_queue();
        let store = {
            let _op = loop {
                let op = lock(&self.profile_op);
                if !self.transfer.running() {
                    break op;
                }
                drop(op);
                self.transfer.cancel_and_forget();
            };
            // Waits for every reader; their connections go with them.
            self.store
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        };
        let Some(store) = store else {
            self.stay_locked(failure_report(
                job.direction,
                json!({"error": "unavailable", "message": "no history"}),
            ));
            return;
        };
        if job.direction == Direction::Encrypt && !self.drop_stale_keychain_use() {
            let report =
                json!({"error": "io", "message": "the keychain marker could not be removed"});
            self.reinstall(
                store,
                failure_report(job.direction, report),
                &job.passphrase,
            );
            return;
        }
        let mut progress = |phase: Phase, done: u64, total: u64| {
            if let Some(running) = &mut lock(&self.history_lock.conversions.status).running {
                running.phase = match phase {
                    Phase::Copying => "copying",
                    Phase::Verifying => "verifying",
                    Phase::CleaningUp => "cleaning_up",
                };
                running.done = done;
                running.total = total;
            }
            #[cfg(test)]
            if let Some(hook) = lock(&self.history_lock.conversions.hook).as_mut() {
                hook();
            }
        };
        let converted = match job.direction {
            Direction::Encrypt => convert::encrypt(
                store,
                &job.passphrase,
                self.work_factor(),
                &job.remove_corrupt,
                &mut progress,
            ),
            Direction::Decrypt => convert::decrypt(store, &job.passphrase, &mut progress),
        };
        match converted {
            Ok(Converted {
                store,
                key,
                cleanup,
            }) => {
                self.read_converted_state(key.is_some());
                let report = success_report(job.direction, &cleanup);
                if job.direction == Direction::Encrypt {
                    crate::temp_sweep::sweep_every_leftover_copy(
                        &self.temp_folder(),
                        SystemTime::now(),
                    );
                }
                let attempt = lock(&self.history_lock.attempt);
                self.install_history(store, key, Some(&job.passphrase), Some(report));
                drop(attempt);
                if job.direction == Direction::Decrypt {
                    self.forget_stale_keychain_later();
                }
            }
            Err(failure) => {
                let report = failure_report(job.direction, failed(&failure.error));
                eprintln!("daemon: conversion failed: {}", report["error"]);
                match failure.store {
                    Some(store) => self.reinstall(*store, report, &job.passphrase),
                    None => self.stay_locked(report),
                }
            }
        }
    }

    /// On a thread of its own: a prompt of the system must not keep the
    /// daemon from stopping. What is not done is tried again at the next start.
    fn forget_stale_keychain_later(&self) {
        let owner = self.history_lock.conversions.owner.get();
        let Some(state) = owner.and_then(Weak::upgrade) else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("keychain-remove".into())
            .spawn(move || state.forget_stale_keychain());
        if let Err(error) = spawned {
            eprintln!("daemon: keychain removal not started: {error}");
        }
    }

    /// Look at the files again after a conversion changed them.
    fn read_converted_state(&self, encrypted: bool) {
        if let Some(profile) = self.config_profile() {
            self.read_history_state(&profile);
        }
        lock(&self.history_lock.info).encrypted = encrypted;
    }

    /// Put back the history a conversion left as it was.
    fn reinstall(&self, store: Store, report: Value, passphrase: &SecretString) {
        let _attempt = lock(&self.history_lock.attempt);
        // Only an encrypted history has one.
        let key = lock(&self.history_lock.info).key.take();
        self.read_converted_state(key.is_some());
        self.install_history(store, key, Some(passphrase), Some(report));
    }

    /// No history could be opened after a conversion.
    fn stay_locked(&self, report: Value) {
        {
            let _attempt = lock(&self.history_lock.attempt);
            if let Some(profile) = self.config_profile() {
                self.read_history_state(&profile);
            }
            lock(&self.history_lock.info).key = None;
            self.conversion_ended(report);
        }
        self.notify_lock_changed();
    }

    pub(super) fn conversion_ended(&self, report: Value) {
        let mut status = lock(&self.history_lock.conversions.status);
        status.running = None;
        status.last = Some(report);
    }

    /// A key left from before must not be taken for the new history's. Without
    /// the marker it is not looked for, so a keychain that fails is no reason
    /// to refuse: its entry is overwritten if it is used again. Returns
    /// whether the marker is out of the way.
    fn drop_stale_keychain_use(&self) -> bool {
        if self.forget_stale_keychain() {
            return true;
        }
        let Some(profile) = self.config_profile() else {
            return true;
        };
        let _change = lock(&self.history_lock.keychain_change);
        remove_marker(&profile)
    }

    /// Remove the key from the keychain and then its marker, once no encrypted
    /// history is there. Returns whether nothing is left to do.
    pub(crate) fn forget_stale_keychain(&self) -> bool {
        let Some(profile) = self.config_profile() else {
            return true;
        };
        let _change = lock(&self.history_lock.keychain_change);
        let there = !absent(&profile.join(ENCRYPTED_DB)) || !absent(&profile.join(KEY_FILE));
        if there || !keychain_marked(&profile) {
            return true;
        }
        let Some(keychain) = lock(&self.history_lock.keychain).clone() else {
            return false;
        };
        if let Err(error) = keychain.remove() {
            eprintln!("daemon: keychain: {error}");
            return false;
        }
        remove_marker(&profile)
    }
}

/// Whether the keychain marker is gone.
fn remove_marker(profile: &Path) -> bool {
    match std::fs::remove_file(profile.join(store_files::KEYCHAIN_MARKER)) {
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        Ok(()) => true,
    }
}
