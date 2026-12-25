//! Reading the database `ArsClip` 5.41 keeps (`clipdatabase\clips<name>.dat`,
//! `SQLite`). Import only; the file is hostile until checked.
//!
//! `SQLite` only ever opens a copy in a private temporary folder, read-only,
//! so that nothing is written beside the user's file. The database keeps
//! deleted text in its free pages, so the copy is removed as soon as it has
//! been read and never goes near the profile.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Seek, Write as _};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use super::record::{
    Cap, DecodeError, Decoded, HistoryRecord, PermanentRecord, Record, MAX_ENTRY_BYTES,
    MAX_LINE_BYTES, MAX_NAME_CHARS, MAX_PERMANENT_BYTES, MAX_RECORDS, MAX_TOTAL_BYTES,
};
use super::source::{Item, ItemDigest};
use super::TransferError;
use crate::store::check_zip_entry;
use crate::temp_folder::TempFolder;

/// The first bytes of every `SQLite` database.
pub(super) const HEADER: &[u8; 16] = b"SQLite format 3\0";
/// The folder of the program folder that holds the database.
const DATA_DIR: &str = "clipdatabase";
/// The only version a sample was seen of.
const KNOWN_VERSION: i64 = 6;
/// Most entries of a zipped program folder.
const MAX_ZIP_ENTRIES: usize = 10_000;
/// Most databases an error names, and how much of each name.
const NAMES_SHOWN: usize = 10;
const NAME_CHARS_SHOWN: usize = 200;
/// Longest group name fetched; a longer one is over the cap in any case.
const MAX_NAME_BYTES: usize = MAX_NAME_CHARS * 4;
/// Longest menu caption fetched; past it the name comes from the text.
const MAX_CAPTION_BYTES: usize = 64 * 1024;
/// Largest content of a permanent clip: its text may be UTF-16.
const MAX_PERMANENT_STORED: usize = MAX_PERMANENT_BYTES * 2 + 2;
/// How much is copied, and how many rows are looked at, between two places
/// where the import can be cancelled.
const COPY_CHUNK: usize = 1024 * 1024;
const ROWS_BETWEEN: usize = 1000;

/// `CLIP_PINNED`.
const PINNED: i64 = 2;
const REMOVED: i64 = 3;
const PERMANENT: i64 = 4;

const DAMAGED: TransferError = TransferError::BadFile("the database is damaged");
const NO_COLUMN: TransferError = TransferError::BadFile("the database lacks a needed column");
const TOO_LARGE: TransferError = TransferError::BadFile("the file is too large");

type Each<'a> = dyn FnMut(ItemDigest, Item) -> Result<(), TransferError> + 'a;

#[allow(clippy::needless_pass_by_value)] // passed to `map_err`
fn damaged(_: rusqlite::Error) -> TransferError {
    DAMAGED
}

/// A place to cancel; see [`Item::Blank`].
fn pause(each: &mut Each<'_>) -> Result<(), TransferError> {
    each(ItemDigest::default(), Item::Blank)
}

/// The folder of the copy.
struct Scratch(TempFolder);

impl Scratch {
    fn new() -> Result<Self, TransferError> {
        let prefix = format!("cm-arsclip-{}-", std::process::id());
        Ok(Self(TempFolder::new(&prefix)?))
    }

    /// Copy `input`, of at most `cap` bytes, into the folder.
    fn copy(
        &self,
        input: impl Read,
        cap: u64,
        each: &mut Each<'_>,
    ) -> Result<PathBuf, TransferError> {
        let path = self.0.path().join("clips.db");
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        let mut input = input.take(cap.saturating_add(1));
        let mut chunk = vec![0; COPY_CHUNK];
        let mut copied = 0;
        loop {
            pause(each)?;
            let read = match input.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            copied += read as u64;
            if copied > cap {
                return Err(TOO_LARGE);
            }
            file.write_all(&chunk[..read])?;
        }
        Ok(path)
    }
}

