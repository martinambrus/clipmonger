//! SQLite clip store: schema, open path, blobs, retention, backup/restore.
//!
//! Implements seg-03 S3/S4/S6 under driver freeze D-F1..F5, D-F9, D-F10.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::config::DbConfig;
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::db_open;
use crate::error::{BackendKind, CoreError};
use crate::hash::spelling_hashes;
use crate::key_file::{DataKey, SecretString};
use crate::model::{Clip, PermanentClip, PermanentKind, Rev};
use crate::policy::Limits;
use crate::store_files::{self, ProfileState};
use crate::transfer::record::{MAX_NAME_CHARS, MAX_PERMANENT_BYTES};
use crate::transfer::TransferError;

#[path = "compact_index.rs"]
mod compact_index;

#[path = "store_import.rs"]
pub(crate) mod store_import;
pub use compact_index::IndexStatus as CompactIndexStatus;

#[path = "compact_scan.rs"]
mod compact_scan;
pub use crate::sql_text_stream::TextStreamError;
pub use compact_scan::{ClipFacts, CompactHit, CompactKind, ScanChunk, ScanError};
#[path = "compact_registry.rs"]
mod compact_registry;
#[path = "convert.rs"]
pub mod convert;
pub use compact_registry::{SnapshotError, SnapshotToken};
use convert::restore_encrypted::{self, Keyed};

/// Schema version this code reads and writes (D-F1).
const SCHEMA_VERSION: i64 = 1;
/// Per-payload inline limit in bytes (D-F3, KiB = 1024).
pub(crate) const INLINE_LIMIT: usize = 256 * 1024;
/// Longest text an edit may give a clip, in bytes.
pub const MAX_EDIT_TEXT_BYTES: usize = 256 * 1024;
// An edited text is stored inline: an edit writes no blob file.
const _: () = assert!(MAX_EDIT_TEXT_BYTES <= INLINE_LIMIT);
/// Longest clip title, in characters.
pub const MAX_TITLE_CHARS: usize = 200;
/// Characters of a clip's text kept as its preview.
pub const PREVIEW_CHARS: usize = 200;
/// Dedupe scan window (matches default `history.dedupe_window`).
const DEDUPE_WINDOW: usize = 100;
/// Legacy startup matching examines only a bounded recent slice of history.
const STARTUP_LEGACY_ROWS: usize = 500;
const STARTUP_LEGACY_TIME: Duration = Duration::from_millis(150);
/// Selected clip IDs per metadata query, below SQLite's minimum variable limit.
const METADATA_BATCH_SIZE: usize = 128;
/// Largest single ZIP entry accepted by restore.
pub(crate) const RESTORE_MAX_ENTRY: u64 = 1024 * 1024 * 1024;
/// Largest total ZIP payload accepted by restore.
pub(crate) const RESTORE_MAX_TOTAL: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum raw `config.toml` bytes accepted for backup or restore.
/// Documented reasonable bound: 1 MiB (typical config is < 10 KiB but allows
/// extensive comments and future unknown fields; prevents unbounded allocation).
pub(crate) const CONFIG_MAX_BYTES: u64 = 1024 * 1024;
/// Databases up to this size are cheap enough to rewrite on the spot.
const SMALL_DB_BYTES: i64 = 4 * 1024 * 1024;
/// From this many clips on, rewriting the search index once beats erasing
/// each entry in place.
const BULK_ERASE: usize = 32;
/// Quiet time before a large database is rewritten after a deletion.
const SCRUB_QUIET: Duration = Duration::from_secs(30);
const DAY_MS: i64 = 86_400_000;
/// How long a deleted clip's identity is remembered.
const TOMBSTONE_MS: i64 = 7 * DAY_MS;
/// DB file name inside a profile directory.
const DB_NAME: &str = crate::store_files::PLAIN_DB;
/// Lock file beside the DB: shared while large items are written, exclusive
/// while files are erased. The DB file itself is left to `SQLite`'s own locks.
const BLOB_LOCK_NAME: &str = "blobs.lock";
const BACKUP_LOCK_NAME: &str = "lock";
const RESTORE_LOCK_NAME: &str = "restore.lock";
/// In a restore stage: the restored store opened.
const RESTORE_DONE_NAME: &str = "installed";
/// Bounds on the leftover cleanup of one run.
const LEFTOVER_ENTRIES: usize = 100_000;
const LEFTOVER_INTENTS: usize = 1000;
/// Most entries a restored archive may list: each one becomes a file.
const RESTORE_MAX_ENTRIES: usize = 1_000_000;
/// DDL for tables and indexes (the FTS table is created separately).
const SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
    "CREATE TABLE IF NOT EXISTS clips(
  id TEXT PRIMARY KEY, created_ms INTEGER NOT NULL, source_app TEXT,
  source_os TEXT NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
  removed INTEGER NOT NULL DEFAULT 0, preview TEXT NOT NULL DEFAULT '',
  search_text TEXT NOT NULL DEFAULT '', bytes_total INTEGER NOT NULL DEFAULT 0,
  content_hash TEXT NOT NULL, rev_ms INTEGER NOT NULL, rev_dev TEXT NOT NULL,
  rev_ctr INTEGER NOT NULL DEFAULT 0, last_used_ms INTEGER NOT NULL,
  origin_dev TEXT NOT NULL DEFAULT '', origin TEXT NOT NULL DEFAULT '');",
    "CREATE INDEX IF NOT EXISTS idx_clips_created ON clips(created_ms DESC);",
    "CREATE INDEX IF NOT EXISTS idx_clips_content ON clips(content_hash);",
    "CREATE INDEX IF NOT EXISTS idx_clips_live_recency ON clips(last_used_ms DESC, id DESC) WHERE removed=0;",
    "CREATE TABLE IF NOT EXISTS clip_payloads(
  clip_id TEXT NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
  mime TEXT NOT NULL, external INTEGER NOT NULL DEFAULT 0,
  data BLOB, blob_key TEXT, native_id TEXT,
  PRIMARY KEY(clip_id, mime));",
    "CREATE TABLE IF NOT EXISTS clip_blobs(
  blob_key TEXT PRIMARY KEY, sha256 TEXT NOT NULL, bytes INTEGER NOT NULL,
  codec TEXT NOT NULL DEFAULT 'raw', created_ms INTEGER NOT NULL);",
    "CREATE TABLE IF NOT EXISTS blob_intents(blob_key TEXT PRIMARY KEY);",
    "CREATE TABLE IF NOT EXISTS uri_payload_versions(clip_id TEXT PRIMARY KEY, version INTEGER NOT NULL);",
    "CREATE TABLE IF NOT EXISTS uri_search(clip_id TEXT PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE, version INTEGER NOT NULL, parser_version INTEGER NOT NULL, names TEXT NOT NULL);",
    "CREATE TRIGGER IF NOT EXISTS uri_payload_insert AFTER INSERT ON clip_payloads WHEN NEW.mime='text/uri-list' BEGIN INSERT INTO uri_payload_versions VALUES(NEW.clip_id,1) ON CONFLICT(clip_id) DO UPDATE SET version=version+1; DELETE FROM uri_search WHERE clip_id=NEW.clip_id; END;",
    "CREATE TRIGGER IF NOT EXISTS uri_payload_delete AFTER DELETE ON clip_payloads WHEN OLD.mime='text/uri-list' BEGIN INSERT INTO uri_payload_versions VALUES(OLD.clip_id,1) ON CONFLICT(clip_id) DO UPDATE SET version=version+1; DELETE FROM uri_search WHERE clip_id=OLD.clip_id; END;",
    "CREATE TRIGGER IF NOT EXISTS uri_payload_update AFTER UPDATE ON clip_payloads WHEN OLD.mime='text/uri-list' OR NEW.mime='text/uri-list' BEGIN INSERT INTO uri_payload_versions VALUES(OLD.clip_id,1) ON CONFLICT(clip_id) DO UPDATE SET version=version+1; DELETE FROM uri_search WHERE clip_id=OLD.clip_id; END;",
    "CREATE TABLE IF NOT EXISTS tombstones(clip_id TEXT PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE, deleted_ms INTEGER NOT NULL);",
    "CREATE TABLE IF NOT EXISTS perm_groups(name TEXT PRIMARY KEY, system INTEGER NOT NULL DEFAULT 0);",
    "CREATE TABLE IF NOT EXISTS permanents(
  id TEXT PRIMARY KEY, grp TEXT NOT NULL REFERENCES perm_groups(name),
  name TEXT NOT NULL, hotkey TEXT, kind TEXT NOT NULL,
  body TEXT NOT NULL, js TEXT,
  rev_ms INTEGER NOT NULL, rev_dev TEXT NOT NULL, rev_ctr INTEGER NOT NULL DEFAULT 0);",
    // Beside `clips`, not in it, so that older versions still open the store.
    "CREATE TABLE IF NOT EXISTS clip_extras(clip_id TEXT PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE, title TEXT NOT NULL DEFAULT '');",
    "CREATE TABLE IF NOT EXISTS perm_extras(id TEXT PRIMARY KEY REFERENCES permanents(id) ON DELETE CASCADE, pos INTEGER, run_in_shell INTEGER NOT NULL DEFAULT 0);",
    "CREATE TABLE IF NOT EXISTS perm_group_order(name TEXT PRIMARY KEY REFERENCES perm_groups(name) ON DELETE CASCADE, pos INTEGER);",
    // What capture learnt about a file list.
    "CREATE TABLE IF NOT EXISTS clip_files(clip_id TEXT PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE, files INTEGER NOT NULL, folder INTEGER NOT NULL);",
];

/// Counter for unique scratch directory names.
static TMP_CTR: AtomicU64 = AtomicU64::new(0);

/// One clip's payloads: MIME plus raw bytes.
pub type ClipPayloads = Vec<(String, Vec<u8>)>;

/// Payload row joined with its blob metadata for verification.
type VerifiedPayload = (
    String,
    i64,
    Option<Vec<u8>>,
    Option<String>,
    Option<String>,
    Option<i64>,
);

/// Outcome of [`Store::insert_clip`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertOutcome {
    /// New row stored.
    Inserted(Uuid),
    /// Duplicate content: the existing row moved to top.
    MovedToTop(Uuid),
    /// Metadata-only stub (no payloads stored).
    Stubbed(Uuid),
}

/// Why [`Store::edit_clip`] changed nothing. Never carries content.
#[derive(Debug, thiserror::Error)]
pub enum EditError {
    /// No live clip has this ID.
    #[error("no such clip")]
    NotFound,
    /// The clip's content is not the one the edit was made from.
    #[error("the clip has changed")]
    Conflict,
    /// The new title or text is not accepted for this clip.
    #[error("{0}")]
    Refused(&'static str),
    /// The store failed or refuses writes.
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// Bounded single-MIME payload snapshot (P4 Task 20 Part 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadSnapshot {
    /// Clip identity (v7 UUID).
    pub clip_id: Uuid,
    /// Stored content hash (hex SHA-256, local dedupe only).
    pub content_hash: String,
    /// Canonical MIME of the selected payload (exact match).
    pub mime: String,
    /// Raw payload bytes (bounded by caller cap).
    pub data: Vec<u8>,
}

/// Result of [`Store::gc_blobs`].
#[derive(Debug, Clone)]
pub struct GcReport {
    /// Orphan files moved to quarantine.
    pub orphaned_files: u64,
    /// Blob rows with no live payload reference (kept, reported).
    pub dangling_blobs: u64,
    /// Directory orphans were moved to.
    pub quarantine_dir: PathBuf,
}

/// One named permanent group (row of `perm_groups` + live clip count).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermGroup {
    /// Group name (primary key).
    pub name: String,
    /// System groups are hidden from popup tabs.
    pub system: bool,
    /// Number of permanents in the group.
    pub count: u64,
}

/// Columns selected for a permanent row, in order; the shell tick follows.
const PERM_COLS: &str =
    "p.id, p.grp, p.name, p.hotkey, p.kind, p.body, p.js, p.rev_ms, p.rev_dev, p.rev_ctr";

/// Raw permanent row tuple over [`PERM_COLS`] and the shell tick.
type PermRow = (
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    i64,
    String,
    i64,
    bool,
);

/// `SELECT` over `permanents p` in the order they are listed: by group, then
/// placed rows before the rest, which go by name. `{shell}` in `columns` is
/// the shell tick. A read-only handle on an older store has no side tables.
fn perm_select(conn: &Connection, columns: &str, filter: &str) -> Result<String, CoreError> {
    let extras = has_table(conn, "perm_extras").map_err(|e| db_err(&e))?;
    let placed = has_table(conn, "perm_group_order").map_err(|e| db_err(&e))?;
    let columns = columns.replace(
        "{shell}",
        if extras {
            "IFNULL(e.run_in_shell, 0)"
        } else {
            "0"
        },
    );
    let mut from = "permanents p".to_string();
    let mut order = Vec::new();
    if placed {
        from.push_str(" LEFT JOIN perm_group_order o ON o.name=p.grp");
        order.push("o.pos IS NULL, o.pos");
    }
    order.push("p.grp");
    if extras {
        from.push_str(" LEFT JOIN perm_extras e ON e.id=p.id");
        order.push("e.pos IS NULL, e.pos");
    }
    order.push("p.name, p.id");
    Ok(format!(
        "SELECT {columns} FROM {from} WHERE {filter} ORDER BY {}",
        order.join(", ")
    ))
}

/// The permanent rows that `filter` picks, in listed order.
fn perm_rows(
    conn: &Connection,
    filter: &str,
    values: impl rusqlite::Params,
) -> Result<Vec<PermanentClip>, CoreError> {
    let sql = perm_select(conn, &format!("{PERM_COLS}, {{shell}}"), filter)?;
    let mut stmt = conn.prepare(&sql).map_err(|e| db_err(&e))?;
    let rows: Vec<PermRow> = stmt
        .query_map(values, |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })
        .map_err(|e| db_err(&e))?
        .collect::<Result<_, _>>()
        .map_err(|e| db_err(&e))?;
    rows.into_iter().map(perm_from_row).collect()
}

/// Group names in listed order.
fn group_names(conn: &Connection) -> Result<Vec<String>, CoreError> {
    let sql = if has_table(conn, "perm_group_order").map_err(|e| db_err(&e))? {
        "SELECT g.name FROM perm_groups g LEFT JOIN perm_group_order o ON o.name=g.name \
         ORDER BY o.pos IS NULL, o.pos, g.name"
    } else {
        "SELECT name FROM perm_groups ORDER BY name"
    };
    let mut stmt = conn.prepare(sql).map_err(|e| db_err(&e))?;
    let names = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| db_err(&e))?
        .collect::<Result<_, _>>()
        .map_err(|e| db_err(&e))?;
    Ok(names)
}

/// Ids of the clips of one group, in listed order.
fn clip_ids(conn: &Connection, group: &str) -> Result<Vec<String>, CoreError> {
    let sql = perm_select(conn, "p.id", "p.grp=?1")?;
    let mut stmt = conn.prepare(&sql).map_err(|e| db_err(&e))?;
    let ids = stmt
        .query_map(params![group], |r| r.get(0))
        .map_err(|e| db_err(&e))?
        .collect::<Result<_, _>>()
        .map_err(|e| db_err(&e))?;
    Ok(ids)
}

fn set_group_pos(conn: &Connection, name: &str, pos: i64) -> Result<(), CoreError> {
    conn.prepare_cached(
        "INSERT INTO perm_group_order(name, pos) VALUES(?1, ?2) \
         ON CONFLICT(name) DO UPDATE SET pos=?2",
    )
    .and_then(|mut stmt| stmt.execute(params![name, pos]))
    .map(drop)
    .map_err(|e| db_err(&e))
}

fn set_clip_pos(conn: &Connection, id: &str, pos: i64) -> Result<(), CoreError> {
    conn.prepare_cached(
        "INSERT INTO perm_extras(id, pos) VALUES(?1, ?2) ON CONFLICT(id) DO UPDATE SET pos=?2",
    )
    .and_then(|mut stmt| stmt.execute(params![id, pos]))
    .map(drop)
    .map_err(|e| db_err(&e))
}

/// Move `item` one place up or down in `items`; `false` when it cannot go.
fn step_one(items: &mut [String], item: &str, up: bool) -> bool {
    let Some(at) = items.iter().position(|i| i == item) else {
        return false;
    };
    let to = if up {
        at.checked_sub(1)
    } else {
        Some(at + 1).filter(|to| *to < items.len())
    };
    to.map(|to| items.swap(at, to)).is_some()
}

/// The stored text of a kind that can be saved.
fn saved_kind(kind: PermanentKind) -> Result<&'static str, CoreError> {
    match kind {
        PermanentKind::Paste => Ok("Paste"),
        PermanentKind::Macro => Ok("Macro"),
        PermanentKind::System => Err(CoreError::Config {
            message: "permanent kind must be Paste or Macro".to_string(),
        }),
    }
}

/// Convert one raw permanent row, rejecting unknown kind text as corrupt.
fn perm_from_row(row: PermRow) -> Result<PermanentClip, CoreError> {
    let (id, group, name, hotkey, kind, body, js, wall_ms, dev, ctr, run_in_shell) = row;
    let kind = match kind.as_str() {
        "Paste" => PermanentKind::Paste,
        "Macro" => PermanentKind::Macro,
        "System" => PermanentKind::System,
        other => {
            return Err(CoreError::Corrupt {
                message: format!("unknown permanent kind {other}"),
            })
        }
    };
    let id = id.parse::<Uuid>().map_err(|e| CoreError::Corrupt {
        message: format!("bad permanent id: {e}"),
    })?;
    Ok(PermanentClip {
        id,
        group,
        name,
        hotkey,
        kind,
        body,
        js,
        rev: Rev {
            wall_ms,
            dev,
            ctr: u64::try_from(ctr.max(0)).unwrap_or(u64::MAX),
        },
        run_in_shell,
        js_on: false,
    })
}

/// Validate and trim permanent group/name/body; body stays verbatim. A macro
/// with a script needs no text.
fn validate_perm_fields(
    group: &str,
    name: &str,
    body: &str,
    kind: PermanentKind,
    js: Option<&str>,
) -> Result<(String, String), CoreError> {
    let group = group.trim();
    let name = name.trim();
    if group.is_empty() || group.chars().any(char::is_control) {
        return Err(CoreError::Config {
            message: "permanent group must be non-empty without control characters".to_string(),
        });
    }
    if name.is_empty() {
        return Err(CoreError::Config {
            message: "permanent name must be non-empty".to_string(),
        });
    }
    let scripted = kind == PermanentKind::Macro && js.is_some_and(|js| !js.trim().is_empty());
    if body.is_empty() && !scripted {
        return Err(CoreError::Config {
            message: "permanent body must be non-empty".to_string(),
        });
    }
    Ok((group.to_string(), name.to_string()))
}

/// A name or text is saved only if an import would take it. Only what is new
/// is checked: what is already longer stays usable.
fn check_perm_name(what: &str, name: &str) -> Result<(), CoreError> {
    if name.chars().nth(MAX_NAME_CHARS).is_some() {
        return Err(CoreError::Config {
            message: format!("{what} is longer than {MAX_NAME_CHARS} characters"),
        });
    }
    Ok(())
}

/// [`check_perm_name`] for a group, which may hold more clips however long
/// its name is once it exists.
fn check_perm_group(conn: &Connection, group: &str) -> Result<(), CoreError> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM perm_groups WHERE name=?1)",
            params![group],
            |r| r.get(0),
        )
        .map_err(|e| db_err(&e))?;
    if exists {
        return Ok(());
    }
    check_perm_name("permanent group name", group)
}

fn check_perm_text(body: &str, js: Option<&str>) -> Result<(), CoreError> {
    if body.len() + js.map_or(0, str::len) > MAX_PERMANENT_BYTES {
        return Err(CoreError::Config {
            message: format!(
                "permanent text is larger than {} KiB",
                MAX_PERMANENT_BYTES / 1024
            ),
        });
    }
    Ok(())
}

/// Normalise an optional hotkey: trimmed, empty becomes `None`.
fn norm_hotkey(hotkey: Option<&str>) -> Option<String> {
    hotkey
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(ToString::to_string)
}

// These operation failures exist only in unit-test builds, never in the runtime API.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestoreFault {
    ExtractSync(usize),
    ExtractDirSync(usize),
    OldMove(usize),
    NewMove(usize),
    NewOpen,
    RollbackRemove,
    RollbackRename,
    OldOpen,
    Close,
    /// Syncing the profile folder after the new data moved in.
    ProfileSync,
    /// The process dies after the restored store opened: the stage stays.
    CrashAfterOpen,
}
#[cfg(test)]
thread_local! {
    static RESTORE_FAULTS: std::cell::RefCell<Vec<RestoreFault>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(test)]
thread_local! {
    static RESTORE_ENTRY_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(RESTORE_MAX_ENTRIES) };
}
fn restore_entry_cap() -> usize {
    #[cfg(test)]
    let cap = RESTORE_ENTRY_CAP.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let cap = RESTORE_MAX_ENTRIES;
    cap
}
#[cfg(test)]
fn check_restore_fault(point: RestoreFault) -> Result<(), CoreError> {
    RESTORE_FAULTS.with(|faults| {
        let mut faults = faults.borrow_mut();
        if let Some(index) = faults.iter().position(|fault| *fault == point) {
            faults.remove(index);
            return Err(CoreError::Io(std::io::Error::other(format!(
                "injected {point:?}"
            ))));
        }
        Ok(())
    })
}
macro_rules! restore_point {
    ($point:expr) => {{
        #[cfg(test)]
        {
            check_restore_fault($point)
        }
        #[cfg(not(test))]
        {
            Ok::<(), CoreError>(())
        }
    }};
}
use restore_point;

/// What [`Store::diagnostics`] reports.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DbInfo {
    /// Size of the database file.
    pub db_bytes: u64,
    /// Size of its write-ahead log.
    pub wal_bytes: u64,
    /// Total size of the external blob files.
    pub blob_bytes: u64,
    /// Free pages inside the database file, which compacting returns.
    pub free_bytes: u64,
    /// Schema version (`PRAGMA user_version`).
    pub schema: u64,
    /// Live clips.
    pub clips: u64,
    /// Deleted clips of which a tombstone row is left.
    pub removed: u64,
    /// The store is a read-only recovery handle.
    pub read_only: bool,
}

/// One permanent clip as [`Store::permanent_index`] names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermanentRef {
    pub id: Uuid,
    pub hotkey: Option<String>,
    pub body_bytes: u64,
    /// Of the paste or macro kind, the ones that are exported.
    pub travels: bool,
}

/// SQLite-backed clip store.
#[derive(Debug)]
pub struct Store {
    /// Path to `blobs/`.
    blobs: PathBuf,
    /// Path to DB file.
    db_path: PathBuf,
    /// The key of an encrypted history, for every later connection.
    key: Option<DataKey>,
    /// Connection guarded for shared `&self` use across threads.
    conn: Mutex<Connection>,
    /// True when FTS5 is available (probed at open).
    fts: bool,
    /// True for recovery handles: every write is refused.
    read_only: bool,
    /// Owned read snapshots; no connection escapes this registry.
    compact_snapshots: Mutex<compact_registry::Registry>,
    uri_epoch: AtomicU64,
    uri_incomplete: std::sync::atomic::AtomicBool,
    /// The last full sweep could not index some clip ([`Store::uri_search_failed`]).
    uri_failed: std::sync::atomic::AtomicBool,
    uri_maintenance: Mutex<UriMaintenance>,
    /// Keeps a blob sweep from unlinking a file an insert has written but not
    /// yet committed. Taken before `conn`, never while holding it.
    blob_gate: Mutex<()>,
    /// When this handle last erased content.
    last_erase: Mutex<Option<Instant>>,
}

#[derive(Debug, Default)]
struct UriMaintenance {
    after: Option<i64>,
    failed: bool,
    epoch: u64,
}

/// Wrap a `rusqlite` failure as a backend error.
fn db_err(e: &rusqlite::Error) -> CoreError {
    CoreError::Backend {
        backend: "sqlite".to_string(),
        kind: BackendKind::Internal,
        message: e.to_string(),
    }
}

/// Wrap a `zip` failure as a backend error.
fn zip_err(e: &zip::result::ZipError) -> CoreError {
    CoreError::Backend {
        backend: "zip".to_string(),
        kind: BackendKind::Internal,
        message: e.to_string(),
    }
}

/// Refusal returned by every write on a recovery handle.
fn readonly_err() -> CoreError {
    CoreError::Unsupported {
        message: "store is open read-only for recovery".to_string(),
    }
}

/// Current wall-clock time in unix millis.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .map_or(i64::MAX, |m| i64::try_from(m).unwrap_or(i64::MAX))
}

/// Machine label for `meta.machine` (disambiguation only).
fn machine_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

/// Create a directory with user-only permissions on Unix.
fn mkdir(dir: &Path) -> Result<(), CoreError> {
    fs::create_dir_all(dir).map_err(CoreError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(dir).map_err(CoreError::Io)?.permissions();
        perms.set_mode(0o700);
        fs::set_permissions(dir, perms).map_err(CoreError::Io)?;
    }
    Ok(())
}

fn mkdir_if_missing(dir: &Path) -> Result<(), CoreError> {
    if dir.exists() {
        // The selected anchor is trusted; pin its canonical target in preparation.
        let meta = fs::metadata(dir).map_err(CoreError::Io)?;
        if !meta.is_dir() {
            return Err(CoreError::Corrupt {
                message: "profile exists as file".to_string(),
            });
        }
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(CoreError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(dir).map_err(CoreError::Io)?.permissions();
        perms.set_mode(0o700);
        fs::set_permissions(dir, perms).map_err(CoreError::Io)?;
    }
    Ok(())
}

fn create_stage_root(profile: &Path) -> Result<PathBuf, CoreError> {
    mkdir_if_missing(profile)?;
    for _ in 0..16 {
        let name = format!(
            ".restore-{}-{}",
            std::process::id(),
            Uuid::now_v7().as_simple()
        );
        let dir = profile.join(&name);
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::DirBuilderExt as _;
            fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let result = fs::create_dir(&dir);
        match result {
            Ok(()) => {
                let incoming = dir.join("incoming");
                let old = dir.join("old");
                let children = (|| -> Result<(), CoreError> {
                    fs::create_dir(&incoming).map_err(CoreError::Io)?;
                    fs::create_dir(&old).map_err(CoreError::Io)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt as _;
                        for p in [&incoming, &old] {
                            let mut perms = fs::metadata(p).map_err(CoreError::Io)?.permissions();
                            perms.set_mode(0o700);
                            fs::set_permissions(p, perms).map_err(CoreError::Io)?;
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = children {
                    let _ = fs::remove_dir_all(&dir);
                    return Err(error);
                }
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(CoreError::Io(e)),
        }
    }
    Err(CoreError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many restore collisions",
    )))
}

fn check_managed_not_symlink(path: &Path) -> Result<(), CoreError> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(CoreError::Unsupported {
                    message: format!("managed component is symlink: {}", path.display()),
                });
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    return Err(CoreError::Unsupported {
                        message: format!("managed component is reparse point: {}", path.display()),
                    });
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::Io(e)),
    }
}

/// Whether two paths name the same file: the same canonical path, or the
/// same file identity (device and inode on Unix, volume serial and file
/// index on Windows), which also catches hard links.
fn same_file(left: &Path, right: &Path) -> bool {
    if let (Ok(left), Ok(right)) = (left.canonicalize(), right.canonicalize()) {
        if left == right {
            return true;
        }
    }
    same_file::is_same_file(left, right).unwrap_or(false)
}

fn is_ancestor_managed(src: &Path, profile: &Path, config: bool) -> Result<bool, CoreError> {
    let source = src.canonicalize().map_err(CoreError::Io)?;
    for name in [
        DB_NAME,
        "clipstore.sqlite3-wal",
        "clipstore.sqlite3-shm",
        "blobs",
        store_files::ENCRYPTED_DB,
        "clipstore.enc.sqlite3-wal",
        "clipstore.enc.sqlite3-shm",
        store_files::KEY_FILE,
    ]
    .into_iter()
    .chain(config.then_some("config.toml"))
    {
        let managed = profile.join(name);
        if same_file(src, &managed) || source.starts_with(&managed) {
            return Ok(true);
        }
        if name == "blobs" && fs::symlink_metadata(&managed).is_ok_and(|m| m.is_dir()) {
            // Hard links cannot be resolved lexically. Inspect the managed blob leaves.
            for entry in fs::read_dir(&managed).map_err(CoreError::Io)? {
                if same_file(src, &entry.map_err(CoreError::Io)?.path()) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn check_restore_components(profile: &Path, config: bool) -> Result<(), CoreError> {
    let names: Vec<&str> = [
        DB_NAME,
        "clipstore.sqlite3-wal",
        "clipstore.sqlite3-shm",
        "blobs",
    ]
    .into_iter()
    .chain(config.then_some("config.toml"))
    .collect();
    check_components(profile, &names)
}

/// That the files a restore replaces in `profile` are what they should be.
fn check_components(profile: &Path, names: &[&str]) -> Result<(), CoreError> {
    #[cfg(unix)]
    let anchor_device = {
        use std::os::unix::fs::MetadataExt as _;
        fs::metadata(profile).map_err(CoreError::Io)?.dev()
    };
    for &name in names {
        let path = profile.join(name);
        check_managed_not_symlink(&path)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(CoreError::Io(error)),
        };
        if (name == "blobs" && !metadata.is_dir()) || (name != "blobs" && !metadata.is_file()) {
            return Err(CoreError::Unsupported {
                message: format!("wrong managed component type: {}", path.display()),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.dev() != anchor_device {
                return Err(CoreError::Unsupported {
                    message: format!("managed component crosses filesystem: {}", path.display()),
                });
            }
        }
    }
    Ok(())
}

fn ensure_profile_container(profile: &Path) -> Result<(), CoreError> {
    mkdir_if_missing(profile)
}

fn create_private_dir(prefix: &str) -> Result<PathBuf, CoreError> {
    for _ in 0..16 {
        let name = format!(
            "{}-{}-{}-{}",
            prefix,
            std::process::id(),
            TMP_CTR.fetch_add(1, Ordering::SeqCst),
            Uuid::now_v7().as_simple()
        );
        let dir = std::env::temp_dir().join(name);
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::DirBuilderExt as _;
            fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let result = fs::create_dir(&dir);
        match result {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(CoreError::Io(e)),
        }
    }
    Err(CoreError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many temp collisions",
    )))
}

#[cfg(test)]
thread_local! {
    static FAIL_DIR_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark a backup's scratch directory as in use. The lock gets its name only
/// once it is held, so an unheld `lock` always means the backup is gone.
/// `None` where files cannot be locked; such a directory is never erased.
fn lock_backup_dir(dir: &Path) -> std::io::Result<Option<fs::File>> {
    let new = dir.join("lock.new");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&new)?;
    if file.lock().is_err() {
        return Ok(None);
    }
    fs::rename(new, dir.join(BACKUP_LOCK_NAME))?;
    Ok(Some(file))
}

/// Erase the database and blob copies of backups that were killed, from the
/// temporary directory. A running backup holds its lock and keeps its copy.
/// Best effort.
pub fn erase_abandoned_backup_copies() {
    erase_abandoned_backup_copies_in(&std::env::temp_dir());
}

fn erase_abandoned_backup_copies_in(temp: &Path) {
    let Ok(entries) = fs::read_dir(temp) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_backup_dir_name) {
            continue;
        }
        // Neither call follows a symlink.
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() || !owned_by_current_user(&metadata) {
            continue;
        }
        let path = entry.path().join(BACKUP_LOCK_NAME);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let Ok(lock) = fs::OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        if lock.try_lock().is_err() {
            continue;
        }
        // Released first: Windows may refuse to remove a directory with an
        // open file, and nobody takes an abandoned lock again.
        drop(lock);
        let _ = fs::remove_dir_all(entry.path());
    }
}

/// `cm-backup-<pid>-<n>-<uuid>`, as [`create_private_dir`] names it.
fn is_backup_dir_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("cm-backup-") else {
        return false;
    };
    let mut parts = rest.split('-');
    parts.next().is_some_and(is_number)
        && parts.next().is_some_and(is_number)
        && parts.next().is_some_and(is_simple_uuid)
        && parts.next().is_none()
}

/// `.restore-<pid>-<uuid>`, as [`create_stage_root`] names it.
fn is_restore_stage_name(name: &str) -> bool {
    name.strip_prefix(".restore-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(pid, id)| is_number(pid) && is_simple_uuid(id))
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn is_simple_uuid(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(unix)]
#[allow(unsafe_code)] // std has no safe way to ask for the user id.
fn owned_by_current_user(metadata: &fs::Metadata) -> bool {
    // SAFETY: geteuid takes no arguments and cannot fail.
    let user = unsafe { libc::geteuid() };
    std::os::unix::fs::MetadataExt::uid(metadata) == user
}

#[cfg(not(unix))]
fn owned_by_current_user(_metadata: &fs::Metadata) -> bool {
    // The temporary directory is per user there.
    true
}

/// The lock that restores share while they own a stage, and that the cleanup
/// of stages needs alone.
fn restore_lock(profile: &Path) -> Result<fs::File, CoreError> {
    let path = profile.join(RESTORE_LOCK_NAME);
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Err(CoreError::Unsupported {
            message: format!("managed component is not a file: {}", path.display()),
        });
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map_err(CoreError::Io)
}

/// Whether an abandoned stage holds nothing that is needed: the restore
/// finished, or it never moved the old data in.
fn restore_stage_is_expendable(stage: &Path) -> bool {
    if fs::symlink_metadata(stage.join(RESTORE_DONE_NAME)).is_ok_and(|m| m.is_file()) {
        return true;
    }
    let old = stage.join("old");
    match fs::symlink_metadata(&old) {
        Ok(metadata) => {
            metadata.is_dir() && fs::read_dir(old).is_ok_and(|mut entries| entries.next().is_none())
        }
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Erase the stages of restores that ended without removing them. A stage
/// that still holds the old database, with no sign that the restore
/// finished, may be the only good copy and stays. Best effort.
fn erase_abandoned_restores(profile: &Path) {
    let Ok(entries) = fs::read_dir(profile) else {
        return;
    };
    let stages: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(is_restore_stage_name)
                // Does not follow a symlink.
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
        .map(|entry| entry.path())
        .collect();
    if stages.is_empty() {
        return;
    }
    let Ok(lock) = restore_lock(profile) else {
        return;
    };
    // Refused while a restore, in any process, is under way.
    if lock.try_lock().is_err() {
        return;
    }
    for stage in stages.iter().filter(|s| restore_stage_is_expendable(s)) {
        let _ = fs::remove_dir_all(stage);
    }
}

/// Sync directory entries after creating or renaming files (Unix only).
/// Filesystems without directory-sync support are accepted.
///
/// # Errors
/// Returns other I/O errors from opening or syncing the directory on Unix.
pub fn fsync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_DIR_SYNC.get() {
        return Err(std::io::Error::other("injected directory sync failure"));
    }
    #[cfg(unix)]
    {
        finish_directory_sync(fs::File::open(dir).and_then(|file| file.sync_all()))
    }
    #[cfg(not(unix))]
    {
        // Non-Unix platforms do not support syncing directories through File::open.
        let _ = dir;
        Ok(())
    }
}

#[cfg(unix)]
fn finish_directory_sync(result: std::io::Result<()>) -> std::io::Result<()> {
    finish_directory_sync_for(result, cfg!(target_os = "macos"))
}

#[cfg(unix)]
fn finish_directory_sync_for(result: std::io::Result<()>, macos: bool) -> std::io::Result<()> {
    match result {
        // The file is synced separately; some filesystems cannot sync directories.
        Err(error)
            if error.kind() == std::io::ErrorKind::Unsupported
                || error.raw_os_error().is_some_and(|code| {
                    [libc::EINVAL, libc::ENOTSUP, libc::EOPNOTSUPP].contains(&code)
                        // macOS sync_all uses F_FULLFSYNC, which may reject directories
                        // with ENOTTY even though their file data was synced separately.
                        || (macos && code == libc::ENOTTY)
                }) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Lowercase hex of bytes.
fn hex_of(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let hi = HEX.get((b >> 4) as usize).copied().unwrap_or(b'0');
        let lo = HEX.get((b & 15) as usize).copied().unwrap_or(b'0');
        out.push(hi as char);
        out.push(lo as char);
    }
    out
}

fn parse_blob_key(key: &str) -> Option<(String, u64)> {
    let bytes = key.as_bytes();
    if bytes.len() < 34 || bytes.len() > 52 {
        return None;
    }
    if bytes[32] != b'-' {
        return None;
    }
    let prefix = &key[..32];
    let size_str = &key[33..];
    if size_str.is_empty() || size_str.len() > 19 {
        return None;
    }
    for &b in prefix.as_bytes() {
        if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return None;
        }
    }
    if size_str == "0" {
    } else {
        if size_str.as_bytes()[0] == b'0' {
            return None;
        }
        for &b in size_str.as_bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
        }
    }
    for &b in size_str.as_bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
    }
    let size: u64 = size_str.parse().ok()?;
    if size > i64::MAX as u64 {
        return None;
    }
    if size_str != size.to_string() {
        return None;
    }
    Some((prefix.to_string(), size))
}

fn is_canonical_hex(s: &str, len: usize) -> bool {
    if s.len() != len {
        return false;
    }
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_blob_metadata(key: &str, sha256: &str, bytes: i64) -> Result<(), CoreError> {
    let (prefix, size) = parse_blob_key(key).ok_or_else(|| CoreError::Corrupt {
        message: "invalid blob key".to_string(),
    })?;
    if !is_canonical_hex(sha256, 64) {
        return Err(CoreError::Corrupt {
            message: "invalid blob sha256".to_string(),
        });
    }
    if !sha256.starts_with(&prefix) {
        return Err(CoreError::Corrupt {
            message: "blob sha prefix mismatch".to_string(),
        });
    }
    if bytes < 0 {
        return Err(CoreError::Corrupt {
            message: "invalid blob bytes".to_string(),
        });
    }
    if u64::try_from(bytes).ok() != Some(size) {
        return Err(CoreError::Corrupt {
            message: "blob bytes mismatch".to_string(),
        });
    }
    Ok(())
}

fn config_bytes_for_backup(profile: &Path) -> Result<Option<(Vec<u8>, u64, String)>, CoreError> {
    let path = profile.join("config.toml");
    match fs::symlink_metadata(&path) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(CoreError::Unsupported {
                    message: format!("config is symlink: {}", path.display()),
                });
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    return Err(CoreError::Unsupported {
                        message: format!("config is reparse point: {}", path.display()),
                    });
                }
            }
            if !m.is_file() {
                return Err(CoreError::Unsupported {
                    message: format!("config wrong type: {}", path.display()),
                });
            }
            if m.len() > CONFIG_MAX_BYTES {
                return Err(CoreError::Config {
                    message: "config exceeds size cap".to_string(),
                });
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CoreError::Io(e)),
    }
    check_managed_not_symlink(&path)?;
    let file = fs::File::open(&path).map_err(CoreError::Io)?;
    let mut buf = Vec::new();
    let n = file
        .take(CONFIG_MAX_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(CoreError::Io)?;
    if n as u64 > CONFIG_MAX_BYTES {
        return Err(CoreError::Config {
            message: "config exceeds size cap".to_string(),
        });
    }
    let sha = hex_of(&Sha256::digest(&buf));
    let len = buf.len() as u64;
    Ok(Some((buf, len, sha)))
}

