//! The locked state of an encrypted history: unlock and lock, the copies held
//! in memory meanwhile, the hotkeys bound without the history, and the key in
//! the system keychain.
//!
//! Lock order: `attempt`, `capture_ingest`, `profile_op`, `store`. The `locked`
//! flag is set under `capture_ingest`, and every user of the store looks at it
//! before taking the store lock. `keychain_change` comes before `attempt`
//! should both ever be needed; locking never takes it, since a prompt of the
//! system can hold it for long.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use clipmonger_core::key_file::{self, DataKey, ExposeSecret as _, KeyFileError, SecretString};
use clipmonger_core::model::PermanentKind;
use clipmonger_core::store_files::{self, ProfileState, RefusedReason};
use clipmonger_core::Store;
use clipmonger_ipc::proto::methods::ENCRYPTION_CHANGED_TOPIC;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

use crate::keychain::Keychain;
use crate::{capture, DaemonState, OversizeEntry, StoreDecision};

/// The most copies held while locked.
pub(crate) const HELD_COPIES: usize = 200;
/// The most bytes held while locked.
pub(crate) const HELD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PAUSE_SECS: u64 = 30;

type Payloads = Vec<(String, Vec<u8>)>;
type SharedKeychain = Arc<dyn Keychain + Send + Sync>;

#[path = "history_convert.rs"]
pub(crate) mod conversion;

/// A copy taken while locked, stored at the next unlock.
pub(crate) struct Held {
    /// Payloads: the content hash. A stub: its identity.
    pub identity: String,
    pub origin: String,
    pub at_ms: i64,
    pub program: Option<String>,
    pub primary: bool,
    pub initial: bool,
    pub body: HeldBody,
}

pub(crate) enum HeldBody {
    Copy {
        payloads: Payloads,
        picture: Payloads,
        source_app: Option<String>,
    },
    Stub(Vec<OversizeEntry>),
}

impl Held {
    fn bytes(&self) -> u64 {
        let size = |payloads: &Payloads| {
            payloads
                .iter()
                .map(|(mime, bytes)| (mime.len() + bytes.len()) as u64)
                .sum::<u64>()
        };
        match &self.body {
            HeldBody::Copy {
                payloads, picture, ..
            } => size(payloads) + size(picture),
            HeldBody::Stub(entries) => entries.iter().map(|e| e.mime.len() as u64).sum(),
        }
    }

    /// Whether this copy carries `text` as its plain text.
    fn says(&self, text: &str) -> bool {
        let HeldBody::Copy { payloads, .. } = &self.body else {
            return false;
        };
        payloads.iter().any(|(mime, bytes)| {
            capture::plain_text(mime)
                && std::str::from_utf8(bytes)
                    .is_ok_and(|found| found.trim_matches(['\r', '\n', '\0', ' ', '\t']) == text)
        })
    }
}

#[derive(Default)]
struct Queue {
    copies: VecDeque<Held>,
    bytes: u64,
    /// Privacy refusals that could not be counted in the history.
    skips: u32,
}

impl Queue {
    fn add(&mut self, mut held: Held) {
        // It would push out every other copy and then itself.
        if held.bytes() > HELD_BYTES {
            return;
        }
        if let Some(at) = self
            .copies
            .iter()
            .position(|old| old.identity == held.identity)
        {
            // A monitor reading the clipboard again is not a new copy.
            if held.initial {
                return;
            }
            let Some(old) = self.copies.remove(at) else {
                return;
            };
            self.bytes -= old.bytes();
            held.primary &= old.primary;
        }
        self.bytes += held.bytes();
        self.copies.push_back(held);
        while self.copies.len() > HELD_COPIES || self.bytes > HELD_BYTES {
            let Some(old) = self.copies.pop_front() else {
                break;
            };
            self.bytes -= old.bytes();
        }
    }

    fn take(&mut self) -> Option<Held> {
        let held = self.copies.pop_front()?;
        self.bytes -= held.bytes();
        Some(held)
    }

    fn put_back(&mut self, held: Held) {
        self.bytes += held.bytes();
        self.copies.push_front(held);
    }
}