/// When `path` was last written: no clip in it is newer.
fn written_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(i64::MAX, |d| {
            i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Said when a `-wal` file holds rows: only the database itself is read.
fn say_wal(each: &mut Each<'_>) -> Result<(), TransferError> {
    let message = "ArsClip may still be open: clips waiting in its -wal file are not imported; \
                   close ArsClip and check again"
        .to_string();
    let digest = digest(&[b"message", message.as_bytes()]);
    each(digest, Item::Message(message))
}

/// Read the database file at `path`.
pub(super) fn read_file(path: &Path, each: &mut Each<'_>) -> Result<(), TransferError> {
    let scratch = Scratch::new()?;
    let copy = scratch.copy(File::open(path)?, MAX_ENTRY_BYTES, each)?;
    read_database(&copy, written_ms(path), each)?;
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    if std::fs::metadata(wal).is_ok_and(|m| m.len() > 0) {
        say_wal(each)?;
    }
    Ok(())
}

/// Whether a file of this name is the database `ArsClip` uses, rather than
/// another one kept beside it.
fn usual_name(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let base = base.to_ascii_lowercase();
    base.starts_with("clips")
        && Path::new(&base)
            .extension()
            .is_some_and(|extension| extension == "dat")
}

/// The one database among `found`, `None` when there is none.
fn only<T>(mut found: Vec<(String, T)>) -> Result<Option<T>, TransferError> {
    if found.iter().any(|(name, _)| usual_name(name)) {
        found.retain(|(name, _)| usual_name(name));
    }
    if found.len() > 1 {
        let mut names: Vec<String> = found
            .iter()
            .map(|(name, _)| {
                let name = name.chars().take(NAME_CHARS_SHOWN);
                name.map(|c| if c.is_control() { ' ' } else { c }).collect()
            })
            .collect();
        names.sort();
        if names.len() > NAMES_SHOWN {
            names.truncate(NAMES_SHOWN);
            names.push("...".to_string());
        }
        return Err(TransferError::SeveralDatabases(names.join(", ")));
    }
    Ok(found.pop().map(|(_, one)| one))
}

fn has_header(mut input: impl Read) -> bool {
    let mut start = [0; HEADER.len()];
    input.read_exact(&mut start).is_ok() && &start == HEADER
}

/// Read the database of the program folder `dir`, or of its data folder.
pub(super) fn read_folder(dir: &Path, each: &mut Each<'_>) -> Result<(), TransferError> {
    let data = dir.join(DATA_DIR);
    let data = if data.is_dir() { data } else { dir.into() };
    let mut found = Vec::new();
    for entry in std::fs::read_dir(data)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Asked first: opening a pipe would wait for its writer.
        if usual_name(&name)
            && std::fs::metadata(&path).is_ok_and(|m| m.is_file())
            && File::open(&path).is_ok_and(has_header)
        {
            found.push((name, path));
        }
    }
    let path = only(found)?.ok_or(TransferError::NotAnExport)?;
    read_file(&path, each)
}

/// Read the database of a zipped program folder. `false` when the archive at
/// `path` holds no database. Only that entry is unpacked.
pub(super) fn read_zip<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    path: &Path,
    each: &mut Each<'_>,
) -> Result<bool, TransferError> {
    const BROKEN: TransferError = TransferError::BadFile("the archive is damaged");
    if zip.len() > MAX_ZIP_ENTRIES {
        return Ok(false);
    }
    let mut total = 0;
    let mut found = Vec::new();
    let mut wals = Vec::new();
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|_| BROKEN)?;
        check_zip_entry(&entry, &mut total)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|_| BROKEN)?.into_owned();
        if entry.size() > 0 && name.to_ascii_lowercase().ends_with("-wal") {
            wals.push(name.to_ascii_lowercase());
        }
        if has_header(entry) {
            found.push((name, index));
        }
    }
    let Some(index) = only(found)? else {
        return Ok(false);
    };
    let scratch = Scratch::new()?;
    let entry = zip.by_index(index).map_err(|_| BROKEN)?;
    let wal = format!("{}-wal", entry.name().map_err(|_| BROKEN)?).to_ascii_lowercase();
    // The declared size was checked above; hold the content to it.
    let declared = entry.size();
    let copy = scratch.copy(entry, declared, each)?;
    read_database(&copy, written_ms(path), each)?;
    if wals.contains(&wal) {
        say_wal(each)?;
    }
    Ok(true)
}