fn validate_config_in_profile(
    tmp: &Path,
    man: &toml::Value,
) -> Result<Option<&'static str>, CoreError> {
    let bad = |msg: &str| CoreError::Config {
        message: msg.to_string(),
    };
    let config_path = tmp.join("config.toml");
    let file_meta = fs::symlink_metadata(&config_path);
    let file_exists = matches!(&file_meta, Ok(m) if m.is_file());
    let is_symlink = matches!(&file_meta, Ok(m) if m.file_type().is_symlink());
    if is_symlink {
        return Err(bad("config symlink rejected"));
    }
    if let Ok(m) = &file_meta {
        if m.is_dir() {
            return Err(bad("config wrong type"));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(bad("config reparse point rejected"));
            }
        }
        if m.len() > CONFIG_MAX_BYTES {
            return Err(bad("config exceeds size cap"));
        }
    }
    let manifest_bytes = man.get("config_bytes");
    let manifest_sha = man.get("config_sha256");
    if let (false, true) = (
        file_exists,
        manifest_bytes.is_some() || manifest_sha.is_some(),
    ) {
        return Err(bad("config metadata without file"));
    }
    if let Some(v) = manifest_bytes {
        let n = v
            .as_integer()
            .ok_or_else(|| bad("config_bytes not an integer"))?;
        if n < 0 {
            return Err(bad("config_bytes not a nonnegative integer"));
        }
        let _ = u64::try_from(n).map_err(|_| bad("config_bytes not a nonnegative integer"))?;
    }
    if let Some(v) = manifest_sha {
        let s = v
            .as_str()
            .ok_or_else(|| bad("config_sha256 not a string"))?;
        if !is_canonical_hex(s, 64) {
            return Err(bad("config sha256 invalid"));
        }
    }
    if file_exists {
        let file = fs::File::open(&config_path).map_err(CoreError::Io)?;
        let mut buf = Vec::new();
        let n = file
            .take(CONFIG_MAX_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(CoreError::Io)?;
        if n as u64 > CONFIG_MAX_BYTES {
            return Err(bad("config exceeds size cap"));
        }
        if let Some(v) = manifest_bytes {
            let expected = u64::try_from(v.as_integer().unwrap()).unwrap();
            if expected != buf.len() as u64 {
                return Err(bad("config size mismatch"));
            }
        }
        if let Some(v) = manifest_sha {
            let expected = v.as_str().unwrap();
            if hex_of(&Sha256::digest(&buf)) != expected {
                return Err(bad("config checksum mismatch"));
            }
        }
        // Integrity failures still refuse the archive. An unreadable settings
        // document must not prevent recovery of its clips.
        let Ok(text) = std::str::from_utf8(&buf) else {
            return Ok(Some("not_utf8"));
        };
        if text.parse::<toml::Table>().is_err() {
            return Ok(Some("invalid_toml"));
        }
    }
    Ok(None)
}

fn blobs_root_ok(blobs: &Path) -> Result<(), CoreError> {
    match fs::symlink_metadata(blobs) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(CoreError::Corrupt {
                    message: "blobs root is symlink".to_string(),
                });
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    return Err(CoreError::Corrupt {
                        message: "blobs root is reparse point".to_string(),
                    });
                }
            }
            if !m.is_dir() {
                return Err(CoreError::Corrupt {
                    message: "blobs root not a directory".to_string(),
                });
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(CoreError::Io(e)),
    }
    Ok(())
}

fn safe_blob_path(blobs: &Path, key: &str) -> Result<PathBuf, CoreError> {
    let (prefix, size) = parse_blob_key(key).ok_or_else(|| CoreError::Corrupt {
        message: "invalid blob key".to_string(),
    })?;
    let _ = prefix;
    let _ = size;
    blobs_root_ok(blobs)?;
    let path = blobs.join(key);
    match fs::symlink_metadata(&path) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(CoreError::Corrupt {
                    message: "blob path is symlink".to_string(),
                });
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    return Err(CoreError::Corrupt {
                        message: "blob reparse point".to_string(),
                    });
                }
            }
            if !m.is_file() {
                return Err(CoreError::Corrupt {
                    message: "blob not a regular file".to_string(),
                });
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(CoreError::Io(e)),
    }
    Ok(path)
}

fn safe_blob_read(blobs: &Path, key: &str, expect_sha: &str) -> Result<Vec<u8>, CoreError> {
    let (prefix, size) = parse_blob_key(key).ok_or_else(|| CoreError::Corrupt {
        message: "invalid blob key".to_string(),
    })?;
    let _ = prefix;
    let path = safe_blob_path(blobs, key)?;
    let meta = fs::symlink_metadata(&path).map_err(|_| CoreError::Corrupt {
        message: "missing external blob".to_string(),
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(CoreError::Corrupt {
            message: "blob not a regular file".to_string(),
        });
    }
    let file_len = meta.len();
    if file_len != size {
        return Err(CoreError::Corrupt {
            message: "external blob size mismatch".to_string(),
        });
    }
    let file = fs::File::open(&path).map_err(|_| CoreError::Corrupt {
        message: "missing external blob".to_string(),
    })?;
    let mut buf = Vec::new();
    let n = file
        .take(size + 1)
        .read_to_end(&mut buf)
        .map_err(CoreError::Io)?;
    if n as u64 != size {
        return Err(CoreError::Corrupt {
            message: "external blob size mismatch".to_string(),
        });
    }
    let mut h = Sha256::new();
    h.update(&buf);
    if hex_of(&h.finalize()) != expect_sha {
        return Err(CoreError::Corrupt {
            message: "external blob failed verification".to_string(),
        });
    }
    Ok(buf)
}

fn capped_read<R: std::io::Read>(reader: R, cap: usize) -> Result<Vec<u8>, CoreError> {
    let cap_plus_one = cap.checked_add(1).ok_or_else(|| CoreError::Backend {
        backend: "store".to_string(),
        kind: BackendKind::Internal,
        message: "cap overflow".to_string(),
    })?;
    let mut buf = Vec::new();
    let n = reader
        .take(cap_plus_one as u64)
        .read_to_end(&mut buf)
        .map_err(CoreError::Io)?;
    if n > cap {
        return Err(CoreError::TooLarge {
            message: format!("read {n} > cap {cap}"),
        });
    }
    Ok(buf)
}

// Keep path validation and the bounded read in one auditable operation.
#[allow(clippy::too_many_lines)]
fn safe_blob_read_capped(
    blobs: &Path,
    key: &str,
    expect_sha: &str,
    cap: usize,
) -> Result<Vec<u8>, CoreError> {
    let (prefix, size) = parse_blob_key(key).ok_or_else(|| CoreError::Corrupt {
        message: "invalid blob key".to_string(),
    })?;
    let _ = prefix;
    let cap_u64 = u64::try_from(cap).map_err(|_| CoreError::Backend {
        backend: "store".to_string(),
        kind: BackendKind::Internal,
        message: "cap overflow u64".to_string(),
    })?;
    if size > cap_u64 {
        return Err(CoreError::TooLarge {
            message: format!("blob size {size} > cap {cap}"),
        });
    }
    let path = safe_blob_path(blobs, key)?;
    // Open the leaf itself without following a final symlink/reparse point. The
    // subsequent checks apply to this handle, not to an earlier pathname check.
    // Ancestor replacement remains the pre-existing blobs-root boundary.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        const O_NONBLOCK: i32 = 0x800;
        const O_NOFOLLOW: i32 = 0x20000;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK | O_NOFOLLOW)
            .open(&path)
    };
    #[cfg(target_os = "macos")]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        // Darwin <sys/fcntl.h> values.
        const O_NONBLOCK: i32 = 0x0004;
        const O_NOFOLLOW: i32 = 0x0100;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK | O_NOFOLLOW)
            .open(&path)
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
    };
    #[cfg(not(any(
        windows,
        target_os = "macos",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )))]
    let file: std::io::Result<fs::File> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "safe blob leaf open unsupported on this platform",
    ));
    let file = file.map_err(|error| {
        if error.kind() == std::io::ErrorKind::Unsupported {
            CoreError::Unsupported {
                message: "safe blob leaf open unsupported on this platform".to_string(),
            }
        } else {
            CoreError::Corrupt {
                message: "missing or unsafe external blob".to_string(),
            }
        }
    })?;
    let meta = file.metadata().map_err(CoreError::Io)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(CoreError::Corrupt {
                message: "blob reparse point".to_string(),
            });
        }
    }
    if !meta.is_file() {
        return Err(CoreError::Corrupt {
            message: "blob not a regular file".to_string(),
        });
    }
    let file_len = meta.len();
    if file_len != size {
        return Err(CoreError::Corrupt {
            message: "external blob size mismatch".to_string(),
        });
    }
    if file_len > cap_u64 {
        return Err(CoreError::TooLarge {
            message: format!("blob file {file_len} > cap {cap}"),
        });
    }
    let buf = capped_read(file, cap)?;
    if buf.len() as u64 != size {
        if buf.len() as u64 > cap_u64 {
            return Err(CoreError::TooLarge {
                message: "external blob exceeds cap on read".to_string(),
            });
        }
        return Err(CoreError::Corrupt {
            message: "external blob size mismatch".to_string(),
        });
    }
    let mut h = Sha256::new();
    h.update(&buf);
    if hex_of(&h.finalize()) != expect_sha {
        return Err(CoreError::Corrupt {
            message: "external blob failed verification".to_string(),
        });
    }
    Ok(buf)
}

fn validate_db_keys(conn: &Connection) -> Result<(), CoreError> {
    validate_db_keys_opening(conn, None).map_err(|error| match error {
        TypedOpenError::Fatal(error) => error,
        TypedOpenError::Retryable { stage, err } => operational_err(&err, stage),
    })
}

fn validate_db_keys_opening(
    conn: &Connection,
    budget: Option<&OpenBudget>,
) -> Result<(), TypedOpenError> {
    let refresh = || -> Result<(), TypedOpenError> {
        if let Some(budget) = budget {
            budget
                .refresh(conn, OpenStage::Validate)
                .map_err(|e| opening_error(OpenStage::Validate, e))?;
        }
        Ok(())
    };
    refresh()?;
    let mut stmt = conn
        .prepare("SELECT blob_key, sha256, bytes FROM clip_blobs")
        .map_err(|e| opening_error(OpenStage::Validate, e))?;
    refresh()?;
    let mut query = stmt
        .query([])
        .map_err(|e| opening_error(OpenStage::Validate, e))?;
    let mut rows = Vec::new();
    loop {
        refresh()?;
        let Some(row) = query
            .next()
            .map_err(|e| opening_error(OpenStage::Validate, e))?
        else {
            break;
        };
        let value: rusqlite::Result<(String, String, i64)> =
            (|| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))();
        rows.push(value.map_err(|_| CoreError::Corrupt {
            message: "invalid blob metadata types".to_string(),
        })?);
    }
    drop(query);
    drop(stmt);
    let mut blob_keys = HashSet::new();
    for (key, sha, bytes) in &rows {
        validate_blob_metadata(key, sha, *bytes)?;
        blob_keys.insert(key.clone());
    }
    refresh()?;
    let mut stmt = conn
        .prepare("SELECT external, blob_key, (data IS NOT NULL) FROM clip_payloads")
        .map_err(|e| opening_error(OpenStage::Validate, e))?;
    refresh()?;
    let mut query = stmt
        .query([])
        .map_err(|e| opening_error(OpenStage::Validate, e))?;
    let mut payload_rows = Vec::new();
    loop {
        refresh()?;
        let Some(row) = query
            .next()
            .map_err(|e| opening_error(OpenStage::Validate, e))?
        else {
            break;
        };
        let value: rusqlite::Result<(i64, Option<String>, i64)> =
            (|| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))();
        payload_rows.push(value.map_err(|_| CoreError::Corrupt {
            message: "invalid payload types".to_string(),
        })?);
    }
    drop(query);
    drop(stmt);
    for (ext, key_opt, has_data) in &payload_rows {
        if *ext != 0 && *ext != 1 {
            return Err(CoreError::Corrupt {
                message: "invalid external flag".to_string(),
            }
            .into());
        }
        if *ext == 1 {
            let k = key_opt.as_deref().ok_or_else(|| CoreError::Corrupt {
                message: "missing external blob_key".to_string(),
            })?;
            parse_blob_key(k).ok_or_else(|| CoreError::Corrupt {
                message: "invalid blob key".to_string(),
            })?;
            if *has_data != 0 {
                return Err(CoreError::Corrupt {
                    message: "external payload has inline data".to_string(),
                }
                .into());
            }
            if !blob_keys.contains(k) {
                return Err(CoreError::Corrupt {
                    message: "missing external blob metadata".to_string(),
                }
                .into());
            }
        } else if let Some(k) = key_opt.as_deref() {
            parse_blob_key(k).ok_or_else(|| CoreError::Corrupt {
                message: "invalid blob key".to_string(),
            })?;
            return Err(CoreError::Corrupt {
                message: "inline payload has blob_key".to_string(),
            }
            .into());
        }
    }
    Ok(())
}

/// Validate one complete candidate before opening any of its blob files.
fn load_payload_rows(blobs: &Path, rows: Vec<VerifiedPayload>) -> Result<ClipPayloads, CoreError> {
    for (_, external, data, key, sha, bytes) in &rows {
        match external {
            1 => {
                if data.is_some() {
                    return Err(CoreError::Corrupt {
                        message: "external payload has inline data".to_string(),
                    });
                }
                let (Some(key), Some(sha), Some(bytes)) = (key, sha, bytes) else {
                    return Err(CoreError::Corrupt {
                        message: "missing external blob metadata".to_string(),
                    });
                };
                validate_blob_metadata(key, sha, *bytes)?;
            }
            0 if key.is_none() => {}
            0 => {
                return Err(CoreError::Corrupt {
                    message: "inline payload has blob_key".to_string(),
                })
            }
            _ => {
                return Err(CoreError::Corrupt {
                    message: "invalid external flag".to_string(),
                })
            }
        }
    }
    rows.into_iter()
        .map(|(mime, _, data, key, sha, _)| {
            let bytes = if let (Some(key), Some(sha)) = (key, sha) {
                safe_blob_read(blobs, &key, &sha)?
            } else {
                data.unwrap_or_default()
            };
            Ok((mime, bytes))
        })
        .collect()
}

/// Create an exclusive quarantine directory without following existing links.
fn create_quarantine(blobs: &Path, now: i64) -> Result<PathBuf, CoreError> {
    for counter in 0..=100 {
        let name = if counter == 0 {
            format!("orphan-{now}")
        } else {
            format!("orphan-{now}-{counter}")
        };
        let path = blobs.join(name);
        match fs::symlink_metadata(&path) {
            Ok(m) => {
                if m.file_type().is_symlink() {
                    return Err(CoreError::Corrupt {
                        message: "quarantine is symlink".to_string(),
                    });
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt as _;
                    if m.file_attributes() & 0x400 != 0 {
                        return Err(CoreError::Corrupt {
                            message: "quarantine is reparse point".to_string(),
                        });
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&path).map_err(CoreError::Io)?;
                blobs_root_ok(&path)?;
                return Ok(path);
            }
            Err(e) => return Err(CoreError::Io(e)),
        }
    }
    Err(CoreError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many quarantine collisions",
    )))
}

/// Fallible `u64` to `i64` for SQL parameters.
fn i64_from_u64(v: u64) -> Result<i64, CoreError> {
    i64::try_from(v).map_err(|e| CoreError::Backend {
        backend: "store".to_string(),
        kind: BackendKind::Internal,
        message: e.to_string(),
    })
}

/// Fallible `usize` to `i64` for SQL parameters.
fn i64_from_usize(v: usize) -> Result<i64, CoreError> {
    let u = u64::try_from(v).map_err(|e| CoreError::Backend {
        backend: "store".to_string(),
        kind: BackendKind::Internal,
        message: e.to_string(),
    })?;
    i64_from_u64(u)
}

/// Initialization diagnostics stay private; only BUSY permits another attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenStage {
    Header,
    Migration,
    Wal,
    EnsureSchema,
    QuickCheck,
    Validate,
}

const STORE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const OPEN_WAIT_SLICE: Duration = Duration::from_millis(50);

struct OpenBudget {
    started: Instant,
    total: Duration,
}

impl OpenBudget {
    fn remaining(&self) -> Duration {
        self.total.saturating_sub(self.started.elapsed())
    }

    // This bounds SQLite lock waits, not CPU work or blocking filesystem I/O.
    // Refresh at every SQL boundary, including individual DDL/meta statements.
    fn refresh(&self, conn: &Connection, stage: OpenStage) -> rusqlite::Result<()> {
        conn.busy_timeout(self.remaining().min(OPEN_WAIT_SLICE))?;
        #[cfg(test)]
        observe_open_boundary(conn, stage);
        #[cfg(not(test))]
        let _ = stage;
        Ok(())
    }
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(err, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::DatabaseBusy)
}

fn is_sqlite_corruption(err: &rusqlite::Error) -> bool {
    matches!(err, rusqlite::Error::SqliteFailure(e, _) if matches!(e.code,
        rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase))
}

fn operational_err(err: &rusqlite::Error, stage: OpenStage) -> CoreError {
    CoreError::Backend {
        backend: "sqlite".to_string(),
        kind: BackendKind::Internal,
        message: format!("{stage:?}: {err}"),
    }
}

enum TypedOpenError {
    Retryable {
        stage: OpenStage,
        err: rusqlite::Error,
    },
    Fatal(CoreError),
}

impl From<CoreError> for TypedOpenError {
    fn from(e: CoreError) -> Self {
        Self::Fatal(e)
    }
}

fn opening_error(stage: OpenStage, err: rusqlite::Error) -> TypedOpenError {
    if is_sqlite_busy(&err) {
        TypedOpenError::Retryable { stage, err }
    } else if stage == OpenStage::Migration
        && !matches!(&err, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::DatabaseLocked)
    {
        TypedOpenError::Fatal(CoreError::MigrationFailed {
            version: 1,
            message: err.to_string(),
        })
    } else {
        TypedOpenError::Fatal(operational_err(&err, stage))
    }
}

// Each unit-test thread controls only its own public opening calls. Callbacks
// are taken out of the cell before invocation, so neither a borrow nor a lock
// surrounds them. The BUSY callback runs after try_open_once has dropped its DB.
#[cfg(test)]
#[derive(Default)]
struct OpenTestControl {
    budget: Option<Duration>,
    busy: Option<Box<BusyObserver>>,
    boundary: Option<Box<BoundaryObserver>>,
}
#[cfg(test)]
type BusyObserver = dyn FnMut(OpenStage, &rusqlite::Error);
#[cfg(test)]
type BoundaryObserver = dyn FnMut(&Connection, OpenStage);
#[cfg(test)]
thread_local! {
    static OPEN_TEST_CONTROL: std::cell::RefCell<OpenTestControl> = std::cell::RefCell::new(OpenTestControl::default());
}
#[cfg(test)]
fn observe_open_busy(stage: OpenStage, error: &rusqlite::Error) {
    let callback = OPEN_TEST_CONTROL.with(|c| c.borrow_mut().busy.take());
    if let Some(mut callback) = callback {
        callback(stage, error);
        OPEN_TEST_CONTROL.with(|c| c.borrow_mut().busy = Some(callback));
    }
}
#[cfg(test)]
fn observe_open_boundary(conn: &Connection, stage: OpenStage) {
    let callback = OPEN_TEST_CONTROL.with(|c| c.borrow_mut().boundary.take());
    if let Some(mut callback) = callback {
        callback(conn, stage);
        OPEN_TEST_CONTROL.with(|c| c.borrow_mut().boundary = Some(callback));
    }
}

/// The first read with the key. A wrong one looks like a damaged file, and
/// closing a connection would then still move a leftover WAL into it.
fn probe_key(conn: &Connection) -> Result<(), TypedOpenError> {
    let keep_wal = |keep| {
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, keep)
            .map(drop)
            .map_err(|e| opening_error(OpenStage::Header, e))
    };
    keep_wal(true)?;
    match conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    }) {
        Ok(_) => keep_wal(false),
        Err(error) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase) => {
            Err(CoreError::WrongKey.into())
        }
        Err(error) => Err(opening_error(OpenStage::Header, error)),
    }
}

/// No copy is set aside for an encrypted history: every start would add one.
fn encrypted_corrupt() -> CoreError {
    CoreError::Corrupt {
        message: "the encrypted history failed its check".to_string(),
    }
}

/// Open a connection with busy timeout, WAL, and foreign keys.
fn open_conn(db: &Path, read_only: bool) -> Result<Connection, CoreError> {
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::default()
    };
    let conn = db_open::open(db, flags, None).map_err(|e| db_err(&e))?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| db_err(&e))?;
    if !read_only {
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .map_err(|e| db_err(&e))?;
    }
    Ok(conn)
}

fn open_corrupt(profile: &Path, db_path: &Path, read_only: bool) -> Result<CoreError, CoreError> {
    if read_only {
        Ok(CoreError::Corrupt {
            message: "restore database failed quick_check".to_string(),
        })
    } else {
        let aside = preserve_aside(profile, db_path)?;
        Ok(CoreError::Corrupt {
            message: format!("quick_check failed; preserved aside at {}", aside.display()),
        })
    }
}

fn quick_check_opening(conn: &Connection, budget: &OpenBudget) -> rusqlite::Result<bool> {
    budget.refresh(conn, OpenStage::QuickCheck)?;
    let mut stmt = conn.prepare("PRAGMA quick_check")?;
    budget.refresh(conn, OpenStage::QuickCheck)?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    loop {
        budget.refresh(conn, OpenStage::QuickCheck)?;
        let Some(row) = rows.next()? else { break };
        let value: String = row.get(0)?;
        if value != "ok" {
            return Ok(false);
        }
        count += 1;
    }
    Ok(count == 1)
}

fn quick_check(conn: &Connection) -> Result<bool, rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA quick_check")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let v: Vec<String> = rows.collect::<Result<Vec<_>, _>>()?;
    Ok(v.len() == 1 && v.first().map(String::as_str) == Some("ok"))
}

#[allow(dead_code)]
fn quick_ok(conn: &Connection) -> bool {
    quick_check(conn).unwrap_or(false)
}

/// Create the search index: FTS5 when available, plain table otherwise.
fn create_fts_on(conn: &Connection, fts: bool) -> Result<(), rusqlite::Error> {
    if fts {
        conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS clips_fts USING fts5(clip_id UNINDEXED, text);",
        )
    } else {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS clips_fts(clip_id TEXT PRIMARY KEY, text TEXT NOT NULL);",
        )
    }
}

/// Insert missing `meta` rows (fresh create and migration alike).
fn ensure_meta(conn: &Connection, now: i64, budget: &OpenBudget) -> rusqlite::Result<()> {
    for (key, value) in [
        ("schema_version", "1".to_string()),
        ("machine", machine_name()),
        ("created", now.to_string()),
        ("privacy_skips", "0".to_string()),
    ] {
        budget.refresh(conn, OpenStage::EnsureSchema)?;
        conn.execute(
            "INSERT OR IGNORE INTO meta(k,v) VALUES(?1,?2)",
            params![key, value],
        )?;
    }
    Ok(())
}

fn ensure_schema_raw(conn: &Connection, now: i64, budget: &OpenBudget) -> rusqlite::Result<()> {
    for statement in SCHEMA_STATEMENTS {
        budget.refresh(conn, OpenStage::EnsureSchema)?;
        conn.execute_batch(statement)?;
    }
    let fts = probe_fts_opening(conn, budget)?;
    budget.refresh(conn, OpenStage::EnsureSchema)?;
    create_fts_on(conn, fts)?;
    ensure_meta(conn, now, budget)?;
    budget.refresh(conn, OpenStage::EnsureSchema)?;
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v < SCHEMA_VERSION {
        budget.refresh(conn, OpenStage::EnsureSchema)?;
        conn.execute_batch("PRAGMA user_version=1")?;
    }
    Ok(())
}

fn probe_fts_opening(conn: &Connection, budget: &OpenBudget) -> rusqlite::Result<bool> {
    budget.refresh(conn, OpenStage::EnsureSchema)?;
    let fts = match conn.execute_batch("CREATE VIRTUAL TABLE temp.fts_probe USING fts5(x)") {
        Ok(()) => true,
        Err(rusqlite::Error::SqliteFailure(error, _)) if error.extended_code == 1 => false,
        Err(error) => return Err(error),
    };
    if fts {
        budget.refresh(conn, OpenStage::EnsureSchema)?;
        conn.execute_batch("DROP TABLE temp.fts_probe")?;
    }
    Ok(fts)
}

/// A transaction that will write. It takes the write lock at once, because
/// SQLite refuses to upgrade one that has read first while another connection
/// writes, without waiting out the busy timeout.
fn write_tx(conn: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
}

fn migrate_on_raw(conn: &mut Connection, budget: &OpenBudget) -> rusqlite::Result<()> {
    budget.refresh(conn, OpenStage::Migration)?;
    let tx = write_tx(conn)?;
    ensure_schema_raw(&tx, now_ms(), budget)?;
    budget.refresh(&tx, OpenStage::Migration)?;
    tx.commit()?;
    Ok(())
}

