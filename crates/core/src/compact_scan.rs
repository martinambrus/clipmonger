//! Bounded, snapshot-consistent indexed history scan. Registry operations hold
//! its mutex and never acquire the primary connection lock. Statements and blobs
//! stay inside the operation; the connection and partial row remain registry-owned.
use std::num::NonZeroUsize;
use std::time::Instant;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::compact_registry::{SnapshotError, SnapshotToken};
use super::Store;
use crate::search_matcher::{PartMatches, SearchMatcher, SearchMode, SearchPattern};
use crate::sql_text_stream::{TextColumn, TextCursor, TextStreamError};

const MAX_BYTES: usize = 64 * 1024;
const MAX_CANDIDATES: usize = 32;
const MAX_ROWS: usize = 50;
const MAX_OUTPUT: usize = 192 * 1024;
const PREVIEW_BYTES: usize = 4096;
// Metadata is bounded separately per touched matching candidate: at most 33
// rowids, 32 MIME reads of <=256 raw bytes and a <=128-byte hash read.
// With at most 32 candidates this is <=266,240 raw metadata bytes per step.
// SQLite page-cache and OS I/O are not bounded by this accounting.
const MAX_MIMES: usize = 32;
const MAX_MIME_BYTES: usize = 256;
const MAX_HASH_BYTES: usize = 128;
/// The most bytes a title of the longest accepted length takes.
const TITLE_BYTES: i64 = 4 * 200;
const _: () = assert!(super::MAX_TITLE_CHARS == 200);
/// A longer source program name is left out; a shorter one is cut.
const SOURCE_BYTES: i64 = 4096;
const SOURCE_CHARS: usize = 128;
const MAX_FORMATS: usize = 16;

#[derive(Debug)]
pub enum ScanError {
    InvalidRegex(String),
    Snapshot(SnapshotError),
    Text(TextStreamError),
    InvalidBudget,
    InvalidId,
    /// A clip has more than 32 MIME rows or one exceeds 256 stored bytes.
    MetadataTooLarge,
    WrongSession,
    Serialization(serde_json::Error),
}
impl From<SnapshotError> for ScanError {
    fn from(e: SnapshotError) -> Self {
        Self::Snapshot(e)
    }
}
impl From<rusqlite::Error> for ScanError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Snapshot(SnapshotError::Sql(e))
    }
}
impl From<TextStreamError> for ScanError {
    fn from(e: TextStreamError) -> Self {
        Self::Text(e)
    }
}
impl From<serde_json::Error> for ScanError {
    fn from(e: serde_json::Error) -> Self {
        Self::Serialization(e)
    }
}

/// Popup format classification, in display precedence order.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CompactKind {
    Image,
    Html,
    File,
    Text,
    Other,
}

/// What a row's tooltip and icon tell about a clip; only what is known.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClipFacts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// When the clip was first copied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<i64>,
    /// At most 128 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    /// MIME types without parameters, each once, at most 16.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<String>,
    /// Characters and lines of a text or HTML clip's text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chars: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<u64>,
    /// Entries of a file clip's list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<u32>,
    /// The list is a single folder.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub folder: bool,
}

/// Bounded metadata from one pinned history snapshot.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompactHit {
    pub id: String,
    pub pinned: bool,
    #[serde(default)]
    pub match_tier: u8,
    pub last_used_ms: i64,
    pub preview: String,
    pub preview_truncated: bool,
    pub kind: CompactKind,
    /// Valid lowercase clip content hash, only when image/png exists.
    pub thumbnail_hash: Option<String>,
    /// The title the user gave the clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub facts: ClipFacts,
}
pub struct ScanChunk {
    pub rows: Vec<CompactHit>,
    pub bytes_read: usize,
    pub candidates: usize,
    pub done: bool,
    pub uri_search_incomplete: bool,
}

pub(super) struct ScanState {
    pattern: SearchPattern,
    mode: SearchMode,
    /// Which rows this scan visits now; a pinned-first scan moves from
    /// `Pinned` to `Unpinned` when the pinned rows run out.
    pass: Pass,
    last: Option<(i64, String)>,
    partial: Option<PartialRow>,
    pending: Option<CompactHit>,
    uri_search_incomplete: bool,
}
// These flags represent independent properties of the partially read row.
#[allow(clippy::struct_excessive_bools)]
struct PartialRow {
    rowid: i64,
    pinned: bool,
    time: i64,
    id: String,
    preview: String,
    truncated: bool,
    phase: Phase,
    cursor: TextCursor,
    matcher: SearchMatcher,
    original_match: Option<u8>,
    parts: PartMatches,
    uri_label: bool,
    match_preview: bool,
    text: TextCounts,
}
/// Characters and lines of the search text, counted as it streams past.
#[derive(Default)]
struct TextCounts {
    chars: u64,
    newlines: u64,
    open_line: bool,
}
impl TextCounts {
    fn feed(&mut self, c: char) {
        self.chars += 1;
        self.open_line = c != '\n';
        self.newlines += u64::from(c == '\n');
    }

    fn lines(&self) -> u64 {
        self.newlines + u64::from(self.open_line)
    }
}
impl PartialRow {
    fn finish_part(&mut self, pattern: &SearchPattern) {
        self.parts
            .absorb(std::mem::replace(&mut self.matcher, pattern.matcher()));
    }

    fn preview_fallback(&self, conn: &rusqlite::Connection) -> Result<bool, ScanError> {
        // Older file-only rows can have names only in their preview until the
        // URI index is populated. A text preview is a truncated duplicate.
        Ok(self.cursor.len() == 0 && uri_row(conn, &self.id)?.is_none())
    }
}

fn uri_row(conn: &rusqlite::Connection, id: &str) -> Result<Option<i64>, ScanError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='uri_search')",
        [],
        |r| r.get(0),
    )?;
    if exists {
        Ok(conn
            .query_row(
                "SELECT rowid FROM uri_search WHERE clip_id=?1 AND parser_version=3 \
                 AND version=COALESCE((SELECT version FROM uri_payload_versions WHERE clip_id=?1),0)",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    } else {
        Ok(None)
    }
}

/// The clip's title; one longer than any edit stores is ignored.
fn title_row(conn: &rusqlite::Connection, id: &str) -> Result<Option<String>, ScanError> {
    let mut stmt = conn.prepare_cached(
        "SELECT CASE WHEN typeof(title)='text' AND length(CAST(title AS BLOB))<=?2 \
         THEN title END FROM clip_extras WHERE clip_id=?1",
    )?;
    let title: Option<Option<String>> = stmt
        .query_row(params![id, TITLE_BYTES], |r| r.get(0))
        .optional()?;
    Ok(title.flatten().filter(|title| !title.is_empty()))
}

/// Rows a scan visits, newest first within each pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// Every live row (the default order).
    All,
    /// Pinned rows only, followed by the `Unpinned` pass.
    Pinned,
    /// Rows that are not pinned.
    Unpinned,
}

impl Pass {
    /// The extra row filter of the candidate query.
    fn filter(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Pinned => " AND pinned = 1",
            Self::Unpinned => " AND pinned = 0",
        }
    }
}

#[derive(PartialEq)]
enum Phase {
    Id,
    Search,
    Preview,
    UriNames,
    Done,
}
impl ScanState {
    pub(super) fn new(query: &str, uri_search_incomplete: bool) -> Self {
        Self {
            pattern: SearchPattern::new(query, SearchMode::Substring).expect("literal query"),
            mode: SearchMode::Substring,
            pass: Pass::All,
            last: None,
            partial: None,
            pending: None,
            uri_search_incomplete,
        }
    }
}