/// `path` as a URI that opens it unchangeable.
fn uri(path: &Path) -> String {
    #[cfg(unix)]
    let raw = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec();
    #[cfg(not(unix))]
    let raw = path.to_string_lossy().replace('\\', "/").into_bytes();
    let mut uri = String::from("file://");
    if raw.first() != Some(&b'/') {
        uri.push('/');
    }
    for byte in raw {
        if byte.is_ascii_alphanumeric() || b"/:._-~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    uri
}

fn open(path: &Path) -> Result<Connection, TransferError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(uri(path), flags).map_err(damaged)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA cell_size_check=ON; PRAGMA mmap_size=0;")
        .map_err(damaged)?;
    Ok(db)
}

/// Whether `name` is a table with rows of its own, not a view or a virtual
/// table; `None` when nothing has that name.
fn real_table(db: &Connection, name: &str) -> Result<Option<bool>, TransferError> {
    db.query_row(
        "SELECT type='table' AND rootpage>0 FROM sqlite_schema \
         WHERE name=?1 COLLATE NOCASE AND type IN ('table','view')",
        params![name],
        |row| row.get::<_, Option<bool>>(0),
    )
    .optional()
    .map(|found| found.map(|real| real == Some(true)))
    .map_err(damaged)
}

/// Whether `table` stores all of `columns`; a computed one does not count.
fn has_columns(db: &Connection, table: &str, columns: &[&str]) -> Result<bool, TransferError> {
    let mut stmt = db
        .prepare("SELECT 1 FROM pragma_table_xinfo(?1) WHERE name=?2 COLLATE NOCASE AND hidden=0")
        .map_err(damaged)?;
    for column in columns {
        if !stmt.exists(params![table, column]).map_err(damaged)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn check_schema(db: &Connection) -> Result<(), TransferError> {
    let tables: [(&str, &[&str]); 2] = [
        (
            "CLIPS",
            &[
                "CLIP_PINNED",
                "CLIP_LOCATION",
                "CLIP_FORMAT",
                "CLIP_TIMESTAMP",
                "CLIP_PLAINTEXT",
                "CLIP_MENUCAPTION",
                "CLIP_CLIP",
                "CLIP_INDEX",
            ],
        ),
        ("PERMGROUPS", &["PERMGROUPS_INDEX", "PERMGROUPS_LOCATION"]),
    ];
    let found = [real_table(db, tables[0].0)?, real_table(db, tables[1].0)?];
    if found == [None, None] {
        return Err(TransferError::NotAnExport);
    }
    if found != [Some(true), Some(true)] {
        return Err(TransferError::BadFile("the database lacks a needed table"));
    }
    for (table, columns) in tables {
        if !has_columns(db, table, columns)? {
            return Err(NO_COLUMN);
        }
        // It would hide the row's own number, which rows are fetched by.
        if has_columns(db, table, &["_rowid_"])? {
            return Err(TransferError::BadFile(
                "the database has an unexpected column",
            ));
        }
    }
    Ok(())
}

fn version(db: &Connection) -> Result<Option<i64>, TransferError> {
    if real_table(db, "INFO")? != Some(true) || !has_columns(db, "INFO", &["INFO_VERSION"])? {
        return Ok(None);
    }
    db.query_row(
        "SELECT CAST(INFO_VERSION AS INTEGER) FROM INFO LIMIT 1",
        [],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
    .map_err(damaged)
}

fn has_hotkeys(db: &Connection) -> Result<bool, TransferError> {
    for table in ["HOTKEY", "HOTKEY2"] {
        if real_table(db, table)? == Some(true)
            && db
                .prepare(&format!("SELECT 1 FROM {table} LIMIT 1"))
                .and_then(|mut stmt| stmt.exists([]))
                .map_err(damaged)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sql(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A column read as text or bytes, when it is within its cap.
fn bytes(value: ValueRef<'_>) -> Option<&[u8]> {
    match value {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(bytes),
        _ => None,
    }
}

/// Where a row stands, without its content.
struct Place {
    row: i64,
    state: i64,
    /// `None`: a location over the name cap.
    location: Option<String>,
    index: i64,
    /// The time the row holds, then the time it is stored as used.
    own_ms: Option<i64>,
    used_ms: i64,
}

/// Every row that may be imported, in the order of its list.
fn places(db: &Connection, each: &mut Each<'_>) -> Result<Vec<Place>, TransferError> {
    // CLIP_TIMESTAMP is local time without a zone.
    let mut stmt = db
        .prepare(
            "SELECT _rowid_, CAST(CLIP_PINNED AS INTEGER), \
             octet_length(CLIP_LOCATION) > ?1, \
             CASE WHEN octet_length(CLIP_LOCATION) <= ?1 THEN CAST(CLIP_LOCATION AS TEXT) END, \
             CAST(CLIP_INDEX AS INTEGER), \
             CASE WHEN octet_length(CLIP_TIMESTAMP) <= 40 \
             THEN CAST(strftime('%s', CLIP_TIMESTAMP, 'utc') AS INTEGER) END \
             FROM CLIPS WHERE CAST(CLIP_PINNED AS INTEGER) IN (1,2,4)",
        )
        .map_err(damaged)?;
    let mut rows = stmt.query(params![sql(MAX_NAME_BYTES)]).map_err(damaged)?;
    let mut places = Vec::new();
    while let Some(row) = rows.next().map_err(damaged)? {
        if places.len() >= MAX_RECORDS {
            return Err(TransferError::BadFile("too many records"));
        }
        if places.len() % ROWS_BETWEEN == 0 {
            pause(each)?;
        }
        let long: Option<bool> = row.get(2).map_err(damaged)?;
        let location = row.get_ref(3).map_err(damaged)?;
        let location = bytes(location).map(|b| String::from_utf8_lossy(b).into_owned());
        let seconds: Option<i64> = row.get(5).map_err(damaged)?;
        places.push(Place {
            row: row.get(0).map_err(damaged)?,
            state: row.get(1).map_err(damaged)?,
            location: (long != Some(true)).then(|| location.unwrap_or_default()),
            index: row.get::<_, Option<i64>>(4).map_err(damaged)?.unwrap_or(0),
            own_ms: seconds.map(|s| s.max(0).saturating_mul(1000)),
            used_ms: 0,
        });
    }
    places.sort_by(|a, b| {
        (a.state, &a.location, a.index, a.row).cmp(&(b.state, &b.location, b.index, b.row))
    });
    Ok(places)
}

/// Give the rows of one list, top first, times of use that keep their order:
/// each is used after the one below it, and before the one above.
fn set_times(list: &mut [Place], written_ms: i64) {
    let mut below = None;
    for place in list.iter_mut().rev() {
        let own = place.own_ms.unwrap_or(0);
        place.used_ms = below.map_or(own, |below: i64| own.max(below + 1));
        below = Some(place.used_ms);
    }
    // A time ahead of the clock would be cut to now by the import, and tie.
    let mut most = written_ms;
    for place in list {
        place.used_ms = place.used_ms.min(most);
        most = place.used_ms.saturating_sub(1);
    }
}

/// A row's content as it is imported.
struct Content {
    text: Option<String>,
    rich: Option<(&'static str, Vec<u8>)>,
}

fn utf16(bytes: &[u8]) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .take_while(|&unit| unit != 0);
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn without_nuls(mut bytes: &[u8]) -> &[u8] {
    while let [rest @ .., 0] = bytes {
        bytes = rest;
    }
    bytes
}

/// The fragment of a `CF_HTML` blob, or all of a malformed one, as the
/// Windows capture stores it.
fn html(raw: &[u8]) -> Vec<u8> {
    const MAX_HEADER_BYTES: usize = 64 * 1024;
    let prefix = &raw[..raw.len().min(MAX_HEADER_BYTES)];
    let header = match std::str::from_utf8(prefix) {
        Ok(header) => header,
        Err(error) => std::str::from_utf8(&prefix[..error.valid_up_to()]).unwrap_or_default(),
    };
    crate::cf_html::cf_html_fragment_range(header, raw.len())
        .ok()
        .map(|range| &raw[range])
        .filter(|fragment| std::str::from_utf8(fragment).is_ok())
        .unwrap_or(raw)
        .to_vec()
}

/// `None` for content that is not text, RTF or HTML. Registered formats have
/// other numbers on other computers, so those are told apart by content.
fn content(format: i64, clip: Option<&[u8]>, plain: Option<&[u8]>) -> Option<Content> {
    let plain = || plain.map(|p| String::from_utf8_lossy(without_nuls(p)).into_owned());
    let (text, rich) = match format {
        // CF_UNICODETEXT, CF_TEXT.
        13 => (clip.map(utf16).or_else(plain), None),
        1 => (plain(), None),
        _ => {
            let clip = without_nuls(clip?);
            let rich = if clip.starts_with(br"{\rtf") {
                ("text/rtf", clip.to_vec())
            } else if clip.starts_with(b"Version:") {
                ("text/html", html(clip))
            } else {
                return None;
            };
            (plain(), Some(rich))
        }
    };
    Some(Content { text, rich })
}

/// The content of one row, within its caps.
struct Fetched {
    format: i64,
    clip: Option<Vec<u8>>,
    plain: Option<Vec<u8>>,
    caption: Option<String>,
}

/// `Ok(None)` for content over `cap`. `total` counts what was fetched: rows
/// of a crafted file can share their content.
fn fetch(
    db: &Connection,
    row: i64,
    cap: usize,
    total: &mut u64,
) -> Result<Option<Fetched>, TransferError> {
    let mut stmt = db
        .prepare_cached(
            "SELECT CAST(CLIP_FORMAT AS INTEGER), \
             max(ifnull(octet_length(CLIP_CLIP),0), ifnull(octet_length(CLIP_PLAINTEXT),0)) > ?2, \
             CASE WHEN octet_length(CLIP_CLIP) <= ?2 THEN CLIP_CLIP END, \
             CASE WHEN octet_length(CLIP_PLAINTEXT) <= ?2 THEN CLIP_PLAINTEXT END, \
             CASE WHEN octet_length(CLIP_MENUCAPTION) <= ?3 THEN CLIP_MENUCAPTION END \
             FROM CLIPS WHERE _rowid_=?1",
        )
        .map_err(damaged)?;
    let mut rows = stmt
        .query(params![row, sql(cap), sql(MAX_CAPTION_BYTES)])
        .map_err(damaged)?;
    let row = rows.next().map_err(damaged)?.ok_or(DAMAGED)?;
    if row.get::<_, bool>(1).map_err(damaged)? {
        return Ok(None);
    }
    let mut column = |at| -> Result<Option<Vec<u8>>, TransferError> {
        let value = bytes(row.get_ref(at).map_err(damaged)?).map(<[u8]>::to_vec);
        *total += value.as_ref().map_or(0, |v| v.len() as u64);
        Ok(value)
    };
    let (clip, plain, caption) = (column(2)?, column(3)?, column(4)?);
    if *total > MAX_TOTAL_BYTES {
        return Err(TOO_LARGE);
    }
    Ok(Some(Fetched {
        format: row.get::<_, Option<i64>>(0).map_err(damaged)?.unwrap_or(0),
        clip,
        plain,
        caption: caption.map(|c| String::from_utf8_lossy(&c).into_owned()),
    }))
}

fn digest(parts: &[&[u8]]) -> ItemDigest {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn emit(each: &mut Each<'_>, digest: ItemDigest, record: Record) -> Result<(), TransferError> {
    let decoded = Decoded {
        record,
        unknown_fields: Vec::new(),
    };
    each(digest, Item::Record(Box::new(decoded)))
}

fn refuse(each: &mut Each<'_>, row: i64, cap: Cap) -> Result<(), TransferError> {
    each(
        digest(&[b"refused", &row.to_le_bytes()]),
        Item::Refused(DecodeError::OverCap(cap)),
    )
}

/// The group `ArsClip` shows nowhere: its clips are for hotkeys.
const SYSTEM_GROUP: &str = "_System";
/// The group whose clips are macros offered on a history clip.
const CLIP_MENU_GROUP: &str = "_Clip Menu";

/// Whether `ArsClip` runs a permanent clip of `group` as a macro.
fn is_macro(group: &str, text: &str) -> bool {
    let starts = |marker: &str| {
        text.get(..marker.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(marker))
    };
    group == CLIP_MENU_GROUP || starts("[KEYS]") || starts("[KEYS=\"IGNORENL\"]")
}

/// The user's own name for a permanent clip, else its first line.
fn name(caption: Option<&str>, text: &str) -> String {
    caption
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .or_else(|| text.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or_default()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect()
}

fn emit_group(each: &mut Each<'_>, name: String) -> Result<(), TransferError> {
    let digest = digest(&[b"group", name.as_bytes()]);
    let record = if name == SYSTEM_GROUP {
        Record::SystemGroup(name)
    } else {
        Record::Group(name)
    };
    emit(each, digest, record)
}

/// The group names, in their order, and where each one comes in it.
fn groups(db: &Connection, each: &mut Each<'_>) -> Result<BTreeMap<String, usize>, TransferError> {
    let mut stmt = db
        .prepare(
            "SELECT _rowid_, octet_length(PERMGROUPS_LOCATION) > ?1, \
             CASE WHEN octet_length(PERMGROUPS_LOCATION) <= ?1 \
             THEN CAST(PERMGROUPS_LOCATION AS TEXT) END \
             FROM PERMGROUPS ORDER BY CAST(PERMGROUPS_INDEX AS INTEGER), _rowid_ LIMIT ?2",
        )
        .map_err(damaged)?;
    let mut rows = stmt
        .query(params![sql(MAX_NAME_BYTES), sql(MAX_RECORDS + 1)])
        .map_err(damaged)?;
    let mut order = BTreeMap::new();
    while let Some(row) = rows.next().map_err(damaged)? {
        if row.get::<_, Option<bool>>(1).map_err(damaged)? == Some(true) {
            refuse(each, row.get(0).map_err(damaged)?, Cap::Name)?;
        } else if let Some(name) = bytes(row.get_ref(2).map_err(damaged)?) {
            let name = String::from_utf8_lossy(name).into_owned();
            let next = order.len();
            order.entry(name.clone()).or_insert(next);
            emit_group(each, name)?;
        }
    }
    Ok(order)
}

/// What the rows that are read add up to.
#[derive(Default)]
struct Tally {
    /// Rows of a kind that cannot be imported.
    skipped: u64,
    /// Permanent clips that are macros.
    macros: u64,
    /// Macros with commands that are not run as written.
    unrunnable: u64,
    /// Permanent clips of the hotkey-only group.
    hidden: u64,
    /// Bytes fetched.
    total: u64,
}

fn permanent_record(
    place: &Place,
    caption: Option<&str>,
    text: String,
    tally: &mut Tally,
    each: &mut Each<'_>,
) -> Result<(), TransferError> {
    let Some(group) = place.location.clone() else {
        return refuse(each, place.row, Cap::Name);
    };
    let name = name(caption, &text);
    let digest = digest(&[
        b"permanent",
        group.as_bytes(),
        name.as_bytes(),
        text.as_bytes(),
    ]);
    let is_macro = is_macro(&group, &text);
    if is_macro {
        tally.macros += 1;
        let program = clipmonger_macrolib::parse(&text);
        let clicked = group == CLIP_MENU_GROUP;
        tally.unrunnable +=
            u64::from(!program.warnings().is_empty() || program.refusal(clicked).is_some());
    }
    tally.hidden += u64::from(group == SYSTEM_GROUP);
    let record = PermanentRecord {
        group,
        name,
        hotkey: None,
        text,
        is_macro,
        js: None,
    };
    emit(each, digest, Record::Permanent(record))
}

fn history_record(
    place: &Place,
    content: Content,
    each: &mut Each<'_>,
) -> Result<(), TransferError> {
    let mut payloads = Vec::new();
    if let Some(text) = content.text {
        payloads.push(("text/plain;charset=utf-8".to_string(), text.into_bytes()));
    }
    if let Some((mime, bytes)) = content.rich {
        payloads.push((mime.to_string(), bytes));
    }
    let pinned = place.state == PINNED;
    let times = [place.own_ms.unwrap_or(-1), place.used_ms].map(i64::to_le_bytes);
    let mut parts: Vec<&[u8]> = vec![b"history", &times[0], &times[1]];
    parts.push(if pinned { b"pinned" } else { b"" });
    for (mime, bytes) in &payloads {
        parts.extend([mime.as_bytes(), bytes]);
    }
    let digest = digest(&parts);
    let record = HistoryRecord {
        created_ms: place.own_ms,
        used_ms: Some(place.used_ms),
        pinned,
        title: String::new(),
        payloads,
        source_app: None,
        source_os: Some("windows".to_string()),
    };
    emit(each, digest, Record::History(record))
}

/// The record of one row.
fn read_row(
    db: &Connection,
    place: &Place,
    tally: &mut Tally,
    each: &mut Each<'_>,
) -> Result<(), TransferError> {
    let permanent = place.state == PERMANENT;
    let (cap, over) = if permanent {
        (MAX_PERMANENT_STORED, Cap::Permanent)
    } else {
        (MAX_LINE_BYTES, Cap::Line)
    };
    let Some(fetched) = fetch(db, place.row, cap, &mut tally.total)? else {
        return refuse(each, place.row, over);
    };
    let found = content(
        fetched.format,
        fetched.clip.as_deref(),
        fetched.plain.as_deref(),
    );
    // Permanent clips are text only.
    let Some(mut found) = found.filter(|c| !permanent || c.text.is_some()) else {
        tally.skipped += 1;
        return Ok(());
    };
    if permanent {
        let text = found.text.take().unwrap_or_default();
        permanent_record(place, fetched.caption.as_deref(), text, tally, each)
    } else {
        history_record(place, found, each)
    }
}

/// Tell what of the database is not imported as it is.
fn report(db: &Connection, tally: &Tally, each: &mut Each<'_>) -> Result<(), TransferError> {
    let count = |filter: &str| -> Result<u64, TransferError> {
        let sql = format!("SELECT COUNT(*) FROM CLIPS WHERE {filter}");
        db.query_row(&sql, [], |r| r.get::<_, i64>(0))
            .map(|n| u64::try_from(n).unwrap_or(0))
            .map_err(damaged)
    };
    let removed = count(&format!("CAST(CLIP_PINNED AS INTEGER) = {REMOVED}"))?;
    let unknown = count("ifnull(CAST(CLIP_PINNED AS INTEGER), 0) NOT IN (1,2,3,4)")?;
    let mut messages = Vec::new();
    if version(db)? != Some(KNOWN_VERSION) {
        messages.push("this ArsClip database is of an untested version".to_string());
    }
    for (count, what) in [
        (removed, "removed in ArsClip and not imported"),
        (tally.skipped, "not text, RTF or HTML and skipped"),
        (tally.macros, "permanent clips imported as macros"),
        (
            tally.unrunnable,
            "macros using commands that Clipmonger does not run as written",
        ),
        (
            tally.hidden,
            "hotkey-only permanent clips imported without a hotkey",
        ),
    ] {
        if count > 0 {
            messages.push(format!("{what}: {count}"));
        }
    }
    if unknown > 0 {
        let digest = digest(&[b"unknown", &unknown.to_le_bytes()]);
        each(digest, Item::UnknownRecords(unknown))?;
    }
    if has_hotkeys(db)? {
        messages.push("ArsClip hotkeys are not imported".to_string());
    }
    for message in messages {
        let digest = digest(&[b"message", message.as_bytes()]);
        each(digest, Item::Message(message))?;
    }
    Ok(())
}

/// The rows of one database: groups, permanent clips, pinned history and then
/// history, so that of two clips alike the pinned one is kept. What is not
/// imported is told in messages at the end.
fn read_database(path: &Path, written_ms: i64, each: &mut Each<'_>) -> Result<(), TransferError> {
    let db = open(path)?;
    check_schema(&db)?;
    let order = groups(&db, each)?;

    let mut places = places(&db, each)?;
    for list in places.chunk_by_mut(|a, b| (a.state, &a.location) == (b.state, &b.location)) {
        set_times(list, written_ms);
    }
    // Permanent clips go in the order of their groups, unlisted ones last.
    places.sort_by_key(|p| match p.state {
        PERMANENT => (
            0,
            p.location
                .as_ref()
                .and_then(|l| order.get(l))
                .copied()
                .unwrap_or(usize::MAX),
        ),
        PINNED => (1, 0),
        _ => (2, 0),
    });

    // A group that is not in the list still hides its clips.
    let hidden = |p: &Place| p.state == PERMANENT && p.location.as_deref() == Some(SYSTEM_GROUP);
    if !order.contains_key(SYSTEM_GROUP) && places.iter().any(hidden) {
        emit_group(each, SYSTEM_GROUP.to_string())?;
    }

    let mut tally = Tally::default();
    for (read, place) in places.iter().enumerate() {
        // Rows that are skipped give no item to cancel at.
        if read % ROWS_BETWEEN == 0 {
            pause(each)?;
        }
        read_row(&db, place, &mut tally, each)?;
    }
    report(&db, &tally, each)
}