/// Copy DB plus WAL/SHM sidecars aside; returns the main aside path. An
/// earlier kept database is never overwritten.
fn preserve_aside(profile: &Path, db: &Path) -> Result<PathBuf, CoreError> {
    let now = now_ms();
    let mut attempt = 0_u32;
    loop {
        let name = if attempt == 0 {
            format!("clipstore.corrupt-{now}.sqlite3")
        } else {
            format!("clipstore.corrupt-{now}-{attempt}.sqlite3")
        };
        let aside = profile.join(name);
        // A stray sidecar of that name would be replayed into the copy.
        let taken = ["", "-wal", "-shm"]
            .iter()
            .any(|suffix| fs::symlink_metadata(format!("{}{suffix}", aside.display())).is_ok());
        if !taken {
            match copy_new(db, &aside) {
                Ok(()) => {
                    for suffix in ["-wal", "-shm"] {
                        let src = PathBuf::from(format!("{}{suffix}", db.display()));
                        if src.is_file() {
                            let dst = PathBuf::from(format!("{}{suffix}", aside.display()));
                            copy_new(&src, &dst).map_err(CoreError::Io)?;
                        }
                    }
                    return Ok(aside);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(CoreError::Io(e)),
            }
        }
        attempt = attempt.checked_add(1).ok_or_else(|| {
            CoreError::Io(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
        })?;
    }
}

/// Like [`fs::copy`], but fails instead of replacing an existing file.
fn copy_new(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut source = fs::File::open(src)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut copy = options.open(dst)?;
    std::io::copy(&mut source, &mut copy)?;
    #[cfg(not(unix))]
    copy.set_permissions(source.metadata()?.permissions())?;
    Ok(())
}

/// Removes a scratch directory on drop.
struct TmpGuard {
    /// Directory to remove.
    path: PathBuf,
    /// Held while the directory is in use.
    lock: Option<fs::File>,
}

impl Drop for TmpGuard {
    fn drop(&mut self) {
        drop(self.lock.take());
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Columns selected for a clip row, in order.
const CLIP_COLS: &str = "id, created_ms, source_app, source_os, pinned, removed, \
    preview, search_text, bytes_total, content_hash, rev_ms, rev_dev, rev_ctr, \
    last_used_ms, origin_dev, origin";

/// Build a `Clip` from a row over [`CLIP_COLS`] (formats filled by caller).
fn clip_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<Clip> {
    let pinned: i64 = row.get(4)?;
    let removed: i64 = row.get(5)?;
    let bytes_i: i64 = row.get(8)?;
    let ctr_i: i64 = row.get(12)?;
    Ok(Clip {
        id: row.get::<_, String>(0)?.parse().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?,
        created_ms: row.get(1)?,
        source_app: row.get(2)?,
        source_os: row.get(3)?,
        pinned: pinned != 0,
        removed: removed != 0,
        preview: row.get(6)?,
        search_text: row.get(7)?,
        formats: Vec::new(),
        bytes_total: u64::try_from(bytes_i.max(0)).unwrap_or(u64::MAX),
        content_hash: row.get(9)?,
        rev: Rev {
            wall_ms: row.get(10)?,
            dev: row.get(11)?,
            ctr: u64::try_from(ctr_i.max(0)).unwrap_or(u64::MAX),
        },
        last_used_ms: row.get(13)?,
        origin_dev: row.get(14)?,
        origin: row.get(15)?,
    })
}

impl Store {
    /// Check an ID directly, including removed clips, without loading metadata or payloads.
    ///
    /// # Errors
    /// Returns a database error if the lookup fails.
    pub fn contains_clip_id(&self, id: Uuid) -> Result<bool, CoreError> {
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM clips WHERE id=?1)",
                [id.to_string()],
                |r| r.get(0),
            )
            .map_err(|e| db_err(&e))
    }

    /// Whether the clip exists and is not deleted. No payload is read.
    ///
    /// # Errors
    ///
    /// Returns the database error.
    pub fn is_live_clip(&self, id: Uuid) -> Result<bool, CoreError> {
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM clips WHERE id=?1 AND removed=0)",
                [id.to_string()],
                |r| r.get(0),
            )
            .map_err(|e| db_err(&e))
    }

    /// Open or create a store at `profile/clipstore.sqlite3`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::DowngradeRefused`] for newer schemas (zero writes),
    /// [`CoreError::MigrationFailed`] when migration fails, or
    /// [`CoreError::Corrupt`] when the DB fails `quick_check`.
    pub fn open(profile: &Path) -> Result<Self, CoreError> {
        Self::open_inner(profile, false)
    }

    /// Open an existing store read-only for recovery (writes are refused).
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::DowngradeRefused`] for newer schemas,
    /// [`CoreError::MigrationFailed`] when migration would be needed, or
    /// [`CoreError::Corrupt`] when the DB is unreadable.
    pub fn open_readonly_recovery(profile: &Path) -> Result<Self, CoreError> {
        Self::open_inner(profile, true)
    }

    /// Open the encrypted history of `profile`. Nothing is created.
    ///
    /// # Errors
    ///
    /// [`CoreError::WrongKey`] when `key` does not open it (nothing is changed),
    /// [`CoreError::Refused`] when the files do not belong together,
    /// [`CoreError::Unsupported`] when the history is not encrypted, or an
    /// error of [`Self::open`].
    pub fn open_encrypted(profile: &Path, key: DataKey) -> Result<Self, CoreError> {
        Self::settle_conversion(profile)?;
        match store_files::inspect(profile)? {
            ProfileState::Encrypted { .. } => {}
            ProfileState::Refused(reason) => return Err(CoreError::Refused { reason }),
            ProfileState::Fresh | ProfileState::Plain { .. } => {
                return Err(CoreError::Unsupported {
                    message: "the history is not encrypted".to_string(),
                });
            }
        }
        let db_path = profile.join(store_files::ENCRYPTED_DB);
        // SQLite takes an empty file for a new database.
        if fs::metadata(&db_path).map_err(CoreError::Io)?.len() == 0 {
            return Err(CoreError::WrongKey);
        }
        Self::open_at(profile, &db_path, false, Some((key, false)))
    }

    /// Start an encrypted history in a profile that has none. The caller writes
    /// the key file afterwards; until then the profile is refused.
    ///
    /// # Errors
    ///
    /// [`CoreError::Refused`] or [`CoreError::Unsupported`] when the profile is
    /// not new (nothing is changed), or an error of [`Self::open`].
    pub fn create_encrypted(profile: &Path, key: DataKey) -> Result<Self, CoreError> {
        match store_files::inspect(profile)? {
            ProfileState::Fresh => {}
            ProfileState::Refused(reason) => return Err(CoreError::Refused { reason }),
            ProfileState::Encrypted { .. } | ProfileState::Plain { .. } => {
                return Err(CoreError::Unsupported {
                    message: "the profile already has a history".to_string(),
                });
            }
        }
        let db_path = profile.join(store_files::ENCRYPTED_DB);
        let store = Self::open_at(profile, &db_path, false, Some((key, true)))?;
        store_files::write_stub(profile)?;
        Ok(store)
    }

    /// Finish or undo a conversion that was cut off, before the files are
    /// judged. While one runs, nothing is opened.
    fn settle_conversion(profile: &Path) -> Result<(), CoreError> {
        match convert::recover(profile)? {
            convert::Recovery::Busy => Err(CoreError::Refused {
                reason: store_files::RefusedReason::UnfinishedConversion,
            }),
            _ => Ok(()),
        }
    }

    fn open_inner(profile: &Path, read_only: bool) -> Result<Self, CoreError> {
        if !read_only {
            Self::settle_conversion(profile)?;
        }
        match store_files::inspect(profile)? {
            ProfileState::Fresh | ProfileState::Plain { .. } => {}
            ProfileState::Encrypted { .. } => {
                // A cut-off restore may have left plain data in its stage.
                if !read_only {
                    erase_abandoned_restores(profile);
                }
                return Err(CoreError::Locked);
            }
            ProfileState::Refused(reason) => return Err(CoreError::Refused { reason }),
        }
        Self::open_at(profile, &profile.join(DB_NAME), read_only, None)
    }

    /// `keyed` is the key and whether the database file may be created.
    fn open_at(
        profile: &Path,
        db_path: &Path,
        read_only: bool,
        keyed: Option<(DataKey, bool)>,
    ) -> Result<Self, CoreError> {
        mkdir(profile)?;
        let blobs = profile.join("blobs");
        blobs_root_ok(&blobs)?;
        mkdir(&blobs)?;
        blobs_root_ok(&blobs)?;
        if read_only && !db_path.exists() {
            return Err(CoreError::Corrupt {
                message: "no store to recover".to_string(),
            });
        }
        #[cfg(test)]
        let total = OPEN_TEST_CONTROL
            .with(|c| c.borrow().budget)
            .unwrap_or(STORE_BUSY_TIMEOUT);
        #[cfg(not(test))]
        let total = STORE_BUSY_TIMEOUT;
        let budget = OpenBudget {
            started: Instant::now(),
            total,
        };
        let mut attempt: u32 = 0;
        loop {
            let key = keyed.as_ref().map(|(key, create)| (key, *create));
            match Self::try_open_once(profile, db_path, &blobs, read_only, &budget, key) {
                Ok(mut store) => {
                    store.key = keyed.map(|(key, _)| key);
                    if !read_only {
                        store.erase_leftovers_at_open();
                    }
                    return Ok(store);
                }
                Err(TypedOpenError::Retryable { stage, err }) => {
                    // The entire failed attempt (including any transaction) is
                    // gone before observation, backoff, or the next connection.
                    #[cfg(test)]
                    observe_open_busy(stage, &err);
                    if budget.remaining().is_zero() {
                        return Err(operational_err(&err, stage));
                    }
                    let backoff = Duration::from_millis((5u64 << attempt.min(4)).min(50));
                    std::thread::sleep(backoff.min(budget.remaining()));
                    // Do not start an extra attempt after backoff used the rest.
                    if budget.remaining().is_zero() {
                        return Err(operational_err(&err, stage));
                    }
                    attempt = attempt.saturating_add(1);
                }
                Err(TypedOpenError::Fatal(error)) => return Err(error),
            }
        }
    }

    #[allow(clippy::too_many_lines)] // The steps of one open, in order.
    fn try_open_once(
        profile: &Path,
        db_path: &Path,
        blobs: &Path,
        read_only: bool,
        budget: &OpenBudget,
        keyed: Option<(&DataKey, bool)>,
    ) -> Result<Self, TypedOpenError> {
        let flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else if let Some((_, false)) = keyed {
            OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE
        } else {
            OpenFlags::default()
        };
        let key = keyed.map(|(key, _)| key);
        let mut conn =
            db_open::open(db_path, flags, key).map_err(|e| opening_error(OpenStage::Header, e))?;
        budget
            .refresh(&conn, OpenStage::Header)
            .map_err(|e| opening_error(OpenStage::Header, e))?;
        if key.is_some() {
            probe_key(&conn)?;
        }
        match conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)) {
            Err(error) if is_sqlite_corruption(&error) => {
                drop(conn);
                if key.is_some() {
                    return Err(encrypted_corrupt().into());
                }
                let aside = preserve_aside(profile, db_path)?;
                return Err(CoreError::Corrupt {
                    message: format!(
                        "unreadable store header; preserved aside at {}",
                        aside.display()
                    ),
                }
                .into());
            }
            Err(error) => return Err(opening_error(OpenStage::Header, error)),
            Ok(found) if found > SCHEMA_VERSION => {
                return Err(CoreError::DowngradeRefused {
                    found,
                    expected: SCHEMA_VERSION,
                }
                .into());
            }
            Ok(found) if found < SCHEMA_VERSION => {
                if read_only {
                    return Err(CoreError::MigrationFailed {
                        version: 1,
                        message: "migration needs a writable store".to_string(),
                    }
                    .into());
                }
                migrate_on_raw(&mut conn, budget)
                    .map_err(|e| opening_error(OpenStage::Migration, e))?;
            }
            Ok(_) => {}
        }
        if !read_only {
            budget
                .refresh(&conn, OpenStage::Wal)
                .map_err(|e| opening_error(OpenStage::Wal, e))?;
            conn.execute_batch("PRAGMA journal_mode=WAL")
                .map_err(|e| opening_error(OpenStage::Wal, e))?;
            budget
                .refresh(&conn, OpenStage::Wal)
                .map_err(|e| opening_error(OpenStage::Wal, e))?;
            conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON")
                .map_err(|e| opening_error(OpenStage::Wal, e))?;
            ensure_schema_raw(&conn, now_ms(), budget)
                .map_err(|e| opening_error(OpenStage::EnsureSchema, e))?;
        }
        match quick_check_opening(&conn, budget) {
            Ok(true) => {}
            Ok(false) => {
                drop(conn);
                if key.is_some() {
                    return Err(encrypted_corrupt().into());
                }
                return Err(open_corrupt(profile, db_path, read_only)?.into());
            }
            Err(error) if is_sqlite_corruption(&error) => {
                drop(conn);
                if key.is_some() {
                    return Err(encrypted_corrupt().into());
                }
                return Err(open_corrupt(profile, db_path, read_only)?.into());
            }
            Err(error) => return Err(opening_error(OpenStage::QuickCheck, error)),
        }
        validate_db_keys_opening(&conn, Some(budget))?;
        if read_only {
            blobs_root_ok(blobs)?;
        }
        let fts = probe_fts_opening(&conn, budget)
            .map_err(|e| opening_error(OpenStage::EnsureSchema, e))?;
        conn.busy_timeout(STORE_BUSY_TIMEOUT)
            .map_err(|e| opening_error(OpenStage::Validate, e))?;
        Ok(Self {
            blobs: blobs.to_path_buf(),
            db_path: db_path.to_path_buf(),
            key: None,
            conn: Mutex::new(conn),
            fts,
            read_only,
            compact_snapshots: Mutex::new(compact_registry::Registry::default()),
            uri_epoch: AtomicU64::new(0),
            uri_incomplete: std::sync::atomic::AtomicBool::new(true),
            uri_failed: std::sync::atomic::AtomicBool::new(false),
            uri_maintenance: Mutex::new(UriMaintenance::default()),
            blob_gate: Mutex::new(()),
            last_erase: Mutex::new(None),
        })
    }

    /// A copy of the data key, for an encrypted history.
    #[must_use]
    pub fn data_key(&self) -> Option<DataKey> {
        self.key
            .as_ref()
            .and_then(|key| DataKey::from_vec(key.expose().to_vec()))
    }

    /// Another connection to this history, keyed like the first.
    fn connect(&self, flags: OpenFlags) -> rusqlite::Result<Connection> {
        db_open::open(&self.db_path, flags, self.key.as_ref())
    }

    /// Whether a payload of `len` bytes goes to a file in `blobs/`. Those are
    /// plaintext, so an encrypted history keeps every payload in the database.
    fn external(&self, len: usize) -> bool {
        self.key.is_none() && len > INLINE_LIMIT
    }

    /// Whether what lies in `blobs/` is this history's to remove or move. An
    /// encrypted one has no files there: any it finds belong to a plain
    /// history, such as one the user has set aside.
    fn owns_blob_files(&self) -> bool {
        self.key.is_none()
    }

    /// Lock the connection (poison heals by taking the guard).
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Flush committed WAL frames, refusing a busy checkpoint.
    ///
    /// # Errors
    /// Returns a database error or Unavailable if another reader blocks truncation.
    pub fn checkpoint(&self) -> Result<(), CoreError> {
        let busy: i64 = self
            .lock()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .map_err(|error| db_err(&error))?;
        if busy != 0 {
            return Err(CoreError::Backend {
                backend: "sqlite".to_string(),
                kind: BackendKind::Unavailable,
                message: "checkpoint is busy".to_string(),
            });
        }
        Ok(())
    }

    /// Checkpoint and close the actual SQLite connection. Failure returns the
    /// original Store so callers can keep serving it without moving any files.
    ///
    /// # Errors
    /// Returns the original Store and the checkpoint or connection-close error.
    #[allow(clippy::result_large_err)]
    pub fn close(self) -> Result<(), (Self, CoreError)> {
        self.drain_compact_snapshots();
        if let Err(error) = self.checkpoint() {
            return Err((self, error));
        }
        #[cfg(test)]
        if let Err(error) = check_restore_fault(RestoreFault::Close) {
            return Err((self, error));
        }
        let Self {
            blobs,
            db_path,
            key,
            conn,
            fts,
            read_only,
            compact_snapshots,
            uri_epoch,
            uri_incomplete,
            uri_failed,
            uri_maintenance,
            blob_gate,
            last_erase,
        } = self;
        let connection = conn
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        connection.close().map_err(|(connection, error)| {
            (
                Self {
                    blobs,
                    db_path,
                    key,
                    conn: Mutex::new(connection),
                    fts,
                    read_only,
                    compact_snapshots,
                    uri_epoch,
                    uri_incomplete,
                    uri_failed,
                    uri_maintenance,
                    blob_gate,
                    last_erase,
                },
                db_err(&error),
            )
        })
    }

    /// Content key and hex digest for one external blob.
    fn blob_key_for(bytes: &[u8]) -> (String, String) {
        let mut h = Sha256::new();
        h.update(bytes);
        let hex = hex_of(&h.finalize());
        let short = hex.get(..32).unwrap_or(&hex).to_string();
        (format!("{short}-{}", bytes.len()), hex)
    }

    /// Crash-safe external blob write: temp, fsync, atomic rename.
    fn write_blob_file(&self, key: &str, bytes: &[u8]) -> Result<(), CoreError> {
        self.write_blob_file_inner(
            key,
            bytes,
            #[cfg(test)]
            || {},
        )
    }

    fn write_blob_file_inner(
        &self,
        key: &str,
        bytes: &[u8],
        #[cfg(test)] before_collision_check: impl FnOnce(),
    ) -> Result<(), CoreError> {
        let (_, sha) = Self::blob_key_for(bytes);
        parse_blob_key(key).ok_or_else(|| CoreError::Corrupt {
            message: "invalid blob key".to_string(),
        })?;
        blobs_root_ok(&self.blobs)?;
        let final_path = safe_blob_path(&self.blobs, key)?;
        // A file found in place may not be durable yet: an earlier sync can have
        // failed, or another writer can have only just renamed it.
        let reuse = || -> Result<(), CoreError> {
            safe_blob_read_capped(&self.blobs, key, &sha, bytes.len())?;
            fsync_dir(&self.blobs).map_err(CoreError::Io)
        };
        if fs::symlink_metadata(&final_path).is_ok() {
            return reuse();
        }
        let tmp_name = format!(
            ".tmp-{key}-{}-{}",
            std::process::id(),
            TMP_CTR.fetch_add(1, Ordering::SeqCst)
        );
        let tmp = self.blobs.join(&tmp_name);
        if fs::symlink_metadata(&tmp).is_ok() {
            return Err(CoreError::Corrupt {
                message: "blob temp path exists as symlink".to_string(),
            });
        }
        let mut created = false;
        let res: Result<(), CoreError> = (|| {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(CoreError::Io)?;
            created = true;
            f.write_all(bytes).map_err(CoreError::Io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mut perms = fs::metadata(&tmp).map_err(CoreError::Io)?.permissions();
                perms.set_mode(0o600);
                fs::set_permissions(&tmp, perms).map_err(CoreError::Io)?;
            }
            f.sync_all().map_err(CoreError::Io)?;
            drop(f);
            if fs::symlink_metadata(&tmp).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CoreError::Corrupt {
                    message: "blob temp became symlink".to_string(),
                });
            }
            #[cfg(test)]
            before_collision_check();
            if fs::symlink_metadata(&final_path).is_ok() {
                return reuse();
            }
            fs::rename(&tmp, &final_path).map_err(CoreError::Io)?;
            // Nothing is committed yet: fail rather than record a file that
            // a crash could still lose.
            fsync_dir(&self.blobs).map_err(CoreError::Io)?;
            Ok(())
        })();
        if created {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    fn payload_rows(conn: &Connection, id: &str) -> Option<Vec<VerifiedPayload>> {
        let mut stmt = conn
            .prepare(
                "SELECT p.mime, p.external, p.data, p.blob_key, b.sha256, b.bytes FROM clip_payloads p LEFT JOIN clip_blobs b ON b.blob_key=p.blob_key WHERE p.clip_id=?1 ORDER BY p.rowid",
            )
            .ok()?;
        let rows: Vec<VerifiedPayload> = stmt
            .query_map(params![id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .ok()?
            .collect::<Result<_, _>>()
            .ok()?;
        Some(rows)
    }

    /// Best-effort payload load for regular dedupe (`None` on any failure).
    fn try_load_payloads(conn: &Connection, blobs: &Path, id: &str) -> Option<ClipPayloads> {
        load_payload_rows(blobs, Self::payload_rows(conn, id)?).ok()
    }

    /// Match an oversize stub by metadata identity, including removed rows and old labels.
    /// No payload or blob is read and history is left unchanged.
    ///
    /// # Errors
    /// Returns an error when the history query fails.
    pub fn contains_stub(
        &self,
        identity: &str,
        legacy_identity: Option<&str>,
        legacy_preview: &str,
    ) -> Result<bool, CoreError> {
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM clips c WHERE bytes_total=0 \
             AND (content_hash=?1 OR (content_hash=?2 AND (preview=?3 OR removed=1))) \
             AND NOT EXISTS(SELECT 1 FROM clip_payloads p WHERE p.clip_id=c.id))",
                params![identity, legacy_identity, legacy_preview],
                |row| row.get(0),
            )
            .map_err(|error| db_err(&error))
    }

    /// Bump a live metadata-only capture with the same full oversize identity.
    ///
    /// # Errors
    /// Returns an error when history is read-only or the lookup/update fails.
    pub fn bump_stub(&self, identity: &str, now_ms: i64) -> Result<Option<Uuid>, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let conn = self.lock();
        let id: Option<String> = conn
            .query_row(
                "SELECT id FROM clips c WHERE removed=0 AND bytes_total=0 AND content_hash=?1 \
             AND NOT EXISTS(SELECT 1 FROM clip_payloads p WHERE p.clip_id=c.id) \
             ORDER BY last_used_ms DESC, id DESC LIMIT 1",
                params![identity],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| db_err(&error))?;
        let Some(id) = id else {
            return Ok(None);
        };
        let parsed = Uuid::parse_str(&id).map_err(|_| CoreError::Corrupt {
            message: "invalid stub id".into(),
        })?;
        conn.execute(
            "UPDATE clips SET last_used_ms=?1 WHERE id=?2",
            params![now_ms, id],
        )
        .map_err(|error| db_err(&error))?;
        Ok(Some(parsed))
    }

    /// Ids and content identities of live clips: those of `only`, or else
    /// every one that is not pinned (what clearing the history removes).
    ///
    /// # Errors
    /// Returns an error when the history query fails.
    pub fn live_identities(&self, only: Option<&[Uuid]>) -> Result<Vec<(Uuid, String)>, CoreError> {
        let conn = self.lock();
        let filter = if only.is_some() { "id=?1" } else { "pinned=0" };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id, content_hash FROM clips WHERE removed=0 AND {filter}"
            ))
            .map_err(|error| db_err(&error))?;
        let mut out = Vec::new();
        let wanted: Vec<Option<String>> = only.map_or_else(
            || vec![None],
            |ids| ids.iter().map(|id| Some(id.to_string())).collect(),
        );
        for id in &wanted {
            let rows = stmt
                .query_map(rusqlite::params_from_iter(id.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| db_err(&error))?;
            for row in rows {
                let (id, hash) = row.map_err(|error| db_err(&error))?;
                if let Ok(id) = id.parse() {
                    out.push((id, hash));
                }
            }
        }
        Ok(out)
    }

    /// Whether a live clip has this content identity.
    ///
    /// # Errors
    /// Returns an error when the history query fails.
    pub fn has_live_content(&self, hash: &str) -> Result<bool, CoreError> {
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM clips WHERE content_hash=?1 AND removed=0)",
                [hash],
                |row| row.get(0),
            )
            .map_err(|error| db_err(&error))
    }

    /// Whether these payloads already exist in history, including removed rows, at any age.
    /// Canonical identities match at any age, including removed rows. Legacy
    /// comparison covers only the newest 500 live rows, with a 150 ms deadline
    /// checked between row operations.
    /// Startup matching never changes recency or upgrades legacy identities.
    ///
    /// # Errors
    /// Returns an error when the history query fails.
    pub fn contains_payloads(&self, payloads: &[(String, Vec<u8>)]) -> Result<bool, CoreError> {
        let incoming = spelling_hashes(payloads, true);
        let conn = self.lock();
        for hash in &incoming {
            if conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM clips WHERE content_hash=?1)",
                    [hash],
                    |row| row.get(0),
                )
                .map_err(|error| db_err(&error))?
            {
                return Ok(true);
            }
        }
        drop(conn);
        let started = Instant::now();
        self.contains_legacy_payloads(payloads, || started.elapsed() >= STARTUP_LEGACY_TIME)
    }

    fn contains_legacy_payloads(
        &self,
        payloads: &[(String, Vec<u8>)],
        mut expired: impl FnMut() -> bool,
    ) -> Result<bool, CoreError> {
        let candidates: Vec<(String, String)> = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare(
                    "SELECT id, content_hash FROM clips WHERE removed=0 \
                 ORDER BY last_used_ms DESC, id DESC LIMIT ?1",
                )
                .map_err(|error| db_err(&error))?;
            let rows = stmt
                .query_map([i64_from_usize(STARTUP_LEGACY_ROWS)?], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .map_err(|error| db_err(&error))?;
            rows.collect::<Result<_, _>>()
                .map_err(|error| db_err(&error))?
        };
        let mut legacy_incoming = None;
        for (id, stored) in candidates {
            if expired() {
                break;
            }
            if crate::hash::is_canonical_hash(&stored) {
                continue;
            }
            // Release the connection before external blob IO and hashing.
            let rows = { Self::payload_rows(&self.lock(), &id) };
            let Some(old) = rows.and_then(|rows| load_payload_rows(&self.blobs, rows).ok()) else {
                continue;
            };
            if expired() {
                break;
            }
            let legacy = legacy_incoming.get_or_insert_with(|| spelling_hashes(payloads, false));
            if legacy.contains(&crate::hash::legacy_content_hash(&old)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Find a dedupe hit among the last live clips (D-F10).
    /// The live clip among the last [`DEDUPE_WINDOW`] whose content equals
    /// `payloads` (hashes `incoming`, one per text spelling). A clip stored with a canonical hash is
    /// compared by that hash alone; one from before it (a 16-digit
    /// identity, or an import's own) is reloaded and compared by the v1
    /// hash, which never decodes images.
    fn dedupe_hit(
        &self,
        incoming: &[String],
        payloads: &[(String, Vec<u8>)],
        exclude: Option<&Uuid>,
    ) -> Result<Option<Uuid>, CoreError> {
        self.dedupe_hit_in(&self.lock(), incoming, payloads, exclude)
    }

    fn dedupe_hit_in(
        &self,
        conn: &Connection,
        incoming: &[String],
        payloads: &[(String, Vec<u8>)],
        exclude: Option<&Uuid>,
    ) -> Result<Option<Uuid>, CoreError> {
        let window = i64_from_usize(DEDUPE_WINDOW)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, content_hash FROM clips WHERE removed=0 \
                 ORDER BY last_used_ms DESC, id DESC LIMIT ?1",
            )
            .map_err(|e| db_err(&e))?;
        let rows: Vec<(String, String)> = stmt
            .query_map(params![window], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        drop(stmt);
        let skip = exclude.map(ToString::to_string);
        let mut legacy_incoming: Option<Vec<String>> = None;
        for (id, stored) in &rows {
            if skip.as_ref() == Some(id) {
                continue;
            }
            let Ok(uuid) = id.parse::<Uuid>() else {
                continue;
            };
            let equal = if crate::hash::is_canonical_hash(stored) {
                incoming.contains(stored)
            } else {
                let Some(old) = Self::try_load_payloads(conn, &self.blobs, id) else {
                    continue;
                };
                let legacy =
                    legacy_incoming.get_or_insert_with(|| spelling_hashes(payloads, false));
                legacy.contains(&crate::hash::legacy_content_hash(&old))
            };
            if equal {
                return Ok(Some(uuid));
            }
        }
        Ok(None)
    }

    /// Snapshot the dedupe candidate before an optional companion capture.
    ///
    /// # Errors
    /// Returns an error when history or payload metadata cannot be read.
    pub fn capture_checkpoint(
        &self,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<Option<Clip>, CoreError> {
        let Some(id) = self.dedupe_hit(&spelling_hashes(payloads, true), payloads, None)? else {
            return Ok(None);
        };
        Ok(self.get_clip(id)?.map(|(clip, _)| clip))
    }

    /// Undo an inserted companion or restore a known dedupe checkpoint.
    /// A dedupe hit without a checkpoint is never deleted.
    ///
    /// # Errors
    /// Returns an error if the write fails or the checkpoint names another clip.
    pub fn rollback_capture(
        &self,
        id: Uuid,
        previous: Option<&Clip>,
        inserted: bool,
    ) -> Result<(), CoreError> {
        // A missing checkpoint can mean a concurrent writer won the dedupe race.
        if previous.is_none() && !inserted {
            return Ok(());
        }
        if self.read_only {
            return Err(readonly_err());
        }
        let conn = self.lock();
        let tx = write_tx(&conn).map_err(|error| db_err(&error))?;
        if let Some(previous) = previous {
            if previous.id != id {
                return Err(CoreError::Config {
                    message: "capture checkpoint ID mismatch".into(),
                });
            }
            tx.execute(
                "UPDATE clips SET last_used_ms=?1, source_app=?2 WHERE id=?3 AND removed=0",
                params![previous.last_used_ms, previous.source_app, id.to_string()],
            )
            .map_err(|error| db_err(&error))?;
        } else {
            delete_clips(&tx, &[id.to_string()])?;
            check_sweep(&tx, &self.blobs)?;
        }
        tx.commit().map_err(|error| db_err(&error))?;
        drop(conn);
        if previous.is_none() {
            self.sweep_pending(None)?;
        }
        Ok(())
    }

    /// Insert or upsert a clip with payloads; dedupe moves the hit to top.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the write fails.
    pub fn insert_clip(
        &self,
        clip: &Clip,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<InsertOutcome, CoreError> {
        self.insert_clip_inner(clip, payloads, false)
    }

    /// Insert a new metadata-only capture, refusing an existing ID.
    ///
    /// # Errors
    /// Returns an error if the ID exists, the store is read-only, or a write fails.
    pub fn insert_metadata_capture(&self, clip: &Clip) -> Result<InsertOutcome, CoreError> {
        self.insert_clip_inner(clip, &[], true)
    }

    fn insert_clip_inner(
        &self,
        clip: &Clip,
        payloads: &[(String, Vec<u8>)],
        insert_only: bool,
    ) -> Result<InsertOutcome, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let spellings = spelling_hashes(payloads, true);
        // The first is the hash of the payloads as given.
        let incoming = &spellings[0];
        let uri_names = payloads
            .iter()
            .find(|(mime, _)| mime == "text/uri-list")
            .and_then(|(_, bytes)| crate::uri_search::basenames(bytes).ok());
        if !payloads.is_empty() {
            if let Some(hit) = self.dedupe_hit(&spellings, payloads, Some(&clip.id))? {
                let moved = self.lock()
                    .execute(
                        "UPDATE clips SET last_used_ms=?1, source_app=COALESCE(?2,source_app) WHERE id=?3 AND removed=0",
                        params![clip.last_used_ms, clip.source_app, hit.to_string()],
                    )
                    .map_err(|e| db_err(&e))?;
                // The hit may have been deleted since it was found.
                if moved > 0 {
                    return Ok(InsertOutcome::MovedToTop(hit));
                }
            }
        }
        let large = payloads.iter().any(|(_, bytes)| self.external(bytes.len()));
        let _gate = large.then(|| self.gate());
        // Held until the insert is committed or cleaned up, so that no other
        // process takes these files for leftovers meanwhile.
        let lock = large
            .then(|| self.blob_lock())
            .flatten()
            .filter(|file| file.lock_shared().is_ok());
        let ext: Vec<(String, String, String)> = payloads
            .iter()
            .map(|(mime, bytes)| {
                let (key, sha) = if self.external(bytes.len()) {
                    Self::blob_key_for(bytes)
                } else {
                    Default::default()
                };
                (mime.clone(), key, sha)
            })
            .collect();
        let announced = if large {
            self.announce_blobs(&ext)?
        } else {
            Vec::new()
        };
        // A capture leaves its identity empty for the store to fill with the
        // canonical hash just computed, so an image decodes once.
        let stored_hash = if clip.content_hash.is_empty() && !payloads.is_empty() {
            incoming.as_str()
        } else {
            clip.content_hash.as_str()
        };
        let written = self.write_clip(
            clip,
            payloads,
            &ext,
            stored_hash,
            uri_names.as_deref(),
            insert_only,
        );
        if written.is_err() && !announced.is_empty() {
            // Refused while another writer holds the lock: the next open
            // erases them. Without a usable lock no later open could either.
            let alone = |file: &fs::File| file.unlock().is_ok() && file.try_lock().is_ok();
            if lock.as_ref().is_none_or(alone) {
                let _ = self.erase_announced(Some(&announced));
            }
        }
        written
    }

    /// Record, durably and before any of them is written, which files are not
    /// there yet: only a recorded file may later be erased as a leftover.
    fn announce_blobs(&self, ext: &[(String, String, String)]) -> Result<Vec<String>, CoreError> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| db_err(&e))?;
        let mut announced = Vec::new();
        for (_, key, _) in ext.iter().filter(|(_, key, _)| !key.is_empty()) {
            let absent = fs::symlink_metadata(self.blobs.join(key))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if absent && !announced.contains(key) {
                tx.execute(
                    "INSERT OR IGNORE INTO blob_intents(blob_key) VALUES(?1)",
                    params![key],
                )
                .map_err(|e| db_err(&e))?;
                announced.push(key.clone());
            }
        }
        tx.commit().map_err(|e| db_err(&e))?;
        Ok(announced)
    }

    /// Write the files of a new clip, then its rows in one transaction.
    // The insert transaction keeps all related writes together.
    #[allow(clippy::too_many_lines)]
    fn write_clip(
        &self,
        clip: &Clip,
        payloads: &[(String, Vec<u8>)],
        ext: &[(String, String, String)],
        stored_hash: &str,
        uri_names: Option<&str>,
        insert_only: bool,
    ) -> Result<InsertOutcome, CoreError> {
        for ((_, bytes), (_, key, _)) in payloads.iter().zip(ext) {
            if !key.is_empty() {
                self.write_blob_file(key, bytes)?;
            }
        }
        let conn = self.lock();
        self.uri_epoch.fetch_add(1, Ordering::SeqCst);
        self.uri_incomplete.store(true, Ordering::SeqCst);
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        // Only a clip that is there already can have a row in the search index.
        // The index is not indexed by clip: looking for one reads all of it.
        let replaces: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM clips WHERE id=?1)",
                params![clip.id.to_string()],
                |row| row.get(0),
            )
            .map_err(|e| db_err(&e))?;
        let inserted = tx.execute(
            "INSERT INTO clips(id, created_ms, source_app, source_os, pinned, removed, \
            preview, search_text, bytes_total, content_hash, rev_ms, rev_dev, rev_ctr, \
            last_used_ms, origin_dev, origin) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16) \
            ON CONFLICT(id) DO UPDATE SET created_ms=excluded.created_ms, source_app=excluded.source_app, \
            source_os=excluded.source_os, pinned=excluded.pinned, removed=excluded.removed, preview=excluded.preview, \
            search_text=excluded.search_text, bytes_total=excluded.bytes_total, content_hash=excluded.content_hash, \
            rev_ms=excluded.rev_ms, rev_dev=excluded.rev_dev, rev_ctr=excluded.rev_ctr, \
            last_used_ms=excluded.last_used_ms, origin_dev=excluded.origin_dev, origin=excluded.origin WHERE ?17 AND clips.removed=0",
            params![
                clip.id.to_string(), clip.created_ms, clip.source_app, clip.source_os,
                i64::from(clip.pinned), i64::from(clip.removed), clip.preview, clip.search_text,
                i64_from_u64(clip.bytes_total)?, stored_hash, clip.rev.wall_ms, clip.rev.dev,
                i64_from_u64(clip.rev.ctr)?, clip.last_used_ms, clip.origin_dev, clip.origin, !insert_only,
            ],
        ).map_err(|e| db_err(&e))?;
        // Distinct metadata captures must never overwrite an existing row,
        // even if their OS-random IDs collide. General upserts retain their
        // existing behavior. Refuse before DELETE/payload/FTS writes.
        if inserted == 0 {
            let message = if insert_only {
                "metadata-only capture ID already exists"
            } else {
                "clip was deleted"
            };
            return Err(CoreError::Unsupported {
                message: message.to_string(),
            });
        }
        // The write lock is now held until the commit, so no sweep can run. One
        // in another process may have removed a file since it was written or
        // found above.
        for ((_, bytes), (_, key, _)) in payloads.iter().zip(ext) {
            if !key.is_empty() && fs::symlink_metadata(self.blobs.join(key)).is_err() {
                self.write_blob_file(key, bytes)?;
            }
        }
        tx.execute(
            "DELETE FROM clip_payloads WHERE clip_id=?1",
            params![clip.id.to_string()],
        )
        .map_err(|e| db_err(&e))?;
        for ((mime, bytes), (_, key, sha)) in payloads.iter().zip(ext.iter()) {
            if key.is_empty() {
                let native = native_id_of(mime);
                tx.execute(
                    "INSERT INTO clip_payloads(clip_id, mime, external, data, blob_key, native_id) \
                    VALUES(?1,?2,0,?3,NULL,?4)",
                    params![clip.id.to_string(), mime, bytes, native],
                ).map_err(|e| db_err(&e))?;
            } else {
                tx.execute(
                    "INSERT OR IGNORE INTO clip_blobs(blob_key, sha256, bytes, codec, created_ms) \
                    VALUES(?1,?2,?3,'raw',?4)",
                    params![key, sha, i64_from_usize(bytes.len())?, clip.created_ms],
                )
                .map_err(|e| db_err(&e))?;
                let (stored_sha, stored_bytes): (String, i64) = tx
                    .query_row(
                        "SELECT sha256, bytes FROM clip_blobs WHERE blob_key=?1",
                        params![key],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(|e| db_err(&e))?;
                if stored_sha != *sha || stored_bytes != i64_from_usize(bytes.len())? {
                    return Err(CoreError::Corrupt {
                        message: "external blob metadata mismatch".to_string(),
                    });
                }
                let native = native_id_of(mime);
                tx.execute(
                    "INSERT INTO clip_payloads(clip_id, mime, external, data, blob_key, native_id) \
                    VALUES(?1,?2,1,NULL,?3,?4)",
                    params![clip.id.to_string(), mime, key, native],
                ).map_err(|e| db_err(&e))?;
                tx.execute("DELETE FROM blob_intents WHERE blob_key=?1", params![key])
                    .map_err(|e| db_err(&e))?;
            }
        }
        if let Some(names) = uri_names {
            tx.execute("INSERT INTO uri_search(clip_id, version, parser_version, names) VALUES(?1, COALESCE((SELECT version FROM uri_payload_versions WHERE clip_id=?1),0), 3, ?2)", params![clip.id.to_string(), names]).map_err(|e| db_err(&e))?;
        }
        if replaces {
            tx.execute(
                "DELETE FROM clips_fts WHERE clip_id=?1",
                params![clip.id.to_string()],
            )
            .map_err(|e| db_err(&e))?;
        }
        tx.execute(
            "INSERT INTO clips_fts(clip_id, text) VALUES(?1,?2)",
            params![clip.id.to_string(), clip.search_text],
        )
        .map_err(|e| db_err(&e))?;
        tx.commit().map_err(|e| db_err(&e))?;
        if payloads.is_empty() {
            Ok(InsertOutcome::Stubbed(clip.id))
        } else {
            Ok(InsertOutcome::Inserted(clip.id))
        }
    }

    /// Bump clip to top of history.
    ///
    /// # Errors
    /// Returns error if store is read-only or SQLite fails.
    pub fn bump_clip(&self, id: Uuid, now_ms: i64) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let changed = self
            .lock()
            .execute(
                "UPDATE clips SET last_used_ms=?1 WHERE id=?2 AND removed=0",
                params![now_ms, id.to_string()],
            )
            .map_err(|e| db_err(&e))?;
        Ok(changed > 0)
    }

    /// Record what a live clip's file list names: its entries and whether it
    /// is a single folder.
    ///
    /// # Errors
    /// Returns error if store is read-only or SQLite fails.
    pub fn set_clip_files(&self, id: Uuid, files: u32, folder: bool) -> Result<(), CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        self.lock()
            .execute(
                "INSERT INTO clip_files(clip_id, files, folder) \
                 SELECT id, ?2, ?3 FROM clips WHERE id=?1 AND removed=0 \
                 ON CONFLICT(clip_id) DO UPDATE SET files=excluded.files, folder=excluded.folder",
                params![id.to_string(), files, folder],
            )
            .map_err(|e| db_err(&e))?;
        Ok(())
    }

    /// Fetch one clip with its payloads (external blobs verified).
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Corrupt`] when an external blob is missing or
    /// fails verification, or a backend error when the read fails.
    pub fn get_clip(&self, id: Uuid) -> Result<Option<(Clip, ClipPayloads)>, CoreError> {
        self.load_clip(id, false)
    }

    /// Like [`Self::get_clip`] for a plain-text reader: `formats` names every
    /// payload, but only the text and file-list ones are read and returned,
    /// so a large or damaged picture does not matter.
    ///
    /// # Errors
    ///
    /// As [`Self::get_clip`], for the payloads that are read.
    pub fn get_clip_text(&self, id: Uuid) -> Result<Option<(Clip, ClipPayloads)>, CoreError> {
        self.load_clip(id, true)
    }

    fn load_clip(
        &self,
        id: Uuid,
        text_only: bool,
    ) -> Result<Option<(Clip, ClipPayloads)>, CoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!("SELECT {CLIP_COLS} FROM clips WHERE id=?1"))
            .map_err(|e| db_err(&e))?;
        let mapped = stmt
            .query_map(params![id.to_string()], clip_of)
            .map_err(|e| db_err(&e))?;
        let mut clips: Vec<Clip> = mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| db_err(&e))?;
        drop(stmt);
        let Some(clip) = clips.first_mut() else {
            return Ok(None);
        };
        let mut stmt = conn
            .prepare(
                "SELECT p.mime, p.external, \
                CASE WHEN ?2=0 OR p.mime LIKE '%text/plain%' OR p.mime LIKE '%text/uri-list%' \
                THEN p.data END, p.blob_key, b.sha256, b.bytes FROM clip_payloads p \
                LEFT JOIN clip_blobs b ON b.blob_key=p.blob_key WHERE p.clip_id=?1 ORDER BY p.rowid",
            )
            .map_err(|e| db_err(&e))?;
        let mapped = stmt
            .query_map(params![id.to_string(), text_only], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            })
            .map_err(|e| db_err(&e))?;
        let mut rows: Vec<VerifiedPayload> =
            mapped
                .collect::<Result<_, _>>()
                .map_err(|_| CoreError::Corrupt {
                    message: "invalid payload types".to_string(),
                })?;
        drop(stmt);
        clip.formats = rows.iter().map(|row| row.0.clone()).collect();
        if text_only {
            rows.retain(|row| crate::plain_text::reads(&row.0));
        }
        let out = load_payload_rows(&self.blobs, rows)?;
        Ok(Some((clip.clone(), out)))
    }

    /// Bounded single-MIME payload snapshot (P4 Task 20 Part 1).
    ///
    /// Direct UUID + exact MIME query with caller cap. Returns `None` for
    /// absent, soft-deleted, missing MIME, or metadata-only (stub) clips.
    /// Errors honestly for corrupt rows or I/O. Enforces cap with checked
    /// `usize`/`u64` arithmetic before materializing inline SQLite BLOB or
    /// allocating external bytes. SQL does not pull unbounded inline BLOB then
    /// check Rust length: metadata + conditional bounded selection within the
    /// coherent SQLite read transaction. Reuses `safe_blob_read` containment/hash/size
    /// protections via `safe_blob_read_capped`. External preflight checks
    /// recorded bytes vs cap, and actual file read uses `cap+1` to handle
    /// growth, never bypassing cap on tampered `recorded_len`. Holds the
    /// same store lock and a read transaction, no aux connection or
    /// `get_clip` full-payload scan, preserving restore/publication semantics.
    ///
    /// Inline payloads are available on all targets. Opening an external
    /// payload is supported on Windows and Linux `x86_64`/`aarch64`; on other
    /// targets it returns [`CoreError::Unsupported`] after earlier metadata,
    /// cap and pathname checks, which may themselves return another error.
    ///
    /// # Errors
    /// Returns an error on invalid metadata, size, I/O, or database failure.
    pub fn get_payload(
        &self,
        id: Uuid,
        mime: &str,
        cap: usize,
    ) -> Result<Option<PayloadSnapshot>, CoreError> {
        self.get_payload_with_interleave(id, mime, cap, || {})
    }

    /// Attempt one URI-list backfill. The caller owns the cursor and wraps it
    /// to None when the end is reached, ensuring failed entries are revisited.
    /// Errors never include clipboard content.
    fn backfill_uri_step(
        &self,
        after: Option<i64>,
    ) -> Result<Option<(i64, bool, bool)>, CoreError> {
        self.backfill_uri_step_with_hook(after, || {})
    }

    fn backfill_uri_step_with_hook<F: FnOnce()>(
        &self,
        after: Option<i64>,
        hook: F,
    ) -> Result<Option<(i64, bool, bool)>, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let candidate: Option<(i64, Option<String>, i64, bool, bool, String)> = {
            let conn = self.lock();
            conn.query_row("SELECT c.rowid, CASE WHEN length(CAST(c.id AS BLOB)) <= 36 THEN c.id END, COALESCE(v.version,0), EXISTS(SELECT 1 FROM clip_payloads p WHERE p.clip_id=c.id AND p.mime='text/uri-list'), EXISTS(SELECT 1 FROM uri_search s WHERE s.clip_id=c.id AND s.version=COALESCE(v.version,0) AND s.parser_version=3), COALESCE((SELECT v FROM meta WHERE k='uri_purge_generation'),'0') FROM clips c LEFT JOIN uri_payload_versions v ON v.clip_id=c.id WHERE c.rowid>?1 ORDER BY c.rowid LIMIT 1", params![after.unwrap_or(i64::MIN)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional().map_err(|e| db_err(&e))?
        };
        let Some((rowid, id, version, has_uri, indexed, purge_generation)) = candidate else {
            return Ok(None);
        };
        if !has_uri || indexed {
            return Ok(Some((rowid, true, false)));
        }
        let Some(id) = id else {
            return Ok(Some((rowid, false, true)));
        };
        let Ok(uuid) = Uuid::parse_str(&id) else {
            return Ok(Some((rowid, false, true)));
        };
        let Ok(Some(payload)) = self.get_payload_internal(
            uuid,
            "text/uri-list",
            crate::uri_search::URI_PAYLOAD_LIMIT,
            true,
            || {},
        ) else {
            // A deletion may have taken the payload: nothing left to index.
            let present = self.lock().query_row(
                "SELECT EXISTS(SELECT 1 FROM clip_payloads WHERE clip_id=?1 AND mime='text/uri-list')",
                params![id],
                |r| r.get::<_, bool>(0),
            );
            return Ok(Some((rowid, matches!(present, Ok(false)), true)));
        };
        let Ok(names) = crate::uri_search::basenames(&payload.data) else {
            return Ok(Some((rowid, false, true)));
        };
        hook();
        let conn = self.lock();
        let committed = (|| -> Result<bool, CoreError> {
            let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
            let current: Option<(i64,i64,String)> = tx.query_row("SELECT c.rowid, COALESCE(v.version,0), COALESCE((SELECT v FROM meta WHERE k='uri_purge_generation'),'0') FROM clip_payloads p JOIN clips c ON c.id=p.clip_id LEFT JOIN uri_payload_versions v ON v.clip_id=p.clip_id WHERE p.clip_id=?1 AND p.mime='text/uri-list'", params![id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e| db_err(&e))?;
            if current == Some((rowid,version,purge_generation.clone())) {
            tx.execute("INSERT INTO uri_search(clip_id,version,parser_version,names) VALUES(?1,?2,3,?3) ON CONFLICT(clip_id) DO UPDATE SET version=excluded.version,parser_version=excluded.parser_version,names=excluded.names", params![id, version, names]).map_err(|e| db_err(&e))?;
            }
            tx.commit().map_err(|e| db_err(&e))?;
            // No payload left means a deletion won the race, not a failure.
            Ok(current.is_none_or(|current| current == (rowid,version,purge_generation)))
        })().unwrap_or(false);
        Ok(Some((rowid, committed, true)))
    }

    /// Coverage is conservative until a complete sweep has observed no failures.
    /// Whether this handle refuses writes (opened for recovery).
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn uri_search_incomplete(&self) -> bool {
        self.uri_incomplete.load(Ordering::SeqCst)
    }

    /// Whether the last full sweep of the file-name index left a clip
    /// unindexed (unreadable or malformed `text/uri-list`). Unlike
    /// [`Self::uri_search_incomplete`] this stays false while the sweep is
    /// only catching up with new clips, so it is what users are told about.
    pub fn uri_search_failed(&self) -> bool {
        self.uri_failed.load(Ordering::SeqCst)
    }

    /// Perform one bounded attempt and retain a fair sweep cursor per store.
    ///
    /// # Errors
    /// Returns an error if the store is read-only or the database lookup fails.
    pub fn maintain_uri_search(&self) -> Result<(), CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let mut state = self
            .uri_maintenance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for _ in 0..32 {
            let next = match self.backfill_uri_step(state.after) {
                Ok(next) => next,
                Err(error) => {
                    self.uri_incomplete.store(true, Ordering::SeqCst);
                    return Err(error);
                }
            };
            if let Some((id, success, attempted)) = next {
                state.after = Some(id);
                state.failed |= !success;
                if attempted {
                    break;
                }
            } else {
                let _conn = self.lock();
                let epoch = self.uri_epoch.load(Ordering::SeqCst);
                self.uri_incomplete
                    .store(state.failed || state.epoch != epoch, Ordering::SeqCst);
                self.uri_failed.store(state.failed, Ordering::SeqCst);
                state.after = None;
                state.failed = false;
                state.epoch = epoch;
                break;
            }
        }
        Ok(())
    }

    // The callback lets the in-module control interleave a second real connection
    // after the first read. Production always supplies a no-op.
    fn get_payload_with_interleave<F: FnOnce()>(
        &self,
        id: Uuid,
        mime: &str,
        cap: usize,
        interleave: F,
    ) -> Result<Option<PayloadSnapshot>, CoreError> {
        self.get_payload_internal(id, mime, cap, false, interleave)
    }

    // Metadata validation and bounded reads share one snapshot transaction.
    #[allow(clippy::too_many_lines)]
    fn get_payload_internal<F: FnOnce()>(
        &self,
        id: Uuid,
        mime: &str,
        cap: usize,
        include_removed: bool,
        interleave: F,
    ) -> Result<Option<PayloadSnapshot>, CoreError> {
        let _cap_plus_one = cap.checked_add(1).ok_or_else(|| CoreError::Backend {
            backend: "store".to_string(),
            kind: BackendKind::Internal,
            message: "cap overflow".to_string(),
        })?;
        let cap_u64 = u64::try_from(cap).map_err(|_| CoreError::Backend {
            backend: "store".to_string(),
            kind: BackendKind::Internal,
            message: "cap overflow u64".to_string(),
        })?;
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| db_err(&e))?;
        let mut stmt = tx
            .prepare(if include_removed { "SELECT CASE WHEN length(CAST(content_hash AS BLOB)) <= 128 THEN content_hash ELSE '' END, removed FROM clips WHERE id=?1" } else { "SELECT content_hash, removed FROM clips WHERE id=?1" })
            .map_err(|e| db_err(&e))?;
        let mut rows = stmt
            .query_map(params![id.to_string()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(|e| db_err(&e))?;
        let Some(row) = rows.next() else {
            return Ok(None);
        };
        let (content_hash, removed) = row.map_err(|e| db_err(&e))?;
        drop(rows);
        drop(stmt);
        if removed != 0 && !include_removed {
            return Ok(None);
        }
        interleave();
        let mut stmt = tx
            .prepare(
                "SELECT p.external, length(p.data), p.blob_key, b.sha256, b.bytes, typeof(p.data)                  FROM clip_payloads p LEFT JOIN clip_blobs b ON b.blob_key=p.blob_key                  WHERE p.clip_id=?1 AND p.mime=?2",
            )
            .map_err(|e| db_err(&e))?;
        let mut rows = stmt
            .query_map(params![id.to_string(), mime], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(|e| db_err(&e))?;
        let Some(row) = rows.next() else {
            return Ok(None);
        };
        let (external, len_opt, blob_key_opt, sha_opt, bytes_opt, data_type) =
            row.map_err(|_| CoreError::Corrupt {
                message: "invalid payload types".to_string(),
            })?;
        drop(rows);
        drop(stmt);
        match external {
            0 => {
                if blob_key_opt.is_some() {
                    return Err(CoreError::Corrupt {
                        message: "inline payload has blob_key".to_string(),
                    });
                }
                // The established reader maps SQL NULL inline payloads to empty bytes.
                if data_type == "null" {
                    if include_removed && mime == "text/uri-list" {
                        return Err(CoreError::Corrupt {
                            message: "missing URI payload".to_string(),
                        });
                    }
                    return Ok(Some(PayloadSnapshot {
                        clip_id: id,
                        mime: mime.to_string(),
                        content_hash,
                        data: Vec::new(),
                    }));
                }
                if data_type != "blob" {
                    return Err(CoreError::Corrupt {
                        message: "invalid inline data".to_string(),
                    });
                }
                let len_i64 = len_opt.ok_or_else(|| CoreError::Corrupt {
                    message: "inline payload missing data".to_string(),
                })?;
                let length = u64::try_from(len_i64).map_err(|_| CoreError::Corrupt {
                    message: "invalid inline length".to_string(),
                })?;
                if length > cap_u64 {
                    return Err(CoreError::TooLarge {
                        message: format!("inline payload {length} > cap {cap}"),
                    });
                }
                let sql_cap = i64::try_from(cap_u64).unwrap_or(i64::MAX);
                let mut stmt = tx
                    .prepare("SELECT data FROM clip_payloads WHERE clip_id=?1 AND mime=?2 AND length(data) <= ?3")
                    .map_err(|e| db_err(&e))?;
                let mut rows = stmt
                    .query_map(params![id.to_string(), mime, sql_cap], |r| {
                        r.get::<_, Vec<u8>>(0)
                    })
                    .map_err(|e| db_err(&e))?;
                let Some(data_row) = rows.next() else {
                    return Err(CoreError::TooLarge {
                        message: "inline payload exceeds cap on re-check".to_string(),
                    });
                };
                let data = data_row.map_err(|_| CoreError::Corrupt {
                    message: "invalid inline data".to_string(),
                })?;
                if data.len() as u64 != length {
                    return Err(CoreError::Corrupt {
                        message: "inline length mismatch".to_string(),
                    });
                }
                if data.len() > cap {
                    return Err(CoreError::TooLarge {
                        message: "inline data exceeds cap after fetch".to_string(),
                    });
                }
                Ok(Some(PayloadSnapshot {
                    clip_id: id,
                    mime: mime.to_string(),
                    content_hash,
                    data,
                }))
            }
            1 => {
                if data_type != "null" {
                    return Err(CoreError::Corrupt {
                        message: "external payload has inline data".to_string(),
                    });
                }
                let blob_key = blob_key_opt.ok_or_else(|| CoreError::Corrupt {
                    message: "missing external blob_key".to_string(),
                })?;
                let sha = sha_opt.ok_or_else(|| CoreError::Corrupt {
                    message: "missing external sha".to_string(),
                })?;
                let bytes_i64 = bytes_opt.ok_or_else(|| CoreError::Corrupt {
                    message: "missing external bytes".to_string(),
                })?;
                validate_blob_metadata(&blob_key, &sha, bytes_i64)?;
                let length = u64::try_from(bytes_i64).map_err(|_| CoreError::Corrupt {
                    message: "invalid blob bytes".to_string(),
                })?;
                if length > cap_u64 {
                    return Err(CoreError::TooLarge {
                        message: format!("external payload {length} > cap {cap}"),
                    });
                }
                let data = safe_blob_read_capped(&self.blobs, &blob_key, &sha, cap)?;
                if data.len() as u64 != length {
                    return Err(CoreError::Corrupt {
                        message: "external bytes length mismatch".to_string(),
                    });
                }
                Ok(Some(PayloadSnapshot {
                    clip_id: id,
                    mime: mime.to_string(),
                    content_hash,
                    data,
                }))
            }
            _ => Err(CoreError::Corrupt {
                message: "invalid external flag".to_string(),
            }),
        }
    }

    /// Create a Paste permanent, minting its v7 id and implicit group.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Config`] for invalid fields or a duplicate
    /// hotkey, [`CoreError::Unsupported`] on a recovery handle, or a
    /// backend error when the write fails.
    pub fn create_permanent(
        &self,
        group: &str,
        name: &str,
        hotkey: Option<&str>,
        body: &str,
    ) -> Result<PermanentClip, CoreError> {
        let kind = PermanentKind::Paste;
        self.create_permanent_as(group, name, hotkey, body, kind, false, None)
    }

    /// [`Self::create_permanent`] of the paste or macro kind.
    ///
    /// # Errors
    ///
    /// As [`Self::create_permanent`], and [`CoreError::Config`] for the
    /// system kind.
    #[allow(clippy::too_many_arguments)] // The fields of one clip.
    pub fn create_permanent_as(
        &self,
        group: &str,
        name: &str,
        hotkey: Option<&str>,
        body: &str,
        kind: PermanentKind,
        run_in_shell: bool,
        js: Option<&str>,
    ) -> Result<PermanentClip, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let (group, name) = validate_perm_fields(group, name, body, kind, js)?;
        check_perm_name("permanent name", &name)?;
        check_perm_text(body, js.filter(|js| !js.trim().is_empty()))?;
        let hotkey = norm_hotkey(hotkey);
        let kind_text = saved_kind(kind)?;
        let clip = PermanentClip {
            id: Uuid::now_v7(),
            group,
            name,
            hotkey,
            kind,
            body: body.to_string(),
            js: js
                .filter(|js| !js.trim().is_empty())
                .map(ToString::to_string),
            run_in_shell,
            js_on: false,
            rev: Rev {
                wall_ms: now_ms(),
                dev: machine_name(),
                ctr: 0,
            },
        };
        let conn = self.lock();
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        check_perm_group(&tx, &clip.group)?;
        if let Some(hk) = &clip.hotkey {
            let dup: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM permanents WHERE hotkey=?1)",
                    params![hk],
                    |r| r.get(0),
                )
                .map_err(|e| db_err(&e))?;
            if dup {
                return Err(CoreError::Config {
                    message: "permanent hotkey already in use".to_string(),
                });
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO perm_groups(name, system) VALUES(?1, 0)",
            params![clip.group],
        )
        .map_err(|e| db_err(&e))?;
        tx.execute(
            "INSERT INTO permanents(id, grp, name, hotkey, kind, body, js, rev_ms, rev_dev, rev_ctr) \
             VALUES(?1,?2,?3,?4,?5,?6,?9,?7,?8,0)",
            params![
                clip.id.to_string(),
                clip.group,
                clip.name,
                clip.hotkey,
                kind_text,
                clip.body,
                clip.rev.wall_ms,
                clip.rev.dev,
                clip.js
            ],
        )
        .map_err(|e| db_err(&e))?;
        if clip.run_in_shell {
            tx.execute(
                "INSERT INTO perm_extras(id, run_in_shell) VALUES(?1, 1)",
                params![clip.id.to_string()],
            )
            .map_err(|e| db_err(&e))?;
        }
        tx.commit().map_err(|e| db_err(&e))?;
        Ok(clip)
    }

    /// Fetch one permanent by id.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Corrupt`] for unknown kind text, or a backend
    /// error when the read fails.
    pub fn get_permanent(&self, id: Uuid) -> Result<Option<PermanentClip>, CoreError> {
        let rows = perm_rows(&self.lock(), "p.id=?1", params![id.to_string()])?;
        Ok(rows.into_iter().next())
    }

    /// List only the identifiers and chords needed by the hotkey owner.
    ///
    /// # Errors
    /// Returns a backend error or corrupt identifier when the query fails.
    pub fn permanent_hotkeys(&self) -> Result<Vec<(Uuid, String)>, CoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, hotkey FROM permanents WHERE kind IN ('Paste','Macro') AND hotkey IS NOT NULL ORDER BY id")
            .map_err(|e| db_err(&e))?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        rows.into_iter()
            .map(|(id, chord)| {
                let id = Uuid::parse_str(&id).map_err(|e| CoreError::Corrupt {
                    message: format!("bad permanent id: {e}"),
                })?;
                Ok((id, chord))
            })
            .collect()
    }

    /// The permanents [`Store::list_permanents`] would list, in its order,
    /// without their content.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Corrupt`] for a bad identifier, or a backend
    /// error when the read fails.
    pub fn permanent_index(&self, group: Option<&str>) -> Result<Vec<PermanentRef>, CoreError> {
        let conn = self.lock();
        let sql = perm_select(
            &conn,
            "p.id, p.hotkey, octet_length(p.body), p.kind!='System'",
            "?1 IS NULL OR p.grp=?1",
        )?;
        let mut stmt = conn.prepare(&sql).map_err(|e| db_err(&e))?;
        let rows: Vec<(String, Option<String>, i64, bool)> = stmt
            .query_map(params![group], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        rows.into_iter()
            .map(|(id, hotkey, bytes, travels)| {
                let id = Uuid::parse_str(&id).map_err(|e| CoreError::Corrupt {
                    message: format!("bad permanent id: {e}"),
                })?;
                Ok(PermanentRef {
                    id,
                    hotkey,
                    body_bytes: u64::try_from(bytes).unwrap_or(0),
                    travels,
                })
            })
            .collect()
    }

    /// List permanents group by group, each in its own order; optionally one
    /// group.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Corrupt`] for unknown kind text, or a backend
    /// error when the read fails.
    pub fn list_permanents(&self, group: Option<&str>) -> Result<Vec<PermanentClip>, CoreError> {
        perm_rows(&self.lock(), "?1 IS NULL OR p.grp=?1", params![group])
    }

    /// Replace editable fields of one permanent, bumping `rev.ctr`.
    /// Returns `false` when no such id exists (never an upsert).
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Config`] for the system kind, invalid fields
    /// or a duplicate hotkey, [`CoreError::Unsupported`] on a recovery
    /// handle, or a backend error when the write fails.
    pub fn update_permanent(&self, clip: &PermanentClip) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let kind = saved_kind(clip.kind)?;
        let (group, name) = validate_perm_fields(
            &clip.group,
            &clip.name,
            &clip.body,
            clip.kind,
            clip.js.as_deref(),
        )?;
        let hotkey = norm_hotkey(clip.hotkey.as_deref());
        let conn = self.lock();
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        let existing: Option<(String, i64, String)> = tx
            .query_row(
                "SELECT rev_dev, rev_ctr, grp FROM permanents WHERE id=?1",
                params![clip.id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| db_err(&e))?;
        let Some((dev, ctr, old_group)) = existing else {
            return Ok(false);
        };
        let (old_name, old_body, old_js): (String, String, Option<String>) = tx
            .query_row(
                "SELECT name, body, js FROM permanents WHERE id=?1",
                params![clip.id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| db_err(&e))?;
        if name != old_name.trim() {
            check_perm_name("permanent name", &name)?;
        }
        if group != old_group {
            check_perm_group(&tx, &group)?;
        }
        if clip.body != old_body || clip.js != old_js {
            check_perm_text(&clip.body, clip.js.as_deref())?;
        }
        if let Some(hk) = &hotkey {
            let dup: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM permanents WHERE hotkey=?1 AND id!=?2)",
                    params![hk, clip.id.to_string()],
                    |r| r.get(0),
                )
                .map_err(|e| db_err(&e))?;
            if dup {
                return Err(CoreError::Config {
                    message: "permanent hotkey already in use".to_string(),
                });
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO perm_groups(name, system) VALUES(?1, 0)",
            params![group],
        )
        .map_err(|e| db_err(&e))?;
        let new_ctr = ctr.saturating_add(1);
        tx.execute(
            "UPDATE permanents SET grp=?1, name=?2, hotkey=?3, kind=?10, body=?4, js=?5, \
             rev_ms=?6, rev_dev=?7, rev_ctr=?8 WHERE id=?9",
            params![
                group,
                name,
                hotkey,
                clip.body,
                clip.js,
                now_ms(),
                dev,
                new_ctr,
                clip.id.to_string(),
                kind
            ],
        )
        .map_err(|e| db_err(&e))?;
        // A place among the old group's clips means nothing in the new one.
        tx.execute(
            "INSERT INTO perm_extras(id, run_in_shell) VALUES(?1, ?2) \
             ON CONFLICT(id) DO UPDATE SET run_in_shell=?2, \
             pos=CASE WHEN ?3 THEN NULL ELSE pos END",
            params![clip.id.to_string(), clip.run_in_shell, old_group != group],
        )
        .map_err(|e| db_err(&e))?;
        tx.commit().map_err(|e| db_err(&e))?;
        Ok(true)
    }

    /// Hard-delete one permanent; `false` when no such id exists.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a
    /// backend error when the write fails.
    pub fn delete_permanent(&self, id: Uuid) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let n = self
            .lock()
            .execute(
                "DELETE FROM permanents WHERE id=?1",
                params![id.to_string()],
            )
            .map_err(|e| db_err(&e))?;
        Ok(n > 0)
    }

    /// List groups with live clip counts, placed ones first, the rest by name.
    ///
    /// # Errors
    ///
    /// Returns a backend error when the read fails.
    pub fn list_perm_groups(&self) -> Result<Vec<PermGroup>, CoreError> {
        let conn = self.lock();
        let (join, order) = if has_table(&conn, "perm_group_order").map_err(|e| db_err(&e))? {
            (
                "LEFT JOIN perm_group_order o ON o.name=g.name",
                "o.pos IS NULL, o.pos, g.name",
            )
        } else {
            ("", "g.name")
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT g.name, g.system, COUNT(p.id) FROM perm_groups g \
                 LEFT JOIN permanents p ON p.grp=g.name {join} GROUP BY g.name ORDER BY {order}"
            ))
            .map_err(|e| db_err(&e))?;
        let groups: Vec<PermGroup> = stmt
            .query_map([], |r| {
                let system: i64 = r.get(1)?;
                let count: i64 = r.get(2)?;
                Ok(PermGroup {
                    name: r.get(0)?,
                    system: system != 0,
                    count: u64::try_from(count.max(0)).unwrap_or(u64::MAX),
                })
            })
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        Ok(groups)
    }

    /// Create an empty group; `false` when it already exists.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Config`] for a blank/control-char name,
    /// [`CoreError::Unsupported`] on a recovery handle, or a backend error.
    pub fn create_perm_group(&self, name: &str) -> Result<bool, CoreError> {
        self.create_perm_group_as(name, false)
    }

    /// [`Self::create_perm_group`]; a system group is for hotkeys only.
    ///
    /// # Errors
    ///
    /// As [`Self::create_perm_group`].
    pub fn create_perm_group_as(&self, name: &str, system: bool) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(CoreError::Config {
                message: "permanent group must be non-empty without control characters".to_string(),
            });
        }
        let conn = self.lock();
        check_perm_group(&conn, name)?;
        let n = conn
            .execute(
                "INSERT OR IGNORE INTO perm_groups(name, system) VALUES(?1, ?2)",
                params![name, system],
            )
            .map_err(|e| db_err(&e))?;
        Ok(n > 0)
    }

    /// Move a permanent one place up or down within its group; `false` when
    /// it is missing or already at that end.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a
    /// backend error when the write fails.
    pub fn move_permanent(&self, id: Uuid, up: bool) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let id = id.to_string();
        let conn = self.lock();
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        let group: Option<String> = tx
            .query_row("SELECT grp FROM permanents WHERE id=?1", params![id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| db_err(&e))?;
        let Some(group) = group else {
            return Ok(false);
        };
        let mut ids = clip_ids(&tx, &group)?;
        if !step_one(&mut ids, &id, up) {
            return Ok(false);
        }
        for (pos, id) in (0..).zip(&ids) {
            set_clip_pos(&tx, id, pos)?;
        }
        tx.commit().map_err(|e| db_err(&e))?;
        Ok(true)
    }

    /// Move a group one place up or down; `false` when it is missing or
    /// already at that end.
    ///
    /// # Errors
    ///
    /// As [`Self::move_permanent`].
    pub fn move_perm_group(&self, name: &str, up: bool) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let conn = self.lock();
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        let mut names = group_names(&tx)?;
        if !step_one(&mut names, name.trim(), up) {
            return Ok(false);
        }
        for (pos, name) in (0..).zip(&names) {
            set_group_pos(&tx, name, pos)?;
        }
        tx.commit().map_err(|e| db_err(&e))?;
        Ok(true)
    }

    /// Delete an empty group; `false` when missing or non-empty.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a
    /// backend error when the write fails.
    pub fn delete_perm_group(&self, name: &str) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let name = name.trim();
        let conn = self.lock();
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM permanents WHERE grp=?1",
                params![name],
                |r| r.get(0),
            )
            .map_err(|e| db_err(&e))?;
        if count > 0 {
            return Ok(false);
        }
        let n = tx
            .execute("DELETE FROM perm_groups WHERE name=?1", params![name])
            .map_err(|e| db_err(&e))?;
        let mut entries = auto_switch_entries(&tx);
        let before = entries.len();
        entries.retain(|(_, group)| group != name);
        if entries.len() != before {
            write_auto_switch(&tx, &entries)?;
        }
        tx.commit().map_err(|e| db_err(&e))?;
        Ok(n > 0)
    }

    /// The permanent group last pasted from into each program, as
    /// `(program, group)`, the most recent first.
    #[must_use]
    pub fn auto_switch(&self) -> Vec<(String, String)> {
        auto_switch_entries(&self.lock())
    }

    /// Replace what [`Self::auto_switch`] returns.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a
    /// backend error when the write fails.
    pub fn set_auto_switch(&self, entries: &[(String, String)]) -> Result<(), CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        write_auto_switch(&self.lock(), entries)
    }

    /// List clips newest-first with formats derived from payload rows.
    ///
    /// # Errors
    ///
    /// Returns a backend error when the read fails.
    pub fn list_history(
        &self,
        limit: u64,
        offset: u64,
        include_removed: bool,
    ) -> Result<Vec<Clip>, CoreError> {
        let conn = self.lock();
        let sql = if include_removed {
            format!("SELECT {CLIP_COLS} FROM clips ORDER BY last_used_ms DESC, id DESC LIMIT ?1 OFFSET ?2")
        } else {
            format!("SELECT {CLIP_COLS} FROM clips WHERE removed=0 ORDER BY last_used_ms DESC, id DESC LIMIT ?1 OFFSET ?2")
        };
        let mut stmt = conn.prepare(&sql).map_err(|e| db_err(&e))?;
        let mut clips: Vec<Clip> = stmt
            .query_map(
                params![i64_from_u64(limit)?, i64_from_u64(offset)?],
                clip_of,
            )
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        drop(stmt);
        fill_formats(&conn, &mut clips)?;
        Ok(clips)
    }

    /// Identifiers of every live clip, newest first: what an export walks
    /// without holding the clips themselves.
    pub(crate) fn live_clip_ids(&self) -> Result<Vec<Uuid>, CoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id FROM clips WHERE removed=0 ORDER BY last_used_ms DESC, id DESC")
            .map_err(|e| db_err(&e))?;
        let ids: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        ids.iter()
            .map(|id| {
                Uuid::parse_str(id).map_err(|_| CoreError::Corrupt {
                    message: "bad clip id".to_string(),
                })
            })
            .collect()
    }

    /// Full-text search over `search_text` (FTS5, LIKE fallback).
    ///
    /// # Errors
    ///
    /// Returns a backend error when the read fails.
    pub fn search(&self, query: &str) -> Result<Vec<Clip>, CoreError> {
        let tokens: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(str::to_lowercase)
            .collect();
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        let uri_ready = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='uri_search' AND type='table')", [], |r| r.get::<_,bool>(0)).unwrap_or(false);
        if self.fts {
            if uri_ready {
                if let Some(mut clips) = fts_search_with_uri(&conn, &tokens) {
                    fill_formats(&conn, &mut clips)?;
                    return Ok(clips);
                }
            }
            let match_q = tokens
                .iter()
                .map(|t| format!("\"{t}\""))
                .collect::<Vec<_>>()
                .join(" AND ");
            if !uri_ready {
                if let Some(mut clips) = fts_search(&conn, &match_q) {
                    fill_formats(&conn, &mut clips)?;
                    return Ok(clips);
                }
            }
        }
        let mut sql = format!("SELECT {CLIP_COLS} FROM clips WHERE removed=0");
        for index in 1..=tokens.len() {
            if uri_ready {
                let _ = write!(sql, " AND (LOWER(search_text) LIKE ?{index} ESCAPE '\\' OR EXISTS (SELECT 1 FROM uri_search s LEFT JOIN uri_payload_versions v ON v.clip_id=s.clip_id WHERE s.clip_id=clips.id AND s.parser_version=3 AND s.version=COALESCE(v.version,0) AND LOWER(s.names) LIKE ?{index} ESCAPE '\\'))");
            } else {
                let _ = write!(sql, " AND LOWER(search_text) LIKE ?{index} ESCAPE '\\'");
            }
        }
        sql.push_str(" ORDER BY last_used_ms DESC, id DESC");
        let mut stmt = conn.prepare(&sql).map_err(|e| db_err(&e))?;
        let like: Vec<String> = tokens
            .iter()
            .map(|t| format!("%{}%", escape_like(t)))
            .collect();
        let mut clips: Vec<Clip> = stmt
            .query_map(rusqlite::params_from_iter(like), clip_of)
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        drop(stmt);
        fill_formats(&conn, &mut clips)?;
        Ok(clips)
    }

    /// Delete one clip: its content is erased at once and only its identity
    /// stays, as a tombstone, so that startup does not capture it again. An
    /// unknown or already erased clip is left as it is.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the write fails (the clip is then unchanged). An error from
    /// removing the clip's blob file is returned after the clip is erased.
    pub fn soft_delete(&self, id: Uuid) -> Result<(), CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let id = id.to_string();
        let keys: Vec<String> = {
            let mut conn = self.lock();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| db_err(&e))?;
            let erased: Option<bool> = tx
                .query_row(
                    "SELECT removed=1 AND EXISTS(SELECT 1 FROM tombstones WHERE clip_id=?1) \
                     FROM clips WHERE id=?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| db_err(&e))?;
            if erased != Some(false) {
                return Ok(());
            }
            let keys = blob_keys_of(&tx, &id)?;
            self.erase_rows(&tx, std::slice::from_ref(&id))?;
            owe_scrub(&tx, true)?;
            tx.commit().map_err(|e| db_err(&e))?;
            keys
        };
        self.after_erase(Some(&keys))
    }

    /// The title of a clip; empty when it has none.
    ///
    /// # Errors
    ///
    /// Returns a backend error when the read fails.
    pub fn clip_title(&self, id: Uuid) -> Result<String, CoreError> {
        title_of(&self.lock(), &id.to_string())
    }

    /// Change a live clip's title, its text, or both. A new text replaces
    /// every format of the clip with one plain text one, and the old content
    /// is erased as a deletion erases it. When another clip already holds
    /// that text, the other clip survives, this one is erased, and the
    /// other's ID is returned. An edit never creates a clip.
    ///
    /// # Errors
    ///
    /// Returns [`EditError::NotFound`] or [`EditError::Conflict`] (when
    /// `expected_hash` is not the clip's content hash), [`EditError::Refused`]
    /// for a title or text that cannot be used, and [`EditError::Core`] on a
    /// recovery handle or when the write fails. The clip is then unchanged.
    pub fn edit_clip(
        &self,
        id: Uuid,
        title: Option<&str>,
        text: Option<&str>,
        expected_hash: Option<&str>,
    ) -> Result<Option<Uuid>, EditError> {
        let edited = self.commit_edit(id, title, text, expected_hash)?;
        if let Some(keys) = edited.erased {
            // The edit has happened; what cannot be cleaned up now is retried
            // by a later open.
            let _ = self.after_erase(Some(&keys));
        }
        Ok(edited.merged_into)
    }

    /// The transaction of [`Self::edit_clip`].
    fn commit_edit(
        &self,
        id: Uuid,
        title: Option<&str>,
        text: Option<&str>,
        expected_hash: Option<&str>,
    ) -> Result<CommittedEdit, EditError> {
        if self.read_only {
            return Err(readonly_err().into());
        }
        if title.is_none() && text.is_none() {
            return Err(EditError::Refused("nothing to change"));
        }
        let title = title.map(clean_title).transpose()?;
        let text = text.map(clean_text).transpose()?;
        let payloads: Option<ClipPayloads> = text.map(|text| {
            vec![(
                "text/plain;charset=utf-8".to_string(),
                text.as_bytes().to_vec(),
            )]
        });
        let spellings = payloads.as_deref().map(|p| spelling_hashes(p, true));
        let id_text = id.to_string();
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| db_err(&e))?;
        let hash: String = tx
            .query_row(
                "SELECT content_hash FROM clips WHERE id=?1 AND removed=0",
                params![id_text],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| db_err(&e))?
            .ok_or(EditError::NotFound)?;
        if expected_hash.is_some_and(|expected| expected != hash) {
            return Err(EditError::Conflict);
        }
        let old_title = title_of(&tx, &id_text)?;
        let new_title = title.as_deref().unwrap_or(&old_title);
        let now = now_ms();
        let mut merged_into = None;
        let mut erased = None;
        if let (Some(text), Some(payloads), Some(spellings)) = (text, &payloads, &spellings) {
            check_text_editable(&tx, &id_text)?;
            let keys = blob_keys_of(&tx, &id_text)?;
            merged_into = match equal_clip(&tx, spellings, &id_text)? {
                Some(other) => Some(other),
                None => self.dedupe_hit_in(&tx, spellings, payloads, Some(&id))?,
            };
            if let Some(other) = merged_into {
                let other = other.to_string();
                tx.execute(
                    "UPDATE clips SET \
                     pinned=max(pinned, (SELECT pinned FROM clips WHERE id=?2)), \
                     last_used_ms=max(last_used_ms, (SELECT last_used_ms FROM clips WHERE id=?2)), \
                     rev_ms=max(rev_ms, ?3), rev_ctr=rev_ctr+1 WHERE id=?1",
                    params![other, id_text, now],
                )
                .map_err(|e| db_err(&e))?;
                if !new_title.is_empty() {
                    put_title(&tx, &other, new_title)?;
                }
                self.erase_rows(&tx, std::slice::from_ref(&id_text))?;
            } else {
                self.replace_content(&tx, &id_text, text, &spellings[0], now)?;
                put_title(&tx, &id_text, new_title)?;
            }
            owe_scrub(&tx, true)?;
            erased = Some(keys);
        } else {
            put_title(&tx, &id_text, new_title)?;
            tx.execute(
                "UPDATE clips SET rev_ms=max(rev_ms, ?2), rev_ctr=rev_ctr+1 WHERE id=?1",
                params![id_text, now],
            )
            .map_err(|e| db_err(&e))?;
            // A replaced title must not stay in the WAL or in free pages.
            if !old_title.is_empty() && old_title != new_title {
                owe_scrub(&tx, true)?;
                erased = Some(Vec::new());
            }
        }
        tx.commit().map_err(|e| db_err(&e))?;
        Ok(CommittedEdit {
            merged_into,
            erased,
        })
    }

    /// Replace every payload of a clip with `text`, and all that derives
    /// from them.
    fn replace_content(
        &self,
        conn: &Connection,
        id: &str,
        text: &str,
        hash: &str,
        now: i64,
    ) -> Result<(), CoreError> {
        self.erase_from_index(conn, is_small(conn), || {
            for table in ["clip_payloads", "uri_search", "clips_fts"] {
                conn.execute(
                    &format!("DELETE FROM {table} WHERE clip_id=?1"),
                    params![id],
                )
                .map_err(|e| db_err(&e))?;
            }
            Ok(())
        })?;
        let preview: String = text.chars().take(PREVIEW_CHARS).collect();
        conn.execute(
            "UPDATE clips SET preview=?2, search_text=?3, bytes_total=?4, content_hash=?5, \
             rev_ms=max(rev_ms, ?6), rev_ctr=rev_ctr+1 WHERE id=?1",
            params![id, preview, text, i64_from_usize(text.len())?, hash, now],
        )
        .map_err(|e| db_err(&e))?;
        conn.execute(
            "INSERT INTO clip_payloads(clip_id, mime, external, data, blob_key, native_id) \
             VALUES(?1,'text/plain;charset=utf-8',0,?2,NULL,NULL)",
            params![id, text.as_bytes()],
        )
        .map_err(|e| db_err(&e))?;
        conn.execute(
            "INSERT INTO clips_fts(clip_id, text) VALUES(?1,?2)",
            params![id, text],
        )
        .map_err(|e| db_err(&e))?;
        Ok(())
    }

    /// Pin or unpin a clip; `false` when there is no such live clip.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the write fails.
    pub fn set_pinned(&self, id: Uuid, pinned: bool) -> Result<bool, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let changed = self
            .lock()
            .execute(
                "UPDATE clips SET pinned=?1 WHERE id=?2 AND removed=0",
                params![i64::from(pinned), id.to_string()],
            )
            .map_err(|e| db_err(&e))?;
        Ok(changed > 0)
    }

    /// Hard-delete every removed clip; returns the purge count.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the write fails (nothing is deleted then).
    pub fn purge_removed(&self) -> Result<u64, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let n = {
            let conn = self.lock();
            let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
            validate_db_keys(&tx)?;
            let ids = removed_ids(&tx)?;
            self.hard_delete(&tx, &ids)?;
            check_sweep(&tx, &self.blobs)?;
            tx.commit().map_err(|e| db_err(&e))?;
            ids.len() as u64
        };
        // The rows are gone whatever happens to the files, which are retried.
        let _ = if n == 0 {
            self.sweep_pending(None)
        } else {
            self.after_erase(None)
        };
        Ok(n)
    }

    /// Hard-delete every history clip that is not pinned, and every removed
    /// one; permanent clips are a separate table and untouched. Returns how
    /// many clips were deleted.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the write fails (nothing is deleted then).
    pub fn clear_history(&self) -> Result<u64, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let n = {
            let conn = self.lock();
            let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
            validate_db_keys(&tx)?;
            let ids: Vec<String> = {
                let mut stmt = tx
                    .prepare("SELECT id FROM clips WHERE pinned=0 OR removed=1")
                    .map_err(|e| db_err(&e))?;
                let mapped = stmt.query_map([], |r| r.get(0)).map_err(|e| db_err(&e))?;
                mapped.collect::<Result<_, _>>().map_err(|e| db_err(&e))?
            };
            self.hard_delete(&tx, &ids)?;
            check_sweep(&tx, &self.blobs)?;
            tx.commit().map_err(|e| db_err(&e))?;
            ids.len() as u64
        };
        let _ = if n == 0 {
            self.sweep_pending(None)
        } else {
            self.after_erase(None)
        };
        Ok(n)
    }

    /// How many clips [`Self::enforce_retention`] would delete under these
    /// limits now. Nothing is changed.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the trial run fails.
    pub fn retention_would_remove(&self, limits: &Limits) -> Result<u64, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let conn = self.lock();
        // Dropped without a commit, which rolls the trial run back.
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        validate_db_keys(&tx)?;
        enforce_limits(&tx, limits)
    }

    /// Enforce count, byte, and age caps oldest-first (pinned exempt), and
    /// forget tombstones older than a week.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the write fails.
    pub fn enforce_retention(&self, limits: &Limits) -> Result<u64, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        // A row that refuses to be erased must not keep the limits from applying.
        let leftovers = self.erase_untombstoned().unwrap_or(0);
        let (purged, expired) = {
            let conn = self.lock();
            let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
            validate_db_keys(&tx)?;
            let purged = enforce_limits(&tx, limits)?;
            let expired = expired_ids(&tx, now_ms().saturating_sub(TOMBSTONE_MS))?;
            delete_clips(&tx, &expired)?;
            if purged > 0 || !expired.is_empty() {
                owe_scrub(&tx, false)?;
            }
            check_sweep(&tx, &self.blobs)?;
            tx.commit().map_err(|e| db_err(&e))?;
            (purged, expired.len())
        };
        let _ = self.sweep_pending(None);
        let conn = self.lock();
        if purged > 0 || expired > 0 || leftovers > 0 {
            truncate_now(&conn);
        }
        if scrub_owed(&conn).as_deref() == Some("now") && self.scrub_is_due(&conn) {
            let _ = self.scrub(&conn, true);
        }
        Ok(purged)
    }

    /// Rewrite the database when a deletion still owes it: soon after a
    /// deletion, or once a day for what retention removed.
    ///
    /// # Errors
    ///
    /// Returns a backend error when the rewrite fails; it stays owed.
    pub fn maintain_erasure(&self) -> Result<(), CoreError> {
        if self.read_only {
            return Ok(());
        }
        let conn = self.lock();
        let due = match scrub_owed(&conn).as_deref() {
            None => false,
            Some("now") => self.scrub_is_due(&conn),
            Some(_) => {
                meta_value(&conn, "scrubbed_ms")
                    .and_then(|v| v.parse::<i64>().ok())
                    .is_none_or(|at| now_ms().saturating_sub(at) >= DAY_MS)
                    && self.scrub_is_due(&conn)
            }
        };
        if due {
            // A failed rewrite must not be retried on every call.
            self.scrub(&conn, true).inspect_err(|_| self.note_erase())?;
        }
        Ok(())
    }

    fn scrub_is_due(&self, conn: &Connection) -> bool {
        is_small(conn)
            || self
                .last_erase
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none_or(|at| at.elapsed() >= SCRUB_QUIET)
    }

    fn note_erase(&self) {
        *self
            .last_erase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
    }

    fn gate(&self) -> MutexGuard<'_, ()> {
        self.blob_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn fts5_index(&self, conn: &Connection) -> bool {
        self.fts
            && conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master \
                     WHERE name='clips_fts' AND sql LIKE '%fts5%')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(false)
    }

    /// Run `delete` on search index rows so that no words stay behind. FTS5's
    /// secure-delete keeps term prefixes, so when `thorough` the whole index is
    /// merged afterwards instead.
    fn erase_from_index(
        &self,
        conn: &Connection,
        thorough: bool,
        delete: impl FnOnce() -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if !self.fts5_index(conn) {
            return delete();
        }
        if !thorough {
            ensure_secure_delete(conn)?;
            return delete();
        }
        set_secure_delete(conn, false)?;
        delete()?;
        conn.execute("INSERT INTO clips_fts(clips_fts) VALUES('optimize')", [])
            .map_err(|e| db_err(&e))?;
        set_secure_delete(conn, true)
    }

    /// Erase the content of these clips, keeping rows and identity hashes.
    fn erase_rows(&self, conn: &Connection, ids: &[String]) -> Result<(), CoreError> {
        load_erase_ids(conn, ids)?;
        let thorough = ids.len() >= BULK_ERASE || is_small(conn);
        self.erase_from_index(conn, thorough, || {
            for table in [
                "clip_payloads",
                "uri_search",
                "clips_fts",
                "clip_extras",
                "clip_files",
            ] {
                conn.execute(
                    &format!(
                        "DELETE FROM {table} WHERE clip_id IN (SELECT id FROM temp.erase_ids)"
                    ),
                    [],
                )
                .map_err(|e| db_err(&e))?;
            }
            Ok(())
        })?;
        conn.execute(
            "UPDATE clips SET removed=1, pinned=0, preview='', search_text='', \
             source_app=NULL, bytes_total=0 WHERE id IN (SELECT id FROM temp.erase_ids)",
            [],
        )
        .map_err(|e| db_err(&e))?;
        conn.execute(
            "INSERT OR REPLACE INTO tombstones(clip_id, deleted_ms) \
             SELECT id, ?1 FROM clips WHERE id IN (SELECT id FROM temp.erase_ids)",
            params![now_ms()],
        )
        .map_err(|e| db_err(&e))?;
        Ok(())
    }

    /// Delete clip rows the user asked to be rid of.
    fn hard_delete(&self, conn: &Connection, ids: &[String]) -> Result<(), CoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let thorough = ids.len() >= BULK_ERASE || is_small(conn);
        self.erase_from_index(conn, thorough, || delete_clips(conn, ids))?;
        owe_scrub(conn, true)
    }

    /// Erase removed rows that still hold content (older versions and restored
    /// backups leave them); returns how many there were.
    fn erase_untombstoned(&self) -> Result<usize, CoreError> {
        let count = {
            let mut conn = self.lock();
            // Looked up first: with nothing to do there is no write lock.
            if untombstoned_ids(&conn)?.is_empty() {
                return Ok(0);
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| db_err(&e))?;
            let ids = untombstoned_ids(&tx)?;
            self.erase_rows(&tx, &ids)?;
            check_sweep(&tx, &self.blobs)?;
            owe_scrub(&tx, true)?;
            tx.commit().map_err(|e| db_err(&e))?;
            ids.len()
        };
        self.note_erase();
        Ok(count)
    }

    /// Delete the titles and file records of removed clips: a version that
    /// does not know these tables erases a clip without them.
    fn erase_removed_extras(&self) -> Result<(), CoreError> {
        const REMOVED: &str = "clip_id IN (SELECT id FROM clips WHERE removed=1)";
        let conn = self.lock();
        // Looked up first: with nothing to do there is no write lock.
        let stale: bool = conn
            .query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM clip_extras WHERE {REMOVED}) \
                     OR EXISTS(SELECT 1 FROM clip_files WHERE {REMOVED})"
                ),
                [],
                |r| r.get(0),
            )
            .map_err(|e| db_err(&e))?;
        if stale {
            let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
            for table in ["clip_extras", "clip_files"] {
                tx.execute(&format!("DELETE FROM {table} WHERE {REMOVED}"), [])
                    .map_err(|e| db_err(&e))?;
            }
            owe_scrub(&tx, true)?;
            tx.commit().map_err(|e| db_err(&e))?;
            self.note_erase();
        }
        Ok(())
    }

    /// Best effort: nothing here may keep the store from opening.
    fn erase_leftovers_at_open(&self) {
        // Startup must not wait out another writer for housekeeping.
        if self.lock().busy_timeout(OPEN_WAIT_SLICE).is_err() {
            return;
        }
        let erased = self.erase_untombstoned().unwrap_or(0);
        let _ = self.erase_removed_extras();
        let unreferenced = {
            let conn = self.lock();
            if self.fts5_index(&conn) {
                let _ = ensure_secure_delete(&conn);
            }
            // Databases from before erasure hold deleted content in free pages
            // and old index segments.
            // Recorded for an empty history too, so later opens write nothing.
            if meta_value(&conn, "erase_v1").is_none() {
                let _ = (|| -> Result<(), CoreError> {
                    let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
                    let used: bool = tx
                        // The purge counter shows that rows were hard-deleted
                        // before, so even an empty history can have leftovers.
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM clips) OR EXISTS(\
                             SELECT 1 FROM meta WHERE k='uri_purge_generation')",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(|e| db_err(&e))?;
                    if used {
                        owe_scrub(&tx, true)?;
                        self.note_erase();
                    }
                    set_meta(&tx, "erase_v1", "1")?;
                    tx.commit().map_err(|e| db_err(&e))
                })();
            }
            unreferenced_keys(&conn).is_ok_and(|keys| !keys.is_empty())
        };
        if unreferenced {
            let _ = self.sweep_pending(None);
        }
        self.erase_abandoned_blobs();
        if let Some(profile) = self.db_path.parent() {
            erase_abandoned_restores(profile);
        }
        let conn = self.lock();
        if erased > 0 || unreferenced || scrub_owed(&conn).is_some() {
            truncate_now(&conn);
        }
        let _ = conn.busy_timeout(STORE_BUSY_TIMEOUT);
    }

    /// The handle on the blob lock file, creating it when needed.
    fn blob_lock(&self) -> Option<fs::File> {
        let path = self.db_path.with_file_name(BLOB_LOCK_NAME);
        if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
            return None;
        }
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path).ok()
    }

    /// Erase what an interrupted insert left: temp files, and finished files
    /// that were announced and never recorded. Best effort.
    fn erase_abandoned_blobs(&self) {
        let _gate = self.gate();
        let Some(lock) = self.blob_lock() else {
            return;
        };
        // Refused while anyone, in any process, is writing.
        if lock.try_lock().is_err() || blobs_root_ok(&self.blobs).is_err() {
            return;
        }
        let files = if self.owns_blob_files() {
            fs::read_dir(&self.blobs).ok()
        } else {
            None
        };
        if let Some(entries) = files {
            for entry in entries.take(LEFTOVER_ENTRIES).flatten() {
                if entry.file_name().to_str().is_some_and(is_blob_temp_name) {
                    let _ = remove_blob_file(&entry.path());
                }
            }
        }
        let _ = self.erase_announced(None);
    }

    /// Erase announced files that no clip records; `only` limits the keys.
    /// The caller holds the gate and the blob lock exclusively.
    fn erase_announced(&self, only: Option<&[String]>) -> Result<(), CoreError> {
        let conn = self.lock();
        // Looked up first: with nothing to do there is no write lock.
        let keys: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT blob_key FROM blob_intents")
                .map_err(|e| db_err(&e))?;
            let rows = stmt.query_map([], |r| r.get(0)).map_err(|e| db_err(&e))?;
            rows.filter_map(Result::ok)
                .filter(|key| only.is_none_or(|only| only.contains(key)))
                .collect()
        };
        // Each key is tried once, so one that keeps its row cannot loop.
        for chunk in keys.chunks(LEFTOVER_INTENTS) {
            let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
            for key in chunk {
                let recorded = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM clip_blobs WHERE blob_key=?1) \
                     OR EXISTS(SELECT 1 FROM clip_payloads WHERE blob_key=?1)",
                    params![key],
                    |r| r.get::<_, bool>(0),
                );
                let done = match recorded {
                    Ok(true) => true,
                    // A file that cannot be removed keeps its row for a retry.
                    Ok(false) => {
                        !self.owns_blob_files()
                            || parse_blob_key(key).is_none()
                            || safe_blob_path(&self.blobs, key)
                                .and_then(|path| remove_blob_file(&path))
                                .is_ok()
                    }
                    Err(_) => false,
                };
                if done {
                    tx.execute("DELETE FROM blob_intents WHERE blob_key=?1", params![key])
                        .map_err(|e| db_err(&e))?;
                }
            }
            tx.commit().map_err(|e| db_err(&e))?;
        }
        Ok(())
    }

    /// Remove blob rows nothing refers to, with their files; `keys` limits the
    /// sweep. A file that cannot be removed keeps its row for a later retry.
    fn sweep_pending(&self, keys: Option<&[String]>) -> Result<(), CoreError> {
        let _gate = self.gate();
        let mut conn = self.lock();
        let all;
        let keys = if let Some(keys) = keys {
            keys
        } else {
            all = unreferenced_keys(&conn)?;
            &all
        };
        let mut first_error = Ok(());
        for key in keys {
            let files = self.owns_blob_files().then_some(self.blobs.as_path());
            let swept = sweep_key(&mut conn, files, key);
            if first_error.is_ok() {
                first_error = swept;
            }
        }
        first_error
    }

    /// What follows a committed deletion: files, then the WAL, then free space.
    fn after_erase(&self, keys: Option<&[String]>) -> Result<(), CoreError> {
        self.note_erase();
        let swept = self.sweep_pending(keys);
        let conn = self.lock();
        if is_small(&conn) {
            // The deletion has happened; a failed rewrite stays owed.
            let _ = self.scrub(&conn, false);
        } else {
            truncate_now(&conn);
        }
        swept
    }

    /// Rewrite the database so that no erased bytes stay in it or in its WAL.
    /// Never waits for a reader: the rewrite then stays owed.
    fn scrub(&self, conn: &Connection, rebuild: bool) -> Result<(), CoreError> {
        if !truncate_now(conn) {
            return Ok(());
        }
        conn.busy_timeout(Duration::ZERO).map_err(|e| db_err(&e))?;
        let rewritten = (|| {
            if rebuild && self.fts5_index(conn) {
                rebuild_index(conn)?;
            }
            conn.execute_batch("VACUUM").map_err(|e| db_err(&e))
        })();
        let restored = conn
            .busy_timeout(STORE_BUSY_TIMEOUT)
            .map_err(|e| db_err(&e));
        rewritten?;
        restored?;
        if truncate_now(conn) {
            scrubbed(conn)?;
        }
        Ok(())
    }

    /// Quarantine orphan blob files; report dangling rows (never delete).
    ///
    /// The program does not call this: every way of erasing a clip removes
    /// its files itself, and an open erases what an interrupted insert left.
    /// It stays as a check that sets aside, rather than erases, a file that
    /// nothing accounts for.
    #[must_use]
    pub fn gc_blobs(&self, now: i64) -> GcReport {
        let empty = || GcReport {
            orphaned_files: 0,
            dangling_blobs: 0,
            quarantine_dir: self.blobs.join(format!("orphan-{now}")),
        };
        self.gc_inner(now).unwrap_or_else(|_| empty())
    }

    /// GC work behind [`Store::gc_blobs`].
    fn gc_inner(&self, now: i64) -> Result<GcReport, CoreError> {
        let quarantine_dir = self.blobs.join(format!("orphan-{now}"));
        if self.read_only || !self.owns_blob_files() {
            return Ok(GcReport {
                orphaned_files: 0,
                dangling_blobs: 0,
                quarantine_dir,
            });
        }
        blobs_root_ok(&self.blobs)?;
        // A writer in any process has files on disk that no row names yet.
        let _gate = self.gate();
        let lock = self.blob_lock();
        if lock.as_ref().is_none_or(|file| file.try_lock().is_err()) {
            return Ok(GcReport {
                orphaned_files: 0,
                dangling_blobs: 0,
                quarantine_dir,
            });
        }
        let conn = self.lock();
        let referenced = referenced_keys(&conn)?;
        let mut stmt = conn
            .prepare("SELECT blob_key FROM clip_blobs")
            .map_err(|e| db_err(&e))?;
        let stored: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        drop(stmt);
        let dangling_blobs = stored
            .iter()
            .filter(|k| !referenced.contains(k.as_str()))
            .count();
        let dangling = u64::try_from(dangling_blobs).unwrap_or(u64::MAX);
        let quarantine_dir = create_quarantine(&self.blobs, now)?;
        let mut orphaned_files = 0_u64;
        let entries = fs::read_dir(&self.blobs).map_err(CoreError::Io)?;
        for e in entries {
            let e = e.map_err(CoreError::Io)?;
            let ft = e.file_type().map_err(CoreError::Io)?;
            if ft.is_symlink() {
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if referenced.contains(name.as_str()) {
                continue;
            }
            let src_meta = fs::symlink_metadata(e.path()).map_err(CoreError::Io)?;
            if src_meta.file_type().is_symlink() || !src_meta.is_file() {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if (src_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    continue;
                }
            }
            fs::rename(e.path(), quarantine_dir.join(&name)).map_err(CoreError::Io)?;
            orphaned_files += 1;
        }
        // The files are already moved; a failed sync cannot undo that.
        let _ = fsync_dir(&self.blobs);
        Ok(GcReport {
            orphaned_files,
            dangling_blobs: dangling,
            quarantine_dir,
        })
    }

    /// Write a ZIP backup: manifest, DB copy (backup API), referenced blobs.
    /// An encrypted history gives an encrypted copy under the same key, with
    /// its key file, so that the passphrase restores it anywhere. The
    /// settings are not encrypted.
    ///
    /// # Errors
    ///
    /// Returns a backend, config, or I/O error when the backup cannot be written.
    /// A missing `config.toml` is not an error; other config read/type/link/
    /// parse/bounded size failures are reported before opening `dest`.
    #[allow(clippy::too_many_lines)]
    pub fn backup_zip(&self, dest: &Path) -> Result<(), CoreError> {
        let encrypted = self.key.is_some();
        let profile = self.db_path.parent().unwrap_or_else(|| Path::new("."));
        check_backup_dest(profile, dest)?;
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                mkdir(parent)?;
            }
        }
        let config_data = config_bytes_for_backup(profile)?;
        let key_file = encrypted
            .then(|| fs::read(profile.join(store_files::KEY_FILE)))
            .transpose()
            .map_err(CoreError::Io)?;
        let tmp = create_private_dir("cm-backup")?;
        let mut guard = TmpGuard {
            path: tmp.clone(),
            lock: None,
        };
        guard.lock = lock_backup_dir(&tmp).map_err(CoreError::Io)?;
        let db_entry = if encrypted {
            store_files::ENCRYPTED_DB
        } else {
            DB_NAME
        };
        let tmp_db = tmp.join(db_entry);
        // An encrypted copy is compacted into a second file: a VACUUM in place
        // would hold all of it in memory.
        let snapshot = if encrypted {
            tmp.join("snapshot.sqlite3")
        } else {
            tmp_db.clone()
        };
        let tmp_blobs = tmp.join("blobs");
        let (clips, referenced, blob_entries) = {
            let conn = self.lock();
            {
                let mut out_db = db_open::open(&snapshot, OpenFlags::default(), self.key.as_ref())
                    .map_err(|e| db_err(&e))?;
                let backup =
                    rusqlite::backup::Backup::new(&conn, &mut out_db).map_err(|e| db_err(&e))?;
                if !matches!(
                    backup.step(-1).map_err(|e| db_err(&e))?,
                    rusqlite::backup::StepResult::Done
                ) {
                    return Err(CoreError::Backend {
                        backend: "sqlite".to_string(),
                        kind: BackendKind::Internal,
                        message: "backup snapshot did not complete".to_string(),
                    });
                }
            }
            let snap_conn = db_open::open(&snapshot, OpenFlags::default(), self.key.as_ref())
                .map_err(|e| db_err(&e))?;
            snap_conn
                .busy_timeout(Duration::from_secs(5))
                .map_err(|e| db_err(&e))?;
            validate_db_keys(&snap_conn)?;
            // The copy has the live file's free pages and old index segments.
            if self.fts5_index(&snap_conn) {
                rebuild_index(&snap_conn)?;
            }
            if encrypted {
                snap_conn
                    .execute(
                        "VACUUM INTO CAST(?1 AS TEXT)",
                        [tmp_db.as_os_str().as_encoded_bytes()],
                    )
                    .map_err(|e| db_err(&e))?;
            } else {
                snap_conn
                    .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
                    .map_err(|e| db_err(&e))?;
            }
            let clips: i64 = snap_conn
                .query_row("SELECT COUNT(*) FROM clips", [], |r| r.get(0))
                .map_err(|e| db_err(&e))?;
            // An encrypted history holds its payloads itself.
            let referenced = if encrypted {
                HashSet::new()
            } else {
                referenced_keys(&snap_conn)?
            };
            let mut blob_metadata = Vec::with_capacity(referenced.len());
            for key in &referenced {
                let (sha, bytes): (String, i64) = snap_conn
                    .query_row(
                        "SELECT sha256, bytes FROM clip_blobs WHERE blob_key=?1",
                        params![key],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(|e| db_err(&e))?;
                validate_blob_metadata(key, &sha, bytes)?;
                blob_metadata.push((key.clone(), sha));
            }
            mkdir(&tmp_blobs)?;
            let mut blob_entries = Vec::new();
            for (key, sha) in &blob_metadata {
                let bytes = safe_blob_read(&self.blobs, key, sha)?;
                fs::write(tmp_blobs.join(key), &bytes).map_err(CoreError::Io)?;
                blob_entries.push(format!(
                    "{{key={key:?},bytes={},sha256={sha:?}}}",
                    bytes.len()
                ));
            }
            drop(snap_conn);
            (clips, referenced, blob_entries)
        };
        let (db_sha, db_bytes) = file_digest(&tmp_db)?;
        // Releases without encryption read version 1 only.
        let version = if encrypted {
            "2\nencrypted = true"
        } else {
            "1"
        };
        let mut manifest = format!(
            "schema_version = {version}\ncreated_ms = {}\nclips = {clips}\ndb_sha256 = {db_sha:?}\n\
            db_bytes = {db_bytes}\nblobs = [{}]\n",
            now_ms(),
            blob_entries.join(",")
        );
        if let Some((_, cfg_len, cfg_sha)) = &config_data {
            let _ = write!(
                manifest,
                "config_bytes = {cfg_len}\nconfig_sha256 = {cfg_sha:?}\n"
            );
        }
        fs::write(tmp.join("manifest.toml"), manifest).map_err(CoreError::Io)?;
        // It holds every clip: private from the start, and an older backup
        // of that name stays until this one is whole.
        crate::transfer::atomic::write_file(dest, true, |file| {
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o600);
            zip.start_file("manifest.toml", opts)
                .map_err(|e| zip_err(&e))?;
            zip.write_all(
                fs::read(tmp.join("manifest.toml"))
                    .map_err(CoreError::Io)?
                    .as_slice(),
            )
            .map_err(CoreError::Io)?;
            // Ciphertext does not compress.
            let db_opts = if encrypted {
                opts.compression_method(zip::CompressionMethod::Stored)
            } else {
                opts
            };
            zip.start_file(db_entry, db_opts).map_err(|e| zip_err(&e))?;
            let mut db = fs::File::open(&tmp_db).map_err(CoreError::Io)?;
            std::io::copy(&mut db, &mut zip).map_err(CoreError::Io)?;
            if let Some(sealed) = &key_file {
                zip.start_file(store_files::KEY_FILE, opts)
                    .map_err(|e| zip_err(&e))?;
                zip.write_all(sealed).map_err(CoreError::Io)?;
            }
            if let Some((cfg_bytes, _, _)) = &config_data {
                zip.start_file("config.toml", opts)
                    .map_err(|e| zip_err(&e))?;
                zip.write_all(cfg_bytes).map_err(CoreError::Io)?;
            }
            for key in &referenced {
                let path = tmp_blobs.join(key);
                zip.start_file(format!("blobs/{key}"), opts)
                    .map_err(|e| zip_err(&e))?;
                zip.write_all(fs::read(&path).map_err(CoreError::Io)?.as_slice())
                    .map_err(CoreError::Io)?;
            }
            zip.finish().map_err(|e| zip_err(&e))?;
            Ok(())
        })
        .map_err(|error| match error {
            TransferError::Core(core) => core,
            other => CoreError::Io(std::io::Error::other(other.to_string())),
        })
    }

    /// Transactionally restore a ZIP backup over `profile`.
    ///
    /// This static method is for callers without an open Store handle.
    /// It cannot close arbitrary external processes' connections; the caller
    /// must ensure no other process holds the DB open.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] for traversal, absolute or
    /// drive-prefixed names, symlinks, or entries whose declared size is over
    /// the cap, [`CoreError::Io`] when entry data exceeds its declared size,
    /// [`CoreError::Config`] for bad manifests, or
    /// [`CoreError::Corrupt`] when the embedded DB fails validation.
    pub fn restore_zip(src: &Path, profile: &Path) -> Result<(), CoreError> {
        let prepared = PreparedRestore::prepare(src, profile)?;
        prepared
            .install_and_open()
            .map(drop)
            .map_err(|failure| failure.error)
    }

    /// Validate a destination-local restore while the live Store is still open.
    ///
    /// # Errors
    /// Returns archive-validation, unsafe-component or I/O errors before replacement.
    pub fn prepare_restore(src: &Path, profile: &Path) -> Result<PreparedRestore, CoreError> {
        PreparedRestore::prepare(src, profile)
    }

    /// [`Self::prepare_restore`] with the secrets that an encrypted backup or
    /// an encrypted profile takes. The result is encrypted if either is.
    ///
    /// # Errors
    /// [`CoreError::PassphraseRequired`] or [`CoreError::WrongPassphrase`] for
    /// an encrypted backup, [`CoreError::Locked`] or [`CoreError::WrongKey`]
    /// for an encrypted profile, all without a change to the profile; else the
    /// errors of [`Self::prepare_restore`].
    pub fn prepare_restore_with(
        src: &Path,
        profile: &Path,
        secrets: RestoreSecrets<'_>,
    ) -> Result<PreparedRestore, CoreError> {
        PreparedRestore::prepare_with(src, profile, secrets)
    }

    /// Run `integrity_check` plus `foreign_key_check` (repair path).
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Corrupt`] when either check fails.
    pub fn integrity_full(&self) -> Result<(), CoreError> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("PRAGMA integrity_check")
            .map_err(|e| db_err(&e))?;
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        drop(stmt);
        if rows.len() != 1 || rows.first().map(String::as_str) != Some("ok") {
            return Err(CoreError::Corrupt {
                message: "integrity_check failed".to_string(),
            });
        }
        let bad: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .map_err(|e| db_err(&e))?;
        if bad != 0 {
            return Err(CoreError::Corrupt {
                message: "foreign_key_check failed".to_string(),
            });
        }
        Ok(())
    }

    /// Local diagnostics for the Settings Databases tab: file sizes, schema
    /// version and clip counts. Cheap: no integrity check.
    ///
    /// # Errors
    ///
    /// Returns a backend error when a query fails.
    pub fn diagnostics(&self) -> Result<DbInfo, CoreError> {
        let file_len = |path: &Path| fs::metadata(path).map_or(0, |m| m.len());
        let wal = self.db_path.with_extension("sqlite3-wal");
        let conn = self.lock();
        let query = |sql: &str| -> Result<i64, CoreError> {
            conn.query_row(sql, [], |r| r.get(0))
                .map_err(|e| db_err(&e))
        };
        let schema = query("PRAGMA user_version")?;
        let page_size = page_size(&conn).map_err(|e| db_err(&e))?;
        let free_pages = query("PRAGMA freelist_count")?;
        let clips = query("SELECT COUNT(*) FROM clips WHERE removed=0")?;
        let removed = query("SELECT COUNT(*) FROM clips WHERE removed=1")?;
        drop(conn);
        let blob_bytes = fs::read_dir(&self.blobs).map_or(0, |entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.metadata().ok())
                .filter(fs::Metadata::is_file)
                .map(|m| m.len())
                .sum()
        });
        let count = |n: i64| u64::try_from(n).unwrap_or(0);
        Ok(DbInfo {
            db_bytes: file_len(&self.db_path),
            wal_bytes: file_len(&wal),
            blob_bytes,
            free_bytes: count(free_pages).saturating_mul(count(page_size)),
            schema: count(schema),
            clips: count(clips),
            removed: count(removed),
            read_only: self.read_only,
        })
    }

    /// Compact the database in place: checkpoint the WAL, `VACUUM` to drop
    /// free pages, then truncate the WAL. Returns the database file size
    /// before and after, WAL included.
    ///
    /// `VACUUM INTO` (seg-03) would write a copy that then has to replace the
    /// open file; the daemon is the single writer, so an in-place `VACUUM`
    /// gives the same result without a swap.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the database is busy (for example while the popup holds a
    /// read snapshot) or the vacuum fails.
    pub fn compact(&self) -> Result<(u64, u64), CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        let wal = self.db_path.with_extension("sqlite3-wal");
        let size = || {
            fs::metadata(&self.db_path).map_or(0, |m| m.len())
                + fs::metadata(&wal).map_or(0, |m| m.len())
        };
        let before = size();
        let conn = self.lock();
        let owed = scrub_owed(&conn).is_some();
        if owed && self.fts5_index(&conn) {
            rebuild_index(&conn)?;
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")
            .map_err(|e| db_err(&e))?;
        let busy: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .map_err(|e| db_err(&e))?;
        if owed && busy == 0 {
            scrubbed(&conn)?;
            truncate_now(&conn);
        }
        drop(conn);
        Ok((before, size()))
    }

    /// Count one OS-privacy skip; creates no clip row.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Unsupported`] on a recovery handle, or a backend
    /// error when the write fails.
    pub fn record_privacy_skip(&self) -> Result<(), CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        self.lock()
            .execute(
                "UPDATE meta SET v = CAST(CAST(v AS INTEGER) + 1 AS TEXT) WHERE k='privacy_skips'",
                [],
            )
            .map_err(|e| db_err(&e))?;
        Ok(())
    }
}