/// A permanent hotkey as it is known without the history: no names.
#[derive(Clone)]
struct SideRow {
    id: uuid::Uuid,
    chord: String,
    is_macro: bool,
}

#[derive(Default)]
struct Info {
    encrypted: bool,
    refused: Option<RefusedReason>,
    warnings: Vec<&'static str>,
    failures: u32,
    retry_at: Option<Instant>,
    /// Held while unlocked, for the keychain.
    key: Option<DataKey>,
    side: Vec<SideRow>,
}

#[derive(Default)]
pub(crate) struct HistoryLock {
    locked: AtomicBool,
    info: Mutex<Info>,
    /// Serialises unlock and lock; changes cancel a pending keychain read.
    attempt: Mutex<u64>,
    /// Held over each keychain store or removal and its marker change.
    keychain_change: Arc<Mutex<()>>,
    held: Mutex<Queue>,
    keychain: Mutex<Option<SharedKeychain>>,
    conversions: conversion::Conversions,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn copy_key(key: &DataKey) -> Option<DataKey> {
    DataKey::from_vec(key.expose().to_vec())
}

pub(crate) fn locked_error() -> IpcError {
    IpcError::new("locked", "the history is locked".into())
}

/// The methods that cannot work without the history. `permanent.list` and
/// `permanent.exec` answer on their own.
pub(crate) fn needs_history(method: &str) -> bool {
    match method {
        "permanent.list" | "permanent.exec" => false,
        "paste.execute" | "macro.test" => true,
        _ => ["history.", "permanent.", "db.", "backup.", "transfer."]
            .iter()
            .chain(&["paste.queue_"])
            .any(|family| method.starts_with(family)),
    }
}

/// Take a passphrase out of the request, so that no copy stays in it.
fn take_passphrase(params: &mut Value, name: &str) -> Result<SecretString, IpcError> {
    match params.get_mut(name).map(Value::take) {
        Some(Value::String(text)) if !text.is_empty() => Ok(SecretString::from(text)),
        _ => Err(IpcError::new("bad_params", "passphrase required".into())),
    }
}

fn reason_code(reason: RefusedReason) -> &'static str {
    match reason {
        RefusedReason::HistoryFileMissing => "history_file_missing",
        RefusedReason::KeyFileMissing => "key_file_missing",
        RefusedReason::KeyAndHistoryMissing => "key_and_history_missing",
        RefusedReason::TwoHistories => "two_histories",
        RefusedReason::UnfinishedConversion => "unfinished_conversion",
    }
}

fn open_error(error: &clipmonger_core::CoreError) -> IpcError {
    // The error's own text can name paths.
    IpcError::new(error.code(), "the history could not be opened".into())
}

fn keychain_error() -> IpcError {
    IpcError::new("keychain", "the system keychain is not available".into())
}

fn side_rows(store: &Store) -> Option<Vec<SideRow>> {
    let rows = store.permanent_hotkeys().ok()?;
    Some(
        rows.into_iter()
            .map(|(id, chord)| {
                let is_macro = store
                    .get_permanent(id)
                    .ok()
                    .flatten()
                    .is_some_and(|clip| clip.kind == PermanentKind::Macro);
                SideRow {
                    id,
                    chord,
                    is_macro,
                }
            })
            .collect(),
    )
}

fn read_side_file(path: &Path) -> Vec<SideRow> {
    let Ok(text) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(Value::Array(rows)) = serde_json::from_slice(&text) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            Some(SideRow {
                id: row.get("id")?.as_str()?.parse().ok()?,
                chord: row.get("chord")?.as_str()?.to_string(),
                is_macro: row.get("macro").and_then(Value::as_bool) == Some(true),
            })
        })
        .collect()
}

impl DaemonState {
    /// A daemon whose history cannot be opened without its passphrase.
    #[must_use]
    pub fn new_locked() -> Self {
        let state = Self::assemble(None, Vec::new(), clipmonger_core::Config::default());
        state.history_lock.locked.store(true, Ordering::SeqCst);
        lock(&state.history_lock.info).encrypted = true;
        state
    }

