//! Importing an export: what would change, then the change itself. Import
//! only adds: nothing in the store is deleted, replaced or moved.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

pub use super::merge::takes_typing_key;
use super::merge::{clean_name, kept_payloads, merge, HistoryCandidate, Incoming, Snapshot};
use super::record::{Cap, DecodeError, Record, MAX_RECORDS};
use super::source::{ImportSource, Item, ItemDigest};
use super::TransferError;
use crate::config::MonitorConfig;
use crate::ignore_patterns::IgnorePatterns;
use crate::policy::Limits;
use crate::store::store_import::{ImportFiles, LegacyHashes};
use crate::Store;

/// Most entries each list in a [`Summary`] holds; the counts are complete.
pub const LIST_CAP: usize = 100;

/// Keeps or drops payloads of one history record by the program it came from
/// (`None` when the file names none), or refuses the record with a fixed
/// reason.
pub type Admit<'a> =
    dyn Fn(Option<&str>, &mut Vec<(String, Vec<u8>)>) -> Result<(), &'static str> + 'a;

/// What the caller allows in. Core has neither the daemon's privacy rules nor
/// the platform's chords, so those come as functions.
pub struct Policy<'a> {
    /// The retention limits as they are enforced (strict mode applied).
    pub limits: Limits,
    /// `max_bytes` and `format_limits` apply to imports too.
    pub monitor: &'a MonitorConfig,
    /// `privacy.ignore_patterns`.
    pub ignore_patterns: &'a [String],
    /// Whether capture would store this MIME type.
    pub wants: &'a dyn Fn(&str) -> bool,
    pub admit: &'a Admit<'a>,
    /// A chord in one spelling, or `None` when it is not a chord.
    pub chord: &'a dyn Fn(&str) -> Option<String>,
    /// The hotkeys the settings already use.
    pub reserved_chords: &'a [String],
    /// Store no source program (strict mode).
    pub drop_source: bool,
}

/// Why something in the file was not imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Refusal {
    /// No payload of a format and size that capture would store.
    NotAllowed,
    /// It matches a never-store pattern.
    IgnorePattern,
    /// A rule about its program, with the caller's reason.
    Rule(&'static str),
    /// No room within the history limits.
    HistoryLimit,
    /// Over a cap on the file's content.
    OverCap(Cap),
    /// Not a valid record.
    Invalid,
}

/// What happens to the records of one kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    pub new: u64,
    /// Already there, or earlier in the file.
    pub duplicate: u64,
    /// Deleted here recently, so it stays deleted.
    pub deleted: u64,
    pub refused: BTreeMap<Refusal, u64>,
}

/// The first [`LIST_CAP`] items and how many there were.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed<T> {
    pub items: Vec<T>,
    pub count: u64,
}

impl<T> Default for Listed<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            count: 0,
        }
    }
}

impl<T> Listed<T> {
    pub(crate) fn push(&mut self, item: T) {
        self.count += 1;
        if self.items.len() < LIST_CAP {
            self.items.push(item);
        }
    }
}

/// A permanent clip added under another name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    pub group: String,
    pub from: String,
    pub to: String,
}

/// Why a permanent clip is added without its hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyProblem {
    Invalid,
    InUse,
    /// Bound system-wide it would take a typing or clipboard key.
    Unsafe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedHotkey {
    pub group: String,
    pub name: String,
    pub hotkey: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedHotkey {
    pub group: String,
    pub name: String,
    pub hotkey: String,
    pub why: HotkeyProblem,
}

/// What an import does, or did. It holds no clip content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub history: Counts,
    pub permanents: Counts,
    /// Lines that are not a record; their kind is unknown.
    pub lines_refused: BTreeMap<Refusal, u64>,
    pub renamed: Listed<Renamed>,
    /// Every one, not only the first [`LIST_CAP`]: each takes a key from all
    /// programs.
    pub hotkeys_added: Vec<AddedHotkey>,
    pub hotkeys_dropped: Listed<DroppedHotkey>,
    pub new_groups: Listed<String>,
    /// Names of fields that were ignored.
    pub unknown_fields: Vec<String>,
    /// Records of a type this version does not know, skipped.
    pub unknown_types: u64,
    /// What the source has to say about itself, to be shown as it stands.
    pub messages: Vec<String>,
    /// The file's settings, not applied.
    pub settings: Option<String>,
    /// Identifies what was read; [`stage`] refuses anything else.
    pub digest: String,
}