/// A backup written over one of the profile's own files would destroy it, so
/// only a `.zip` may be written below the profile folder.
fn check_backup_dest(profile: &Path, dest: &Path) -> Result<(), CoreError> {
    if dest
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
    {
        return Ok(());
    }
    let folder = dest
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if resolved(folder)?.starts_with(resolved(profile)?) {
        return Err(CoreError::Unsupported {
            message: "a backup in the profile folder must have a name ending in .zip".to_string(),
        });
    }
    Ok(())
}

/// `path` with its links followed as far as it exists.
fn resolved(path: &Path) -> Result<PathBuf, CoreError> {
    let mut real = PathBuf::new();
    for part in std::path::absolute(path)
        .map_err(CoreError::Io)?
        .components()
    {
        if part == std::path::Component::ParentDir {
            real.pop();
            continue;
        }
        real.push(part);
        if let Ok(found) = real.canonicalize() {
            real = found;
        }
    }
    Ok(real)
}

/// What a restore needs when the backup or the profile is encrypted.
#[derive(Clone, Copy, Default)]
pub struct RestoreSecrets<'a> {
    /// The passphrase of an encrypted backup.
    pub passphrase: Option<&'a SecretString>,
    /// The data key of an encrypted profile, which keeps it.
    pub current: Option<&'a DataKey>,
}