    /// Whether the history is locked or refused.
    #[must_use]
    pub fn history_locked(&self) -> bool {
        self.history_lock.locked.load(Ordering::SeqCst)
    }

    /// Note what the files of `profile` are, for `encryption.status` and the
    /// hotkeys of a locked history. Call once at startup.
    pub fn read_history_state(&self, profile: &Path) {
        let Ok(found) = store_files::inspect(profile) else {
            return;
        };
        let mut info = lock(&self.history_lock.info);
        info.warnings.clear();
        info.refused = None;
        match found {
            ProfileState::Fresh => info.encrypted = false,
            ProfileState::Plain {
                stray_encrypted_file,
            } => {
                info.encrypted = false;
                if stray_encrypted_file {
                    info.warnings.push("stray_encrypted_file");
                }
            }
            ProfileState::Encrypted { damaged_plain_file } => {
                info.encrypted = true;
                if damaged_plain_file {
                    info.warnings.push("damaged_plain_file");
                }
            }
            ProfileState::Refused(reason) => {
                info.encrypted = true;
                info.refused = Some(reason);
            }
        }
        if info.encrypted {
            info.side = read_side_file(&profile.join(store_files::HOTKEY_FILE));
        }
    }

    /// The keychain that may hold the data key (call once at startup).
    pub fn set_keychain(&self, keychain: Arc<dyn Keychain + Send + Sync>) {
        *lock(&self.history_lock.keychain) = Some(keychain);
    }

    /// Try the key in the keychain, once, on a thread of its own: the system
    /// may hold the call back with a prompt.
    pub fn start_keychain_unlock(self: &Arc<Self>) {
        let state = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("keychain-unlock".into())
            .spawn(move || {
                state.forget_stale_keychain();
                state.unlock_from_keychain();
            });
        if let Err(error) = spawned {
            eprintln!("daemon: keychain unlock not started: {error}");
        }
    }

    /// Any failure leaves the history locked: the passphrase still works.
    pub(crate) fn unlock_from_keychain(&self) {
        let Some(profile) = self.lockable_profile() else {
            return;
        };
        let generation = {
            let attempt = lock(&self.history_lock.attempt);
            if !self.history_locked() || !keychain_marked(&profile) {
                return;
            }
            *attempt
        };
        let Some(keychain) = lock(&self.history_lock.keychain).clone() else {
            return;
        };
        // No lock is held over the call: a prompt must not keep the passphrase
        // from being tried.
        let Ok(Some(key)) = keychain.load() else {
            return;
        };
        let attempt = lock(&self.history_lock.attempt);
        if *attempt != generation
            || self.converting()
            || !self.history_locked()
            || !keychain_marked(&profile)
        {
            return;
        }
        let Some(spare) = copy_key(&key) else {
            return;
        };
        match Store::open_encrypted(&profile, key) {
            Ok(store) => self.install_history(store, Some(spare), None, None),
            Err(error) => eprintln!("daemon: keychain key not usable: {}", error.code()),
        }
    }

    /// The profile, when its history is encrypted and can be unlocked.
    fn lockable_profile(&self) -> Option<PathBuf> {
        let info = lock(&self.history_lock.info);
        if !info.encrypted || info.refused.is_some() {
            return None;
        }
        drop(info);
        self.config_profile()
    }

    /// [`Self::handle`] for a request that is done with after: the passphrase
    /// is moved out of it, not copied.
    ///
    /// # Errors
    /// As [`Self::handle`].
    pub fn handle_owned(&self, method: &str, params: Value) -> Result<Value, IpcError> {
        if method.starts_with("encryption.") {
            return self.encryption_method(method, params);
        }
        // A locked history is refused by `handle`, like every method on it.
        if method == "backup.restore" && !self.history_locked() {
            return self.restore_backup(params);
        }
        self.handle(method, &params)
    }