impl Store {
    /// Begin a scan owned by the given session.
    ///
    /// # Errors
    /// Returns a snapshot error if the scan cannot be opened.
    pub fn begin_compact_scan(&self, owner: u64, query: &str) -> Result<SnapshotToken, ScanError> {
        Ok(self.begin_snapshot(owner, query, true)?)
    }
    /// Begin a mode-aware search, validating regex before opening a snapshot.
    ///
    /// # Errors
    /// Returns an invalid regex or snapshot error.
    pub fn begin_compact_scan_mode(
        &self,
        owner: u64,
        query: &str,
        mode: SearchMode,
    ) -> Result<SnapshotToken, ScanError> {
        let pattern = SearchPattern::new(query, mode)
            .map_err(|error| ScanError::InvalidRegex(error.to_string()))?;
        let token = self.begin_compact_scan(owner, query)?;
        let mut registry = self.lock_compact_registry();
        let index = registry.find(owner, token, Instant::now())?;
        let state = registry.entries[index]
            .scan
            .as_mut()
            .ok_or(ScanError::WrongSession)?;
        state.pattern = pattern;
        state.mode = mode;
        Ok(token)
    }

    /// Check that a continuation uses its original mode.
    ///
    /// # Errors
    /// Returns a snapshot error for a mode mismatch or unavailable scan.
    pub fn validate_compact_mode(
        &self,
        owner: u64,
        token: SnapshotToken,
        mode: SearchMode,
    ) -> Result<(), ScanError> {
        let mut registry = self.lock_compact_registry();
        let index = registry.find(owner, token, Instant::now())?;
        if registry.entries[index]
            .scan
            .as_ref()
            .is_none_or(|state| state.mode != mode)
        {
            return Err(SnapshotError::QueryMismatch.into());
        }
        Ok(())
    }

    /// Begin a scan that returns every pinned row first, then the rows that
    /// are not pinned, each newest first.
    ///
    /// # Errors
    /// Returns a snapshot error if the scan cannot be opened.
    pub fn begin_compact_scan_pinned_first(
        &self,
        owner: u64,
        query: &str,
    ) -> Result<SnapshotToken, ScanError> {
        self.begin_compact_scan_pinned_first_mode(owner, query, SearchMode::Substring)
    }

    /// Begin a pinned-first scan with an explicit search mode.
    ///
    /// # Errors
    /// Returns an invalid regex or snapshot error.
    pub fn begin_compact_scan_pinned_first_mode(
        &self,
        owner: u64,
        query: &str,
        mode: SearchMode,
    ) -> Result<SnapshotToken, ScanError> {
        let token = self.begin_compact_scan_mode(owner, query, mode)?;
        let mut registry = self.lock_compact_registry();
        let index = registry.find(owner, token, Instant::now())?;
        if let Some(state) = registry.entries[index].scan.as_mut() {
            state.pass = Pass::Pinned;
        }
        Ok(token)
    }
    /// Live history rows that are not pinned.
    ///
    /// # Errors
    /// Returns an error when the count cannot be read.
    pub fn unpinned_history_count(&self) -> Result<u64, ScanError> {
        let conn = self.lock();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.clips WHERE removed = 0 AND pinned = 0",
            [],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(count).unwrap_or(0))
    }
    /// Cancel an owned scan.
    ///
    /// # Errors
    /// Returns a snapshot error if the token is invalid or unavailable.
    pub fn cancel_compact_scan(&self, owner: u64, token: SnapshotToken) -> Result<(), ScanError> {
        Ok(self.cancel_compact_snapshot(owner, token)?)
    }
    /// Verify that a continuation belongs to the same session and exact query.
    ///
    /// # Errors
    /// Returns a snapshot error for an invalid token, owner, or query.
    pub fn validate_compact_query(
        &self,
        owner: u64,
        token: SnapshotToken,
        query: &str,
    ) -> Result<(), ScanError> {
        let mut registry = self.lock_compact_registry();
        let index = registry.find(owner, token, Instant::now())?;
        if registry.entries[index].query != query {
            return Err(SnapshotError::QueryMismatch.into());
        }
        Ok(())
    }
    /// Budgets count raw text bytes, touched candidates (including a resumed
    /// row), and returned rows. Empty chunks with continuation are progress.
    /// Metadata is separately limited per matching candidate to 32 MIME rows
    /// of 256 stored bytes and one 128-byte hash, plus a source program of at
    /// most 4096 bytes and the small file record. Up to 266,240 raw metadata
    /// bytes and 1,056 MIME index entries may be inspected per step; they are
    /// not included in `bytes_read`. SQLite page and OS I/O are not bounded.
    ///
    /// # Errors
    /// Returns an error for invalid budgets, snapshot state, or scan reads.
    pub fn step_compact_scan(
        &self,
        owner: u64,
        token: SnapshotToken,
        byte_budget: usize,
        candidate_budget: usize,
        row_budget: usize,
    ) -> Result<ScanChunk, ScanError> {
        let mut registry = self.lock_compact_registry();
        let index = registry.find(owner, token, Instant::now())?;
        if !(1..=MAX_BYTES).contains(&byte_budget)
            || !(1..=MAX_CANDIDATES).contains(&candidate_budget)
            || !(1..=MAX_ROWS).contains(&row_budget)
        {
            registry.entries.remove(index);
            return Err(ScanError::InvalidBudget);
        }
        let entry = &mut registry.entries[index];
        if entry.conn.is_autocommit() {
            registry.entries.remove(index);
            return Err(SnapshotError::TransactionEnded.into());
        }
        let result = match entry.scan.as_mut() {
            Some(state) => state.step(&entry.conn, byte_budget, candidate_budget, row_budget),
            None => Err(ScanError::WrongSession),
        };
        if entry.conn.is_autocommit() {
            registry.entries.remove(index);
            return Err(SnapshotError::TransactionEnded.into());
        }
        if result.as_ref().map_or(true, |chunk| chunk.done) {
            registry.entries.remove(index);
        }
        result
    }
}