/// A validated archive bound to its canonical destination and private stage.
pub struct PreparedRestore {
    stage_root: PathBuf,
    incoming: PathBuf,
    old_dir: PathBuf,
    profile: PathBuf,
    cleanup: bool,
    has_config: bool,
    config_warning: Option<&'static str>,
    /// Set when the restored history will be encrypted.
    keyed: Option<Keyed>,
    /// Shared, so that restores do not block each other. Released after the
    /// stage is removed.
    lock: fs::File,
}

/// Failed installation, with a usable original Store after successful rollback.
/// When recovery fails, `store` is absent and `recovery_dir` is retained.
/// An initially absent database also has no original Store to return.
#[derive(Debug)]
pub struct RestoreFailure {
    pub error: CoreError,
    pub store: Option<Store>,
    pub recovery_dir: Option<PathBuf>,
}

impl Drop for PreparedRestore {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_dir_all(&self.stage_root);
        }
    }
}

impl PreparedRestore {
    fn prepare(src: &Path, profile: &Path) -> Result<Self, CoreError> {
        Self::prepare_with(src, profile, RestoreSecrets::default())
    }

    fn prepare_with(
        src: &Path,
        profile: &Path,
        secrets: RestoreSecrets<'_>,
    ) -> Result<Self, CoreError> {
        check_entry_count(src, restore_entry_cap())?;
        let backup_key = restore_encrypted::backup_key(src, secrets.passphrase)?;
        restore_encrypted::settle_journal(profile)?;
        let keyed = match store_files::inspect(profile)? {
            ProfileState::Refused(reason) => return Err(CoreError::Refused { reason }),
            ProfileState::Encrypted { .. } => {
                let current = secrets.current.ok_or(CoreError::Locked)?;
                restore_encrypted::check_current_key(profile, current)?;
                DataKey::from_vec(current.expose().to_vec()).map(Keyed::Into)
            }
            ProfileState::Fresh | ProfileState::Plain { .. } => {
                if backup_key.is_some() {
                    restore_encrypted::check_adoptable(profile)?;
                }
                backup_key
                    .as_ref()
                    .and_then(|key| DataKey::from_vec(key.expose().to_vec()))
                    .map(Keyed::Adopt)
            }
        };
        ensure_profile_container(profile)?;
        let profile = profile.canonicalize().map_err(CoreError::Io)?;
        check_restore_components(&profile, false)?;
        if is_ancestor_managed(src, &profile, false)? {
            return Err(CoreError::Unsupported {
                message: "restore source aliases managed component".to_string(),
            });
        }
        // Taken before the stage exists, so that no open takes it for abandoned.
        let lock = restore_lock(&profile)?;
        match lock.lock_shared() {
            // Where files cannot be locked, the cleanup cannot lock either.
            Err(error) if error.kind() != std::io::ErrorKind::Unsupported => {
                return Err(CoreError::Io(error));
            }
            _ => {}
        }
        let stage_root = create_stage_root(&profile)?;
        let mut prepared = Self {
            incoming: stage_root.join("incoming"),
            old_dir: stage_root.join("old"),
            stage_root,
            profile,
            cleanup: true,
            has_config: false,
            config_warning: None,
            keyed,
            lock,
        };
        extract_zip(src, &prepared.incoming)?;
        prepared.config_warning = match &backup_key {
            Some(key) => restore_encrypted::validate_encrypted(&prepared.incoming, key)?,
            None => validate_profile(&prepared.incoming)?,
        };
        if prepared.config_warning.is_some() {
            fs::remove_file(prepared.incoming.join("config.toml")).map_err(CoreError::Io)?;
        }
        prepared.has_config = prepared.incoming.join("config.toml").is_file();
        // Config is managed only when the validated archive supplies it. Legacy
        // archives must leave unrelated config links and bytes alone.
        match prepared.keyed {
            // The plain files of an encrypted profile are not its own.
            Some(Keyed::Into(_)) => {}
            _ => check_restore_components(&prepared.profile, prepared.has_config)?,
        }
        if prepared.has_config {
            crate::config_stage::ConfigStage::check_target(&prepared.profile.join("config.toml"))?;
        }
        if is_ancestor_managed(src, &prepared.profile, prepared.has_config)? {
            return Err(CoreError::Unsupported {
                message: "restore source aliases managed component".to_string(),
            });
        }
        if let Some(keyed) = &prepared.keyed {
            restore_encrypted::stage(&prepared.incoming, keyed, backup_key.as_ref())?;
        } else {
            let blobs = prepared.incoming.join("blobs");
            if !blobs.exists() {
                mkdir(&blobs)?;
            }
            check_restore_components(&prepared.incoming, prepared.has_config)?;
        }
        sync_extracted_directories(&prepared.incoming)?;
        Ok(prepared)
    }

    /// Fixed reason why the archive's settings were skipped, without file content.
    #[must_use]
    pub fn config_warning(&self) -> Option<&'static str> {
        self.config_warning
    }

    #[must_use]
    pub fn stage_root(&self) -> &Path {
        &self.stage_root
    }
    #[must_use]
    pub fn incoming(&self) -> &Path {
        &self.incoming
    }

    /// Install with every external Store handle closed. The returned connection
    /// is the validated serving connection; recovery is retained until it opens.
    ///
    /// # Errors
    /// Returns the primary error and the reopened original Store after rollback.
    /// Failed rollback or reopen returns no Store and retains the recovery path.
    #[allow(clippy::result_large_err)]
    #[allow(clippy::too_many_lines)]
    pub fn install_and_open(mut self) -> Result<Store, RestoreFailure> {
        match self.keyed.take() {
            Some(Keyed::Into(key)) => return self.install_into_encrypted(&key),
            Some(Keyed::Adopt(key)) => return self.install_adopting(&key),
            None => {}
        }
        let had_database = self.profile.join(DB_NAME).is_file();
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut installed: Vec<PathBuf> = Vec::new();
        let install = (|| {
            check_restore_components(&self.profile, self.has_config)?;
            if self.has_config {
                crate::config_stage::ConfigStage::check_target(&self.profile.join("config.toml"))?;
            }
            for (index, name) in [
                DB_NAME,
                "clipstore.sqlite3-wal",
                "clipstore.sqlite3-shm",
                "blobs",
            ]
            .into_iter()
            .chain(self.has_config.then_some("config.toml"))
            .enumerate()
            {
                let original = self.profile.join(name);
                match fs::symlink_metadata(&original) {
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(CoreError::Io(error)),
                }
                restore_point!(RestoreFault::OldMove(index))?;
                let backup = self.old_dir.join(name);
                fs::rename(&original, &backup).map_err(CoreError::Io)?;
                moved.push((backup, original));
                let _ = index;
            }
            for (index, name) in ["blobs", DB_NAME].iter().enumerate() {
                restore_point!(RestoreFault::NewMove(index))?;
                let target = self.profile.join(name);
                fs::rename(self.incoming.join(name), &target).map_err(CoreError::Io)?;
                installed.push(target);
                let _ = index;
            }
            if self.has_config {
                let name = "config.toml";
                restore_point!(RestoreFault::NewMove(2))?;
                let target = self.profile.join(name);
                fs::rename(self.incoming.join(name), &target).map_err(CoreError::Io)?;
                installed.push(target);
            }
            // Opening SQLite can create sidecars even when opening later fails.
            installed.push(self.profile.join("clipstore.sqlite3-wal"));
            installed.push(self.profile.join("clipstore.sqlite3-shm"));
            restore_point!(RestoreFault::NewOpen)?;
            Store::open(&self.profile)
        })();
        match install {
            Ok(store) => {
                self.retire_stage();
                Ok(store)
            }
            Err(primary) => {
                if !had_database && moved.is_empty() && installed.is_empty() {
                    return Err(RestoreFailure {
                        error: primary,
                        store: None,
                        recovery_dir: None,
                    });
                }
                let rollback = Self::rollback_moves(&mut moved, &mut installed).and_then(|()| {
                    if !had_database {
                        return Ok(None);
                    }
                    restore_point!(RestoreFault::OldOpen)?;
                    Store::open(&self.profile).map(Some)
                });
                match rollback {
                    Ok(store) => Err(RestoreFailure {
                        error: primary,
                        store,
                        recovery_dir: None,
                    }),
                    Err(recovery) => Err(self.unrecovered(&primary, &recovery)),
                }
            }
        }
    }

    /// After the restored store opened. Errors leave an owned recovery
    /// directory; nothing is rolled back once a connection is serving.
    fn retire_stage(&mut self) {
        // The restored store is already serving: best effort.
        let synced = restore_point!(RestoreFault::ProfileSync)
            .and_then(|()| fsync_dir(&self.profile).map_err(CoreError::Io));
        if synced.is_ok() {
            // Without it, a stage left by a crash is kept.
            let _ = fs::File::create(self.stage_root.join(RESTORE_DONE_NAME));
        } else {
            // The new data may not survive a crash: keep the old.
            self.cleanup = false;
        }
        #[cfg(test)]
        if check_restore_fault(RestoreFault::CrashAfterOpen).is_err() {
            self.cleanup = false;
        }
    }

    /// The rollback failed too: the stage is all that says what was there.
    fn unrecovered(&mut self, primary: &CoreError, recovery: &CoreError) -> RestoreFailure {
        self.cleanup = false;
        RestoreFailure {
            error: CoreError::Backend { backend: "restore".to_string(), kind: BackendKind::Unavailable,
                message: format!("restore failed: {primary}; recovery failed: {recovery}; recovery at {} (original components may also be in {})", self.stage_root.display(), self.profile.display()) },
            store: None,
            recovery_dir: Some(self.stage_root.clone()),
        }
    }

    fn rollback_moves(
        moved: &mut Vec<(PathBuf, PathBuf)>,
        installed: &mut Vec<PathBuf>,
    ) -> Result<(), CoreError> {
        while let Some(path) = installed.last() {
            restore_point!(RestoreFault::RollbackRemove)?;
            match fs::symlink_metadata(path) {
                Ok(metadata) => {
                    if metadata.is_dir() {
                        fs::remove_dir_all(path)
                    } else {
                        fs::remove_file(path)
                    }
                    .map_err(CoreError::Io)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(CoreError::Io(error)),
            }
            installed.pop();
        }
        while let Some((backup, original)) = moved.last() {
            restore_point!(RestoreFault::RollbackRename)?;
            fs::rename(backup, original).map_err(CoreError::Io)?;
            moved.pop();
        }
        Ok(())
    }
}

/// `native_id` for passthrough formats, `None` for canonical ones.
fn native_id_of(mime: &str) -> Option<String> {
    if mime.starts_with("x-os/") || mime.starts_with("x-os:") {
        Some(mime.to_string())
    } else {
        None
    }
}

/// Bounded selected-ID slots with positions to preserve the caller's order.
fn metadata_batch_values() -> String {
    (0..METADATA_BATCH_SIZE)
        .map(|index| format!("(?{}, {index})", index + 1))
        .collect::<Vec<_>>()
        .join(",")
}

/// Fill selected payload MIME strings in insertion order, in bounded batches.
fn fill_formats(conn: &Connection, clips: &mut [Clip]) -> Result<(), CoreError> {
    if clips.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "WITH selected(selected_id, position) AS (VALUES {}) \
        SELECT p.mime, selected.position FROM selected CROSS JOIN clip_payloads p \
        ON p.clip_id=selected.selected_id ORDER BY selected.position, p.rowid",
        metadata_batch_values()
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| db_err(&e))?;
    for batch in clips.chunks_mut(METADATA_BATCH_SIZE) {
        let mut ids: Vec<Option<String>> =
            batch.iter().map(|clip| Some(clip.id.to_string())).collect();
        ids.resize_with(METADATA_BATCH_SIZE, || None);
        for clip in &mut *batch {
            clip.formats.clear();
        }
        let rows = stmt
            .query_map(rusqlite::params_from_iter(ids), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u8>(1)?))
            })
            .map_err(|e| db_err(&e))?;
        for row in rows {
            let (mime, position) = row.map_err(|e| db_err(&e))?;
            batch[usize::from(position)].formats.push(mime);
        }
    }
    Ok(())
}

/// Escape one LIKE token (`%`, `_`, `\`).
fn escape_like(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    for c in token.chars() {
        if c == '%' || c == '_' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// IDs of every removed clip.
fn removed_ids(conn: &Connection) -> Result<Vec<String>, CoreError> {
    let mut stmt = conn
        .prepare("SELECT id FROM clips WHERE removed=1")
        .map_err(|e| db_err(&e))?;
    let mapped = stmt.query_map([], |r| r.get(0)).map_err(|e| db_err(&e))?;
    mapped.collect::<Result<_, _>>().map_err(|e| db_err(&e))
}

/// What a committed edit leaves to do.
struct CommittedEdit {
    merged_into: Option<Uuid>,
    /// Set when content was erased: the blob keys the clip held.
    erased: Option<Vec<String>>,
}

/// A title as stored: one trimmed line.
pub(crate) fn clean_title(title: &str) -> Result<String, EditError> {
    let breaks = [
        '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    let title = title.replace("\r\n", " ").replace(breaks, " ");
    let title = title.trim();
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(EditError::Refused("title too long"));
    }
    Ok(title.to_string())
}

/// A text as stored: without the NUL terminators captures drop too.
fn clean_text(text: &str) -> Result<&str, EditError> {
    let text = text.trim_end_matches('\0');
    if text.is_empty() {
        return Err(EditError::Refused("empty text"));
    }
    if text.len() > MAX_EDIT_TEXT_BYTES {
        return Err(EditError::Refused("text too long"));
    }
    Ok(text)
}

/// Whether there is a `clip_extras` table: a recovery handle on a store from
/// an older version has none.
fn has_extras(conn: &Connection) -> rusqlite::Result<bool> {
    has_table(conn, "clip_extras")
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
}

fn title_of(conn: &Connection, id: &str) -> Result<String, CoreError> {
    if !has_extras(conn).map_err(|e| db_err(&e))? {
        return Ok(String::new());
    }
    conn.query_row(
        "SELECT title FROM clip_extras WHERE clip_id=?1",
        params![id],
        |r| r.get(0),
    )
    .optional()
    .map_err(|e| db_err(&e))
    .map(Option::unwrap_or_default)
}

/// Set a clip's title; an empty one removes the row.
fn put_title(conn: &Connection, id: &str, title: &str) -> Result<(), CoreError> {
    let sql = if title.is_empty() {
        "DELETE FROM clip_extras WHERE clip_id=?1 AND ?2=''"
    } else {
        "INSERT INTO clip_extras(clip_id, title) VALUES(?1,?2) \
         ON CONFLICT(clip_id) DO UPDATE SET title=excluded.title"
    };
    conn.execute(sql, params![id, title])
        .map_err(|e| db_err(&e))?;
    Ok(())
}

/// Text can be edited only where it is the content: not on a picture without
/// text, nor on a file list, whose text merely names the files.
fn check_text_editable(conn: &Connection, id: &str) -> Result<(), EditError> {
    let mut stmt = conn
        .prepare("SELECT mime FROM clip_payloads WHERE clip_id=?1")
        .map_err(|e| db_err(&e))?;
    let mimes: Vec<String> = stmt
        .query_map(params![id], |r| r.get(0))
        .map_err(|e| db_err(&e))?
        .collect::<Result<_, _>>()
        .map_err(|e| db_err(&e))?;
    let has = |wanted: &str| {
        mimes.iter().any(|mime| {
            let base = mime.split(';').next().unwrap_or_default().trim();
            base.eq_ignore_ascii_case(wanted)
        })
    };
    if !has("text/plain") || has("text/uri-list") {
        return Err(EditError::Refused("the text of this clip cannot be edited"));
    }
    Ok(())
}

/// The newest other live clip, of any age, with one of these content hashes.
fn equal_clip(conn: &Connection, hashes: &[String], id: &str) -> Result<Option<Uuid>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, last_used_ms FROM clips WHERE content_hash=?1 AND removed=0 AND id<>?2 \
             ORDER BY last_used_ms DESC, id DESC LIMIT 1",
        )
        .map_err(|e| db_err(&e))?;
    let mut newest: Option<(i64, String)> = None;
    for hash in hashes {
        let found = stmt
            .query_row(params![hash, id], |r| Ok((r.get(1)?, r.get(0)?)))
            .optional()
            .map_err(|e| db_err(&e))?;
        newest = newest.max(found);
    }
    newest
        .map(|(_, id)| {
            id.parse::<Uuid>().map_err(|e| CoreError::Corrupt {
                message: format!("bad clip id: {e}"),
            })
        })
        .transpose()
}

/// Blob keys a clip's payloads refer to.
fn blob_keys_of(conn: &Connection, id: &str) -> Result<Vec<String>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT blob_key FROM clip_payloads \
             WHERE clip_id=?1 AND blob_key IS NOT NULL",
        )
        .map_err(|e| db_err(&e))?;
    let mapped = stmt
        .query_map(params![id], |r| r.get(0))
        .map_err(|e| db_err(&e))?;
    mapped.collect::<Result<_, _>>().map_err(|e| db_err(&e))
}

/// Fill `temp.erase_ids` with `ids`, so that one statement can match them all.
fn load_erase_ids(conn: &Connection, ids: &[String]) -> Result<(), CoreError> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS erase_ids(id TEXT PRIMARY KEY); \
         DELETE FROM temp.erase_ids;",
    )
    .map_err(|e| db_err(&e))?;
    for id in ids {
        conn.execute(
            "INSERT OR IGNORE INTO temp.erase_ids(id) VALUES(?1)",
            params![id],
        )
        .map_err(|e| db_err(&e))?;
    }
    Ok(())
}