    pub(crate) fn handle_encryption(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Value, IpcError> {
        self.encryption_method(method, params.clone())
    }

    fn encryption_method(&self, method: &str, mut params: Value) -> Result<Value, IpcError> {
        match method {
            "encryption.status" => Ok(self.encryption_status()),
            "encryption.unlock" => {
                self.unlock_history(&take_passphrase(&mut params, "passphrase")?)
            }
            "encryption.lock" => self.lock_history(),
            "encryption.keychain" => self.set_keychain_use(&params),
            "encryption.plan" => self.plan_encryption(),
            "encryption.enable" => self.enable_encryption(params),
            "encryption.disable" => self.disable_encryption(params),
            "encryption.passphrase" => self.change_passphrase(params),
            other => Err(IpcError::new(
                "unknown_method",
                format!("unknown method: {other}"),
            )),
        }
    }

    fn encryption_status(&self) -> Value {
        let marked = self
            .config_profile()
            .is_some_and(|profile| keychain_marked(&profile));
        let locked = self.history_locked();
        let held = self.held_count();
        let (converting, last) = self.conversion_status();
        let info = lock(&self.history_lock.info);
        let reason = locked.then(|| match info.refused {
            _ if !converting.is_null() => "converting",
            Some(reason) => reason_code(reason),
            None if info.encrypted => "encrypted",
            // A conversion left a plain history that could not be opened.
            None => "unavailable",
        });
        json!({
            "encryption": if info.encrypted { "on" } else { "off" },
            "locked": locked,
            "reason": reason,
            "held": held,
            "retry_after_ms": pause_left_ms(info.retry_at),
            // A marker left beside a plain history waits to be removed.
            "keychain": marked && info.encrypted,
            "warnings": info.warnings,
            "converting": converting,
            "last": last,
        })
    }

    fn unlock_history(&self, passphrase: &SecretString) -> Result<Value, IpcError> {
        if self.converting() {
            return Err(conversion::converting_error());
        }
        let mut attempt = lock(&self.history_lock.attempt);
        *attempt = attempt.wrapping_add(1);
        if self.converting() {
            return Err(conversion::converting_error());
        }
        if !self.history_locked() {
            return Ok(json!({"unlocked": true}));
        }
        if let Some(reason) = lock(&self.history_lock.info).refused {
            return Err(IpcError::new("history_refused", reason.to_string()));
        }
        let wait = self.pause_left();
        if wait > 0 {
            return Ok(refusal("try_later", &try_later(wait), wait));
        }
        let profile = self
            .config_profile()
            .ok_or_else(|| IpcError::new("internal", "no profile dir".into()))?;
        let key = match key_file::open(&profile.join(store_files::KEY_FILE), passphrase) {
            Ok(key) => key,
            Err(error @ KeyFileError::WrongPassphrase) => {
                let pause = self.note_wrong_passphrase();
                return Ok(refusal("wrong_passphrase", &error.to_string(), pause));
            }
            // These texts are fixed; an I/O cause is left out.
            Err(error) => return Err(IpcError::new("key_file", error.to_string())),
        };
        let spare =
            copy_key(&key).ok_or_else(|| IpcError::new("internal", "key copy failed".into()))?;
        let store = Store::open_encrypted(&profile, key).map_err(|error| open_error(&error))?;
        self.install_history(store, Some(spare), Some(passphrase), None);
        drop(attempt);
        if keychain_marked(&profile) {
            self.restore_keychain_key(&profile);
        }
        Ok(json!({"unlocked": true}))
    }

    /// How long no passphrase is tried, in milliseconds.
    fn pause_left(&self) -> u64 {
        pause_left_ms(lock(&self.history_lock.info).retry_at)
    }

    /// Each wrong passphrase doubles the pause before the next try. Returns
    /// the pause in milliseconds.
    fn note_wrong_passphrase(&self) -> u64 {
        let mut info = lock(&self.history_lock.info);
        info.failures = info.failures.saturating_add(1);
        let secs = (1_u64 << (info.failures - 1).min(5)).min(MAX_PAUSE_SECS);
        info.retry_at = Some(Instant::now() + Duration::from_secs(secs));
        secs * 1000
    }

    fn passphrase_accepted(&self) {
        let mut info = lock(&self.history_lock.info);
        info.failures = 0;
        info.retry_at = None;
    }

    /// The keychain lost the key or never had it. Stored on a thread of its
    /// own: neither the unlock reply nor "Lock now" may wait for a prompt.
    fn restore_keychain_key(&self, profile: &Path) {
        let keychain = lock(&self.history_lock.keychain).clone();
        let key = lock(&self.history_lock.info)
            .key
            .as_ref()
            .and_then(copy_key);
        let (Some(keychain), Some(key)) = (keychain, key) else {
            return;
        };
        let change = Arc::clone(&self.history_lock.keychain_change);
        let profile = profile.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("keychain-store".into())
            .spawn(move || {
                let _change = lock(&change);
                // Turned off meanwhile: the key must not come back.
                if !keychain_marked(&profile) {
                    return;
                }
                if let Err(error) = keychain.store(&key) {
                    eprintln!("daemon: keychain: {error}");
                }
            });
        if let Err(error) = spawned {
            eprintln!("daemon: keychain store not started: {error}");
        }
    }

    /// Put the opened history in place and store what was held. The caller
    /// holds `attempt`. `converted` is the report of the conversion that ends
    /// here.
    fn install_history(
        &self,
        store: Store,
        key: Option<DataKey>,
        passphrase: Option<&SecretString>,
        converted: Option<Value>,
    ) {
        {
            let _ingest = self.lock_capture_ingest();
            let _op = lock(&self.profile_op);
            let mut slot = self.store.write().unwrap_or_else(PoisonError::into_inner);
            let store = slot.insert(store);
            *lock(&self.autoswitch) = crate::autoswitch::AutoSwitch::new(store.auto_switch());
            if lock(&self.history_lock.info).encrypted {
                self.write_side_list(store);
            } else {
                self.remove_side_list();
            }
            let mut captured = Vec::new();
            self.store_held(store, passphrase, &mut captured);
            let mut info = lock(&self.history_lock.info);
            info.key = key;
            info.failures = 0;
            info.retry_at = None;
            drop(info);
            self.retention_failed.store(false, Ordering::SeqCst);
            // Before the flag: a client must not see it unlocked and converting.
            if let Some(report) = converted {
                self.conversion_ended(report);
            }
            self.history_lock.locked.store(false, Ordering::SeqCst);
            self.plugin_held_captured(&captured);
        }
        if !self.auto_switch_on() {
            self.forget_auto_switch();
        }
        if let Err(error) = self.enforce_retention_now() {
            eprintln!("daemon: retention after unlock failed: {}", error.code);
        }
        self.notify_history_changed();
        self.notify_permanents_changed();
        self.notify_lock_changed();
    }

    fn notify_lock_changed(&self) {
        self.publish_event_with(ENCRYPTION_CHANGED_TOPIC, json!({}));
        self.notify_caps_changed();
    }

    fn lock_history(&self) -> Result<Value, IpcError> {
        let mut attempt = lock(&self.history_lock.attempt);
        *attempt = attempt.wrapping_add(1);
        if self.converting() {
            return Err(conversion::converting_error());
        }
        if !lock(&self.history_lock.info).encrypted {
            return Err(IpcError::new(
                "unsupported",
                "the history is not encrypted".into(),
            ));
        }
        if self.history_locked() {
            return Ok(json!({"locked": true}));
        }
        {
            // No capture is half way through the store after this.
            let _ingest = self.lock_capture_ingest();
            self.history_lock.locked.store(true, Ordering::SeqCst);
            self.forget_plugin_history();
        }
        // Without `profile_op`: a macro and a job may be waiting for it.
        self.macros.cancel_and_wait();
        self.transfer.cancel_and_forget();
        self.end_paste_queue();
        {
            let _op = loop {
                let op = lock(&self.profile_op);
                if !self.transfer.running() {
                    break op;
                }
                drop(op);
                self.transfer.cancel_and_forget();
            };
            let mut slot = self.store.write().unwrap_or_else(PoisonError::into_inner);
            if let Some(store) = slot.take() {
                self.write_side_list(&store);
                // A checkpoint that fails, on a full disk say, must not leave
                // the history open: the connection is dropped, and the
                // encrypted WAL keeps the data.
                if let Err((store, error)) = store.close() {
                    eprintln!("daemon: history closed uncleanly: {}", error.code());
                    drop(store);
                }
            }
            self.forget_clip_data();
        }
        self.notify_history_changed();
        self.notify_permanents_changed();
        self.notify_lock_changed();
        Ok(json!({"locked": true}))
    }

    /// Everything in memory that came from a clip, and the key. The hashes of
    /// refused and ignored copies stay: they keep those out when a clipboard
    /// keeper offers them again.
    fn forget_clip_data(&self) {
        self.forget_plugin_history();
        lock(&self.history_lock.info).key = None;
        *lock(&self.autoswitch) = crate::autoswitch::AutoSwitch::default();
        self.live.forget_clips();
        *lock(&self.last_captured) = None;
        *lock(&self.last_stub) = None;
        #[cfg(linux_wayland)]
        {
            *lock(&self.merger) = clipmonger_backend_wayland::merge::Merger::new(2000);
            self.forget_assists();
        }
        self.uploads().clear();
        self.retention_failed.store(false, Ordering::SeqCst);
    }

    fn set_keychain_use(&self, params: &Value) -> Result<Value, IpcError> {
        let enable = params
            .get("enable")
            .and_then(Value::as_bool)
            .ok_or_else(|| IpcError::new("bad_params", "enable required".into()))?;
        if !enable {
            let mut attempt = lock(&self.history_lock.attempt);
            *attempt = attempt.wrapping_add(1);
        }
        if self.converting() {
            return Err(conversion::converting_error());
        }
        if self.history_locked() {
            return Err(locked_error());
        }
        let not_encrypted = || IpcError::new("unsupported", "the history is not encrypted".into());
        if !lock(&self.history_lock.info).encrypted {
            return Err(not_encrypted());
        }
        let profile = self.config_profile().ok_or_else(not_encrypted)?;
        let _change = lock(&self.history_lock.keychain_change);
        let keychain = lock(&self.history_lock.keychain)
            .clone()
            .ok_or_else(keychain_error)?;
        let marker = profile.join(store_files::KEYCHAIN_MARKER);
        let failed = |_| IpcError::new("io", "the profile could not be written".into());
        if enable {
            // Locked while waiting its turn: the key is gone.
            let key = lock(&self.history_lock.info)
                .key
                .as_ref()
                .and_then(copy_key)
                .ok_or_else(locked_error)?;
            keychain.store(&key).map_err(|_| keychain_error())?;
            if let Err(error) = std::fs::write(&marker, b"") {
                // Without the marker the key would stay there unused.
                if !keychain_marked(&profile) {
                    let _ = keychain.remove();
                }
                return Err(failed(error));
            }
        } else {
            keychain.remove().map_err(|_| keychain_error())?;
            match std::fs::remove_file(&marker) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(failed(error));
                }
                _ => {}
            }
        }
        Ok(json!({"keychain": enable}))
    }

    pub(crate) fn held_count(&self) -> usize {
        lock(&self.history_lock.held).copies.len()
    }

    pub(crate) fn hold(&self, held: Held) {
        lock(&self.history_lock.held).add(held);
    }

    pub(crate) fn count_held_skip(&self) {
        let mut held = lock(&self.history_lock.held);
        held.skips = held.skips.saturating_add(1);
    }

    pub(crate) fn holds(&self, identity: &str) -> bool {
        lock(&self.history_lock.held)
            .copies
            .iter()
            .any(|held| held.identity == identity)
    }

    /// Whether `payloads` are a part of the newest held copy, as a clipboard
    /// keeper offers it when the program that made it exits.
    pub(crate) fn newest_held_contains(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        let held = lock(&self.history_lock.held);
        let Some(HeldBody::Copy {
            payloads: newest, ..
        }) = held.copies.back().map(|held| &held.body)
        else {
            return false;
        };
        !payloads.is_empty()
            && payloads.len() < newest.len()
            && payloads.iter().all(|payload| newest.contains(payload))
    }

    /// Store what an earlier unlock could not.
    pub(crate) fn store_held_now(&self) {
        if self.held_count() == 0 {
            return;
        }
        let _ingest = self.lock_capture_ingest();
        let _op = lock(&self.profile_op);
        let Ok(guard) = self.store_read() else {
            return;
        };
        if let Some(store) = guard.as_ref() {
            let mut captured = Vec::new();
            let stored = self.store_held(store, None, &mut captured);
            self.plugin_held_captured(&captured);
            drop(guard);
            if stored > 0 {
                self.notify_history_changed();
            }
        }
    }

    /// Store the held copies, oldest first, and count those stored. Those that
    /// fail stay queued, in their order, for the next try. The caller holds
    /// `capture_ingest` and `profile_op`.
    fn store_held(
        &self,
        store: &Store,
        passphrase: Option<&SecretString>,
        captured: &mut Vec<uuid::Uuid>,
    ) -> usize {
        let Ok(cfg) = self.config.lock().map(|config| config.clone()) else {
            return 0;
        };
        let skips = std::mem::take(&mut lock(&self.history_lock.held).skips);
        for _ in 0..skips {
            let _ = store.record_privacy_skip();
        }
        let passphrase = passphrase.map(|secret| {
            secret
                .expose_secret()
                .trim_matches(['\r', '\n', '\0', ' ', '\t'])
        });
        let waiting = self.held_count();
        let mut stored = 0;
        let mut failed = Vec::new();
        for _ in 0..waiting {
            let Some(held) = lock(&self.history_lock.held).take() else {
                break;
            };
            if passphrase.is_some_and(|text| !text.is_empty() && held.says(text)) {
                continue;
            }
            if Self::store_one_held(store, &cfg, &held, captured) {
                stored += 1;
            } else {
                failed.push(held);
            }
        }
        let mut queue = lock(&self.history_lock.held);
        for held in failed.into_iter().rev() {
            queue.put_back(held);
        }
        stored
    }

    fn store_one_held(
        store: &Store,
        cfg: &clipmonger_core::Config,
        held: &Held,
        captured: &mut Vec<uuid::Uuid>,
    ) -> bool {
        match &held.body {
            HeldBody::Copy {
                payloads,
                picture,
                source_app,
            } => {
                if held.initial && store.contains_payloads(payloads).unwrap_or(false) {
                    return true;
                }
                let picture = Self::store_office_picture(
                    store,
                    &held.origin,
                    crate::office_split::OfficePicture {
                        payloads: picture.clone(),
                    },
                    source_app.as_deref(),
                    cfg,
                    held.at_ms.saturating_sub(1),
                );
                let (decision, _) = crate::store_payloads_from(
                    store,
                    &held.origin,
                    false,
                    payloads,
                    held.at_ms,
                    held.program.as_deref(),
                );
                let stored = !matches!(decision, StoreDecision::Failed);
                if let StoreDecision::Stored(id) | StoreDecision::MovedToTop(id) = decision {
                    captured.push(id);
                }
                if let (false, Some(picture)) = (stored, &picture) {
                    let _ = Self::rollback_office_picture(store, picture);
                }
                stored
            }
            HeldBody::Stub(entries) => {
                if held.initial
                    && crate::matches_startup_stub(store, entries, cfg.monitor.max_bytes)
                        .unwrap_or(false)
                {
                    return true;
                }
                let stored = crate::store_stub(
                    store,
                    &held.origin,
                    entries,
                    cfg.monitor.max_bytes,
                    held.at_ms,
                    clipmonger_core::entropy::random_u64,
                    false,
                    held.program.as_deref(),
                );
                if let Ok(id) = stored {
                    captured.push(id);
                }
                stored.is_ok()
            }
        }
    }

    /// Keep the chords of the permanent clips of an encrypted history where
    /// they can be read while it is locked.
    pub(crate) fn save_side_list(&self) {
        if !lock(&self.history_lock.info).encrypted {
            return;
        }
        let Ok(guard) = self.store_read() else {
            return;
        };
        if let Some(store) = guard.as_ref() {
            self.write_side_list(store);
        }
    }

    fn write_side_list(&self, store: &Store) {
        let (Some(rows), Some(profile)) = (side_rows(store), self.config_profile()) else {
            return;
        };
        let list: Vec<Value> = rows
            .iter()
            .map(|row| json!({"id": row.id, "chord": row.chord, "macro": row.is_macro}))
            .collect();
        lock(&self.history_lock.info).side = rows;
        let written = clipmonger_core::config_stage::ConfigStage::create(
            &profile.join(store_files::HOTKEY_FILE),
            Value::Array(list).to_string().as_bytes(),
        )
        .and_then(clipmonger_core::config_stage::ConfigStage::commit);
        if let Err(error) = written {
            eprintln!("daemon: hotkey list not saved: {}", error.kind());
        }
    }

    fn remove_side_list(&self) {
        lock(&self.history_lock.info).side.clear();
        let Some(profile) = self.config_profile() else {
            return;
        };
        match std::fs::remove_file(profile.join(store_files::HOTKEY_FILE)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("daemon: hotkey list not removed: {}", error.kind());
            }
            _ => {}
        }
    }

    /// The chords of a locked history: the permanent ones from the side list.
    pub(crate) fn side_hotkeys(&self) -> Vec<(uuid::Uuid, String)> {
        lock(&self.history_lock.info)
            .side
            .iter()
            .map(|row| (row.id, row.chord.clone()))
            .collect()
    }

    #[cfg(linux_wayland)]
    pub(crate) fn side_is_macro(&self, id: uuid::Uuid) -> bool {
        lock(&self.history_lock.info)
            .side
            .iter()
            .any(|row| row.id == id && row.is_macro)
    }

    /// `permanent.list` without the history: the chords alone, among the extra
    /// ones, which the GNOME extension binds alike.
    pub(crate) fn locked_permanent_list(&self, params: &Value) -> Value {
        let first = params.get("group").and_then(Value::as_str).is_none()
            && params.get("offset").and_then(Value::as_u64).unwrap_or(0) == 0;
        let mut extra = self.extra_hotkeys();
        if first {
            extra.extend(
                self.side_hotkeys()
                    .into_iter()
                    .map(|(id, chord)| json!({"id": id, "hotkey": chord})),
            );
        }
        json!({
            "permanents": [],
            "extra_hotkeys": extra,
            "truncated": false,
            "next_offset": Value::Null,
            "oversized": 0,
        })
    }

    /// A permanent hotkey pressed while locked asks for the passphrase.
    pub(crate) fn ask_to_unlock(&self, id: uuid::Uuid) -> bool {
        let works_locked = [
            crate::IGNORE_NEXT_ID,
            crate::PLAIN_PASTE_ID,
            crate::PASTE_QUEUE_ID,
        ]
        .contains(&id);
        if works_locked || !self.history_locked() {
            return false;
        }
        // Never `Press`: a second one would close the question.
        self.trigger_popup(crate::popup::PopupSource::CliRequest);
        true
    }

    #[cfg(all(test, unix))]
    pub(crate) fn pretend_locked(&self) {
        self.history_lock.locked.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn end_unlock_pause(&self) {
        lock(&self.history_lock.info).retry_at = None;
    }

    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> u64 {
        lock(&self.history_lock.held).bytes
    }
}

fn keychain_marked(profile: &Path) -> bool {
    std::fs::symlink_metadata(profile.join(store_files::KEYCHAIN_MARKER)).is_ok()
}

fn pause_left_ms(retry_at: Option<Instant>) -> u64 {
    retry_at.map_or(0, |at| {
        let left = at.saturating_duration_since(Instant::now());
        u64::try_from(left.as_millis()).unwrap_or(u64::MAX)
    })
}

fn try_later(wait_ms: u64) -> String {
    format!("try again in {} s", wait_ms.div_ceil(1000))
}

fn refusal(error: &str, message: &str, retry_after_ms: u64) -> Value {
    json!({
        "unlocked": false,
        "error": error,
        "message": message,
        "retry_after_ms": retry_after_ms,
    })
}