/// An import that is ready to be committed: what was read, and the large
/// files written for it. Dropping it cancels it.
pub struct Staged<'a> {
    source: &'a dyn ImportSource,
    files: ImportFiles<'a>,
    incoming: Incoming,
    legacy: LegacyHashes,
    /// What [`stage`] chose: the commit adds no other history.
    chosen: HashSet<usize>,
}

impl Staged<'_> {
    /// Add everything in one transaction, merged again with what the store
    /// holds by then. The store is locked until this returns, so `progress`
    /// must not use it. The caller keeps captures out meanwhile and passes
    /// the policy as it is now; its filters are not run again.
    ///
    /// # Errors
    ///
    /// See [`TransferError`]. The store is then as it was.
    pub fn commit(
        self,
        policy: &Policy<'_>,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Summary, TransferError> {
        let Self {
            source,
            mut files,
            incoming,
            mut legacy,
            chosen,
        } = self;
        files.transaction(|tx| {
            let snapshot = tx.snapshot(&mut legacy)?;
            let decisions = merge(
                &incoming,
                &snapshot,
                &policy.limits,
                policy.chord,
                policy.reserved_chords,
                Some(&chosen),
                now_ms(),
            );
            for group in &decisions.groups {
                tx.add_group(group, incoming.system_groups.contains(group))?;
            }
            let history: HashMap<usize, &HistoryCandidate> =
                incoming.history.iter().map(|c| (c.ord, c)).collect();
            replay(source, &incoming.digests, progress, |ord, record| {
                match record {
                    Record::History(record) => {
                        if let (Some(&used_ms), Some(&clip)) =
                            (decisions.history.get(&ord), history.get(&ord))
                        {
                            tx.add_clip(clip, used_ms, &kept_payloads(record, &clip.keep))?;
                        }
                    }
                    Record::Permanent(record) => {
                        if let Some((name, hotkey)) = decisions.permanents.get(&ord) {
                            let group = clean_name(&record.group);
                            tx.add_permanent(
                                &group,
                                name,
                                hotkey.as_deref(),
                                record.is_macro,
                                &record.text,
                                record.js.as_deref(),
                            )?;
                        }
                    }
                    Record::Group(_) | Record::SystemGroup(_) => {}
                }
                Ok(())
            })?;
            Ok(decisions.summary)
        })
    }
}