impl ScanState {
    // The scan phases share budget accounting and continuation state.
    #[allow(clippy::too_many_lines)]
    fn step(
        &mut self,
        conn: &rusqlite::Connection,
        bytes: usize,
        candidates: usize,
        row_limit: usize,
    ) -> Result<ScanChunk, ScanError> {
        let mut chunk = ScanChunk {
            rows: Vec::new(),
            bytes_read: 0,
            candidates: 0,
            done: false,
            uri_search_incomplete: self.uri_search_incomplete,
        };
        if let Some(hit) = self.pending.take() {
            chunk.rows.push(hit);
        }
        let titled = super::has_extras(conn)?;
        let listed = super::has_table(conn, "clip_files")?;
        while chunk.rows.len() < row_limit
            && chunk.candidates < candidates
            && chunk.bytes_read < bytes
        {
            if self.partial.is_none() {
                let row = next_row(conn, self.pass, self.last.as_ref())?;
                let Some((rowid, pinned, time)) = row else {
                    if self.pass == Pass::Pinned {
                        // The pinned rows are done: start over on the rest.
                        self.pass = Pass::Unpinned;
                        self.last = None;
                        continue;
                    }
                    chunk.done = true;
                    break;
                };
                self.partial = Some(PartialRow {
                    rowid,
                    pinned: pinned != 0,
                    time,
                    id: String::new(),
                    preview: String::new(),
                    truncated: false,
                    phase: Phase::Id,
                    cursor: TextCursor::new(conn, rowid, TextColumn::Id)?,
                    matcher: self.pattern.matcher(),
                    original_match: None,
                    parts: PartMatches::default(),
                    uri_label: false,
                    match_preview: false,
                    text: TextCounts::default(),
                });
            }
            chunk.candidates += 1;
            let row = self.partial.as_mut().unwrap();
            loop {
                let remaining = bytes - chunk.bytes_read;
                if remaining == 0 {
                    break;
                }
                let mut invalid_id = false;
                let progress =
                    row.cursor
                        .step(conn, NonZeroUsize::new(remaining).unwrap(), |c| {
                            match row.phase {
                                Phase::Id => {
                                    if row.id.len() + c.len_utf8() <= 36 {
                                        row.id.push(c);
                                    } else {
                                        invalid_id = true;
                                    }
                                }
                                Phase::Search => {
                                    row.matcher.feed(c);
                                    row.text.feed(c);
                                }
                                Phase::Preview => {
                                    if self.mode == SearchMode::Substring {
                                        row.matcher.feed(c);
                                    } else if row.match_preview {
                                        if c == '\n' {
                                            row.parts.absorb(std::mem::replace(
                                                &mut row.matcher,
                                                self.pattern.matcher(),
                                            ));
                                        } else {
                                            row.matcher.feed(c);
                                        }
                                    }
                                    if !row.truncated {
                                        if row.preview.len() + c.len_utf8() <= PREVIEW_BYTES {
                                            row.preview.push(c);
                                        } else {
                                            row.truncated = true;
                                        }
                                    }
                                }
                                Phase::UriNames => {
                                    if self.mode != SearchMode::Substring && c == '\n' {
                                        row.parts.absorb(std::mem::replace(
                                            &mut row.matcher,
                                            self.pattern.matcher(),
                                        ));
                                    } else {
                                        row.matcher.feed(c);
                                    }
                                    if row.uri_label && !row.truncated {
                                        if row.preview.len() + c.len_utf8() <= PREVIEW_BYTES {
                                            row.preview.push(c);
                                        } else {
                                            row.truncated = true;
                                        }
                                    }
                                }
                                Phase::Done => unreachable!(),
                            }
                        })?;
                if invalid_id {
                    return Err(ScanError::InvalidId);
                }
                chunk.bytes_read += progress.bytes_read;
                if !progress.eof {
                    break;
                }
                match row.phase {
                    Phase::Id => {
                        let parsed =
                            uuid::Uuid::parse_str(&row.id).map_err(|_| ScanError::InvalidId)?;
                        if parsed.hyphenated().to_string() != row.id {
                            return Err(ScanError::InvalidId);
                        }
                        row.phase = Phase::Search;
                        row.cursor = TextCursor::new(conn, row.rowid, TextColumn::SearchText)?;
                    }
                    Phase::Search => {
                        if self.mode == SearchMode::Substring {
                            row.matcher.feed('\n');
                        } else {
                            row.match_preview = row.preview_fallback(conn)?;
                            row.finish_part(&self.pattern);
                        }
                        row.phase = Phase::Preview;
                        row.cursor = TextCursor::new(conn, row.rowid, TextColumn::Preview)?;
                    }
                    Phase::Preview => {
                        if self.mode == SearchMode::Substring {
                            row.original_match =
                                std::mem::replace(&mut row.matcher, self.pattern.matcher())
                                    .finish();
                        } else {
                            row.finish_part(&self.pattern);
                        }
                        row.uri_label = row.preview.is_empty() && !row.truncated;
                        if let Some(uri_row) = uri_row(conn, &row.id)? {
                            row.phase = Phase::UriNames;
                            row.cursor = TextCursor::new(conn, uri_row, TextColumn::UriNames)?;
                        } else {
                            row.phase = Phase::Done;
                            break;
                        }
                    }
                    Phase::UriNames => {
                        if self.mode != SearchMode::Substring {
                            row.finish_part(&self.pattern);
                        }
                        row.phase = Phase::Done;
                        break;
                    }
                    Phase::Done => unreachable!(),
                }
            }
            if row.phase != Phase::Done {
                continue;
            }
            let mut row = self.partial.take().unwrap();
            self.last = Some((row.time, row.id.clone()));
            let title = if titled {
                title_row(conn, &row.id)?
            } else {
                None
            };
            let title_matcher = title.as_deref().map(|title| {
                let mut matcher = self.pattern.matcher();
                title.chars().for_each(|c| matcher.feed(c));
                matcher
            });
            let matched = if self.mode == SearchMode::Substring {
                // A title ranks by where it matches, as the preview does.
                let content = row.original_match.or(row.matcher.finish());
                let title = title_matcher.and_then(crate::search_matcher::SearchMatcher::finish);
                content.into_iter().chain(title).min()
            } else if self.pattern.browsing() {
                Some(0)
            } else {
                if let Some(matcher) = title_matcher {
                    row.parts.absorb(matcher);
                }
                row.parts.finish()
            };
            if let Some(match_tier) = matched {
                let (kind, thumbnail_hash, formats) = project_metadata(conn, row.rowid, &row.id)?;
                let mut facts = clip_row_facts(conn, row.rowid)?;
                facts.formats = formats;
                if matches!(kind, CompactKind::Text | CompactKind::Html) && row.text.chars > 0 {
                    facts.chars = Some(row.text.chars);
                    facts.lines = Some(row.text.lines());
                }
                if kind == CompactKind::File {
                    let record = if listed {
                        file_record(conn, &row.id)?
                    } else {
                        None
                    };
                    (facts.files, facts.folder) = match record {
                        Some((files, folder)) => (Some(files), folder),
                        None => (preview_files(&row.preview), false),
                    };
                }
                let hit = CompactHit {
                    id: row.id,
                    pinned: row.pinned,
                    match_tier,
                    last_used_ms: row.time,
                    preview: row.preview,
                    preview_truncated: row.truncated,
                    kind,
                    thumbnail_hash,
                    title,
                    facts,
                };
                chunk.rows.push(hit);
                if serde_json::to_vec(&chunk.rows)?.len() > MAX_OUTPUT {
                    self.pending = chunk.rows.pop();
                    break;
                }
            }
        }
        // A step that stopped on a budget at the last clip says so now, or a
        // window would offer a further page with nothing on it.
        if !chunk.done && self.partial.is_none() && self.pending.is_none() {
            chunk.done = self.exhausted(conn)?;
        }
        Ok(chunk)
    }

    /// Whether no clip is left to examine, in this pass or the next.
    fn exhausted(&self, conn: &rusqlite::Connection) -> Result<bool, ScanError> {
        Ok(next_row(conn, self.pass, self.last.as_ref())?.is_none()
            && (self.pass != Pass::Pinned || next_row(conn, Pass::Unpinned, None)?.is_none()))
    }
}