/// Delete clip and FTS rows; the caller sweeps after all SQL deletions.
fn delete_clips(conn: &Connection, ids: &[String]) -> Result<(), CoreError> {
    if !ids.is_empty() {
        // Rowids and per-clip versions can both be reused after a purge. Keep
        // in-flight URI backfills from accepting an earlier incarnation.
        let changed = conn.execute("INSERT INTO meta(k,v) VALUES('uri_purge_generation','1') ON CONFLICT(k) DO UPDATE SET v=CAST(v AS INTEGER)+1 WHERE CAST(v AS INTEGER)<9223372036854775807", []).map_err(|e| db_err(&e))?;
        if changed != 1 {
            return Err(CoreError::Corrupt {
                message: "URI purge generation exhausted".to_string(),
            });
        }
        // `clip_id` is not indexed in the search table: one statement per id
        // would scan the whole index each time.
        load_erase_ids(conn, ids)?;
        conn.execute(
            "DELETE FROM clips_fts WHERE clip_id IN (SELECT id FROM temp.erase_ids)",
            [],
        )
        .map_err(|e| db_err(&e))?;
    }
    for id in ids {
        conn.execute("DELETE FROM clips WHERE id=?1", params![id])
            .map_err(|e| db_err(&e))?;
        // The cascading payload delete increments the version, so remove it
        // only after the clip and its payloads have been deleted.
        conn.execute(
            "DELETE FROM uri_payload_versions WHERE clip_id=?1",
            params![id],
        )
        .map_err(|e| db_err(&e))?;
    }
    Ok(())
}

/// Keys of blob rows no payload refers to.
fn unreferenced_keys(conn: &Connection) -> Result<Vec<String>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT blob_key FROM clip_blobs WHERE blob_key NOT IN \
            (SELECT blob_key FROM clip_payloads WHERE blob_key IS NOT NULL)",
        )
        .map_err(|e| db_err(&e))?;
    let mapped = stmt.query_map([], |r| r.get(0)).map_err(|e| db_err(&e))?;
    mapped.collect::<Result<_, _>>().map_err(|e| db_err(&e))
}

/// Refuse a deletion whole when a blob it leaves to sweep is hostile; runs
/// before the commit.
fn check_sweep(conn: &Connection, blobs: &Path) -> Result<(), CoreError> {
    let keys = unreferenced_keys(conn)?;
    for k in &keys {
        parse_blob_key(k).ok_or_else(|| CoreError::Corrupt {
            message: "invalid blob key".to_string(),
        })?;
    }
    blobs_root_ok(blobs)?;
    for k in &keys {
        safe_blob_path(blobs, k)?;
    }
    Ok(())
}

/// Remove one unreferenced blob: its file first, then its row. Without
/// `blobs` only the row goes.
fn sweep_key(conn: &mut Connection, blobs: Option<&Path>, key: &str) -> Result<(), CoreError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| db_err(&e))?;
    let unreferenced: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM clip_blobs WHERE blob_key=?1) \
             AND NOT EXISTS(SELECT 1 FROM clip_payloads WHERE blob_key=?1)",
            params![key],
            |r| r.get(0),
        )
        .map_err(|e| db_err(&e))?;
    if !unreferenced {
        return Ok(());
    }
    parse_blob_key(key).ok_or_else(|| CoreError::Corrupt {
        message: "invalid blob key".to_string(),
    })?;
    if let Some(blobs) = blobs {
        blobs_root_ok(blobs)?;
        remove_blob_file(&safe_blob_path(blobs, key)?)?;
    }
    tx.execute("DELETE FROM clip_blobs WHERE blob_key=?1", params![key])
        .map_err(|e| db_err(&e))?;
    tx.commit().map_err(|e| db_err(&e))
}

/// Exactly the name `write_blob_file_inner` gives a temp file.
fn is_blob_temp_name(name: &str) -> bool {
    let canonical = |s: &str| s.parse::<u64>().is_ok_and(|n| n.to_string() == s);
    let Some(rest) = name.strip_prefix(".tmp-") else {
        return false;
    };
    let mut parts = rest.rsplitn(3, '-');
    let (Some(counter), Some(pid), Some(key)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    canonical(counter) && canonical(pid) && parse_blob_key(key).is_some()
}

/// Unlink a regular file; anything else at the path is left alone.
fn remove_blob_file(path: &Path) -> Result<(), CoreError> {
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(CoreError::Io(e)),
    };
    if m.file_type().is_symlink() || !m.is_file() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Ok(());
        }
    }
    fs::remove_file(path).map_err(CoreError::Io)
}

/// IDs of removed clips whose content was never erased.
fn untombstoned_ids(conn: &Connection) -> Result<Vec<String>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT id FROM clips c WHERE removed=1 \
             AND NOT EXISTS(SELECT 1 FROM tombstones t WHERE t.clip_id=c.id)",
        )
        .map_err(|e| db_err(&e))?;
    let mapped = stmt.query_map([], |r| r.get(0)).map_err(|e| db_err(&e))?;
    mapped.collect::<Result<_, _>>().map_err(|e| db_err(&e))
}

/// IDs of clips deleted at or before `cutoff`.
fn expired_ids(conn: &Connection, cutoff: i64) -> Result<Vec<String>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT c.id FROM tombstones t JOIN clips c ON c.id=t.clip_id \
             WHERE c.removed=1 AND t.deleted_ms<=?1",
        )
        .map_err(|e| db_err(&e))?;
    let mapped = stmt
        .query_map(params![cutoff], |r| r.get(0))
        .map_err(|e| db_err(&e))?;
    mapped.collect::<Result<_, _>>().map_err(|e| db_err(&e))
}

fn meta_value(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT v FROM meta WHERE k=?1", params![key], |r| r.get(0))
        .ok()
}

fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), CoreError> {
    conn.execute(
        "INSERT INTO meta(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![key, value],
    )
    .map_err(|e| db_err(&e))?;
    Ok(())
}

/// The meta key of [`Store::auto_switch`].
const AUTO_SWITCH_KEY: &str = "autoswitch";

fn auto_switch_entries(conn: &Connection) -> Vec<(String, String)> {
    meta_value(conn, AUTO_SWITCH_KEY)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_auto_switch(conn: &Connection, entries: &[(String, String)]) -> Result<(), CoreError> {
    // A list of string pairs always serialises.
    let text = serde_json::to_string(entries).unwrap_or_default();
    set_meta(conn, AUTO_SWITCH_KEY, &text)
}

/// `now` or `later` while the database still has to be rewritten.
fn scrub_owed(conn: &Connection) -> Option<String> {
    meta_value(conn, "scrub_owed")
}

fn owe_scrub(conn: &Connection, now: bool) -> Result<(), CoreError> {
    conn.execute(
        "INSERT INTO meta(k,v) VALUES('scrub_owed',?1) ON CONFLICT(k) DO UPDATE \
         SET v=excluded.v WHERE v<>'now'",
        params![if now { "now" } else { "later" }],
    )
    .map_err(|e| db_err(&e))?;
    Ok(())
}

fn scrubbed(conn: &Connection) -> Result<(), CoreError> {
    set_meta(conn, "scrubbed_ms", &now_ms().to_string())?;
    conn.execute("DELETE FROM meta WHERE k='scrub_owed'", [])
        .map_err(|e| db_err(&e))?;
    Ok(())
}

/// Truncate the WAL without waiting; `false` when a reader or writer is in the way.
fn truncate_now(conn: &Connection) -> bool {
    let previous: i64 = conn
        .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
        .unwrap_or(0);
    let done = conn.busy_timeout(Duration::ZERO).is_ok()
        && conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                r.get::<_, i64>(0)
            })
            .is_ok_and(|busy| busy == 0);
    let _ = conn.busy_timeout(Duration::from_millis(u64::try_from(previous).unwrap_or(0)));
    done
}

/// With a key, `SQLCipher` answers this pragma in text.
fn page_size(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA page_size", [], |r| match r.get::<_, i64>(0) {
        Ok(size) => Ok(size),
        Err(error) => r.get::<_, String>(0)?.parse().map_err(|_| error),
    })
}

fn is_small(conn: &Connection) -> bool {
    let pages = conn.query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0));
    match (pages, page_size(conn)) {
        (Ok(pages), Ok(size)) => pages.saturating_mul(size) <= SMALL_DB_BYTES,
        _ => false,
    }
}

fn set_secure_delete(conn: &Connection, on: bool) -> Result<(), CoreError> {
    conn.execute(
        "INSERT INTO clips_fts(clips_fts, rank) VALUES('secure-delete', ?1)",
        params![i64::from(on)],
    )
    .map_err(|e| db_err(&e))?;
    Ok(())
}

/// The setting is stored in the database, so it is written only once.
fn ensure_secure_delete(conn: &Connection) -> Result<(), CoreError> {
    let on: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM clips_fts_config WHERE k='secure-delete' AND v=1)",
            [],
            |r| r.get(0),
        )
        .map_err(|e| db_err(&e))?;
    if on {
        Ok(())
    } else {
        set_secure_delete(conn, true)
    }
}

fn rebuild_index(conn: &Connection) -> Result<(), CoreError> {
    conn.execute("INSERT INTO clips_fts(clips_fts) VALUES('rebuild')", [])
        .map_err(|e| db_err(&e))?;
    Ok(())
}

/// Keys referenced by all external payload rows, including removed clips.
fn referenced_keys(conn: &Connection) -> Result<HashSet<String>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT blob_key FROM clip_payloads WHERE external=1 AND blob_key IS NOT NULL",
        )
        .map_err(|e| db_err(&e))?;
    let mapped = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| db_err(&e))?;
    mapped.collect::<Result<_, _>>().map_err(|e| db_err(&e))
}

/// A clip in `clips` that holds pictures and nothing else: counted against
/// `max_images`.
const PICTURE_ONLY: &str = "EXISTS(SELECT 1 FROM clip_payloads p WHERE p.clip_id=clips.id AND p.mime LIKE 'image/%') AND NOT EXISTS(SELECT 1 FROM clip_payloads p WHERE p.clip_id=clips.id AND p.mime NOT LIKE 'image/%')";

/// Every retention cap, applied inside `tx`; how many clips it deleted.
fn enforce_limits(tx: &rusqlite::Transaction<'_>, limits: &Limits) -> Result<u64, CoreError> {
    let mut purged = 0_u64;
    if limits.max_images == 0 {
        purged += enforce_count(tx, limits.max_items, None)?;
    } else {
        purged += enforce_count(tx, limits.max_items, Some(false))?;
        purged += enforce_count(tx, limits.max_images, Some(true))?;
    }
    purged += enforce_age(tx, limits.max_age_days, now_ms())?;
    purged += enforce_bytes(tx, limits.max_store_bytes)?;
    Ok(purged)
}

/// Delete oldest unpinned clips while the live count exceeds `max`.
fn enforce_count(
    tx: &rusqlite::Transaction<'_>,
    max: u64,
    pictures: Option<bool>,
) -> Result<u64, CoreError> {
    // Payload existence queries use the existing (clip_id, mime) primary key.
    // Empty stubs and mixed copies stay in the ordinary history count.
    let class = match pictures {
        None => String::new(),
        Some(true) => format!(" AND ({PICTURE_ONLY})"),
        Some(false) => format!(" AND NOT ({PICTURE_ONLY})"),
    };
    let live: i64 = tx
        .query_row(
            &format!("SELECT COUNT(*) FROM clips WHERE removed=0 AND pinned=0{class}"),
            [],
            |r| r.get(0),
        )
        .map_err(|e| db_err(&e))?;
    let live_u = u64::try_from(live.max(0)).unwrap_or(u64::MAX);
    if live_u <= max {
        return Ok(0);
    }
    let mut stmt = tx
        .prepare(&format!("SELECT id FROM clips WHERE removed=0 AND pinned=0{class} ORDER BY last_used_ms ASC, created_ms ASC, id ASC LIMIT ?1"))
        .map_err(|e| db_err(&e))?;
    let ids: Vec<String> = stmt
        .query_map(params![i64_from_u64(live_u - max)?], |r| r.get(0))
        .map_err(|e| db_err(&e))?
        .collect::<Result<_, _>>()
        .map_err(|e| db_err(&e))?;
    drop(stmt);
    let n = ids.len() as u64;
    delete_clips(tx, &ids)?;
    Ok(n)
}

/// Delete oldest unpinned clips older than `max_age_days` (0 = off).
fn enforce_age(
    tx: &rusqlite::Transaction<'_>,
    max_age_days: u64,
    now: i64,
) -> Result<u64, CoreError> {
    if max_age_days == 0 {
        return Ok(0);
    }
    let cutoff = now.saturating_sub(i64_from_u64(max_age_days)?.saturating_mul(86_400_000));
    let mut stmt = tx
        .prepare("SELECT id FROM clips WHERE removed=0 AND pinned=0 AND last_used_ms < ?1 ORDER BY last_used_ms ASC, id ASC")
        .map_err(|e| db_err(&e))?;
    let ids: Vec<String> = stmt
        .query_map(params![cutoff], |r| r.get(0))
        .map_err(|e| db_err(&e))?
        .collect::<Result<_, _>>()
        .map_err(|e| db_err(&e))?;
    drop(stmt);
    let n = ids.len() as u64;
    delete_clips(tx, &ids)?;
    Ok(n)
}

/// Delete oldest unpinned clips while logical bytes exceed `max`.
fn enforce_bytes(tx: &rusqlite::Transaction<'_>, max: u64) -> Result<u64, CoreError> {
    let total_i: i64 = tx
        .query_row(
            "SELECT COALESCE(SUM(bytes_total),0) FROM clips WHERE removed=0",
            [],
            |r| r.get(0),
        )
        .map_err(|e| db_err(&e))?;
    let mut total = u128::try_from(total_i.max(0)).unwrap_or(u128::MAX);
    let cap = u128::from(max);
    let mut purged = 0_u64;
    while total > cap {
        let id: Option<String> = tx
            .query_row(
                "SELECT id FROM clips WHERE removed=0 AND pinned=0 ORDER BY last_used_ms ASC, created_ms ASC, id ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| db_err(&e))?;
        let Some(id) = id else { break };
        let bytes_i: i64 = tx
            .query_row(
                "SELECT bytes_total FROM clips WHERE id=?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(|e| db_err(&e))?;
        delete_clips(tx, std::slice::from_ref(&id))?;
        total = total.saturating_sub(u128::try_from(bytes_i.max(0)).unwrap_or(u128::MAX));
        purged += 1;
    }
    Ok(purged)
}

/// Reject symlinks via file type bits 0o12 in the Unix mode `zip` reports.
fn is_symlink_entry<R: std::io::Read + std::io::Seek>(e: &zip::read::ZipFile<'_, R>) -> bool {
    e.unix_mode().is_some_and(|m| m >> 12 == 0o12)
}

/// FTS5 search; `None` on any failure so callers fall back to LIKE.
/// Legacy search may scan all indexed URI rows. Each bounded name document is
/// evaluated in its own fresh in-memory FTS5 database, so SQLite supplies the
/// exact tokenizer without accumulating a persistent URI index or merge work.
/// Original FTS contributes only clip IDs; original text is fetched only for
/// clips that match the final query, as required by the existing return type.
fn fts_search_with_uri(conn: &Connection, tokens: &[String]) -> Option<Vec<Clip>> {
    let queries: Vec<String> = tokens.iter().map(|token| format!("\"{token}\"")).collect();
    let mut hits: Vec<HashSet<Uuid>> = Vec::with_capacity(queries.len());
    for query in &queries {
        let mut stmt = conn.prepare("SELECT CASE WHEN length(CAST(clip_id AS BLOB)) <= 36 THEN clip_id END FROM clips_fts WHERE clips_fts MATCH ?1").ok()?;
        let rows = stmt
            .query_map([query], |r| r.get::<_, Option<String>>(0))
            .ok()?;
        let mut ids = HashSet::new();
        for row in rows {
            if let Some(id) = row.ok()? {
                if let Ok(uuid) = Uuid::parse_str(&id) {
                    ids.insert(uuid);
                }
            }
        }
        hits.push(ids);
    }
    let mut stmt = conn.prepare("SELECT s.rowid, s.clip_id FROM uri_search s JOIN clips c ON c.id=s.clip_id LEFT JOIN uri_payload_versions v ON v.clip_id=s.clip_id WHERE c.removed=0 AND s.parser_version=3 AND s.version=COALESCE(v.version,0) AND length(CAST(s.clip_id AS BLOB))<=36 AND typeof(s.names)='text'").ok()?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .ok()?;
    for row in rows {
        let (rowid, id) = row.ok()?;
        let Ok(id) = Uuid::parse_str(&id) else {
            continue;
        };
        let blob = conn
            .blob_open(rusqlite::MAIN_DB, "uri_search", "names", rowid, true)
            .ok()?;
        if blob.len() > crate::uri_search::URI_SEARCH_LIMIT {
            return None;
        }
        drop(blob);
        let names: String = conn
            .query_row(
                "SELECT names FROM uri_search WHERE rowid=?1",
                [rowid],
                |r| r.get(0),
            )
            .ok()?;
        if names.len() > crate::uri_search::URI_SEARCH_LIMIT {
            return None;
        }
        let temp = Connection::open_in_memory().ok()?;
        temp.execute_batch("CREATE VIRTUAL TABLE names_fts USING fts5(text)")
            .ok()?;
        temp.execute("INSERT INTO names_fts(text) VALUES(?1)", [&names])
            .ok()?;
        for (index, query) in queries.iter().enumerate() {
            let matched: bool = temp
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM names_fts WHERE names_fts MATCH ?1)",
                    [query],
                    |r| r.get(0),
                )
                .ok()?;
            if matched {
                hits[index].insert(id);
            }
        }
    }
    let mut intersection = hits.into_iter();
    let mut matched = intersection.next()?;
    for ids in intersection {
        matched.retain(|id| ids.contains(id));
    }
    if matched.is_empty() {
        return Some(Vec::new());
    }
    let sql = format!(
        "WITH selected(selected_id, position) AS (VALUES {}) \
        SELECT {CLIP_COLS} FROM selected CROSS JOIN clips ON clips.id=selected.selected_id \
        WHERE removed=0 ORDER BY selected.position",
        metadata_batch_values()
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let mut clips = Vec::new();
    let matched: Vec<Uuid> = matched.into_iter().collect();
    for batch in matched.chunks(METADATA_BATCH_SIZE) {
        let mut ids: Vec<Option<String>> = batch.iter().map(|id| Some(id.to_string())).collect();
        ids.resize_with(METADATA_BATCH_SIZE, || None);
        let rows = stmt
            .query_map(rusqlite::params_from_iter(ids), clip_of)
            .ok()?;
        clips.extend(rows.collect::<Result<Vec<_>, _>>().ok()?);
    }
    clips.sort_by_key(|a| std::cmp::Reverse((a.last_used_ms, a.id)));
    Some(clips)
}

fn fts_search(conn: &Connection, match_q: &str) -> Option<Vec<Clip>> {
    let sql = format!(
        "SELECT {CLIP_COLS} FROM clips JOIN clips_fts ON clips_fts.clip_id=clips.id \
        WHERE clips.removed=0 AND clips_fts MATCH ?1 ORDER BY clips.last_used_ms DESC, clips.id DESC"
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let mapped = stmt.query_map(params![match_q], clip_of).ok()?;
    mapped.collect::<Result<Vec<_>, _>>().ok()
}

/// Rejection error for unsafe or oversize restore entries.
fn unsupported(msg: &str) -> CoreError {
    CoreError::Unsupported {
        message: msg.to_string(),
    }
}

/// The checks every ZIP entry passes before it is read, whoever reads the
/// archive: a relative name that stays inside, not a symlink, and, for a
/// file, sizes within the caps. `total` sums the declared sizes so far.
pub(crate) fn check_zip_entry<R: std::io::Read + std::io::Seek>(
    e: &zip::read::ZipFile<'_, R>,
    total: &mut u64,
) -> Result<(), CoreError> {
    let name = e.name().map_err(|e| zip_err(&e))?;
    let bytes = name.as_bytes();
    if name.starts_with(['/', '\\'])
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Err(unsupported("zip absolute or drive-prefixed entry rejected"));
    }
    e.enclosed_name()
        .ok_or_else(|| unsupported("zip entry escapes target directory"))?;
    if is_symlink_entry(e) {
        return Err(unsupported("zip symlink entry rejected"));
    }
    if !e.is_dir() {
        if e.size() > RESTORE_MAX_ENTRY {
            return Err(unsupported("zip entry exceeds size cap"));
        }
        *total = total.saturating_add(e.size());
        if *total > RESTORE_MAX_TOTAL {
            return Err(unsupported("zip archive exceeds size cap"));
        }
    }
    Ok(())
}

/// Refuse an archive that lists more than `cap` entries.
fn check_entry_count(src: &Path, cap: usize) -> Result<(), CoreError> {
    let file = fs::File::open(src).map_err(CoreError::Io)?;
    let zip = zip::ZipArchive::new(file).map_err(|e| zip_err(&e))?;
    if zip.len() > cap {
        return Err(unsupported("zip archive has too many entries"));
    }
    Ok(())
}

/// Validate every ZIP name, then extract into `tmp` (profile untouched).
fn extract_zip(src: &Path, tmp: &Path) -> Result<(), CoreError> {
    let file = fs::File::open(src).map_err(CoreError::Io)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| zip_err(&e))?;
    let mut indices = Vec::with_capacity(zip.len());
    let mut total = 0_u64;
    for i in 0..zip.len() {
        let e = zip.by_index(i).map_err(|e| zip_err(&e))?;
        check_zip_entry(&e, &mut total)?;
        if e.is_dir() && e.enclosed_name().as_deref() == Some(Path::new("config.toml")) {
            return Err(unsupported("config archive entry is a directory"));
        }
        if !e.is_dir() {
            indices.push(i);
        }
    }
    for (sync_index, i) in indices.into_iter().enumerate() {
        let mut e = zip.by_index(i).map_err(|e| zip_err(&e))?;
        let out = tmp.join(
            e.enclosed_name()
                .ok_or_else(|| unsupported("zip entry escapes target directory"))?,
        );
        if let Some(parent) = out.parent() {
            mkdir(parent)?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out_f = options.open(&out).map_err(CoreError::Io)?;
        let mut take = (&mut e).take(RESTORE_MAX_ENTRY + 1);
        let n = std::io::copy(&mut take, &mut out_f).map_err(CoreError::Io)?;
        if n > RESTORE_MAX_ENTRY {
            return Err(unsupported("zip entry exceeds size cap"));
        }
        // Directory syncing after rename cannot make unsynced file data durable.
        // This fault tests cleanup only: a successful sync has no portable observable
        // effect without simulating a crash and loss of the filesystem's caches.
        restore_point!(RestoreFault::ExtractSync(sync_index))?;
        out_f.sync_all().map_err(CoreError::Io)?;
        let _ = sync_index;
    }
    Ok(())
}

// Sync children before their parents so nested blob names survive installation.
// This also covers the empty blobs directory and any skipped-config removal.
fn sync_extracted_directories(root: &Path) -> Result<(), CoreError> {
    let mut directories = vec![root.to_path_buf()];
    let mut index = 0;
    while index < directories.len() {
        for entry in fs::read_dir(&directories[index]).map_err(CoreError::Io)? {
            let entry = entry.map_err(CoreError::Io)?;
            if entry.file_type().map_err(CoreError::Io)?.is_dir() {
                directories.push(entry.path());
            }
        }
        index += 1;
    }
    for (sync_index, directory) in directories.into_iter().rev().enumerate() {
        // As with ExtractSync, this fault proves cleanup, not crash durability.
        restore_point!(RestoreFault::ExtractDirSync(sync_index))?;
        // Best effort, like every other directory sync: some network and FUSE
        // mounts refuse directory fsync, and refusing the whole restore there
        // would be worse than the small durability gap. File data is still
        // synced strictly in extract_zip.
        let _ = fsync_dir(&directory);
        let _ = sync_index;
    }
    Ok(())
}

/// Preflight every manifest blob before reading any blob data.
fn validated_manifest_blobs(man: &toml::Value) -> Result<Vec<(String, u64, String)>, CoreError> {
    let bad = |msg: &str| CoreError::Config {
        message: msg.to_string(),
    };
    let Some(value) = man.get("blobs") else {
        return Ok(Vec::new());
    };
    let blobs = value
        .as_array()
        .ok_or_else(|| bad("restore manifest blobs not an array"))?;
    let mut out = Vec::with_capacity(blobs.len());
    let mut keys = HashSet::with_capacity(blobs.len());
    for blob in blobs {
        let key = blob
            .get("key")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| bad("restore manifest blob key missing or not a string"))?;
        let (prefix, size) =
            parse_blob_key(key).ok_or_else(|| bad("restore manifest invalid blob key"))?;
        if !keys.insert(key) {
            return Err(bad("restore manifest duplicate blob key"));
        }
        if size > RESTORE_MAX_ENTRY {
            return Err(bad("restore blob exceeds size cap"));
        }
        if let Some(value) = blob.get("bytes") {
            let bytes = value
                .as_integer()
                .ok_or_else(|| bad("restore manifest blob bytes not an integer"))?;
            if u64::try_from(bytes).ok() != Some(size) {
                return Err(bad("restore blob size mismatch"));
            }
        }
        let sha = if let Some(value) = blob.get("sha256") {
            let sha = value
                .as_str()
                .ok_or_else(|| bad("restore manifest blob sha256 not a string"))?;
            if !is_canonical_hex(sha, 64) {
                return Err(bad("restore blob sha256 invalid"));
            }
            if !sha.starts_with(&prefix) {
                return Err(bad("restore blob sha prefix mismatch"));
            }
            sha.to_string()
        } else {
            String::new()
        };
        if blob.get("db_sha256").is_some_and(|v| !v.is_str()) {
            return Err(bad("restore manifest db_sha256 not a string"));
        }
        out.push((key.to_string(), size, sha));
    }
    Ok(out)
}

/// SHA-256 and length of a file, read in pieces: a database can be large.
fn file_digest(path: &Path) -> Result<(String, u64), CoreError> {
    let mut file = fs::File::open(path).map_err(CoreError::Io)?;
    let mut hash = Sha256::new();
    let mut piece = vec![0; 64 * 1024];
    let mut length = 0_u64;
    loop {
        let read = file.read(&mut piece).map_err(CoreError::Io)?;
        if read == 0 {
            return Ok((hex_of(&hash.finalize()), length));
        }
        hash.update(&piece[..read]);
        length += read as u64;
    }
}

/// That the database is the one the manifest describes.
fn check_database_digest(db: &Path, man: &toml::Value) -> Result<(), CoreError> {
    let bad = |msg: &str| CoreError::Config {
        message: msg.to_string(),
    };
    let (found, length) = file_digest(db)?;
    if let Some(value) = man.get("db_bytes") {
        let expected = value
            .as_integer()
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| bad("restore manifest db_bytes not a nonnegative integer"))?;
        if length != expected {
            return Err(bad("restore database db_bytes mismatch"));
        }
    }
    if let Some(sha) = man.get("db_sha256").and_then(toml::Value::as_str) {
        if found != sha {
            return Err(bad("restore database checksum mismatch"));
        }
    }
    Ok(())
}

/// Validate an extracted profile: manifest, checksums, DB, blobs.
fn validate_profile(tmp: &Path) -> Result<Option<&'static str>, CoreError> {
    let bad = |msg: &str| CoreError::Config {
        message: msg.to_string(),
    };
    let text = fs::read_to_string(tmp.join("manifest.toml"))
        .map_err(|_| bad("restore manifest missing"))?;
    let man: toml::Value =
        toml::from_str(&text).map_err(|e| bad(&format!("restore manifest invalid: {e}")))?;
    let ver = man
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| bad("restore manifest missing schema_version"))?;
    if ver != 1 {
        return Err(bad("restore manifest has unsupported schema_version"));
    }
    if let Some(v) = man.get("db_sha256") {
        if !v.is_str() {
            return Err(bad("restore manifest db_sha256 not a string"));
        }
    }

    let db = tmp.join("clipstore.sqlite3");
    if !db.is_file() {
        return Err(bad("restore archive missing clipstore.sqlite3"));
    }
    check_database_digest(&db, &man)?;
    let probe = open_conn(&db, true)?;
    let v: i64 = probe
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| db_err(&e))?;
    if v != SCHEMA_VERSION {
        return Err(bad("restore database has unsupported user_version"));
    }
    if !quick_ok(&probe) {
        return Err(CoreError::Corrupt {
            message: "restore database failed quick_check".to_string(),
        });
    }
    validate_db_keys(&probe)?;
    let manifest_blobs = validated_manifest_blobs(&man)?;
    let referenced = referenced_keys(&probe)?;
    let manifest_keys: HashSet<_> = manifest_blobs
        .iter()
        .map(|(key, _, _)| key.clone())
        .collect();
    if manifest_keys != referenced {
        return Err(bad("restore manifest blob reference set mismatch"));
    }
    let blobs_root = tmp.join("blobs");
    for (key, _, manifest_sha) in &manifest_blobs {
        let db_sha: String = probe
            .query_row(
                "SELECT sha256 FROM clip_blobs WHERE blob_key=?1",
                params![key],
                |r| r.get(0),
            )
            .map_err(|e| db_err(&e))?;
        let bytes = safe_blob_read(&blobs_root, key, &db_sha)?;
        if !manifest_sha.is_empty() && hex_of(&Sha256::digest(&bytes)) != *manifest_sha {
            return Err(bad("restore blob checksum mismatch"));
        }
    }
    validate_config_in_profile(tmp, &man)
}

#[cfg(test)]
mod tests {
    use super::{escape_like, InsertOutcome, Store};
    use crate::model::{self, Clip};
    use crate::policy::Limits;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Barrier;
    use uuid::Uuid;

    #[test]
    fn directory_sync_succeeds_on_a_real_temporary_directory() {
        let dir = unique_dir("directory-sync");
        let result = super::fsync_dir(&dir);
        std::fs::remove_dir(&dir).unwrap();
        result.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn directory_sync_accepts_enotty_only_for_macos() {
        let error = || Err(std::io::Error::from_raw_os_error(libc::ENOTTY));
        assert!(super::finish_directory_sync_for(error(), true).is_ok());
        assert_eq!(
            super::finish_directory_sync_for(error(), false)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENOTTY)
        );
        assert_eq!(
            super::finish_directory_sync(error()).is_ok(),
            cfg!(target_os = "macos")
        );
    }

    #[cfg(unix)]
    #[test]
    fn directory_sync_tolerates_only_unsupported_errors() {
        use std::io::{Error, ErrorKind};

        assert!(super::finish_directory_sync(Ok(())).is_ok());
        for error in [
            Error::from(ErrorKind::Unsupported),
            Error::from_raw_os_error(libc::EINVAL),
            Error::from_raw_os_error(libc::ENOTSUP),
            Error::from_raw_os_error(libc::EOPNOTSUPP),
        ] {
            assert!(super::finish_directory_sync(Err(error)).is_ok());
        }
        for error in [
            Error::from(ErrorKind::PermissionDenied),
            Error::from(ErrorKind::InvalidInput),
            Error::other("sync failed"),
            Error::from_raw_os_error(libc::EACCES),
            Error::from_raw_os_error(libc::EIO),
            Error::from_raw_os_error(libc::ENOSPC),
            Error::from_raw_os_error(libc::ENOENT),
        ] {
            let kind = error.kind();
            let raw = error.raw_os_error();
            let actual = super::finish_directory_sync(Err(error)).unwrap_err();
            assert_eq!(actual.kind(), kind);
            assert_eq!(actual.raw_os_error(), raw);
        }
    }