/// Read `source` again, holding it to the `digests` of the first reading.
/// `progress` is called before each item and once at the end.
fn replay(
    source: &dyn ImportSource,
    digests: &[ItemDigest],
    progress: &mut dyn FnMut(u64, u64) -> bool,
    mut each: impl FnMut(usize, Record) -> Result<(), TransferError>,
) -> Result<(), TransferError> {
    let total = digests.len() as u64;
    let mut step = |done: usize| {
        if progress(done as u64, total) {
            Ok(())
        } else {
            Err(TransferError::Cancelled)
        }
    };
    let mut ord = 0;
    source.read(&mut |digest, item| {
        step(ord)?;
        if matches!(item, Item::Blank) {
            return Ok(());
        }
        if digests.get(ord) != Some(&digest) {
            return Err(TransferError::Changed);
        }
        if let Item::Record(decoded) = item {
            each(ord, decoded.record)?;
        }
        ord += 1;
        Ok(())
    })?;
    if ord != digests.len() {
        return Err(TransferError::Changed);
    }
    step(ord)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Read the whole source once, filtering as it goes.
fn read(
    source: &dyn ImportSource,
    policy: &Policy<'_>,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Incoming, TransferError> {
    let patterns = IgnorePatterns::compile(policy.ignore_patterns);
    let now = now_ms();
    let mut incoming = Incoming::default();
    let mut whole = Sha256::new();
    let mut unknown = BTreeSet::new();
    let mut records = 0;
    source.read(&mut |digest, item| {
        let ord = incoming.digests.len();
        if !progress(ord as u64, 0) {
            return Err(TransferError::Cancelled);
        }
        if matches!(item, Item::Blank) {
            return Ok(());
        }
        whole.update(digest);
        incoming.digests.push(digest);
        if matches!(item, Item::Record(_) | Item::Refused(_)) {
            records += 1;
            if records > MAX_RECORDS {
                return Err(TransferError::BadFile("too many records"));
            }
        }
        match item {
            Item::Record(decoded) => {
                for name in decoded.unknown_fields {
                    if unknown.len() < LIST_CAP {
                        unknown.insert(name);
                    }
                }
                incoming.add(ord, decoded.record, policy, &patterns, now);
            }
            Item::Refused(why) => {
                let why = match why {
                    DecodeError::NewerFormat => return Err(TransferError::NewerFormat),
                    DecodeError::UnknownType => {
                        incoming.summary.unknown_types += 1;
                        return Ok(());
                    }
                    DecodeError::OverCap(cap) => Refusal::OverCap(cap),
                    DecodeError::Invalid(_) => Refusal::Invalid,
                };
                *incoming.summary.lines_refused.entry(why).or_default() += 1;
            }
            Item::Settings(text) => incoming.summary.settings = Some(text),
            Item::UnknownFields(names) => unknown.extend(names),
            Item::Message(text) => incoming.summary.messages.push(text),
            Item::UnknownRecords(count) => incoming.summary.unknown_types += count,
            Item::Blank => {}
        }
        Ok(())
    })?;
    incoming.summary.unknown_fields = unknown.into_iter().collect();
    incoming.summary.digest = whole
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
    Ok(incoming)
}

/// What importing `source` would do. Nothing is written. `progress` counts
/// items read, of a total not yet known (0).
///
/// # Errors
///
/// See [`TransferError`].
pub fn plan(
    store: &Store,
    source: &dyn ImportSource,
    policy: &Policy<'_>,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Summary, TransferError> {
    let incoming = read(source, policy, progress)?;
    let snapshot = store.import_snapshot(&mut LegacyHashes::new())?;
    Ok(planned(&incoming, &snapshot, policy))
}

/// [`plan`] for an import that retention under `policy.limits` runs ahead of,
/// as when settings that change the limits are applied first.
///
/// # Errors
///
/// See [`TransferError`].
pub fn plan_after_retention(
    store: &Store,
    source: &dyn ImportSource,
    policy: &Policy<'_>,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Summary, TransferError> {
    let incoming = read(source, policy, progress)?;
    let snapshot = store.import_snapshot_after(&policy.limits, &mut LegacyHashes::new())?;
    Ok(planned(&incoming, &snapshot, policy))
}

fn planned(incoming: &Incoming, snapshot: &Snapshot, policy: &Policy<'_>) -> Summary {
    merge(
        incoming,
        snapshot,
        &policy.limits,
        policy.chord,
        policy.reserved_chords,
        None,
        now_ms(),
    )
    .summary
}

/// The first half of an import, which can take its time: read and check the
/// source and write the large files, without holding up the store.
///
/// # Errors
///
/// [`TransferError::Changed`] when the source is not the one `digest` names.
/// The store is then, and on any other error, as it was.
pub fn stage<'a>(
    store: &'a Store,
    source: &'a dyn ImportSource,
    digest: &str,
    policy: &Policy<'_>,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Staged<'a>, TransferError> {
    let mut files = store.import_files()?.ok_or(TransferError::BlobLock)?;
    let incoming = read(source, policy, progress)?;
    if incoming.summary.digest != digest {
        return Err(TransferError::Changed);
    }
    let mut legacy = LegacyHashes::new();
    let snapshot = store.import_snapshot(&mut legacy)?;
    let decisions = merge(
        &incoming,
        &snapshot,
        &policy.limits,
        policy.chord,
        policy.reserved_chords,
        None,
        now_ms(),
    );
    let large: HashMap<usize, &HistoryCandidate> = incoming
        .history
        .iter()
        .filter(|c| c.large && decisions.history.contains_key(&c.ord))
        .map(|c| (c.ord, c))
        .collect();
    if !large.is_empty() {
        replay(source, &incoming.digests, progress, |ord, record| {
            if let (Record::History(record), Some(clip)) = (record, large.get(&ord)) {
                files.write(&kept_payloads(record, &clip.keep))?;
            }
            Ok(())
        })?;
    }
    Ok(Staged {
        source,
        files,
        chosen: decisions.history.into_keys().collect(),
        incoming,
        legacy,
    })
}

/// [`stage`] and [`Staged::commit`] in one.
///
/// # Errors
///
/// See [`TransferError`]. The store is then as it was.
pub fn apply(
    store: &Store,
    source: &dyn ImportSource,
    digest: &str,
    policy: &Policy<'_>,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Summary, TransferError> {
    stage(store, source, digest, policy, progress)?.commit(policy, progress)
}