/// The rowid, pin and use time of the first clip of `pass` after `last`.
fn next_row(
    conn: &rusqlite::Connection,
    pass: Pass,
    last: Option<&(i64, String)>,
) -> Result<Option<(i64, i64, i64)>, ScanError> {
    let filter = pass.filter();
    let row = match last {
        None => conn.query_row(&format!("SELECT rowid, pinned, last_used_ms FROM main.clips INDEXED BY idx_clips_compact_history WHERE removed = 0{filter} ORDER BY last_used_ms DESC, id DESC LIMIT 1"), [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?,
        Some((time, id)) => conn.query_row(&format!("SELECT rowid, pinned, last_used_ms FROM main.clips INDEXED BY idx_clips_compact_history WHERE removed = 0{filter} AND (last_used_ms, id) < (?1, ?2) ORDER BY last_used_ms DESC, id DESC LIMIT 1"), params![time, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?,
    };
    Ok(row)
}

/// The facts kept in the clip's own row.
fn clip_row_facts(conn: &rusqlite::Connection, rowid: i64) -> Result<ClipFacts, ScanError> {
    let mut stmt = conn.prepare_cached(
        "SELECT CASE WHEN typeof(bytes_total)='integer' THEN bytes_total END, \
         CASE WHEN typeof(created_ms)='integer' THEN created_ms END, \
         CASE WHEN typeof(source_app)='text' AND length(CAST(source_app AS BLOB))<=?2 \
         THEN source_app END FROM main.clips WHERE rowid=?1",
    )?;
    Ok(stmt.query_row(params![rowid, SOURCE_BYTES], |r| {
        let bytes: Option<i64> = r.get(0)?;
        // A name that is not valid text is no reason to lose the history.
        let source: Option<String> = r.get(2).unwrap_or(None);
        Ok(ClipFacts {
            bytes: bytes.and_then(|b| u64::try_from(b).ok()).filter(|b| *b > 0),
            created_ms: r.get(1)?,
            source_app: source
                .filter(|name| !name.is_empty())
                .map(|name| name.chars().take(SOURCE_CHARS).collect()),
            ..ClipFacts::default()
        })
    })?)
}

/// What capture recorded about a file list: its entries and "one folder".
fn file_record(conn: &rusqlite::Connection, id: &str) -> Result<Option<(u32, bool)>, ScanError> {
    let mut stmt = conn.prepare_cached(
        "SELECT files, folder FROM clip_files WHERE clip_id=?1 AND typeof(files)='integer' \
         AND files BETWEEN 1 AND 4294967295",
    )?;
    Ok(stmt
        .query_row([id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))
        .optional()?)
}

/// For a clip captured without a record: the names its preview lists, which
/// is a lower bound when the preview is cut. Links are not files.
fn preview_files(preview: &str) -> Option<u32> {
    let mut lines = preview.lines().map(str::trim).filter(|l| !l.is_empty());
    let count = lines.try_fold(0_u32, |count, line| {
        let link = line.contains("://") && !line.starts_with("file:");
        (!link).then(|| count.saturating_add(1))
    })?;
    (count > 0).then_some(count)
}

/// Read only bounded metadata. The indexed `clip_id` prefix and LIMIT cap the
/// number of visited MIME records; blob lengths are obtained without a SQL
/// length/substring or UTF conversion of an unrestricted stored value.
fn project_metadata(
    conn: &rusqlite::Connection,
    rowid: i64,
    id: &str,
) -> Result<(CompactKind, Option<String>, Vec<String>), ScanError> {
    let mut stmt =
        conn.prepare("SELECT rowid FROM main.clip_payloads INDEXED BY idx_compact_payload_clip WHERE clip_id=?1 LIMIT 33")?;
    let ids = stmt
        .query_map([id], |r| r.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if ids.len() > MAX_MIMES {
        return Err(ScanError::MetadataTooLarge);
    }
    let mut image = false;
    let mut html = false;
    let mut file = false;
    let mut text = ids.is_empty();
    let mut png = false;
    let mut formats: Vec<String> = Vec::new();
    for mime_id in ids {
        let mut cursor = TextCursor::new(conn, mime_id, TextColumn::Mime)?;
        if cursor.len() > MAX_MIME_BYTES {
            return Err(ScanError::MetadataTooLarge);
        }
        let mut mime = String::new();
        cursor.step(conn, NonZeroUsize::new(MAX_MIME_BYTES).unwrap(), |c| {
            mime.push(c);
        })?;
        image |= mime.starts_with("image/");
        html |= mime.contains("html");
        file |= mime.contains("uri-list");
        text |= mime
            .split(';')
            .next()
            .is_some_and(|base| base.trim().starts_with("text/"));
        png |= mime == "image/png";
        let base = mime.split(';').next().unwrap_or_default().trim();
        if !base.is_empty() && formats.len() < MAX_FORMATS && !formats.iter().any(|f| f == base) {
            formats.push(base.to_string());
        }
    }
    let kind = if image {
        CompactKind::Image
    } else if html {
        CompactKind::Html
    } else if file {
        CompactKind::File
    } else if text {
        CompactKind::Text
    } else {
        CompactKind::Other
    };
    let hash = if png {
        match TextCursor::new(conn, rowid, TextColumn::ContentHash) {
            Ok(mut cursor) if cursor.len() <= MAX_HASH_BYTES => {
                let mut value = String::new();
                match cursor.step(conn, NonZeroUsize::new(MAX_HASH_BYTES).unwrap(), |c| {
                    value.push(c);
                }) {
                    Ok(_) if crate::model::valid_clip_content_hash(&value) => Some(value),
                    Ok(_) | Err(TextStreamError::InvalidText | TextStreamError::WrongType) => None,
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(_) | Err(TextStreamError::WrongType) => None,
            Err(e) => return Err(e.into()),
        }
    } else {
        None
    };
    Ok((kind, hash, formats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("scan-{}", uuid::Uuid::now_v7()));
            std::fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn setup() -> (Scratch, Store) {
        let s = Scratch::new();
        let db = Store::open(&s.0).unwrap();
        db.lock().execute_batch("CREATE INDEX idx_clips_compact_history ON clips(removed, last_used_ms DESC, id DESC); CREATE INDEX idx_compact_payload_clip ON clip_payloads(clip_id)").unwrap();
        (s, db)
    }
    fn id(n: usize) -> String {
        format!("00000000-0000-0000-0000-{n:012x}")
    }
    fn insert(db: &Store, n: usize, time: i64, search: &str, preview: &str, removed: bool) {
        db.lock().execute("INSERT INTO clips(id,created_ms,source_os,preview,search_text,content_hash,rev_ms,rev_dev,last_used_ms,removed) VALUES(?1,1,'test',?2,?3,'hash',1,'test',?4,?5)", params![id(n), preview, search, time, removed]).unwrap();
    }
    fn collect(
        db: &Store,
        token: SnapshotToken,
        query_budget: usize,
        candidates: usize,
        limit: usize,
    ) -> (Vec<CompactHit>, usize) {
        let mut rows = Vec::new();
        let mut empty = 0;
        loop {
            let c = db
                .step_compact_scan(1, token, query_budget, candidates, limit)
                .unwrap();
            assert!(
                c.bytes_read <= query_budget && c.candidates <= candidates && c.rows.len() <= limit
            );
            assert!(serde_json::to_vec(&c.rows).unwrap().len() <= MAX_OUTPUT);
            if c.rows.is_empty() && !c.done {
                empty += 1;
            }
            rows.extend(c.rows);
            if c.done {
                break;
            }
        }
        (rows, empty)
    }
    #[test]
    fn fix2_all_modes_ignore_source_app() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "alpha", "alpha", false);
        db.lock()
            .execute("UPDATE clips SET source_app='Editor' WHERE id=?1", [id(1)])
            .unwrap();
        for mode in [
            SearchMode::Substring,
            SearchMode::Words,
            SearchMode::Fuzzy,
            SearchMode::Regex,
        ] {
            let token = db.begin_compact_scan_mode(1, "Editor", mode).unwrap();
            assert!(collect(&db, token, 1, 1, 1).0.is_empty(), "{mode:?}");
        }
    }

    #[test]
    fn fix2_regex_does_not_anchor_to_a_truncated_preview() {
        let (_scratch, db) = setup();
        let preview = format!("{}foo", "é".repeat(197));
        assert_eq!(preview.chars().count(), 200);
        insert(&db, 1, 1, &format!("{preview} tail"), &preview, false);
        insert(&db, 2, 2, &format!("{preview} tail foo"), &preview, false);
        for query in [r"foo$", r"foo\z"] {
            let token = db
                .begin_compact_scan_mode(1, query, SearchMode::Regex)
                .unwrap();
            let rows = collect(&db, token, 1, 1, 1).0;
            assert_eq!(
                rows.iter().map(|row| row.id.clone()).collect::<Vec<_>>(),
                [id(2)],
                "{query}"
            );
        }
    }

    #[test]
    fn fix2_file_preview_fallback_matches_each_line_only_without_other_parts() {
        let (_scratch, db) = setup();
        let names = crate::uri_search::basenames(b"file:///tmp/a.txt\nfile:///tmp/b.txt").unwrap();
        // Missing URI indexes occur before the maintenance sweep of older rows.
        insert(&db, 1, 1, "", &names, false);
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',?2)",
                params![id(1), b"file:///tmp/a.txt\nfile:///tmp/b.txt".as_slice()],
            )
            .unwrap();
        let indexed: bool = db
            .lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM uri_search WHERE clip_id=?1)",
                [id(1)],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!indexed);
        insert(&db, 2, 2, "", &names, false);
        db.lock()
            .execute("INSERT INTO uri_search(clip_id,version,parser_version,names) VALUES(?1,0,3,'actual.txt')", [id(2)])
            .unwrap();
        for (mode, query, expected) in [
            (SearchMode::Regex, r"^b\.txt$", vec![id(1)]),
            (SearchMode::Regex, r"^actual\.txt$", vec![id(2)]),
            (SearchMode::Regex, r"a\.txt\s+b\.txt", vec![]),
            (SearchMode::Fuzzy, "ab", vec![]),
            (SearchMode::Words, "a.txt b.txt", vec![id(1)]),
        ] {
            let token = db.begin_compact_scan_mode(1, query, mode).unwrap();
            let rows = collect(&db, token, 1, 1, 1).0;
            assert_eq!(
                rows.iter().map(|row| row.id.clone()).collect::<Vec<_>>(),
                expected,
                "{mode:?} {query}"
            );
        }
    }

    #[test]
    fn file_names_indexed_for_other_payloads_are_not_searched() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "", "new.txt", false);
        // The payloads changed (version 1) after these names were indexed.
        db.lock()
            .execute(
                "INSERT INTO uri_payload_versions(clip_id,version) VALUES(?1,1)",
                [id(1)],
            )
            .unwrap();
        db.lock()
            .execute("INSERT INTO uri_search(clip_id,version,parser_version,names) VALUES(?1,0,3,'old.txt')", [id(1)])
            .unwrap();
        for (query, expected) in [(r"^old\.txt$", 0), (r"^new\.txt$", 1)] {
            let token = db
                .begin_compact_scan_mode(1, query, SearchMode::Regex)
                .unwrap();
            assert_eq!(
                collect(&db, token, MAX_BYTES, 1, 1).0.len(),
                expected,
                "{query}"
            );
        }
    }

    #[test]
    fn fix2_indexed_file_names_match_the_second_name() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "", "a.txt\nb.txt", false);
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',?2)",
                params![id(1), b"file:///tmp/a.txt\nfile:///tmp/b.txt".as_slice()],
            )
            .unwrap();
        for _ in 0..3 {
            db.maintain_uri_search().unwrap();
        }
        let token = db
            .begin_compact_scan_mode(1, r"^b\.txt$", SearchMode::Regex)
            .unwrap();
        assert_eq!(collect(&db, token, 1, 1, 1).0[0].id, id(1));
    }

    #[test]
    fn fix1_absent_parts_never_match_empty_regex() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "a", "a", false);
        insert(&db, 2, 2, "", "", false);
        for query in [r"^$", r"^\s*$", r"\B"] {
            let token = db
                .begin_compact_scan_mode(1, query, SearchMode::Regex)
                .unwrap();
            assert!(collect(&db, token, 1, 1, 1).0.is_empty(), "{query}");
        }
    }

    #[test]
    fn fix1_fuzzy_does_not_cross_preview() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "abc", "abc", false);
        let token = db
            .begin_compact_scan_mode(1, "cab", SearchMode::Fuzzy)
            .unwrap();
        assert_eq!(collect(&db, token, 1, 1, 1).0, [] as [CompactHit; 0]);
    }

    #[test]
    fn fix1_regex_anchors_apply_to_full_text() {
        let (_scratch, db) = setup();
        insert(
            &db,
            1,
            1,
            &format!("{}foo", "x".repeat(5000)),
            "short",
            false,
        );
        for query in [r"foo$", r"foo\z", r"\Ax+foo\z", r"^x+foo$"] {
            let token = db
                .begin_compact_scan_mode(1, query, SearchMode::Regex)
                .unwrap();
            assert_eq!(collect(&db, token, 127, 1, 1).0.len(), 1, "{query}");
        }
    }

    #[test]
    fn fix1_uri_names_are_independent_parts_and_ignore_source() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "abc", "abc", false);
        db.lock()
            .execute("UPDATE clips SET source_app='Editor' WHERE id=?1", [id(1)])
            .unwrap();
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',?2)",
                params![id(1), b"file:///tmp/def\nfile:///tmp/ghi".as_slice()],
            )
            .unwrap();
        for _ in 0..3 {
            db.maintain_uri_search().unwrap();
        }
        for (mode, query, expected) in [
            (SearchMode::Fuzzy, "ad", false),
            (SearchMode::Fuzzy, "dg", false),
            (SearchMode::Fuzzy, "gE", false),
            (SearchMode::Regex, r"abc\s+def", false),
            (SearchMode::Regex, r"def\s+ghi", false),
            (SearchMode::Regex, r"^def$", true),
            (SearchMode::Regex, r"\Aghi\z", true),
            (SearchMode::Regex, r"^Editor$", false),
            (SearchMode::Words, "abc def Editor", false),
            (SearchMode::Words, "bc ef hi", true),
        ] {
            let token = db.begin_compact_scan_mode(1, query, mode).unwrap();
            assert_eq!(
                !collect(&db, token, 1, 1, 1).0.is_empty(),
                expected,
                "{mode:?} {query}"
            );
        }
    }

    #[test]
    fn fix1_whitespace_new_modes_browse_even_empty_rows() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "abc", "abc", false);
        insert(&db, 2, 2, "", "", false);
        for mode in [SearchMode::Words, SearchMode::Fuzzy] {
            let token = db.begin_compact_scan_mode(1, " \t\n", mode).unwrap();
            assert_eq!(collect(&db, token, 1, 1, 1).0.len(), 2);
        }
    }

    #[test]
    fn fix2_preview_is_ignored_when_text_exists() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "abc", "def", false);
        for (mode, query, expected) in [
            (SearchMode::Fuzzy, "ad", false),
            (SearchMode::Regex, r"abc\s+def", false),
            (SearchMode::Regex, r"^def$", false),
            (SearchMode::Words, "abc def", false),
        ] {
            let token = db.begin_compact_scan_mode(1, query, mode).unwrap();
            assert_eq!(
                !collect(&db, token, 1, 1, 1).0.is_empty(),
                expected,
                "{mode:?} {query}"
            );
        }
    }

    #[test]
    fn fix1_regex_bound_resets_at_uri_parts() {
        let (_scratch, db) = setup();
        let long = "x".repeat(crate::search_matcher::REGEX_TEXT_LIMIT + 10);
        insert(&db, 1, 1, &long, "", false);
        let uris = format!("file:///tmp/{long}\nfile:///tmp/hit");
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',?2)",
                params![id(1), uris.as_bytes()],
            )
            .unwrap();
        for _ in 0..3 {
            db.maintain_uri_search().unwrap();
        }
        let token = db
            .begin_compact_scan_mode(1, "^hit$", SearchMode::Regex)
            .unwrap();
        assert_eq!(collect(&db, token, MAX_BYTES, 1, 1).0.len(), 1);
    }

    #[test]
    fn fix1_best_part_determines_tier() {
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "xxhit", "xxhit", false);
        db.lock()
            .execute("INSERT INTO uri_search(clip_id,version,parser_version,names) VALUES(?1,0,3,'hit app')", [id(1)])
            .unwrap();
        for mode in [SearchMode::Words, SearchMode::Fuzzy, SearchMode::Regex] {
            let token = db.begin_compact_scan_mode(1, "hit", mode).unwrap();
            assert_eq!(collect(&db, token, 1, 1, 1).0[0].match_tier, 0, "{mode:?}");
        }
    }

    #[test]
    #[ignore = "manual 5,000-clip search timing"]
    fn search_fixture_5000_timing() {
        let (_scratch, db) = setup();
        {
            let conn = db.lock();
            conn.execute_batch("BEGIN").unwrap();
            for n in 1..=5000 {
                conn.execute("INSERT INTO clips(id,created_ms,source_os,preview,search_text,content_hash,rev_ms,rev_dev,last_used_ms,removed) VALUES(?1,1,'test','short preview',?2,'hash',1,'test',?3,0)", params![id(n), format!("fixture {n} {} needle", "sample text ".repeat(80)), i64::try_from(n).unwrap()]).unwrap();
            }
            conn.execute_batch("COMMIT").unwrap();
        }
        for run in 0..5 {
            let start = Instant::now();
            let token = db.begin_compact_scan(1, "needle").unwrap();
            let (rows, _) = collect(&db, token, MAX_BYTES, MAX_CANDIDATES, MAX_ROWS);
            assert_eq!(rows.len(), 5000);
            eprintln!(
                "5000 substring run {run}: {:.3} ms",
                start.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    #[test]
    fn empty_exact_scan_can_be_retried_as_fuzzy_fallback() {
        use crate::search_matcher::SearchMode;
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "Hello world", "", false);
        for mode in [SearchMode::Substring, SearchMode::Words] {
            let token = db.begin_compact_scan_mode(1, "hwd", mode).unwrap();
            assert_eq!(collect(&db, token, 1, 1, 1).0, [] as [CompactHit; 0]);
            let token = db
                .begin_compact_scan_mode(1, "hwd", SearchMode::Fuzzy)
                .unwrap();
            assert_eq!(collect(&db, token, 1, 1, 1).0[0].id, id(1));
        }
    }

    #[test]
    fn mode_scan_matches_file_names_and_validates_continuation_mode() {
        use crate::search_matcher::SearchMode;
        let (_scratch, db) = setup();
        insert(&db, 1, 1, "", "", false);
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',?2)",
                params![id(1), b"file:///tmp/Hello%20world.txt".as_slice()],
            )
            .unwrap();
        for _ in 0..4 {
            db.maintain_uri_search().unwrap();
        }
        for (mode, query) in [
            (SearchMode::Substring, "world"),
            (SearchMode::Words, "world hello"),
            (SearchMode::Fuzzy, "h w d"),
            (SearchMode::Regex, "hello.*txt$"),
        ] {
            let token = db.begin_compact_scan_mode(1, query, mode).unwrap();
            assert!(db.validate_compact_mode(1, token, mode).is_ok());
            assert_eq!(
                db.validate_compact_mode(1, token, SearchMode::Regex)
                    .is_ok(),
                mode == SearchMode::Regex
            );
            let (rows, _) = collect(&db, token, 1, 1, 1);
            assert_eq!(rows.len(), 1, "{mode:?}");
            assert_eq!(rows[0].preview, "Hello world.txt");
        }
    }

    #[test]
    fn mode_scan_reports_tiers_across_tiny_steps() {
        use crate::search_matcher::SearchMode;
        let (_scratch, db) = setup();
        for (n, text) in [(1, "  hit"), (2, "a hit"), (3, "xxhit")] {
            insert(&db, n, i64::try_from(n).unwrap(), text, "", false);
        }
        for mode in [
            SearchMode::Substring,
            SearchMode::Words,
            SearchMode::Fuzzy,
            SearchMode::Regex,
        ] {
            let token = db.begin_compact_scan_mode(1, "hit", mode).unwrap();
            let (rows, _) = collect(&db, token, 1, 1, 1);
            assert_eq!(
                rows.iter()
                    .map(|r| (r.id.clone(), r.match_tier))
                    .collect::<Vec<_>>(),
                vec![(id(3), 2), (id(2), 1), (id(1), 0)]
            );
        }
        assert!(db
            .begin_compact_scan_mode(1, "[", SearchMode::Regex)
            .is_err());
    }

    #[test]
    fn pinned_first_scan_returns_pinned_rows_then_the_rest() {
        let (_s, db) = setup();
        for n in 1..=12 {
            insert(&db, n, i64::try_from(n).unwrap(), "", "", false);
            if n % 4 == 0 {
                db.lock()
                    .execute("UPDATE clips SET pinned=1 WHERE id=?1", params![id(n)])
                    .unwrap();
            }
        }
        let token = db.begin_compact_scan_pinned_first(1, "").unwrap();
        // Small budgets make the pass change happen across steps.
        let (rows, _) = collect(&db, token, 1024, 2, 50);
        let order: Vec<(String, bool)> = rows.into_iter().map(|r| (r.id, r.pinned)).collect();
        let expected: Vec<(String, bool)> = [12, 8, 4, 11, 10, 9, 7, 6, 5, 3, 2, 1]
            .into_iter()
            .map(|n| (id(n), n % 4 == 0))
            .collect();
        assert_eq!(order, expected);
        assert_eq!(db.unpinned_history_count().unwrap(), 9);
    }

    #[test]
    fn a_step_that_stops_at_the_last_clip_is_done() {
        let (_s, db) = setup();
        for n in 1..=3 {
            insert(&db, n, i64::try_from(n).unwrap(), "hit", "hit", false);
        }
        db.lock()
            .execute("UPDATE clips SET pinned=1 WHERE id=?1", [id(1)])
            .unwrap();
        // The row budget, then the candidate budget, ends on the last clip.
        for (candidates, rows) in [(32, 3), (3, 50)] {
            for query in ["", "hit"] {
                let token = db.begin_compact_scan(1, query).unwrap();
                let chunk = db
                    .step_compact_scan(1, token, 65536, candidates, rows)
                    .unwrap();
                assert_eq!((chunk.rows.len(), chunk.done), (3, true), "{query}");
            }
            let token = db.begin_compact_scan_pinned_first(1, "").unwrap();
            let chunk = db
                .step_compact_scan(1, token, 65536, candidates, rows)
                .unwrap();
            assert_eq!((chunk.rows.len(), chunk.done), (3, true), "pinned first");
        }
        // With a clip left, the step is not done; nor where the pinned rows
        // end and others follow.
        for (pinned_first, rows) in [(false, 2), (true, 1)] {
            let token = if pinned_first {
                db.begin_compact_scan_pinned_first(1, "").unwrap()
            } else {
                db.begin_compact_scan(1, "").unwrap()
            };
            let chunk = db.step_compact_scan(1, token, 65536, 32, rows).unwrap();
            assert!(!chunk.done, "{pinned_first}");
            db.cancel_compact_scan(1, token).unwrap();
        }
    }

    #[test]
    fn compact_uri_names_use_snapshot_and_display_label() {
        let (_s, db) = setup();
        for n in 1..=120 {
            insert(&db, n, i64::try_from(n).unwrap(), "", "", false);
        }
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/uri-list',?2)",
                params![id(1), b"file:///tmp/needle%20name.txt".as_slice()],
            )
            .unwrap();
        for _ in 0..122 {
            db.maintain_uri_search().unwrap();
        }
        let token = db.begin_compact_scan(1, "needle name").unwrap();
        // The snapshot is pinned before a later replacement.
        db.lock()
            .execute(
                "UPDATE clip_payloads SET data=?2 WHERE clip_id=?1 AND mime='text/uri-list'",
                params![id(1), b"file:///tmp/new.txt".as_slice()],
            )
            .unwrap();
        let (rows, _) = collect(&db, token, 1024, 16, 50);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id(1));
        assert_eq!(rows[0].preview, "needle name.txt");
    }
    #[test]
    fn compact_missing_derived_table_is_honestly_incomplete() {
        let (_s, db) = setup();
        insert(&db, 1, 1, "plain", "plain", false);
        db.lock().execute_batch("DROP TABLE uri_search").unwrap();
        let token = db.begin_compact_scan(1, "plain").unwrap();
        let chunk = db.step_compact_scan(1, token, MAX_BYTES, 32, 50).unwrap();
        assert!(chunk.uri_search_incomplete);
        assert_eq!(chunk.rows.len(), 1);
    }
    #[test]
    fn compact_projection_rejects_oversized_mime() {
        let (_s, db) = setup();
        insert(&db, 1, 1, "", "row", false);
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime) VALUES(?1,?2)",
                params![id(1), "x".repeat(257)],
            )
            .unwrap();
        let token = db.begin_compact_scan(1, "").unwrap();
        let result = db.step_compact_scan(1, token, 65536, 32, 50);
        assert!(
            matches!(result, Err(ref e) if format!("{e:?}").contains("MetadataTooLarge")),
            "oversized MIME must fail explicitly"
        );
        assert!(
            db.cancel_compact_scan(1, token).is_err(),
            "failure drains snapshot"
        );
    }

    #[test]
    fn compact_projection_caps_mime_count_and_closes_failed_scan() {
        let (_s, db) = setup();
        insert(&db, 1, 1, "", "row", false);
        for n in 0..33 {
            db.lock()
                .execute(
                    "INSERT INTO clip_payloads(clip_id,mime) VALUES(?1,?2)",
                    params![id(1), format!("application/{n:02}")],
                )
                .unwrap();
        }
        let token = db.begin_compact_scan(1, "").unwrap();
        assert!(matches!(
            db.step_compact_scan(1, token, 65536, 32, 50),
            Err(ScanError::MetadataTooLarge)
        ));
        assert!(matches!(
            db.cancel_compact_scan(1, token),
            Err(ScanError::Snapshot(SnapshotError::Unknown))
        ));
    }

    #[test]
    fn compact_projection_late_markers_and_single_byte_progress() {
        let (_s, db) = setup();
        insert(&db, 1, 1, "", "row", false);
        insert(&db, 2, 2, "", "row", false);
        let html = format!("{}html", "a".repeat(240));
        let uri = format!("{}uri-list", "a".repeat(240));
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime) VALUES(?1,?2)",
                params![id(1), html],
            )
            .unwrap();
        db.lock()
            .execute(
                "INSERT INTO clip_payloads(clip_id,mime) VALUES(?1,?2)",
                params![id(2), uri],
            )
            .unwrap();
        let token = db.begin_compact_scan(1, "").unwrap();
        let mut rows = Vec::new();
        for _ in 0..256 {
            let chunk = db.step_compact_scan(1, token, 1, 1, 50).unwrap();
            assert!(chunk.bytes_read <= 1 && chunk.candidates <= 1);
            rows.extend(chunk.rows);
            if chunk.done {
                break;
            }
        }
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows.iter().find(|r| r.id == id(1)).unwrap().kind,
            CompactKind::Html
        );
        assert_eq!(
            rows.iter().find(|r| r.id == id(2)).unwrap().kind,
            CompactKind::File
        );
        assert!(matches!(
            db.cancel_compact_scan(1, token),
            Err(ScanError::Snapshot(SnapshotError::Unknown))
        ));
    }

    #[test]
    fn compact_projection_uses_pinned_snapshot_and_valid_hash() {
        let (_s, db) = setup();
        for n in 1..=9 {
            insert(&db, n, i64::try_from(n).unwrap(), "", "row", false);
        }
        let valid = "a".repeat(64);
        {
            let conn = db.lock();
            conn.execute(
                "UPDATE clips SET content_hash=?1 WHERE id IN (?2,?3,?4)",
                params![valid, id(1), id(2), id(3)],
            )
            .unwrap();
            conn.execute(
                "UPDATE clips SET content_hash=?1 WHERE id=?2",
                params!["a".repeat(65), id(4)],
            )
            .unwrap();
            conn.execute(
                "UPDATE clips SET content_hash=?1 WHERE id=?2",
                params!["g".repeat(64), id(6)],
            )
            .unwrap();
            conn.execute(
                "UPDATE clips SET content_hash=CAST(?1 AS BLOB) WHERE id=?2",
                params![valid, id(7)],
            )
            .unwrap();
            conn.execute(
                "UPDATE clips SET content_hash=?1 WHERE id=?2",
                params!["a".repeat(100_000), id(8)],
            )
            .unwrap();
            conn.execute(
                "UPDATE clips SET content_hash=?1 WHERE id=?2",
                params!["af63dc4c8601ec8c", id(9)],
            )
            .unwrap();
            for (n, mime) in [
                (9, "image/png"),
                (1, "text/html"),
                (1, "image/png"),
                (2, "image/jpeg"),
                (3, "text/uri-list"),
                (3, "text/html"),
                (4, "image/png"),
                (5, "application/example"),
                (6, "image/png"),
                (7, "image/png"),
                (8, "image/png"),
            ] {
                conn.execute(
                    "INSERT INTO clip_payloads(clip_id,mime) VALUES(?1,?2)",
                    params![id(n), mime],
                )
                .unwrap();
            }
        }
        let token = db.begin_compact_scan(1, "").unwrap();
        {
            let conn = db.lock();
            conn.execute(
                "DELETE FROM clip_payloads WHERE clip_id=?1 AND mime='image/png'",
                [id(1)],
            )
            .unwrap();
        }
        let (rows, _) = collect(&db, token, 65536, 32, 50);
        let row = |n| rows.iter().find(|row| row.id == id(n)).unwrap();
        assert_eq!(row(1).kind, CompactKind::Image);
        assert_eq!(row(1).thumbnail_hash.as_deref(), Some(valid.as_str()));
        assert_eq!(row(2).kind, CompactKind::Image);
        assert_eq!(row(2).thumbnail_hash, None);
        assert_eq!(row(3).kind, CompactKind::Html);
        assert_eq!(row(4).thumbnail_hash, None);
        assert_eq!(row(5).kind, CompactKind::Other);
        assert_eq!(row(9).thumbnail_hash.as_deref(), Some("af63dc4c8601ec8c"));
        for n in 6..=8 {
            assert_eq!(row(n).thumbnail_hash, None);
        }
    }

    #[test]
    fn compact_scan_order_predicate_partial_and_snapshot() {
        let (_s, db) = setup();
        let mut fixtures = Vec::new();
        for n in 0..130 {
            let search = if n % 19 == 0 {
                "Σigma\0needle"
            } else {
                "ordinary"
            };
            let preview = if n % 23 == 0 { "tail\nPRE" } else { "value" };
            insert(
                &db,
                n,
                i64::try_from(n / 4).unwrap(),
                search,
                preview,
                n == 114,
            );
            fixtures.push((n, search.to_owned(), preview.to_owned()));
        }
        let old = db.begin_compact_scan(1, "needle").unwrap();
        let first = db.step_compact_scan(1, old, 7, 2, 2).unwrap();
        assert!(first.rows.is_empty() && !first.done);
        db.lock()
            .execute(
                "UPDATE clips SET search_text='needle' WHERE id=?1",
                [id(129)],
            )
            .unwrap();
        let (mut got, empty) = collect(&db, old, 13, 3, 2);
        assert!(empty > 0);
        got.splice(0..0, first.rows);
        let mut expected: Vec<_> = fixtures
            .iter()
            .filter(|(n, s, p)| *n != 114 && format!("{s}\n{p}").to_lowercase().contains("needle"))
            .map(|(n, _, _)| *n)
            .collect();
        expected.sort_by_key(|n| std::cmp::Reverse((n / 4, *n)));
        assert_eq!(
            got.iter().map(|h| h.id.clone()).collect::<Vec<_>>(),
            expected.iter().map(|n| id(*n)).collect::<Vec<_>>()
        );
        let new = db.begin_compact_scan(1, "needle").unwrap();
        let (got, _) = collect(&db, new, MAX_BYTES, 32, 50);
        assert_eq!(got[0].id, id(129));
        let sep = db.begin_compact_scan(1, "ordinary\nvalue").unwrap();
        let (got, _) = collect(&db, sep, MAX_BYTES, 32, 50);
        assert_ne!(got.len(), 0);
    }
    #[test]
    fn compact_scan_large_fields_pending_and_invalid_tail() {
        let (_s, db) = setup();
        insert(
            &db,
            100,
            100,
            &format!("{}late", "x".repeat(1_100_000)),
            "",
            false,
        );
        insert(
            &db,
            101,
            101,
            "",
            &format!("{}late-preview", "x".repeat(5000)),
            false,
        );
        let preview_token = db.begin_compact_scan(1, "late-preview").unwrap();
        let (preview_hits, _) = collect(&db, preview_token, MAX_BYTES, 32, 50);
        assert_eq!(preview_hits.len(), 1);
        assert_eq!(preview_hits[0].id, id(101));
        assert!(preview_hits[0].preview_truncated);
        let t = db.begin_compact_scan(1, "late").unwrap();
        let (got, empty) = collect(&db, t, MAX_BYTES, 32, 50);
        assert_eq!(got.len(), 2);
        assert!(empty > 0);
        for n in 0..50 {
            insert(
                &db,
                n,
                i64::try_from(n).unwrap(),
                "hit",
                &"\"".repeat(5000),
                false,
            );
        }
        let t = db.begin_compact_scan(1, "hit").unwrap();
        let (got, _) = collect(&db, t, MAX_BYTES, 32, 50);
        assert_eq!(got.len(), 50);
        assert!(got
            .iter()
            .all(|x| x.preview.len() == 4096 && x.preview_truncated));
        insert(&db, 200, 200, "match", "ok", false);
        db.lock()
            .execute(
                "UPDATE clips SET preview=CAST(x'ff' AS TEXT) WHERE id=?1",
                [id(200)],
            )
            .unwrap();
        let t = db.begin_compact_scan(1, "match").unwrap();
        assert!(matches!(
            db.step_compact_scan(1, t, MAX_BYTES, 32, 50),
            Err(ScanError::Text(TextStreamError::InvalidText))
        ));
        assert!(matches!(
            db.step_compact_scan(1, t, MAX_BYTES, 32, 50),
            Err(ScanError::Snapshot(SnapshotError::Unknown))
        ));
    }
    #[test]
    fn compact_scan_encoded_limit_pending_and_row_limit() {
        let (_s, db) = setup();
        for n in 0..50 {
            insert(
                &db,
                n,
                i64::try_from(n).unwrap(),
                "hit",
                &"\0".repeat(4096),
                false,
            );
        }
        let token = db.begin_compact_scan(1, "hit").unwrap();
        let mut ids = Vec::new();
        let mut saw_pending = false;
        loop {
            let chunk = db
                .step_compact_scan(1, token, MAX_BYTES, MAX_CANDIDATES, MAX_ROWS)
                .unwrap();
            assert!(serde_json::to_vec(&chunk.rows).unwrap().len() <= MAX_OUTPUT);
            {
                let registry = db.lock_compact_registry();
                if !chunk.done {
                    saw_pending |= registry
                        .entries
                        .iter()
                        .any(|e| e.scan.as_ref().is_some_and(|s| s.pending.is_some()));
                }
            }
            ids.extend(chunk.rows.into_iter().map(|h| h.id));
            if chunk.done {
                break;
            }
        }
        assert!(saw_pending);
        assert_eq!(ids, (0..50).rev().map(id).collect::<Vec<_>>());
        let token = db.begin_compact_scan(1, "hit").unwrap();
        let first = db
            .step_compact_scan(1, token, MAX_BYTES, MAX_CANDIDATES, 1)
            .unwrap();
        assert_eq!(first.rows.len(), 1);
        let (rest, _) = collect(&db, token, MAX_BYTES, MAX_CANDIDATES, 1);
        assert_eq!(
            first
                .rows
                .into_iter()
                .chain(rest)
                .map(|h| h.id)
                .collect::<Vec<_>>(),
            ids
        );
    }
    #[test]
    fn compact_scan_real_query_plan() {
        let (_s, db) = setup();
        let conn = db.lock();
        for sql in [
            "SELECT rowid, pinned, last_used_ms FROM main.clips INDEXED BY idx_clips_compact_history WHERE removed = 0 ORDER BY last_used_ms DESC, id DESC LIMIT 1",
            "SELECT rowid, pinned, last_used_ms FROM main.clips INDEXED BY idx_clips_compact_history WHERE removed = 0 AND (last_used_ms, id) < (100, 'z') ORDER BY last_used_ms DESC, id DESC LIMIT 1",
            "SELECT rowid, pinned, last_used_ms FROM main.clips INDEXED BY idx_clips_compact_history WHERE removed = 0 AND pinned = 1 ORDER BY last_used_ms DESC, id DESC LIMIT 1",
            "SELECT rowid, pinned, last_used_ms FROM main.clips INDEXED BY idx_clips_compact_history WHERE removed = 0 AND pinned = 0 AND (last_used_ms, id) < (100, 'z') ORDER BY last_used_ms DESC, id DESC LIMIT 1",
        ] {
            let plan: Vec<String> = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap().query_map([], |r| r.get(3)).unwrap().collect::<Result<_,_>>().unwrap();
            assert!(plan.iter().any(|s| s.contains("idx_clips_compact_history")), "{plan:?}");
            assert!(!plan.iter().any(|s| s.contains("TEMP B-TREE")), "{plan:?}");
        }
    }
    #[test]
    fn compact_scan_index_and_contract() {
        let scratch = Scratch::new();
        let db = Store::open(&scratch.0).unwrap();
        assert!(matches!(
            db.begin_compact_scan(1, ""),
            Err(ScanError::Snapshot(SnapshotError::IndexMissing))
        ));
        let readonly = Store::open_readonly_recovery(&scratch.0).unwrap();
        assert!(matches!(
            readonly.begin_compact_scan(1, ""),
            Err(ScanError::Snapshot(SnapshotError::IndexMissingReadOnly))
        ));
        drop(readonly);
        db.lock()
            .execute_batch("CREATE INDEX idx_clips_compact_history ON clips(id)")
            .unwrap();
        assert!(matches!(
            db.begin_compact_scan(1, ""),
            Err(ScanError::Snapshot(SnapshotError::IndexInvalid))
        ));
        db.lock().execute_batch("DROP INDEX idx_clips_compact_history; CREATE INDEX idx_clips_compact_history ON clips(removed,last_used_ms DESC,id DESC); CREATE INDEX IF NOT EXISTS idx_compact_payload_clip ON clip_payloads(clip_id)").unwrap();
        let t = db.begin_compact_scan(1, "").unwrap();
        assert!(matches!(
            db.step_compact_scan(1, t, 0, 1, 1),
            Err(ScanError::InvalidBudget)
        ));
        assert!(matches!(
            db.cancel_compact_scan(1, t),
            Err(ScanError::Snapshot(SnapshotError::Unknown))
        ));
        let t = db.begin_compact_scan(1, "").unwrap();
        assert!(matches!(
            db.cancel_compact_scan(2, t),
            Err(ScanError::Snapshot(SnapshotError::OwnerMismatch))
        ));
        db.cancel_compact_scan(1, t).unwrap();
        let t = db.begin_compact_snapshot(1, "").unwrap();
        assert!(matches!(
            db.use_compact_snapshot(1, t, |conn, _| conn.execute_batch("COMMIT")),
            Err(SnapshotError::TransactionEnded)
        ));
        assert!(matches!(
            db.cancel_compact_snapshot(1, t),
            Err(SnapshotError::Unknown)
        ));
        let t = db.begin_compact_scan(1, "").unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = db.use_compact_snapshot(1, t, |conn, _| -> rusqlite::Result<()> {
                conn.execute_batch("COMMIT")?;
                panic!("fixture")
            });
        }));
        assert!(matches!(
            db.step_compact_scan(1, t, 1, 1, 1),
            Err(ScanError::Snapshot(SnapshotError::Unknown))
        ));
        let fresh = db.begin_compact_scan(1, "").unwrap();
        assert!(db.step_compact_scan(1, fresh, 1, 1, 1).unwrap().done);
    }
}