    #[test]
    fn fix1_startup_legacy_lookup_stops_after_the_newest_500_rows() {
        let profile = unique_dir("startup-legacy-budget");
        let store = Store::open(&profile).unwrap();
        let payloads = [("text/plain".into(), b"synthetic legacy target".to_vec())];
        let id = Uuid::now_v7().to_string();
        let canonical = crate::hash::content_hash(&payloads);
        // The lookup needs legacy identities, recency and one inline payload.
        {
            let mut conn = store.lock();
            let tx = conn.transaction().unwrap();
            for n in 1..=1200 {
                let row_id = if n == 1 {
                    id.clone()
                } else {
                    Uuid::now_v7().to_string()
                };
                tx.execute(
                    "INSERT INTO clips(id, created_ms, source_os, content_hash, rev_ms, rev_dev, last_used_ms) \
                    VALUES(?1,?2,'linux','0123456789abcdef',?2,'dev-test',?2)",
                    rusqlite::params![row_id, n],
                ).unwrap();
            }
            tx.execute(
                "INSERT INTO clip_payloads(clip_id, mime, external, data) VALUES(?1,?2,0,?3)",
                rusqlite::params![id, payloads[0].0, payloads[0].1],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert!(
            !store.contains_payloads(&payloads).unwrap(),
            "old legacy payload must lie outside the hard scan budget"
        );
        store
            .lock()
            .execute("UPDATE clips SET last_used_ms=2000 WHERE id=?1", [&id])
            .unwrap();
        assert!(
            store.contains_payloads(&payloads).unwrap(),
            "newest legacy row is compared"
        );
        let mut checks = 0;
        assert!(
            !store
                .contains_legacy_payloads(&payloads, || {
                    checks += 1;
                    checks >= 2
                })
                .unwrap(),
            "deadline reached during a row stops the lookup before hashing"
        );
        assert_eq!(checks, 2);
        store
            .lock()
            .execute(
                "UPDATE clips SET last_used_ms=1,content_hash=?2 WHERE id=?1",
                rusqlite::params![id, canonical],
            )
            .unwrap();
        assert!(
            store.contains_payloads(&payloads).unwrap(),
            "canonical equality remains unbounded by age"
        );
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn t76_late_blob_collision_is_verified_and_temp_removed() {
        for valid in [false, true] {
            let profile = unique_dir("t76-late-collision");
            let store = Store::open(&profile).unwrap();
            let bytes = vec![42; 262_145];
            let (key, _) = Store::blob_key_for(&bytes);
            let path = profile.join("blobs").join(&key);
            let mut collision = bytes.clone();
            if !valid {
                collision[0] ^= 1;
            }
            let result = store
                .write_blob_file_inner(&key, &bytes, || std::fs::write(&path, collision).unwrap());
            assert_eq!(result.is_ok(), valid);
            assert_eq!(std::fs::read_dir(profile.join("blobs")).unwrap().count(), 1);
            let _ = std::fs::remove_dir_all(profile);
        }
    }

    #[test]
    fn a_file_swept_while_its_insert_runs_is_written_again() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        let profile = unique_dir("swept-mid-insert");
        let store = Store::open(&profile).unwrap();
        let bytes = vec![7; super::INLINE_LIMIT + 1];
        let (key, _) = Store::blob_key_for(&bytes);
        let file = profile.join("blobs").join(key);
        // The authorizer runs after the file is written and before the rows
        // are, which is where a sweep in another process could take it.
        let swept = file.clone();
        store
            .lock()
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if matches!(
                    ctx.action,
                    AuthAction::Insert {
                        table_name: "clips"
                    }
                ) {
                    let _ = std::fs::remove_file(&swept);
                }
                Authorization::Allow
            }))
            .unwrap();
        store
            .insert_clip(
                &sample_clip(Uuid::now_v7(), "", "", 1),
                &[("image/png".into(), bytes.clone())],
            )
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_backfill_upgrades_prototype_markers() {
        let profile = unique_dir("uri-prototype-upgrade");
        let store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let clip = sample_clip(id, "", "base", 19);
        store
            .insert_clip(
                &clip,
                &[("text/uri-list".into(), b"file:///current.txt".to_vec())],
            )
            .unwrap();
        for version in [1, 2] {
            store
                .lock()
                .execute(
                    "UPDATE uri_search SET parser_version=?2, names='obsolete' WHERE clip_id=?1",
                    rusqlite::params![id.to_string(), version],
                )
                .unwrap();
            assert_eq!(store.search("obsolete").unwrap().len(), 0);
            for _ in 0..3 {
                store.maintain_uri_search().unwrap();
            }
            let row: (i64, String) = store
                .lock()
                .query_row(
                    "SELECT parser_version,names FROM uri_search WHERE clip_id=?1",
                    [id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(row, (3, "current.txt".into()));
            assert!(store
                .search("current")
                .unwrap()
                .iter()
                .any(|clip| clip.id == id));
        }
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_versions_follow_clip_lifecycle() {
        use rusqlite::OptionalExtension;
        let profile = unique_dir("uri-version-lifecycle");
        let store = Store::open(&profile).unwrap();
        let survivor = sample_clip(Uuid::now_v7(), "", "survivor", 100);
        store
            .insert_clip(
                &survivor,
                &[("text/uri-list".into(), b"file:///survivor".to_vec())],
            )
            .unwrap();
        store.soft_delete(survivor.id).unwrap();
        let version = |id: Uuid| -> Option<i64> {
            store
                .lock()
                .query_row(
                    "SELECT version FROM uri_payload_versions WHERE clip_id=?1",
                    [id.to_string()],
                    |r| r.get(0),
                )
                .optional()
                .unwrap()
        };
        let original = version(survivor.id).unwrap();
        for i in 0..3 {
            let clip = sample_clip(Uuid::now_v7(), "", "cycle", i);
            store
                .insert_clip(
                    &clip,
                    &[(
                        "text/uri-list".into(),
                        format!("file:///cycle{i}").into_bytes(),
                    )],
                )
                .unwrap();
            store.soft_delete(clip.id).unwrap();
            // Restore the first clip logically while purging each cycle.
            store
                .lock()
                .execute(
                    "UPDATE clips SET removed=0 WHERE id=?1",
                    [survivor.id.to_string()],
                )
                .unwrap();
            assert_eq!(store.purge_removed().unwrap(), 1);
            assert_eq!(version(clip.id), None);
            assert_eq!(version(survivor.id), Some(original));
            store.soft_delete(survivor.id).unwrap();
        }
        store
            .lock()
            .execute(
                "UPDATE clips SET removed=0 WHERE id=?1",
                [survivor.id.to_string()],
            )
            .unwrap();
        let old = sample_clip(Uuid::now_v7(), "", "old", 1);
        store
            .insert_clip(&old, &[("text/uri-list".into(), b"file:///old".to_vec())])
            .unwrap();
        let limits = Limits {
            max_items: 1,
            max_images: 0,
            max_store_bytes: u64::MAX,
            max_age_days: 0,
        };
        assert_eq!(store.enforce_retention(&limits).unwrap(), 1);
        assert_eq!(version(old.id), None);
        assert_eq!(version(survivor.id), Some(original));
        let archive = profile.join("backup.zip");
        store.backup_zip(&archive).unwrap();
        let restored_profile = unique_dir("uri-version-restored");
        Store::restore_zip(&archive, &restored_profile).unwrap();
        let restored = Store::open(&restored_profile).unwrap();
        assert_eq!(
            restored
                .lock()
                .query_row(
                    "SELECT version FROM uri_payload_versions WHERE clip_id=?1",
                    [survivor.id.to_string()],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            original
        );
        restored.soft_delete(survivor.id).unwrap();
        assert_eq!(restored.purge_removed().unwrap(), 1);
        assert_eq!(
            restored
                .lock()
                .query_row("SELECT count(*) FROM uri_payload_versions", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(restored_profile);
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_backfill_discards_purged_and_reinserted_clip() {
        let profile = unique_dir("uri-purge-race");
        let store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let clip = sample_clip(id, "", "race", 19);
        store
            .insert_clip(
                &clip,
                &[("text/uri-list".into(), b"file:///old.txt".to_vec())],
            )
            .unwrap();
        store.lock().execute("DELETE FROM uri_search", []).unwrap();
        let initial: (i64, i64) = store.lock().query_row("SELECT c.rowid,v.version FROM clips c JOIN uri_payload_versions v ON c.id=v.clip_id WHERE c.id=?1", [id.to_string()], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        let result = store.backfill_uri_step_with_hook(None, || {
            store.soft_delete(id).unwrap();
            assert_eq!(store.purge_removed().unwrap(), 1);
            store.insert_clip(&clip, &[("text/uri-list".into(), b"file:///new.txt".to_vec())]).unwrap();
            let replaced: (i64, i64) = store.lock().query_row("SELECT c.rowid,v.version FROM clips c JOIN uri_payload_versions v ON c.id=v.clip_id WHERE c.id=?1", [id.to_string()], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(replaced, initial);
            store.lock().execute("DELETE FROM uri_search", []).unwrap();
        }).unwrap().unwrap();
        assert!(!result.1);
        assert_eq!(
            store
                .lock()
                .query_row("SELECT count(*) FROM uri_search", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(profile);
    }

    mod delayed_erasure {
        use super::super::*;
        use super::{sample_clip, unique_dir, TestDir};

        const TRACE: &[u8] = b"QzvDelayedTraceMk";

        /// A database too large to rewrite inside a deletion, holding one clip with
        /// a marker. Secure delete is off so that deleting it leaves real traces.
        fn large_store_with_trace(name: &str) -> (TestDir, Store, Uuid) {
            let profile = unique_dir(name);
            let store = Store::open(&profile).unwrap();
            for i in 0..24_u8 {
                store
                    .insert_clip(
                        &sample_clip(Uuid::now_v7(), "", "filler", 2_000),
                        &[("application/x-filler".into(), vec![i; 200 * 1024])],
                    )
                    .unwrap();
            }
            let id = Uuid::now_v7();
            let body = TRACE.repeat(2000);
            store
                .insert_clip(
                    &sample_clip(id, "", "trace", 1_000),
                    &[("application/x-trace".into(), body)],
                )
                .unwrap();
            assert!(!is_small(&store.lock()));
            assert_eq!(scrub_owed(&store.lock()), None);
            store
                .lock()
                .execute_batch("PRAGMA secure_delete=OFF")
                .unwrap();
            (profile, store, id)
        }

        fn trace_on_disk(profile: &Path) -> bool {
            [DB_NAME.to_string(), format!("{DB_NAME}-wal")]
                .iter()
                .filter_map(|name| fs::read(profile.join(name)).ok())
                .any(|data| data.windows(TRACE.len()).any(|w| w == TRACE))
        }

        fn age_last_erase(store: &Store, by: Duration) {
            *store.last_erase.lock().unwrap() = Some(Instant::now().checked_sub(by).unwrap());
        }

        #[test]
        fn large_database_is_rewritten_once_deletions_have_been_quiet() {
            let (profile, store, id) = large_store_with_trace("scrub-quiet");
            store.soft_delete(id).unwrap();
            assert!(trace_on_disk(&profile), "control: a trace is left behind");
            assert_eq!(scrub_owed(&store.lock()).as_deref(), Some("now"));

            age_last_erase(&store, SCRUB_QUIET / 2);
            store.maintain_erasure().unwrap();
            assert!(trace_on_disk(&profile), "too early for a rewrite");

            age_last_erase(&store, SCRUB_QUIET);
            store.maintain_erasure().unwrap();
            assert!(!trace_on_disk(&profile));
            assert_eq!(scrub_owed(&store.lock()), None);
            drop(store);
            let _ = std::fs::remove_dir_all(profile);
        }

        #[test]
        fn retention_traces_in_a_large_database_go_within_a_day() {
            let (profile, store, _) = large_store_with_trace("scrub-daily");
            let limits = Limits {
                max_items: 24,
                max_images: 0,
                max_store_bytes: u64::MAX >> 1,
                max_age_days: 0,
            };
            let rewritten_before = |ms: i64| {
                set_meta(&store.lock(), "scrubbed_ms", &(now_ms() - ms).to_string()).unwrap();
            };
            rewritten_before(DAY_MS / 2);
            assert_eq!(store.enforce_retention(&limits).unwrap(), 1);
            assert!(trace_on_disk(&profile), "control: a trace is left behind");
            assert_eq!(scrub_owed(&store.lock()).as_deref(), Some("later"));

            store.maintain_erasure().unwrap();
            assert!(trace_on_disk(&profile), "at most one rewrite a day");

            rewritten_before(DAY_MS);
            store.maintain_erasure().unwrap();
            assert!(!trace_on_disk(&profile));
            assert_eq!(scrub_owed(&store.lock()), None);
            drop(store);
            let _ = std::fs::remove_dir_all(profile);
        }

        #[test]
        fn a_reader_only_postpones_the_rewrite_of_a_large_database() {
            let (profile, store, id) = large_store_with_trace("scrub-reader");
            let reader = Connection::open(profile.join(DB_NAME)).unwrap();
            reader.execute_batch("BEGIN").unwrap();
            reader
                .query_row("SELECT count(*) FROM clips", [], |r| r.get::<_, i64>(0))
                .unwrap();
            store.soft_delete(id).unwrap();
            age_last_erase(&store, SCRUB_QUIET);
            store.maintain_erasure().unwrap();
            assert!(trace_on_disk(&profile), "control: the reader is in the way");
            assert_eq!(scrub_owed(&store.lock()).as_deref(), Some("now"));

            reader.execute_batch("COMMIT").unwrap();
            store.maintain_erasure().unwrap();
            assert!(!trace_on_disk(&profile));
            assert_eq!(scrub_owed(&store.lock()), None);
            drop((reader, store));
            let _ = std::fs::remove_dir_all(profile);
        }
    }

    #[test]
    fn uri_backfill_of_a_clip_deleted_midway_is_not_a_failure() {
        let profile = unique_dir("uri-delete-race");
        let store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        store
            .insert_clip(
                &sample_clip(id, "", "race", 19),
                &[("text/uri-list".into(), b"file:///old.txt".to_vec())],
            )
            .unwrap();
        store.lock().execute("DELETE FROM uri_search", []).unwrap();
        let result = store
            .backfill_uri_step_with_hook(None, || store.soft_delete(id).unwrap())
            .unwrap()
            .unwrap();
        assert!(result.1);
        assert_eq!(
            store
                .lock()
                .query_row("SELECT count(*) FROM uri_search", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_capture_and_purge_leave_prototype_global_fts_untouched() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        let profile = unique_dir("uri-no-global-writes");
        let store = Store::open(&profile).unwrap();
        store.lock().execute_batch("CREATE VIRTUAL TABLE uri_fts USING fts5(text); INSERT INTO uri_fts(text) VALUES('sentinel')").unwrap();
        let attempts = std::sync::Arc::new(AtomicU64::new(0));
        let seen = attempts.clone();
        store
            .lock()
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                // A VACUUM copies every table into its own scratch database.
                if ctx.database_name != Some("main") {
                    return Authorization::Allow;
                }
                let denied = match ctx.action {
                    AuthAction::Delete { table_name }
                    | AuthAction::Insert { table_name }
                    | AuthAction::Update { table_name, .. }
                    | AuthAction::CreateVtable { table_name, .. } => {
                        table_name.starts_with("uri_fts")
                    }
                    _ => false,
                };
                if denied {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Authorization::Deny
                } else {
                    Authorization::Allow
                }
            }))
            .unwrap();
        let id = Uuid::now_v7();
        let clip = sample_clip(id, "", "base", 19);
        store
            .insert_clip(
                &clip,
                &[("text/uri-list".into(), b"file:///name.txt".to_vec())],
            )
            .unwrap();
        store.soft_delete(id).unwrap();
        assert_eq!(store.purge_removed().unwrap(), 1);
        store
            .lock()
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT count(*) FROM uri_fts WHERE uri_fts MATCH 'sentinel'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_search_uses_sqlite_tokenizer_and_preserves_mixed_queries() {
        let profile = unique_dir("uri-tokenizer");
        let mut store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let clip = sample_clip(id, "", "memo", 19);
        store
            .insert_clip(
                &clip,
                &[(
                    "text/uri-list".into(),
                    "file:///tmp/R%C3%A9sum%C3%A9-Payroll.pdf"
                        .as_bytes()
                        .to_vec(),
                )],
            )
            .unwrap();
        assert!(store.search("resume").unwrap().iter().any(|c| c.id == id));
        assert!(store
            .search("memo payroll")
            .unwrap()
            .iter()
            .any(|c| c.id == id));
        assert!(store.search("sum").unwrap().iter().all(|c| c.id != id));
        assert!(store
            .search("memo nonexistent")
            .unwrap()
            .iter()
            .all(|c| c.id != id));
        store.fts = false;
        assert!(store
            .search("memo payroll")
            .unwrap()
            .iter()
            .any(|c| c.id == id));
        assert!(store
            .search("memo nonexistent")
            .unwrap()
            .iter()
            .all(|c| c.id != id));
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_search_failed_only_after_a_sweep_that_could_not_index() {
        let profile = unique_dir("uri-failed");
        let store = Store::open(&profile).unwrap();
        store
            .insert_metadata_capture(&sample_clip(Uuid::now_v7(), "", "plain", 1))
            .unwrap();
        assert!(store.uri_search_incomplete(), "new clip: sweep pending");
        assert!(!store.uri_search_failed(), "pending is not a failure");
        for _ in 0..4 {
            store.maintain_uri_search().unwrap();
        }
        assert!(!store.uri_search_incomplete());
        assert!(!store.uri_search_failed());
        let broken = Uuid::now_v7();
        store
            .insert_metadata_capture(&sample_clip(broken, "", "broken", 2))
            .unwrap();
        store
            .lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',NULL)",
                [broken.to_string()],
            )
            .unwrap();
        for _ in 0..8 {
            store.maintain_uri_search().unwrap();
        }
        assert!(store.uri_search_incomplete());
        assert!(store.uri_search_failed(), "an unindexable clip is reported");
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_inline_null_stays_pending_until_repaired() {
        let profile = unique_dir("uri-null");
        let store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let mut clip = sample_clip(id, "", "keep", 19);
        clip.removed = true;
        store.insert_metadata_capture(&clip).unwrap();
        store
            .lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',NULL)",
                [id.to_string()],
            )
            .unwrap();
        let empty = Uuid::now_v7();
        store
            .insert_metadata_capture(&sample_clip(empty, "", "empty", 20))
            .unwrap();
        store
            .lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',?2)",
                rusqlite::params![empty.to_string(), b"".as_slice()],
            )
            .unwrap();
        assert_eq!(
            store
                .get_payload(empty, "text/uri-list", 8)
                .unwrap()
                .unwrap()
                .data,
            b""
        );
        for _ in 0..3 {
            store.maintain_uri_search().unwrap();
        }
        assert!(store.uri_search_incomplete());
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT count(*) FROM uri_search WHERE clip_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT names FROM uri_search WHERE clip_id=?1",
                    [empty.to_string()],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            ""
        );
        store
            .lock()
            .execute(
                "UPDATE clip_payloads SET data=?2 WHERE clip_id=?1 AND mime='text/uri-list'",
                rusqlite::params![id.to_string(), b"file:///repaired.txt".as_slice()],
            )
            .unwrap();
        for _ in 0..4 {
            store.maintain_uri_search().unwrap();
        }
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT names FROM uri_search WHERE clip_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "repaired.txt"
        );
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn only_a_replaced_clip_is_looked_for_in_the_search_index() {
        let profile = unique_dir("fts-replace");
        let store = Store::open(&profile).unwrap();
        // The index is not indexed by clip: a delete from it reads all of it.
        let deletes = std::sync::Arc::new(AtomicU64::new(0));
        let seen = deletes.clone();
        store
            .lock()
            .authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
                use rusqlite::hooks::{AuthAction, Authorization};
                if let AuthAction::Delete { table_name } = ctx.action {
                    if table_name == "clips_fts" {
                        seen.fetch_add(1, Ordering::SeqCst);
                    }
                }
                Authorization::Allow
            }))
            .unwrap();
        let id = Uuid::now_v7();
        let mut clip = sample_clip(id, "first", "first", 1);
        store.insert_clip(&clip, &text_payloads("first")).unwrap();
        assert_eq!(deletes.load(Ordering::SeqCst), 0);
        clip.preview = "second".to_string();
        clip.search_text = "second".to_string();
        store.insert_clip(&clip, &text_payloads("second")).unwrap();
        assert_eq!(deletes.load(Ordering::SeqCst), 1);
        let conn = store.lock();
        let mut rows = conn
            .prepare("SELECT text FROM clips_fts WHERE clip_id=?1")
            .unwrap();
        let rows: Vec<String> = rows
            .query_map([id.to_string()], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, ["second"]);
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One fixture compares multiple history sizes.
    fn uri_backfill_fts_work_does_not_scale_with_history_or_base_text() {
        let profile = unique_dir("uri-fts-bound");
        let store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let clip = sample_clip(id, "", "initial", 19);
        store
            .insert_clip(
                &clip,
                &[("text/uri-list".into(), b"file:///bounded.txt".to_vec())],
            )
            .unwrap();
        store.maintain_uri_search().unwrap();
        {
            let conn = store.lock();
            conn.execute(
                "UPDATE uri_search SET parser_version=1,names='obsolete'",
                [],
            )
            .unwrap();
            conn.execute("DELETE FROM clips_fts WHERE clip_id=?1", [id.to_string()])
                .unwrap();
            conn.execute(
                "INSERT INTO clips_fts(rowid,clip_id,text) VALUES(90000,?1,'original')",
                [id.to_string()],
            )
            .unwrap();
            conn.execute(
                "UPDATE clips SET search_text=?2 WHERE id=?1",
                rusqlite::params![id.to_string(), "x".repeat(2 * 1024 * 1024)],
            )
            .unwrap();
            for n in 1..=5000 {
                conn.execute(
                    "INSERT INTO clips_fts(clip_id,text) VALUES(?1,'other')",
                    [format!("unrelated-{n}")],
                )
                .unwrap();
            }
        }
        assert!(store
            .search("original")
            .unwrap()
            .iter()
            .any(|clip| clip.id == id));
        assert!(store
            .search("bounded")
            .unwrap()
            .iter()
            .all(|clip| clip.id != id));
        let calls = std::sync::Arc::new(AtomicU64::new(0));
        let progress = calls.clone();
        let forbidden = std::sync::Arc::new(AtomicU64::new(0));
        let seen = forbidden.clone();
        store
            .lock()
            .authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
                use rusqlite::hooks::{AuthAction, Authorization};
                let blocked = match ctx.action {
                    AuthAction::Delete { table_name }
                    | AuthAction::Insert { table_name }
                    | AuthAction::Update { table_name, .. }
                    | AuthAction::CreateVtable { table_name, .. } => {
                        table_name == "clips_fts" || table_name.starts_with("uri_fts")
                    }
                    AuthAction::Read {
                        table_name,
                        column_name,
                    } => table_name == "clips" && column_name == "search_text",
                    _ => false,
                };
                if blocked {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Authorization::Deny
                } else {
                    Authorization::Allow
                }
            }))
            .unwrap();
        store
            .lock()
            .progress_handler(
                1,
                Some(move || progress.fetch_add(1, Ordering::SeqCst) > 10000),
            )
            .unwrap();
        store.maintain_uri_search().unwrap();
        store.maintain_uri_search().unwrap();
        store
            .lock()
            .progress_handler(0, None::<fn() -> bool>)
            .unwrap();
        store
            .lock()
            .authorizer(
                None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>,
            )
            .unwrap();
        assert_eq!(
            forbidden.load(Ordering::SeqCst),
            0,
            "backfill accessed global FTS or base text"
        );
        eprintln!(
            "bounded URI maintenance SQLite VM callbacks: {}",
            calls.load(Ordering::SeqCst)
        );
        assert!(
            calls.load(Ordering::SeqCst) < 10000,
            "URI maintenance exceeded VM work bound"
        );
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT names FROM uri_search WHERE clip_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "bounded.txt"
        );
        assert_eq!(
            store
                .lock()
                .query_row("SELECT text FROM clips_fts WHERE rowid=90000", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
            "original"
        );
        assert!(store
            .search("bounded")
            .unwrap()
            .iter()
            .any(|clip| clip.id == id));
        assert!(store
            .search("original bounded")
            .unwrap()
            .iter()
            .any(|clip| clip.id == id));
        let original_reads = std::sync::Arc::new(AtomicU64::new(0));
        let seen_reads = original_reads.clone();
        store
            .lock()
            .authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
                use rusqlite::hooks::{AuthAction, Authorization};
                if matches!(
                    ctx.action,
                    AuthAction::Read {
                        table_name: "clips",
                        column_name: "search_text"
                    }
                ) {
                    seen_reads.fetch_add(1, Ordering::SeqCst);
                    Authorization::Deny
                } else {
                    Authorization::Allow
                }
            }))
            .unwrap();
        assert_eq!(store.search("unmatchedtoken").unwrap().len(), 0);
        store
            .lock()
            .authorizer(
                None::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>,
            )
            .unwrap();
        assert_eq!(
            original_reads.load(Ordering::SeqCst),
            0,
            "URI matching fetched unrestricted original text"
        );
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_backfill_retries_fairly_and_preserves_metadata() {
        let profile = unique_dir("uri-backfill");
        let store = Store::open(&profile).unwrap();
        let bad = Uuid::now_v7();
        let good = Uuid::now_v7();
        for (id, bytes) in [
            (bad, b"https://unsupported/example".as_slice()),
            (good, b"file:///tmp/caf%C3%A9.txt".as_slice()),
        ] {
            let mut clip = sample_clip(id, "", "original text", 17);
            clip.removed = id == good;
            store
                .insert_clip(&clip, &[("text/uri-list".into(), bytes.to_vec())])
                .unwrap();
        }
        // Simulate legacy history without touching payloads or user metadata.
        store.lock().execute("DELETE FROM uri_search", []).unwrap();
        store
            .lock()
            .execute(
                "UPDATE clips SET pinned=1, preview='edited', rev_ctr=42 WHERE id=?1",
                [good.to_string()],
            )
            .unwrap();
        let before: (String, i64, i64, i64) = store
            .lock()
            .query_row(
                "SELECT preview,pinned,rev_ctr,last_used_ms FROM clips WHERE id=?1",
                [good.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        for _ in 0..8 {
            store.maintain_uri_search().unwrap();
        }
        assert!(store.uri_search_incomplete());
        let names: String = store
            .lock()
            .query_row(
                "SELECT names FROM uri_search WHERE clip_id=?1",
                [good.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(names, "café.txt");
        let after: (String, i64, i64, i64) = store
            .lock()
            .query_row(
                "SELECT preview,pinned,rev_ctr,last_used_ms FROM clips WHERE id=?1",
                [good.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(before, after);
        assert_eq!(
            store
                .get_payload_internal(good, "text/uri-list", 100, true, || {})
                .unwrap()
                .unwrap()
                .data,
            b"file:///tmp/caf%C3%A9.txt"
        );
        assert!(store
            .lock()
            .query_row(
                "SELECT names FROM uri_search WHERE clip_id=?1",
                [good.to_string()],
                |r| r.get::<_, String>(0)
            )
            .unwrap()
            .contains("café.txt"));
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_backfill_discards_replaced_payload_without_losing_edits() {
        let profile = unique_dir("uri-race");
        let store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let clip = sample_clip(id, "", "original", 19);
        store
            .insert_clip(
                &clip,
                &[("text/uri-list".into(), b"file:///old.txt".to_vec())],
            )
            .unwrap();
        store.lock().execute("DELETE FROM uri_search", []).unwrap();
        let result = store
            .backfill_uri_step_with_hook(None, || {
                let conn = store.lock();
                conn.execute(
                    "UPDATE clip_payloads SET data=?2 WHERE clip_id=?1 AND mime='text/uri-list'",
                    rusqlite::params![id.to_string(), b"file:///new.txt".as_slice()],
                )
                .unwrap();
                conn.execute(
                    "UPDATE clips SET pinned=1, preview='edited', rev_ctr=8 WHERE id=?1",
                    [id.to_string()],
                )
                .unwrap();
            })
            .unwrap()
            .unwrap();
        assert!(!result.1);
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT count(*) FROM uri_search WHERE clip_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        for _ in 0..3 {
            store.maintain_uri_search().unwrap();
        }
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT names FROM uri_search WHERE clip_id=?1",
                    [id.to_string()],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "new.txt"
        );
        assert!(store
            .lock()
            .query_row(
                "SELECT (pinned, preview, rev_ctr) = (1, 'edited', 8) FROM clips WHERE id=?1",
                [id.to_string()],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_backfill_rolls_back_marker_on_write_failure_and_retries() {
        let profile = unique_dir("uri-rollback");
        let store = Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let clip = sample_clip(id, "", "original", 19);
        store
            .insert_clip(
                &clip,
                &[("text/uri-list".into(), b"file:///name.txt".to_vec())],
            )
            .unwrap();
        store
            .lock()
            .execute_batch("DELETE FROM uri_search; CREATE TRIGGER uri_fail BEFORE INSERT ON uri_search BEGIN SELECT RAISE(ABORT,'failure'); END;")
            .unwrap();
        store.maintain_uri_search().unwrap();
        assert_eq!(
            store
                .lock()
                .query_row("SELECT count(*) FROM uri_search", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        store.lock().execute_batch("DROP TRIGGER uri_fail").unwrap();
        for _ in 0..3 {
            store.maintain_uri_search().unwrap();
        }
        let text: String = store
            .lock()
            .query_row(
                "SELECT names FROM uri_search WHERE clip_id=?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(text, "name.txt");
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn uri_backfill_large_and_missing_blobs_remain_pending() {
        let profile = unique_dir("uri-pending");
        let store = Store::open(&profile).unwrap();
        let large = Uuid::now_v7();
        let missing = Uuid::now_v7();
        for id in [large, missing] {
            let clip = sample_clip(id, "", "untouched", 19);
            store.insert_metadata_capture(&clip).unwrap();
        }
        store.lock().execute("INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',zeroblob(?2))", rusqlite::params![large.to_string(), i64::try_from(crate::uri_search::URI_PAYLOAD_LIMIT + 1).unwrap()]).unwrap();
        store.lock().execute("INSERT INTO clip_payloads(clip_id,mime,external,blob_key) VALUES(?1,'text/uri-list',1,'missing')", [missing.to_string()]).unwrap();
        for _ in 0..6 {
            store.maintain_uri_search().unwrap();
        }
        assert!(store.uri_search_incomplete());
        assert_eq!(
            store
                .lock()
                .query_row("SELECT count(*) FROM uri_search", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT count(*) FROM clips WHERE search_text='untouched'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            2
        );
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn bounded_read_counts_consumed_bytes() {
        struct ReadSpy {
            inner: std::io::Cursor<Vec<u8>>,
            consumed: usize,
        }
        impl std::io::Read for ReadSpy {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = std::io::Read::read(&mut self.inner, buf)?;
                self.consumed += n;
                Ok(n)
            }
        }
        let cap = 16;
        let mut spy = ReadSpy {
            inner: std::io::Cursor::new(vec![0xaa; cap + 8]),
            consumed: 0,
        };
        assert!(matches!(
            super::capped_read(&mut spy, cap),
            Err(crate::CoreError::TooLarge { .. })
        ));
        assert!(spy.consumed <= cap + 1, "consumed {} bytes", spy.consumed);
        assert_eq!(spy.consumed, cap + 1);
        assert!(matches!(
            super::capped_read(std::io::Cursor::new(Vec::<u8>::new()), usize::MAX),
            Err(crate::CoreError::Backend { .. })
        ));
    }

    #[test]
    fn bounded_snapshot_keeps_sqlite_view_across_other_connection_commit() {
        let profile = unique_dir("payload-view");
        let store = super::Store::open(&profile).unwrap();
        let id = Uuid::now_v7();
        let mut clip = sample_clip(id, "view", "view", 7);
        clip.content_hash = "old-hash".to_string();
        let mime = "text/plain;charset=utf-8";
        store.insert_clip(&clip, &text_payloads("old!")).unwrap();
        let mut writer = rusqlite::Connection::open(db_path(&profile)).unwrap();
        let old = store
            .get_payload_with_interleave(id, mime, 4, || {
                let tx = writer.transaction().unwrap();
                tx.execute(
                    "UPDATE clips SET content_hash=?1 WHERE id=?2",
                    rusqlite::params!["new-hash", id.to_string()],
                )
                .unwrap();
                tx.execute(
                    "UPDATE clip_payloads SET data=?1 WHERE clip_id=?2 AND mime=?3",
                    rusqlite::params![b"new!".as_slice(), id.to_string(), mime],
                )
                .unwrap();
                tx.commit().unwrap();
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            (old.content_hash.as_str(), old.data.as_slice()),
            ("old-hash", b"old!".as_slice())
        );
        let new = store.get_payload(id, mime, 4).unwrap().unwrap();
        assert_eq!(
            (new.content_hash.as_str(), new.data.as_slice()),
            ("new-hash", b"new!".as_slice())
        );
    }

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Unique scratch dir under the OS temp dir.
    #[test]
    fn diagnostics_report_counts_and_compact_returns_free_pages() {
        let dir = unique_dir("diagnostics");
        let store = Store::open(&dir).unwrap();
        let mut ids = Vec::new();
        for n in 0..20 {
            let big = format!("{n}-{}", "x".repeat(200 * 1024));
            let id = Uuid::now_v7();
            let clip = sample_clip(id, &format!("clip {n}"), &big, 1_000 + n);
            store.insert_clip(&clip, &text_payloads(&big)).unwrap();
            ids.push(id);
        }
        store.soft_delete(ids[0]).unwrap();
        let info = store.diagnostics().unwrap();
        assert_eq!((info.clips, info.removed), (19, 1));
        assert!(info.schema >= 1, "{info:?}");
        assert!(info.db_bytes + info.wal_bytes > 0, "{info:?}");
        assert!(!info.read_only);
        for id in &ids[1..] {
            store.soft_delete(*id).unwrap();
        }
        assert_eq!(store.purge_removed().unwrap(), 20);
        let (before, after) = store.compact().unwrap();
        assert!(after < before, "compact shrank {before} -> {after}");
        let info = store.diagnostics().unwrap();
        assert_eq!((info.clips, info.removed, info.free_bytes), (0, 0, 0));
        assert_eq!(info.wal_bytes, 0);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A test profile, removed when the test that made it ends.
    struct TestDir(PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TestDir {
        type Target = std::path::Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for TestDir {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    fn unique_dir(tag: &str) -> TestDir {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("cm-self-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TestDir(dir)
    }

    fn sample_clip(id: Uuid, preview: &str, search_text: &str, last_used_ms: i64) -> Clip {
        Clip {
            id,
            created_ms: last_used_ms,
            source_app: Some("test-app".to_string()),
            source_os: "linux".to_string(),
            pinned: false,
            removed: false,
            preview: preview.to_string(),
            search_text: search_text.to_string(),
            formats: vec!["text/plain;charset=utf-8".to_string()],
            bytes_total: preview.len() as u64,
            content_hash: format!("hash-{}", id.as_simple()),
            rev: model::Rev {
                wall_ms: last_used_ms,
                dev: "dev-test".to_string(),
                ctr: 0,
            },
            last_used_ms,
            origin_dev: "dev-test".to_string(),
            origin: "test".to_string(),
        }
    }

    fn text_payloads(text: &str) -> Vec<(String, Vec<u8>)> {
        vec![(
            "text/plain;charset=utf-8".to_string(),
            text.as_bytes().to_vec(),
        )]
    }

    fn db_path(profile: &Path) -> PathBuf {
        profile.join("clipstore.sqlite3")
    }

    fn user_version(path: &Path) -> i64 {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    fn history_ids(store: &Store) -> Vec<Uuid> {
        store
            .list_history(10_000, 0, false)
            .unwrap()
            .iter()
            .map(|c| c.id)
            .collect()
    }

    struct OpenControlGuard;
    impl OpenControlGuard {
        fn install(control: super::OpenTestControl) -> Self {
            super::OPEN_TEST_CONTROL.with(|c| *c.borrow_mut() = control);
            Self
        }
    }
    impl Drop for OpenControlGuard {
        fn drop(&mut self) {
            super::OPEN_TEST_CONTROL.with(|c| *c.borrow_mut() = super::OpenTestControl::default());
        }
    }

    fn rollback_fixture(tag: &str) -> (TestDir, Uuid, rusqlite::Connection) {
        let profile = unique_dir(tag);
        let store = Store::open(&profile).unwrap();
        let sentinel = sample_clip(Uuid::now_v7(), "sentinel", "sentinel", 17);
        store
            .insert_clip(&sentinel, &text_payloads("sentinel"))
            .unwrap();
        drop(store);
        let conn = rusqlite::Connection::open(db_path(&profile)).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        (profile, sentinel.id, conn)
    }

    fn assert_no_asides(profile: &Path) {
        assert!(!std::fs::read_dir(profile).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".corrupt-")
        }));
    }

    /// The observer sees a real public-open WAL BUSY before releasing its lock.
    #[test]
    fn opening_wal_busy_retries_same_public_call() {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;
        let (profile, sentinel, blocker) = rollback_fixture("wal-retry");
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let observed = Rc::new(Cell::new(0));
        let count = Rc::clone(&observed);
        let nested_profile = unique_dir("observer-reentrant");
        let _guard = OpenControlGuard::install(super::OpenTestControl {
            // Generous: the callback's nested open of a fresh profile does
            // real I/O, and under coverage instrumentation it used up a
            // 700 ms budget before the retry. The test needs one retry, not
            // a tight deadline.
            budget: Some(Duration::from_secs(5)),
            busy: Some(Box::new(move |stage, error| {
                assert_eq!(stage, super::OpenStage::Wal);
                assert!(super::is_sqlite_busy(error));
                eprintln!("actual public Store::open BUSY stage={stage:?} code={error:?}");
                count.set(count.get() + 1);
                // An exclusive lock proves the failed opening connection has
                // dropped its read transaction before this callback runs.
                blocker
                    .execute_batch("ROLLBACK; BEGIN EXCLUSIVE; COMMIT")
                    .unwrap();
                // A nested public open proves there is no callback borrow/lock.
                drop(Store::open(&nested_profile).unwrap());
            })),
            ..Default::default()
        });
        let store = Store::open(&profile).expect("same public open must retry");
        assert_eq!(observed.get(), 1);
        let mode: String = store
            .lock()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(history_ids(&store), vec![sentinel]);
        assert_no_asides(&profile);
    }

    /// A late successful writable/recovery open must retain the serving policy.
    #[test]
    fn opening_late_success_restores_serving_timeout() {
        use std::time::Duration;
        for recovery in [false, true] {
            let (profile, sentinel, blocker) = rollback_fixture("late-open");
            blocker
                .execute_batch(if recovery {
                    "BEGIN EXCLUSIVE"
                } else {
                    "BEGIN IMMEDIATE"
                })
                .unwrap();
            let _guard = OpenControlGuard::install(super::OpenTestControl {
                // Generous: the hook alone sleeps 300 ms after the first wait, and
                // slow CI runners need headroom for the retry after it.
                budget: Some(Duration::from_millis(3000)),
                busy: Some(Box::new(move |_, error| {
                    assert!(super::is_sqlite_busy(error));
                    std::thread::sleep(Duration::from_millis(300));
                    blocker.execute_batch("ROLLBACK").unwrap();
                })),
                ..Default::default()
            });
            let store = if recovery {
                Store::open_readonly_recovery(&profile)
            } else {
                Store::open(&profile)
            }
            .unwrap();
            assert_eq!(
                store
                    .lock()
                    .query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                5000
            );
            let path = db_path(&profile);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let lock = std::thread::spawn(move || {
                let conn = rusqlite::Connection::open(path).unwrap();
                conn.execute_batch(if recovery {
                    "BEGIN EXCLUSIVE"
                } else {
                    "BEGIN IMMEDIATE"
                })
                .unwrap();
                ready_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(450));
                conn.execute_batch("ROLLBACK").unwrap();
            });
            ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            if recovery {
                assert_eq!(history_ids(&store), vec![sentinel]);
            } else {
                assert!(store.create_perm_group("after-contention").unwrap());
            }
            lock.join().unwrap();
            assert_no_asides(&profile);
        }
    }

    #[test]
    fn opening_exhausted_budget_has_no_extra_attempt_or_floor() {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;
        let (profile, sentinel, blocker) = rollback_fixture("open-deadline");
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let attempts = Rc::new(Cell::new(0));
        let count = Rc::clone(&attempts);
        let guard = OpenControlGuard::install(super::OpenTestControl {
            budget: Some(Duration::ZERO),
            boundary: Some(Box::new(move |conn, stage| {
                assert_eq!(stage, super::OpenStage::Header);
                assert_eq!(
                    conn.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
                        .unwrap(),
                    0
                );
                count.set(count.get() + 1);
            })),
            ..Default::default()
        });
        assert!(matches!(
            Store::open(&profile),
            Err(crate::CoreError::Backend { .. })
        ));
        assert_eq!(attempts.get(), 1);
        blocker.execute_batch("ROLLBACK").unwrap();
        drop(guard);
        assert_eq!(history_ids(&Store::open(&profile).unwrap()), vec![sentinel]);
        assert_no_asides(&profile);
    }

    /// Earlier successful SQLite waits must reduce a later stage's allowance.
    #[test]
    fn opening_successful_waits_share_one_contention_budget() {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::time::Duration;
        for attempt in 0..3 {
            let (profile, sentinel, blocker) = rollback_fixture(&format!("open-waits-{attempt}"));
            drop(blocker);
            let path = db_path(&profile);
            // One blocker per stage, connected before the open starts: the open's
            // budget is wall-clock time, so the boundary hook must only signal a
            // ready blocker (opening a connection and spawning a thread there
            // used the 90 ms budget up on slow CI runners).
            let mut blockers = std::collections::HashMap::new();
            let mut workers = Vec::new();
            for stage in [
                super::OpenStage::Header,
                super::OpenStage::Wal,
                super::OpenStage::EnsureSchema,
            ] {
                let path = path.clone();
                let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
                let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                workers.push(std::thread::spawn(move || {
                    let blocker = rusqlite::Connection::open(path).unwrap();
                    if go_rx.recv().is_err() {
                        return;
                    }
                    match stage {
                        super::OpenStage::Header => {
                            blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
                        }
                        super::OpenStage::Wal => {
                            blocker.execute_batch("BEGIN; SELECT * FROM meta").unwrap();
                        }
                        _ => blocker.execute_batch("BEGIN IMMEDIATE").unwrap(),
                    }
                    ready_tx.send(()).unwrap();
                    // Short holds in the first two stages (a slow runner's
                    // scheduling delay must not use up the 50 ms slice there),
                    // one longer than the whole budget in the schema stage.
                    std::thread::sleep(Duration::from_millis(
                        if stage == super::OpenStage::EnsureSchema {
                            400
                        } else {
                            5
                        },
                    ));
                    blocker.execute_batch("ROLLBACK").unwrap();
                }));
                blockers.insert(format!("{stage:?}"), (go_tx, ready_rx));
            }
            let seen = Rc::new(RefCell::new(Vec::new()));
            let boundaries = Rc::clone(&seen);
            let guard = OpenControlGuard::install(super::OpenTestControl {
                budget: Some(Duration::from_millis(60)),
                boundary: Some(Box::new(move |conn, stage| {
                    // First boundary of each blocked stage only.
                    let Some((go, ready)) = blockers.remove(&format!("{stage:?}")) else {
                        return;
                    };
                    let timeout: i64 = conn
                        .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
                        .unwrap();
                    boundaries.borrow_mut().push((stage, timeout));
                    go.send(()).unwrap();
                    ready.recv_timeout(Duration::from_secs(3)).unwrap();
                })),
                ..Default::default()
            });
            let result = Store::open(&profile);
            // Release the blockers of stages the open never reached before
            // joining them (their start signal lives in the hook).
            drop(guard);
            for worker in workers {
                worker.join().unwrap();
            }
            // A 5 ms hold can outlast the 50 ms slice of the header or WAL stage
            // when a loaded runner deschedules the blocker thread; that run says
            // nothing about the shared budget, so try again (at most 3 runs).
            if attempt < 2
                && matches!(&result, Err(crate::CoreError::Backend { message, .. })
                    if message.starts_with("Header:") || message.starts_with("Wal:"))
            {
                eprintln!("attempt {attempt}: early stage outlasted its slice: {result:?}");
                continue;
            }
            assert!(
                matches!(&result, Err(crate::CoreError::Backend { message, .. }) if message.starts_with("EnsureSchema:")),
                "{result:?}"
            );
            let seen = seen.borrow();
            eprintln!("actual successive SQL waits: {seen:?}; {result:?}");
            assert_eq!(seen.len(), 3);
            assert!(
                seen[2].1 < seen[0].1,
                "later SQL reused a stale allowance: {seen:?}"
            );
            assert_eq!(history_ids(&Store::open(&profile).unwrap()), vec![sentinel]);
            assert_no_asides(&profile);
            return;
        }
    }

    /// Exercise actual public-opening SQL across stages and individual schema
    /// statements. A slow earlier boundary cannot replenish the next wait.
    ///
    /// The boundary callback drives the clock instead of fixed sleeps against
    /// a tight budget: earlier stages do real I/O, and under a loaded run
    /// (slow CI runners) they used up a 45 ms and later a 300 ms budget before
    /// the schema stage, so every schema reading was 0. With 1 s the schema
    /// stage starts at the 50 ms slice cap; the first capped schema boundary
    /// sleeps until about 40 ms are left (the test tracks the budget's clock
    /// itself), later ones half of what is left, so the readings fall inside
    /// that stage; the first later boundary with time left sleeps past the
    /// budget, so a 0 follows.
    #[test]
    fn opening_budget_refreshes_across_stages_and_schema_statements() {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::time::Duration;
        let (profile, sentinel, blocker) = rollback_fixture("open-stages");
        drop(blocker);
        let readings = Rc::new(RefCell::new(Vec::new()));
        let output = Rc::clone(&readings);
        let slice = i64::try_from(super::OPEN_WAIT_SLICE.as_millis()).unwrap();
        let budget = Duration::from_millis(1000);
        // Starts no later than the open's own budget clock, so the estimate
        // of what is left never exceeds the real remainder.
        let started = std::time::Instant::now();
        let _guard = OpenControlGuard::install(super::OpenTestControl {
            budget: Some(budget),
            boundary: Some(Box::new(move |conn, stage| {
                let timeout: i64 = conn
                    .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
                    .unwrap();
                output.borrow_mut().push((stage, timeout));
                let left = i64::try_from(budget.saturating_sub(started.elapsed()).as_millis())
                    .unwrap_or(i64::MAX);
                let sleep_ms = match stage {
                    super::OpenStage::Header => 12,
                    super::OpenStage::EnsureSchema if timeout >= slice => (left - 40).max(1),
                    super::OpenStage::EnsureSchema => (timeout / 2).max(1),
                    _ if timeout > 0 => timeout + 2,
                    _ => 0,
                };
                std::thread::sleep(Duration::from_millis(sleep_ms.unsigned_abs()));
            })),
            ..Default::default()
        });
        let store = Store::open(&profile).unwrap();
        let readings = readings.borrow();
        assert!(readings.windows(2).all(|pair| pair[1].1 <= pair[0].1));
        assert!(readings
            .iter()
            .any(|(stage, _)| *stage == super::OpenStage::Wal));
        let schema: Vec<_> = readings
            .iter()
            .filter(|(stage, _)| *stage == super::OpenStage::EnsureSchema)
            .collect();
        assert!(schema.len() > super::SCHEMA_STATEMENTS.len());
        assert!(schema.windows(2).any(|pair| pair[1].1 < pair[0].1));
        assert!(readings.iter().any(|(_, timeout)| *timeout == 0));
        assert_eq!(
            store
                .lock()
                .query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            5000
        );
        assert_eq!(history_ids(&store), vec![sentinel]);
        assert_no_asides(&profile);
    }

    /// Blob key shape follows `sha256hex[0..32]-<bytes>`.
    #[test]
    fn blob_key_shape() {
        let (key, sha) = Store::blob_key_for(b"abc");
        assert_eq!(
            sha,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(key.starts_with(&sha[..32]));
        assert!(key.ends_with("-3"));
    }

    /// LIKE metacharacters are escaped.
    #[test]
    fn like_escape() {
        assert_eq!(escape_like("100%_\\"), "100\\%\\_\\\\");
    }

    /// Schema tables, indexes, `user_version`, and meta rows on fresh create.
    #[test]
    fn self_schema_create() {
        let profile = unique_dir("schema");
        let _store = Store::open(&profile).unwrap();
        let path = db_path(&profile);
        assert!(path.exists());
        let conn = rusqlite::Connection::open(&path).unwrap();
        let names: HashSet<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM sqlite_master WHERE type IN ('table','index')")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        for t in [
            "meta",
            "clips",
            "clip_payloads",
            "clip_blobs",
            "perm_groups",
            "permanents",
            "clips_fts",
            "idx_clips_created",
            "idx_clips_content",
        ] {
            assert!(names.contains(t), "missing {t}; have {names:?}");
        }
        // FTS5 virtual-table shadows prove the FTS branch (not LIKE fallback).
        assert!(
            names.contains("clips_fts_data"),
            "missing FTS5 shadows; have {names:?}"
        );
        assert_eq!(user_version(&path), 1);
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
    }

    /// Downgrade refusal names versions and writes zero bytes.
    #[test]
    fn self_downgrade_refused() {
        let profile = unique_dir("downgrade");
        let store = Store::open(&profile).unwrap();
        let clip = sample_clip(Uuid::now_v7(), "v1", "v1", 1_700_000_000_400);
        let _ = store.insert_clip(&clip, &text_payloads("v1")).unwrap();
        drop(store);
        let path = db_path(&profile);
        let current = user_version(&path);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version={}", current + 1))
            .unwrap();
        drop(conn);
        let before = std::fs::read(&path).unwrap();
        let err = Store::open(&profile).expect_err("newer schema must be refused");
        match err {
            crate::CoreError::DowngradeRefused { found, expected } => {
                assert_eq!(found, current + 1);
                assert_eq!(expected, current);
            }
            other => panic!("expected DowngradeRefused, got {other:?}"),
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// Older version migrates with rows preserved.
    #[test]
    fn self_migration_preserves_rows() {
        let profile = unique_dir("migrate");
        let store = Store::open(&profile).unwrap();
        let sentinel = sample_clip(Uuid::now_v7(), "s", "s", 1_700_000_000_200);
        let _ = store.insert_clip(&sentinel, &text_payloads("s")).unwrap();
        drop(store);
        let path = db_path(&profile);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version=0").unwrap();
        drop(conn);
        let reopened = Store::open(&profile).unwrap();
        assert!(history_ids(&reopened).contains(&sentinel.id));
        assert!(user_version(&path) > 0);
    }

    #[test]
    fn an_edit_cut_off_after_its_commit_is_cleaned_up_by_the_next_open() {
        const MARKER: &str = "Crash9OldTextMk";
        fn holds_marker(profile: &Path) -> bool {
            let mut files = vec![db_path(profile), profile.join("clipstore.sqlite3-wal")];
            let blobs = std::fs::read_dir(profile.join("blobs")).unwrap();
            files.extend(blobs.map(|entry| entry.unwrap().path()));
            files.iter().any(|file| {
                std::fs::read(file)
                    .is_ok_and(|data| data.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()))
            })
        }
        let dir = unique_dir("edit-crash");
        let image = unique_dir("edit-crash-image");
        let store = Store::open(&dir).unwrap();
        let id = Uuid::now_v7();
        // Large enough to be kept in a blob file.
        let old = format!("{0} {MARKER} {0}", ".".repeat(150 * 1024));
        store
            .insert_clip(&sample_clip(id, "old", &old, 1), &text_payloads(&old))
            .unwrap();
        assert!(store.commit_edit(id, None, Some("new"), None).is_ok());

        // The files as a crash before the cleanup would leave them.
        std::fs::create_dir_all(image.join("blobs")).unwrap();
        for name in ["clipstore.sqlite3", "clipstore.sqlite3-wal"] {
            std::fs::copy(dir.join(name), image.join(name)).unwrap();
        }
        for entry in std::fs::read_dir(dir.join("blobs")).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), image.join("blobs").join(entry.file_name())).unwrap();
        }
        assert!(holds_marker(&image), "control: nothing was cleaned up yet");

        let reopened = Store::open(&image).unwrap();

        assert!(!holds_marker(&image));
        let (clip, payloads) = reopened.get_clip(id).unwrap().unwrap();
        assert_eq!(clip.search_text, "new");
        assert_eq!(payloads[0].1, b"new");
    }

    #[test]
    fn corrupt_aside_never_overwrites_an_earlier_one() {
        let profile = unique_dir("aside-collision");
        let db = db_path(&profile);
        std::fs::write(&db, b"damaged").unwrap();
        std::fs::write(profile.join("clipstore.sqlite3-wal"), b"damaged wal").unwrap();
        // Every name the next call could pick first is already taken.
        let start = super::now_ms();
        let taken: Vec<PathBuf> = (start..start + 200)
            .map(|ms| profile.join(format!("clipstore.corrupt-{ms}.sqlite3")))
            .collect();
        for path in &taken {
            std::fs::write(path, b"earlier").unwrap();
        }
        let aside = super::preserve_aside(&profile, &db).unwrap();
        for path in &taken {
            assert_eq!(std::fs::read(path).unwrap(), b"earlier", "{path:?}");
        }
        assert!(!taken.contains(&aside));
        assert!(aside.to_string_lossy().contains(".corrupt-"));
        assert_eq!(std::fs::read(&aside).unwrap(), b"damaged");
        let wal = PathBuf::from(format!("{}-wal", aside.display()));
        assert_eq!(std::fs::read(wal).unwrap(), b"damaged wal");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&aside).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn blob_directory_sync_failure_fails_the_insert_without_leftovers() {
        let profile = unique_dir("blob-dir-sync");
        let store = Store::open(&profile).unwrap();
        let clip = sample_clip(Uuid::now_v7(), "big", "big", 17);
        let payloads = [("image/png".to_string(), vec![5_u8; super::INLINE_LIMIT + 1])];
        super::FAIL_DIR_SYNC.set(true);
        let result = store.insert_clip(&clip, &payloads);
        super::FAIL_DIR_SYNC.set(false);
        let error = result.expect_err("an unsynced blob must not be committed");
        assert!(error.to_string().contains("injected"), "{error}");
        assert!(!store.contains_clip_id(clip.id).unwrap());
        for table in ["clips", "clip_payloads", "clip_blobs", "blob_intents"] {
            let rows: i64 = store
                .lock()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows, 0, "{table}");
        }
        assert_eq!(std::fs::read_dir(profile.join("blobs")).unwrap().count(), 0);
        store.insert_clip(&clip, &payloads).unwrap();
        assert!(store.contains_clip_id(clip.id).unwrap());
        drop(store);
        std::fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn blob_directory_sync_failure_fails_an_insert_that_reuses_a_blob() {
        let profile = unique_dir("blob-reuse-dir-sync");
        let store = Store::open(&profile).unwrap();
        let first = sample_clip(Uuid::now_v7(), "big", "big", 17);
        let image = ("image/png".to_string(), vec![5_u8; super::INLINE_LIMIT + 1]);
        let payloads = [image.clone()];
        store.insert_clip(&first, &payloads).unwrap();
        // The extra payload keeps dedupe from merging the two clips.
        let mut second = sample_clip(Uuid::now_v7(), "other", "other", 18);
        second.content_hash = String::new();
        super::FAIL_DIR_SYNC.set(true);
        let result = store.insert_clip(&second, &[image, ("text/html".into(), b"x".to_vec())]);
        super::FAIL_DIR_SYNC.set(false);
        let error = result.expect_err("a blob that may not be durable must not be committed");
        assert!(error.to_string().contains("injected"), "{error}");
        assert!(!store.contains_clip_id(second.id).unwrap());
        let (_, kept) = store.get_clip(first.id).unwrap().unwrap();
        assert_eq!(kept, payloads);
        assert_eq!(std::fs::read_dir(profile.join("blobs")).unwrap().count(), 1);
        drop(store);
        std::fs::remove_dir_all(&profile).unwrap();
    }

    const PLAIN: &str = "text/plain";
    const UTF8: &str = "text/plain;charset=utf-8";

    fn spelled(mimes: &[&str], bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        mimes
            .iter()
            .map(|mime| ((*mime).to_string(), bytes.to_vec()))
            .collect()
    }

    fn capture(store: &Store, payloads: &[(String, Vec<u8>)]) -> InsertOutcome {
        let mut clip = sample_clip(Uuid::now_v7(), "text", "text", 17);
        clip.content_hash = String::new();
        store.insert_clip(&clip, payloads).unwrap()
    }

    #[test]
    fn spellings_of_the_same_utf8_text_are_one_clip() {
        let spellings: [&[&str]; 3] = [&[PLAIN], &[UTF8], &[PLAIN, UTF8]];
        for (first, stored) in spellings.iter().enumerate() {
            for (second, copied) in spellings.iter().enumerate() {
                let profile = unique_dir("text-spelling");
                let store = Store::open(&profile).unwrap();
                let mut old = spelled(stored, "h\u{e9}llo".as_bytes());
                old.push(("text/html".into(), b"<p>same</p>".to_vec()));
                let mut new = spelled(copied, "h\u{e9}llo".as_bytes());
                new.push(("text/html".into(), b"<p>same</p>".to_vec()));
                let InsertOutcome::Inserted(id) = capture(&store, &old) else {
                    panic!("first capture");
                };
                assert!(store.contains_payloads(&new).unwrap(), "{first} {second}");
                assert_eq!(
                    store.capture_checkpoint(&new).unwrap().map(|c| c.id),
                    Some(id),
                    "{first} {second}"
                );
                assert_eq!(
                    capture(&store, &new),
                    InsertOutcome::MovedToTop(id),
                    "{first} {second}"
                );
                // The stored bytes and identity stay as first captured.
                let (clip, payloads) = store.get_clip(id).unwrap().unwrap();
                assert_eq!(payloads, old);
                assert_eq!(clip.content_hash, crate::hash::content_hash(&old));
            }
        }
    }

    #[test]
    fn other_text_and_non_utf8_bytes_get_no_alias() {
        let profile = unique_dir("text-no-alias");
        let store = Store::open(&profile).unwrap();
        capture(&store, &spelled(&[PLAIN], b"one"));
        let other = spelled(&[UTF8], b"two");
        assert!(!store.contains_payloads(&other).unwrap());
        assert!(matches!(
            capture(&store, &other),
            InsertOutcome::Inserted(_)
        ));
        // Latin-1 bytes are not known to mean the same under both names.
        capture(&store, &spelled(&[PLAIN], b"caf\xe9"));
        let latin = spelled(&[UTF8], b"caf\xe9");
        assert!(!store.contains_payloads(&latin).unwrap());
        assert!(matches!(
            capture(&store, &latin),
            InsertOutcome::Inserted(_)
        ));
        // Entries that disagree are not one text.
        let mixed = vec![
            (PLAIN.to_string(), b"one".to_vec()),
            (UTF8.to_string(), b"three".to_vec()),
        ];
        assert!(!store.contains_payloads(&mixed).unwrap());
        assert!(matches!(
            capture(&store, &mixed),
            InsertOutcome::Inserted(_)
        ));
    }

    #[test]
    fn a_legacy_row_matches_the_other_spelling_of_its_text() {
        let profile = unique_dir("text-spelling-legacy");
        let store = Store::open(&profile).unwrap();
        let mut clip = sample_clip(Uuid::now_v7(), "text", "text", 17);
        clip.content_hash = "0123456789abcdef".into();
        store
            .insert_clip(&clip, &spelled(&[PLAIN], b"old"))
            .unwrap();
        let new = spelled(&[UTF8], b"old");
        assert!(store.contains_payloads(&new).unwrap());
        assert_eq!(capture(&store, &new), InsertOutcome::MovedToTop(clip.id));
    }

    /// True corruption is preserved aside and reported.
    #[test]
    fn self_corruption_aside() {
        let profile = unique_dir("corrupt");
        let store = Store::open(&profile).unwrap();
        drop(store);
        let path = db_path(&profile);
        std::fs::write(&path, vec![0xFFu8; 4096]).unwrap();
        let err = Store::open(&profile).expect_err("corrupt DB must fail open");
        assert_eq!(err.code(), "corrupt");
        let mut asides = Vec::new();
        for e in std::fs::read_dir(&profile).unwrap().flatten() {
            if e.file_name().to_string_lossy().contains(".corrupt-") {
                asides.push(e.path());
            }
        }
        assert_eq!(asides.len(), 1);
        assert_eq!(std::fs::read(&asides[0]).unwrap(), vec![0xFFu8; 4096]);
    }

    /// Blob boundary, sha verification, dedupe, retention, purge, order, privacy.
    #[test]
    fn self_store_behaviors() {
        const KIB256: usize = 256 * 1024;
        let profile = unique_dir("behaviors");
        let store = Store::open(&profile).unwrap();
        let path = db_path(&profile);
        // Boundary: exactly 256 KiB inline.
        let small = sample_clip(Uuid::now_v7(), "small", "small", 1_700_000_001_000);
        let small_bytes = vec![b'a'; KIB256];
        let _ = store
            .insert_clip(&small, &[("text/plain".to_string(), small_bytes.clone())])
            .unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let (ext, key): (i64, Option<String>) = conn
            .query_row(
                "SELECT external, blob_key FROM clip_payloads WHERE clip_id=?1",
                [small.id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ext, 0);
        assert!(key.is_none());
        drop(conn);
        // 256 KiB + 1 external with blob file.
        let big = sample_clip(Uuid::now_v7(), "big", "big", 1_700_000_001_001);
        let big_bytes = vec![b'b'; KIB256 + 1];
        let _ = store
            .insert_clip(&big, &[("text/plain".to_string(), big_bytes.clone())])
            .unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let (ext_big, key_big): (i64, Option<String>) = conn
            .query_row(
                "SELECT external, blob_key FROM clip_payloads WHERE clip_id=?1",
                [big.id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ext_big, 1);
        let key_big = key_big.unwrap();
        assert!(profile.join("blobs").join(&key_big).exists());
        drop(conn);
        let (_, got_small) = store.get_clip(small.id).unwrap().unwrap();
        assert_eq!(got_small[0].1, small_bytes);
        let (_, got_big) = store.get_clip(big.id).unwrap().unwrap();
        assert_eq!(got_big[0].1, big_bytes);
        // Tamper is not readable.
        let blob = profile.join("blobs").join(&key_big);
        let mut raw = std::fs::read(&blob).unwrap();
        raw[0] ^= 0xFF;
        std::fs::write(&blob, raw).unwrap();
        match store.get_clip(big.id) {
            Err(_) | Ok(None) => {}
            Ok(Some(_)) => panic!("tampered blob must not read back"),
        }
        // Dedupe: same bytes move the first row to top.
        let first = sample_clip(Uuid::now_v7(), "first", "same-content", 1_700_000_002_000);
        let _ = store
            .insert_clip(&first, &text_payloads("same-content"))
            .unwrap();
        let other = sample_clip(Uuid::now_v7(), "other", "other", 1_700_000_002_001);
        let _ = store.insert_clip(&other, &text_payloads("other")).unwrap();
        let dupe = sample_clip(Uuid::now_v7(), "first", "same-content", 1_700_000_002_002);
        match store
            .insert_clip(&dupe, &text_payloads("same-content"))
            .unwrap()
        {
            InsertOutcome::MovedToTop(id) => assert_eq!(id, first.id),
            other => panic!("expected MovedToTop, got {other:?}"),
        }
        // Retention tested on a fresh profile below; purge here.
        let _ = store.soft_delete(other.id);
        assert!(!history_ids(&store).contains(&other.id));
        assert_eq!(store.purge_removed().unwrap(), 1);
        // Privacy skips create no rows and bump the counter.
        let conn = rusqlite::Connection::open(&path).unwrap();
        let before: i64 = conn
            .query_row("SELECT v FROM meta WHERE k='privacy_skips'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
            .parse()
            .unwrap();
        drop(conn);
        let rows_before = store.list_history(10_000, 0, true).unwrap().len();
        store.record_privacy_skip().unwrap();
        store.record_privacy_skip().unwrap();
        assert_eq!(
            store.list_history(10_000, 0, true).unwrap().len(),
            rows_before
        );
        let conn = rusqlite::Connection::open(&path).unwrap();
        let after: i64 = conn
            .query_row("SELECT v FROM meta WHERE k='privacy_skips'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(after, before + 2);
    }

    fn same_timestamp_clips(tag: &str) -> (TestDir, Store, [Uuid; 3]) {
        let profile = unique_dir(tag);
        let store = Store::open(&profile).unwrap();
        let ids = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
        assert!(ids[0] < ids[1] && ids[1] < ids[2]);
        for index in [1, 2, 0] {
            let text = format!("tie clip {index}");
            let clip = sample_clip(ids[index], &text, &text, 1_700_000_000_000);
            store.insert_clip(&clip, &text_payloads(&text)).unwrap();
        }
        (profile, store, ids)
    }

    #[test]
    fn same_timestamp_history_and_search_order() {
        let (profile, mut store, ids) = same_timestamp_clips("timestamp-history");
        let expected = vec![ids[2], ids[1], ids[0]];
        for include_removed in [false, true] {
            let listed = store.list_history(10, 0, include_removed).unwrap();
            assert_eq!(
                listed.iter().map(|clip| clip.id).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                store.list_history(1, 1, include_removed).unwrap()[0].id,
                ids[1]
            );
        }
        for branch in ["uri-fts", "uri-like", "plain-fts", "plain-like"] {
            store.fts = branch.ends_with("fts");
            if branch == "plain-fts" {
                store
                    .lock()
                    .execute_batch("ALTER TABLE uri_search RENAME TO legacy_uri_search")
                    .unwrap();
            }
            let found = store.search("tie").unwrap();
            assert_eq!(
                found.iter().map(|clip| clip.id).collect::<Vec<_>>(),
                expected,
                "{branch}"
            );
        }
        drop(store);
        let _ = std::fs::remove_dir_all(profile);
    }

    #[test]
    fn same_timestamp_retention_purges_oldest_id() {
        for byte_cap in [false, true] {
            let (profile, store, ids) = same_timestamp_clips("timestamp-retention");
            let limits = Limits {
                max_items: if byte_cap { u64::MAX } else { 2 },
                max_images: 0,
                max_store_bytes: if byte_cap { 20 } else { u64::MAX },
                max_age_days: 0,
            };
            assert_eq!(store.enforce_retention(&limits).unwrap(), 1);
            assert!(store.get_clip(ids[0]).unwrap().is_none(), "{byte_cap}");
            for id in &ids[1..] {
                assert!(store.get_clip(*id).unwrap().is_some(), "{byte_cap}");
            }
            drop(store);
            let _ = std::fs::remove_dir_all(profile);
        }
    }

    /// Pinned clips survive count-cap retention; oldest unpinned purges first.
    #[test]
    fn self_retention_pinned_exempt() {
        let profile = unique_dir("retention");
        let store = Store::open(&profile).unwrap();
        let mut pinned = sample_clip(Uuid::now_v7(), "pinned", "pinned", 1_700_000_003_000);
        pinned.pinned = true;
        let _ = store
            .insert_clip(&pinned, &text_payloads("pinned"))
            .unwrap();
        let mut oldest = Uuid::nil();
        for i in 0..5 {
            let c = sample_clip(
                Uuid::now_v7(),
                &format!("c{i}"),
                &format!("c{i}"),
                1_700_000_003_001 + i,
            );
            if i == 0 {
                oldest = c.id;
            }
            let t = format!("c{i}");
            let _ = store.insert_clip(&c, &text_payloads(&t)).unwrap();
        }
        let limits = Limits {
            max_items: 3,
            max_images: 0,
            max_store_bytes: u64::MAX,
            max_age_days: 0,
        };
        let _ = store.enforce_retention(&limits);
        let ids = history_ids(&store);
        assert!(ids.contains(&pinned.id));
        assert!(!ids.contains(&oldest));
        assert!(ids.len() <= 4);
    }

    /// List order, formats passthrough, and FTS/LIKE parity.
    #[test]
    fn self_list_search_parity() {
        let profile = unique_dir("search");
        let store = Store::open(&profile).unwrap();
        let body = "width independent quarterly report kiwi";
        for (i, width) in [20usize, 80, usize::MAX].iter().enumerate() {
            let preview: String = body.chars().take(*width).collect();
            let clip = sample_clip(
                Uuid::now_v7(),
                &preview,
                body,
                1_700_000_010_000 + i64::try_from(i).unwrap(),
            );
            let _ = store.insert_clip(&clip, &text_payloads(body)).unwrap();
        }
        let extra = sample_clip(
            Uuid::now_v7(),
            "unrelated",
            "unrelated zebra",
            1_700_000_010_010,
        );
        let _ = store
            .insert_clip(&extra, &text_payloads("unrelated zebra"))
            .unwrap();
        for q in ["kiwi", "quarterly", "report", "zebra", "missing-token-xyz"] {
            let fts: HashSet<Uuid> = store.search(q).unwrap().iter().map(|c| c.id).collect();
            let like: HashSet<Uuid> = store
                .list_history(10_000, 0, false)
                .unwrap()
                .iter()
                .filter(|c| c.search_text.to_lowercase().contains(&q.to_lowercase()))
                .map(|c| c.id)
                .collect();
            assert_eq!(fts, like, "parity for {q:?}");
        }
        // Identical payloads dedupe per D-F10, so one row answers `kiwi`.
        assert_eq!(store.search("kiwi").unwrap().len(), 1);
        // Formats passthrough incl. native mime.
        let new = sample_clip(Uuid::now_v7(), "new", "new", 1_700_000_011_000);
        let payloads = vec![
            ("text/plain;charset=utf-8".to_string(), b"new".to_vec()),
            ("x-os/win:HTML Format".to_string(), b"native".to_vec()),
        ];
        let _ = store.insert_clip(&new, &payloads).unwrap();
        let list = store.list_history(10, 0, false).unwrap();
        assert_eq!(list[0].id, new.id);
        assert!(list[0]
            .formats
            .contains(&"x-os/win:HTML Format".to_string()));
        store.integrity_full().unwrap();
    }

    /// Metadata preparation stays constant while result and MIME order survive every branch.
    #[test]
    #[allow(clippy::too_many_lines)] // One fixture compares history and all search branches.
    fn list_search_reuses_metadata_statements() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        use std::sync::Arc;

        let profile = unique_dir("search-metadata-reuse");
        let mut store = Store::open(&profile).unwrap();
        let single = sample_clip(Uuid::now_v7(), "single", "reuse single", 10);
        store
            .insert_clip(&single, &text_payloads("single"))
            .unwrap();
        let multi = sample_clip(Uuid::now_v7(), "multi", "reuse multi", 20);
        let formats = vec!["x-os/win:HTML Format".to_string(), "text/plain".to_string()];
        store
            .insert_clip(
                &multi,
                &[
                    (formats[0].clone(), b"native".to_vec()),
                    (formats[1].clone(), b"multi".to_vec()),
                ],
            )
            .unwrap();
        let stub = sample_clip(Uuid::now_v7(), "stub", "reuse stub", 30);
        store.insert_metadata_capture(&stub).unwrap();
        let removed = sample_clip(Uuid::now_v7(), "removed", "reuse removed", 40);
        store
            .insert_clip(&removed, &text_payloads("removed"))
            .unwrap();
        // Flagged only, so that the row keeps payloads to be corrupted below.
        store
            .lock()
            .execute(
                "UPDATE clips SET removed=1 WHERE id=?1",
                [removed.id.to_string()],
            )
            .unwrap();
        let expected = vec![
            (stub.id, vec![]),
            (multi.id, formats),
            (single.id, single.formats.clone()),
        ];
        let mime_prepares = Arc::new(AtomicU64::new(0));
        let clip_prepares = Arc::new(AtomicU64::new(0));
        let mime_seen = Arc::clone(&mime_prepares);
        let clip_seen = Arc::clone(&clip_prepares);
        store
            .lock()
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if let AuthAction::Read {
                    table_name,
                    column_name,
                } = ctx.action
                {
                    if table_name == "clip_payloads" {
                        assert!(
                            column_name != "data" && column_name != "blob_key",
                            "metadata read payload storage"
                        );
                        if column_name == "mime" {
                            mime_seen.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    if table_name == "clips" && column_name == "preview" {
                        clip_seen.fetch_add(1, Ordering::SeqCst);
                    }
                }
                Authorization::Allow
            }))
            .unwrap();
        let snapshot = |clips: Vec<Clip>| {
            clips
                .into_iter()
                .map(|c| (c.id, c.formats))
                .collect::<Vec<_>>()
        };
        let listed = snapshot(store.list_history(10, 0, false).unwrap());
        assert_eq!(listed, expected);
        assert_eq!(
            mime_prepares.swap(0, Ordering::SeqCst),
            1,
            "history MIME preparations"
        );
        assert_eq!(
            snapshot(store.list_history(1, 1, false).unwrap()),
            expected[1..2]
        );
        let mut all = vec![(removed.id, removed.formats.clone())];
        all.extend(expected.clone());
        assert_eq!(snapshot(store.list_history(10, 0, true).unwrap()), all);
        for branch in ["uri-fts", "uri-like", "plain-fts", "plain-like"] {
            store.fts = branch.ends_with("fts");
            if branch == "plain-fts" {
                store
                    .lock()
                    .execute_batch("ALTER TABLE uri_search RENAME TO legacy_uri_search")
                    .unwrap();
            }
            mime_prepares.store(0, Ordering::SeqCst);
            clip_prepares.store(0, Ordering::SeqCst);
            assert_eq!(
                snapshot(store.search("reuse").unwrap()),
                expected,
                "{branch}"
            );
            assert_eq!(
                mime_prepares.load(Ordering::SeqCst),
                1,
                "{branch} MIME preparations"
            );
            // Bound LIMIT/LIKE queries may be automatically recompiled by SQLite.
            // Count only the optimized URI FTS lookup, which has neither clause.
            if branch == "uri-fts" {
                assert_eq!(
                    clip_prepares.load(Ordering::SeqCst),
                    1,
                    "{branch} clip preparations"
                );
            }
            mime_prepares.store(0, Ordering::SeqCst);
            assert_eq!(store.search("absent").unwrap(), [] as [Clip; 0]);
            assert_eq!(
                mime_prepares.load(Ordering::SeqCst),
                0,
                "{branch} empty result"
            );
        }
        store
            .lock()
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        // Unselected corrupt MIME metadata must not affect reads; selected corruption must fail.
        store
            .lock()
            .execute(
                "UPDATE clip_payloads SET mime=x'00' WHERE clip_id=?1",
                [removed.id.to_string()],
            )
            .unwrap();
        assert_eq!(snapshot(store.search("reuse").unwrap()), expected);
        store
            .lock()
            .execute(
                "UPDATE clip_payloads SET mime=x'00' WHERE clip_id=?1",
                [single.id.to_string()],
            )
            .unwrap();
        assert!(store.search("reuse").is_err());
        assert!(store.list_history(10, 0, false).is_err());
        assert_eq!(store.list_history(0, 0, false).unwrap(), [] as [Clip; 0]);
        drop(store);
        let _ = std::fs::remove_dir_all(profile);
    }

    /// Selected metadata stays ordered and isolated across multiple SQL batches.
    #[test]
    #[allow(clippy::too_many_lines)] // Shared fixture exercises both batches and selected corruption.
    fn list_search_metadata_batch_boundaries() {
        let profile = unique_dir("search-metadata-batches");
        let mut store = Store::open(&profile).unwrap();
        // More live hits than one batch, with timestamps independent of insertion order.
        let count = 131;
        let mut expected = Vec::new();
        let mut removed_id = Uuid::nil();
        for index in 0..count {
            let clip = sample_clip(
                Uuid::now_v7(),
                "batch",
                "batch selected",
                (index * 37) % count,
            );
            let formats = match index % 3 {
                0 => Vec::new(),
                1 => vec!["text/plain".to_string()],
                _ => vec!["x-os/win:HTML Format".to_string(), "text/plain".to_string()],
            };
            if formats.is_empty() {
                store.insert_metadata_capture(&clip).unwrap();
            } else {
                let payloads = formats
                    .iter()
                    .map(|mime| (mime.clone(), format!("{mime}-{index}").into_bytes()))
                    .collect::<Vec<_>>();
                store.insert_clip(&clip, &payloads).unwrap();
            }
            if index == 1 {
                store.soft_delete(clip.id).unwrap();
                removed_id = clip.id;
            } else {
                expected.push((clip.last_used_ms, clip.id, formats));
            }
        }
        expected.sort_by_key(|(time, _, _)| std::cmp::Reverse(*time));
        let expected = expected
            .into_iter()
            .map(|(_, id, formats)| (id, formats))
            .collect::<Vec<_>>();
        let unselected = sample_clip(Uuid::now_v7(), "other", "unrelated", -1);
        store
            .insert_clip(&unselected, &text_payloads("unrelated"))
            .unwrap();
        for id in [unselected.id, removed_id] {
            store
                .lock()
                .execute(
                    "UPDATE clips SET preview=x'00' WHERE id=?1",
                    [id.to_string()],
                )
                .unwrap();
            store
                .lock()
                .execute(
                    "UPDATE clip_payloads SET mime=x'00' WHERE clip_id=?1",
                    [id.to_string()],
                )
                .unwrap();
        }
        let snapshot = |clips: Vec<Clip>| {
            clips
                .into_iter()
                .map(|c| (c.id, c.formats))
                .collect::<Vec<_>>()
        };
        let limit = u64::try_from(expected.len()).unwrap();
        assert_eq!(
            snapshot(store.list_history(limit, 0, false).unwrap()),
            expected
        );
        assert_eq!(
            snapshot(store.list_history(limit - 2, 1, false).unwrap()),
            expected[1..expected.len() - 1]
        );
        for fts in [true, false] {
            store.fts = fts;
            assert_eq!(
                snapshot(store.search("batch selected").unwrap()),
                expected,
                "FTS={fts}"
            );
        }
        // Corruption in a selected tail batch must still propagate to the caller.
        let tail_id = expected[super::METADATA_BATCH_SIZE..]
            .iter()
            .find(|(_, formats)| formats.len() == 1)
            .unwrap()
            .0;
        store
            .lock()
            .execute(
                "UPDATE clip_payloads SET mime=x'00' WHERE clip_id=?1",
                [tail_id.to_string()],
            )
            .unwrap();
        assert!(store.search("batch selected").is_err());
        assert!(store.list_history(limit, 0, false).is_err());
        assert_eq!(store.search("absent").unwrap(), [] as [Clip; 0]);
        drop(store);
        let _ = std::fs::remove_dir_all(profile);
    }

    /// Backup roundtrip with an external blob; source untouched.
    #[cfg(unix)]
    #[test]
    fn a_backup_is_private_and_replaces_the_old_file_only_when_whole() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        struct TestDir(PathBuf);
        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let dir = TestDir(std::env::temp_dir().join(format!("cm-bk-mode-{}", std::process::id())));
        fs::create_dir_all(&dir.0).unwrap();
        let store = Store::open(&dir.0.join("profile")).unwrap();
        let target = dir.0.join("backup.zip");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        // A second name of the old file shows whether it was written over.
        fs::hard_link(&target, dir.0.join("old")).unwrap();
        store.backup_zip(&target).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("old")).unwrap(), "old");
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn self_backup_restore_roundtrip() {
        const KIB256: usize = 256 * 1024;
        let src = unique_dir("backup-src");
        let store = Store::open(&src).unwrap();
        let inline = sample_clip(Uuid::now_v7(), "inline", "inline backup", 1_700_000_006_000);
        let inline_p = text_payloads("inline backup body");
        let _ = store.insert_clip(&inline, &inline_p).unwrap();
        let big = sample_clip(Uuid::now_v7(), "big", "external backup", 1_700_000_006_001);
        let big_p = vec![("image/png".to_string(), vec![7u8; KIB256 + 64])];
        let _ = store.insert_clip(&big, &big_p).unwrap();
        let zip_path = src.join("backup.zip");
        store.backup_zip(&zip_path).unwrap();
        assert!(zip_path.exists());
        let dst = unique_dir("backup-dst");
        Store::restore_zip(&zip_path, &dst).unwrap();
        let restored = Store::open(&dst).unwrap();
        for (clip, payloads) in [(&inline, &inline_p), (&big, &big_p)] {
            let (_, got) = restored
                .get_clip(clip.id)
                .unwrap()
                .unwrap_or_else(|| panic!("missing {}", clip.id));
            assert_eq!(got.len(), payloads.len());
            for ((em, eb), (am, ab)) in payloads.iter().zip(got.iter()) {
                assert_eq!(em, am);
                assert_eq!(eb, ab);
            }
        }
        assert_eq!(history_ids(&store).len(), 2);
    }

    #[test]
    fn restore_keeps_the_old_data_when_the_profile_sync_fails() {
        let src = unique_dir("sync-fail-src");
        let dst = unique_dir("sync-fail-dst");
        let zip_path = src.join("backup.zip");
        Store::open(&src).unwrap().backup_zip(&zip_path).unwrap();
        Store::open(&dst).unwrap().close().unwrap();

        let prepared = Store::prepare_restore(&zip_path, &dst).unwrap();
        let stage = prepared.stage_root().to_path_buf();
        super::RESTORE_FAULTS
            .with(|faults| *faults.borrow_mut() = vec![super::RestoreFault::ProfileSync]);
        prepared.install_and_open().unwrap().close().unwrap();
        assert!(stage.join("old/clipstore.sqlite3").is_file());
        assert!(!stage.join(super::RESTORE_DONE_NAME).exists());
        Store::open(&dst).unwrap().close().unwrap();
        assert!(stage.join("old/clipstore.sqlite3").is_file());
    }

    /// Restore rejects traversal, symlink, and bad-manifest fixtures.
    #[test]
    fn self_restore_rejections() {
        let profile = unique_dir("restore-rej");
        let store = Store::open(&profile).unwrap();
        let keep = sample_clip(Uuid::now_v7(), "keep", "keep", 1_700_000_009_000);
        let _ = store.insert_clip(&keep, &text_payloads("keep")).unwrap();
        drop(store);
        let evil_dir = unique_dir("restore-evil");
        let evil = evil_dir.join("evil.zip");
        {
            let file = std::fs::File::create(&evil).unwrap();
            let mut w = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("../evil.txt", opts).unwrap();
            std::io::Write::write_all(&mut w, b"escape").unwrap();
            w.start_file("manifest.toml", opts).unwrap();
            std::io::Write::write_all(&mut w, b"schema_version = 1").unwrap();
            w.finish().unwrap();
        }
        assert!(Store::restore_zip(&evil, &profile).is_err());
        let bad_dir = unique_dir("restore-bad");
        let bad = bad_dir.join("bad.zip");
        {
            let file = std::fs::File::create(&bad).unwrap();
            let mut w = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("manifest.toml", opts).unwrap();
            std::io::Write::write_all(&mut w, b"schema_version = 999\nchecksum = \"deadbeef\"")
                .unwrap();
            w.finish().unwrap();
        }
        assert!(Store::restore_zip(&bad, &profile).is_err());
        let store2 = Store::open(&profile).unwrap();
        assert_eq!(history_ids(&store2), vec![keep.id]);
    }

    /// GC quarantines planted orphans and reports dangling rows.
    #[test]
    fn self_gc_quarantine() {
        const KIB256: usize = 256 * 1024;
        let profile = unique_dir("gc");
        let store = Store::open(&profile).unwrap();
        let live = sample_clip(Uuid::now_v7(), "live", "live", 1_700_000_008_000);
        let _ = store
            .insert_clip(&live, &[("image/png".to_string(), vec![9u8; KIB256 + 8])])
            .unwrap();
        let orphan_bytes = b"orphan-fixture-bytes".to_vec();
        std::fs::write(profile.join("blobs").join("planted-orphan"), &orphan_bytes).unwrap();
        let path = profile.join("clipstore.sqlite3");
        let conn = rusqlite::Connection::open(&path).unwrap();
        let key: String = conn
            .query_row(
                "SELECT blob_key FROM clip_payloads WHERE clip_id=?1",
                [live.id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        drop(conn);
        std::fs::remove_file(profile.join("blobs").join(&key)).unwrap();
        let _report = store.gc_blobs(1_700_000_008_100);
        assert!(!profile.join("blobs").join("planted-orphan").exists());
        let mut found = false;
        let mut stack = vec![profile.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if std::fs::read(&p).unwrap() == orphan_bytes {
                    assert!(p.to_string_lossy().contains("orphan-"));
                    found = true;
                }
            }
        }
        assert!(found, "orphan bytes must survive in quarantine");
        assert!(history_ids(&store).contains(&live.id));
    }

    /// Concurrent writers and readers share one profile via WAL.
    #[test]
    fn self_concurrent_burst() {
        let profile = unique_dir("burst");
        let writers = 4usize;
        let per_writer = 10usize;
        let readers = 2usize;
        let start = Barrier::new(writers + readers);
        // SQLite queues nobody for its write lock: with commits that wait for a
        // loaded disk, one writer can lose every turn for the whole busy
        // timeout. Without the syncs the lock is held too briefly for that.
        // Creating the store syncs as well, so a concurrent first open may
        // give up on the lock and is tried again; any other failure is a bug.
        let open = || {
            for _ in 0..4 {
                match Store::open(profile.as_ref()) {
                    Err(error) if error.to_string().contains("database is locked") => {}
                    result => return result.expect("open"),
                }
            }
            Store::open(profile.as_ref()).expect("open")
        };
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            let open = &open;
            let start = &start;
            for w in 0..writers {
                handles.push(s.spawn(move || {
                    start.wait();
                    let store = open();
                    store
                        .lock()
                        .execute_batch("PRAGMA synchronous=OFF")
                        .unwrap();
                    for i in 0..per_writer {
                        let text = format!("w{w}-i{i}-unique-padding-{}", Uuid::now_v7());
                        let at = 1_700_000_007_000 + i64::try_from(w * per_writer + i).unwrap();
                        let clip = sample_clip(Uuid::now_v7(), &text, &text, at);
                        store
                            .insert_clip(&clip, &text_payloads(&text))
                            .expect("burst insert");
                    }
                }));
            }
            for _ in 0..readers {
                handles.push(s.spawn(|| {
                    start.wait();
                    let store = open();
                    let mut seen = 0usize;
                    for _ in 0..(writers * per_writer) {
                        let rows = store.list_history(10_000, 0, false).expect("read");
                        assert!(rows.len() >= seen);
                        seen = rows.len();
                        if seen == writers * per_writer {
                            break;
                        }
                    }
                }));
            }
            for h in handles {
                h.join().expect("thread");
            }
        });
        let store = Store::open(&profile).unwrap();
        assert_eq!(history_ids(&store).len(), writers * per_writer);
    }
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod restore_tests;

#[cfg(test)]
#[path = "encrypted_tests.rs"]
mod encrypted_tests;
