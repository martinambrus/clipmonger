//! What to take from a file: the capture filters and the merge rules. No
//! I/O, so that a plan and the commit decide by the same code.

use std::collections::{HashMap, HashSet};

use sha2::{Digest, Sha256};

use super::import::{AddedHotkey, DroppedHotkey, HotkeyProblem, Policy, Refusal, Renamed, Summary};
use super::record::{
    Cap, HistoryRecord, PermanentRecord, Record, MAX_GROUPS, MAX_NAME_CHARS, MAX_PERMANENT_BYTES,
};
use super::source::ItemDigest;
use crate::config::{format_class, text_companion};
use crate::hash::{is_native, spelling_hashes};
use crate::ignore_patterns::IgnorePatterns;
use crate::policy::Limits;

const DAY_MS: i64 = 86_400_000;

/// A history record that passed the filters. Its content is read again when
/// it is stored.
pub(crate) struct HistoryCandidate {
    /// Its place among the items of the source.
    pub ord: usize,
    /// Every identity a clip with this content may be stored under.
    pub hashes: Vec<String>,
    pub created_ms: i64,
    pub used_ms: i64,
    pub pinned: bool,
    /// Counted against `max_images`.
    pub picture: bool,
    pub bytes: u64,
    /// Whether any payload goes to a file of its own.
    pub large: bool,
    /// The formats the filters let through.
    pub keep: Vec<String>,
    pub title: String,
    pub source_app: Option<String>,
    pub source_os: String,
}

/// A group or permanent record, in the order of the file.
pub(crate) enum PermItem {
    Group(String),
    Clip {
        ord: usize,
        group: String,
        name: String,
        hotkey: Option<String>,
        body: ItemDigest,
    },
}

/// What one reading of a source holds.
#[derive(Default)]
pub(crate) struct Incoming {
    pub history: Vec<HistoryCandidate>,
    pub permanents: Vec<PermItem>,
    /// Groups a record marks as for hotkeys only, wherever it stands.
    pub system_groups: HashSet<String>,
    /// One digest per item.
    pub digests: Vec<ItemDigest>,
    /// The part of the summary that does not depend on the store.
    pub summary: Summary,
}

/// What the store holds that the merge rules ask about.
#[derive(Default)]
pub(crate) struct Snapshot {
    pub live: HashSet<String>,
    /// Identities of clips deleted recently enough to stay deleted.
    pub removed: HashSet<String>,
    pub unpinned: u64,
    pub unpinned_pictures: u64,
    /// Bytes of all live clips, pinned ones included.
    pub bytes: u64,
    pub newest_ms: Option<i64>,
    pub groups: HashSet<String>,
    pub permanents: Vec<StoredPermanent>,
}

pub(crate) struct StoredPermanent {
    pub group: String,
    pub name: String,
    pub hotkey: Option<String>,
    /// `None` for the system kind: it only takes up its name.
    pub body: Option<ItemDigest>,
}

/// What to add.
pub(crate) struct Decisions {
    /// Place in the source to the time the clip is stored as used.
    pub history: HashMap<usize, i64>,
    /// Place in the source to the name and hotkey the permanent gets.
    pub permanents: HashMap<usize, (String, Option<String>)>,
    pub groups: Vec<String>,
    pub summary: Summary,
}

/// What tells two permanent clips of one name apart.
pub(crate) fn permanent_digest(is_macro: bool, body: &str, js: Option<&str>) -> ItemDigest {
    let mut digest = Sha256::new();
    digest.update([u8::from(is_macro)]);
    digest.update(body.as_bytes());
    if let Some(js) = js.filter(|js| !js.trim().is_empty()) {
        // A byte no text has, so that the two parts cannot run together.
        digest.update([0xff]);
        digest.update(js.as_bytes());
    }
    digest.finalize().into()
}

/// Drop the NUL terminators capture drops from text.
fn trim_terminators(payloads: &mut [(String, Vec<u8>)]) {
    for (mime, bytes) in payloads {
        if mime.to_ascii_lowercase().starts_with("text/") {
            while bytes.last() == Some(&0) {
                bytes.pop();
            }
        }
    }
}

/// The payloads of a record that `keep` names, as they are stored.
pub(crate) fn kept_payloads(record: HistoryRecord, keep: &[String]) -> Vec<(String, Vec<u8>)> {
    let mut payloads = record.payloads;
    payloads.retain(|(mime, _)| keep.contains(mime));
    trim_terminators(&mut payloads);
    payloads
}

/// Put a history record through what capture would refuse.
fn history_candidate(
    ord: usize,
    record: HistoryRecord,
    policy: &Policy<'_>,
    patterns: &IgnorePatterns,
    now: i64,
) -> Result<HistoryCandidate, Refusal> {
    let created = record.created_ms;
    let used = record.used_ms.or(created).unwrap_or(now);
    let mut payloads = record.payloads;
    payloads.retain(|(mime, _)| !is_native(mime));
    trim_terminators(&mut payloads);
    // Patterns and rules see every format, as they do at capture, before any
    // is dropped for its type or size.
    if patterns.matches(&payloads) {
        return Err(Refusal::IgnorePattern);
    }
    (policy.admit)(record.source_app.as_deref(), &mut payloads).map_err(Refusal::Rule)?;
    payloads.retain(|(mime, _)| (policy.wants)(mime));
    let max = policy.monitor.max_bytes;
    let over = |bytes: &[u8]| bytes.len() as u64 > max;
    let text_over = payloads
        .iter()
        .any(|(mime, bytes)| format_class(mime) == Some("text") && over(bytes));
    payloads.retain(|(mime, bytes)| !(over(bytes) || text_over && text_companion(mime)));
    policy.monitor.filter_format_limits(&mut payloads);
    if payloads.iter().all(|(_, bytes)| bytes.is_empty()) {
        return Err(Refusal::NotAllowed);
    }
    let mut hashes = spelling_hashes(&payloads, true);
    if payloads.iter().any(|(mime, _)| mime == "image/png") {
        hashes.extend(spelling_hashes(&payloads, false));
    }
    let title =
        crate::store::clean_title(&record.title).map_err(|_| Refusal::OverCap(Cap::Title))?;
    Ok(HistoryCandidate {
        ord,
        hashes,
        created_ms: created.unwrap_or(now).clamp(0, now),
        // Still ahead of the clock if the file says so: `stored_times` brings
        // it back without losing the order.
        used_ms: used.max(0),
        pinned: record.pinned,
        picture: payloads.iter().all(|(mime, _)| mime.starts_with("image/")),
        bytes: payloads.iter().map(|(_, bytes)| bytes.len() as u64).sum(),
        large: payloads
            .iter()
            .any(|(_, bytes)| bytes.len() > crate::store::INLINE_LIMIT),
        keep: payloads.into_iter().map(|(mime, _)| mime).collect(),
        title,
        source_app: record.source_app.filter(|_| !policy.drop_source),
        source_os: record
            .source_os
            .unwrap_or_else(|| std::env::consts::OS.to_string()),
    })
}

/// A group or permanent name as stored.
pub(crate) fn clean_name(name: &str) -> String {
    name.replace(char::is_control, " ").trim().to_string()
}

impl Incoming {
    /// Take in the record at `ord`.
    pub(crate) fn add(
        &mut self,
        ord: usize,
        record: Record,
        policy: &Policy<'_>,
        patterns: &IgnorePatterns,
        now: i64,
    ) {
        // A source other than our own lines has not checked these.
        let capped = record.check_fields();
        match record {
            Record::History(history) => {
                let candidate = capped
                    .map_err(Refusal::OverCap)
                    .and_then(|()| history_candidate(ord, history, policy, patterns, now));
                match candidate {
                    Ok(candidate) => self.history.push(candidate),
                    Err(why) => *self.summary.history.refused.entry(why).or_default() += 1,
                }
            }
            Record::Permanent(permanent) => {
                let item = capped
                    .map_err(Refusal::OverCap)
                    .and_then(|()| permanent_item(ord, &permanent));
                self.add_permanent(item);
            }
            Record::Group(name) => self.add_group(capped, &name, false),
            Record::SystemGroup(name) => self.add_group(capped, &name, true),
        }
    }

    fn add_group(&mut self, capped: Result<(), Cap>, name: &str, system: bool) {
        let item = capped.map_err(Refusal::OverCap).and_then(|()| {
            Some(clean_name(name))
                .filter(|name| !name.is_empty())
                .ok_or(Refusal::Invalid)
        });
        if let (Ok(name), true) = (&item, system) {
            self.system_groups.insert(name.clone());
        }
        self.add_permanent(item.map(PermItem::Group));
    }

    fn add_permanent(&mut self, item: Result<PermItem, Refusal>) {
        match item {
            Ok(item) => self.permanents.push(item),
            Err(why) => *self.summary.permanents.refused.entry(why).or_default() += 1,
        }
    }
}

fn permanent_item(ord: usize, record: &PermanentRecord) -> Result<PermItem, Refusal> {
    let js = record.js.as_deref().filter(|js| !js.trim().is_empty());
    if record.text.len() + js.map_or(0, str::len) > MAX_PERMANENT_BYTES {
        return Err(Refusal::OverCap(super::record::Cap::Permanent));
    }
    let group = clean_name(&record.group);
    let name = clean_name(&record.name);
    let empty = record.text.is_empty() && !(record.is_macro && js.is_some());
    if group.is_empty() || name.is_empty() || empty {
        return Err(Refusal::Invalid);
    }
    Ok(PermItem::Clip {
        ord,
        group,
        name,
        hotkey: record
            .hotkey
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_string),
        body: permanent_digest(record.is_macro, &record.text, js),
    })
}

/// The times imported clips are stored as used: below the newest local clip,
/// so that plain paste stays local, not ahead of `now`, and in the order they
/// had.
fn stored_times(newest_first: &[&HistoryCandidate], newest_ms: Option<i64>, now: i64) -> Vec<i64> {
    let after_now = now.saturating_add(1);
    let newest = newest_ms.map_or(after_now, |newest| newest.min(after_now));
    let mut last: Option<(i64, i64)> = None;
    newest_first
        .iter()
        .map(|c| {
            let stored = match last {
                Some((used, stored)) if used == c.used_ms => stored,
                _ => c
                    .used_ms
                    .min(last.map_or(newest, |(_, stored)| stored).saturating_sub(1)),
            };
            last = Some((c.used_ms, stored));
            stored
        })
        .collect()
}

/// Choose the history records to add. `planned`, when given, holds the ones
/// that may be added: what the user was told, and what has its files.
fn merge_history(
    incoming: &Incoming,
    snapshot: &Snapshot,
    limits: &Limits,
    planned: Option<&HashSet<usize>>,
    now: i64,
    decisions: &mut Decisions,
) {
    let counts = &mut decisions.summary.history;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut wanted: Vec<&HistoryCandidate> = Vec::new();
    for candidate in &incoming.history {
        let hashes = || candidate.hashes.iter().map(String::as_str);
        if hashes().any(|h| snapshot.live.contains(h) || seen.contains(h)) {
            counts.duplicate += 1;
        } else if hashes().any(|h| snapshot.removed.contains(h)) {
            counts.deleted += 1;
        } else {
            seen.extend(hashes());
            wanted.push(candidate);
        }
    }
    wanted.sort_by_key(|c| (std::cmp::Reverse(c.used_ms), c.ord));
    let times = stored_times(&wanted, snapshot.newest_ms, now);
    let mut order: Vec<(&HistoryCandidate, i64)> = wanted.into_iter().zip(times).collect();
    // Pinned clips are asked for, so they get the room first.
    order.sort_by_key(|(c, _)| !c.pinned);
    let cutoff = (limits.max_age_days > 0).then(|| {
        let days = i64::try_from(limits.max_age_days).unwrap_or(i64::MAX);
        now.saturating_sub(days.saturating_mul(DAY_MS))
    });
    let mut others = snapshot.unpinned;
    let mut pictures = 0;
    if limits.max_images > 0 {
        pictures = snapshot.unpinned_pictures;
        others = others.saturating_sub(pictures);
    }
    let mut bytes = snapshot.bytes;
    for (candidate, used_ms) in order {
        let (count, max) = if candidate.picture && limits.max_images > 0 {
            (&mut pictures, limits.max_images)
        } else {
            (&mut others, limits.max_items)
        };
        let room = planned.is_none_or(|p| p.contains(&candidate.ord))
            && bytes.saturating_add(candidate.bytes) <= limits.max_store_bytes
            && (candidate.pinned || *count < max && cutoff.is_none_or(|cutoff| used_ms >= cutoff));
        if room {
            bytes += candidate.bytes;
            if !candidate.pinned {
                *count += 1;
            }
            counts.new += 1;
            decisions.history.insert(candidate.ord, used_ms);
        } else {
            *counts.refused.entry(Refusal::HistoryLimit).or_default() += 1;
        }
    }
}

/// `name (n)`, cut so that it stays within the name cap.
fn numbered(name: &str, n: u64) -> String {
    let suffix = format!(" ({n})");
    let keep = MAX_NAME_CHARS.saturating_sub(suffix.len());
    let mut out: String = name.chars().take(keep).collect();
    out.push_str(&suffix);
    out
}

type Key = (String, String);

/// The names taken in each group, and the texts stored under them.
#[derive(Default)]
struct Names {
    taken: HashMap<Key, HashSet<ItemDigest>>,
    /// For a name that had to be numbered: the texts under it and its
    /// numbers, and the next number to look at. Kept so that a file full of
    /// one name is not walked from the start each time.
    families: HashMap<Key, (HashSet<ItemDigest>, u64)>,
}

impl Names {
    /// The name to store `body` under, or `None` when it is there already.
    fn place(&mut self, group: &str, name: &str, body: ItemDigest) -> Option<String> {
        let key = (group.to_string(), name.to_string());
        let Some(bodies) = self.taken.get(&key) else {
            self.taken.entry(key).or_default().insert(body);
            return Some(name.to_string());
        };
        if bodies.contains(&body) {
            return None;
        }
        let (texts, next) = self
            .families
            .entry(key)
            .or_insert_with(|| (bodies.clone(), 2));
        loop {
            let candidate = (group.to_string(), numbered(name, *next));
            match self.taken.get(&candidate) {
                Some(found) => texts.extend(found.iter().copied()),
                None if texts.contains(&body) => return None,
                None => {
                    let numbered = candidate.1.clone();
                    self.taken.entry(candidate).or_default().insert(body);
                    return Some(numbered);
                }
            }
            *next += 1;
        }
    }
}

/// Whether a chord, in the one spelling [`Policy::chord`] gives, is a key
/// that typing or the clipboard needs: one without ctrl, alt or super that is
/// not a function key, or a copy, cut or paste key.
#[must_use]
pub fn takes_typing_key(chord: &str) -> bool {
    let chord = chord.to_ascii_lowercase();
    let (mods, key) = chord.rsplit_once('+').unwrap_or(("", &chord));
    let held = mods
        .split('+')
        .any(|m| matches!(m, "ctrl" | "alt" | "super"));
    let function_key = key
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    let clipboard = matches!(key, "c" | "v" | "x");
    !held && !function_key
        || matches!(mods, "ctrl" | "super") && clipboard
        || mods == "ctrl" && key == "insert"
}

fn merge_permanents(
    incoming: &Incoming,
    snapshot: &Snapshot,
    chord: &dyn Fn(&str) -> Option<String>,
    reserved: &[String],
    decisions: &mut Decisions,
) {
    let mut names = Names::default();
    for stored in &snapshot.permanents {
        let texts = names
            .taken
            // As a record's name is read, so that one holding a control
            // character is still found.
            .entry((stored.group.clone(), clean_name(&stored.name)))
            .or_default();
        texts.extend(stored.body);
    }
    let normal = |raw: &str| chord(raw).unwrap_or_else(|| raw.to_string());
    let mut chords: HashSet<String> = snapshot
        .permanents
        .iter()
        .filter_map(|p| p.hotkey.as_deref())
        .chain(reserved.iter().map(String::as_str))
        .map(normal)
        .collect();
    let mut groups = snapshot.groups.clone();
    let summary = &mut decisions.summary;
    for item in &incoming.permanents {
        let (PermItem::Group(group) | PermItem::Clip { group, .. }) = item;
        if !groups.contains(group) && groups.len() >= MAX_GROUPS {
            let refused = &mut summary.permanents.refused;
            *refused.entry(Refusal::OverCap(Cap::Groups)).or_default() += 1;
            continue;
        }
        let group = match item {
            PermItem::Group(group) => group,
            PermItem::Clip {
                ord,
                group,
                name,
                hotkey,
                body,
            } => {
                let Some(placed) = names.place(group, name, *body) else {
                    summary.permanents.duplicate += 1;
                    continue;
                };
                summary.permanents.new += 1;
                if placed != *name {
                    summary.renamed.push(Renamed {
                        group: group.clone(),
                        from: name.clone(),
                        to: placed.clone(),
                    });
                }
                let hotkey = hotkey.as_ref().and_then(|raw| {
                    let why = match chord(raw) {
                        Some(chord) if takes_typing_key(&chord) => HotkeyProblem::Unsafe,
                        Some(chord) if chords.insert(chord.clone()) => {
                            summary.hotkeys_added.push(AddedHotkey {
                                group: group.clone(),
                                name: placed.clone(),
                                hotkey: raw.clone(),
                            });
                            return Some(raw.clone());
                        }
                        Some(_) => HotkeyProblem::InUse,
                        None => HotkeyProblem::Invalid,
                    };
                    summary.hotkeys_dropped.push(DroppedHotkey {
                        group: group.clone(),
                        name: placed.clone(),
                        hotkey: raw.clone(),
                        why,
                    });
                    None
                });
                decisions.permanents.insert(*ord, (placed, hotkey));
                group
            }
        };
        if groups.insert(group.clone()) {
            summary.new_groups.push(group.clone());
            decisions.groups.push(group.clone());
        }
    }
}

/// Decide what of `incoming` to add to a store that holds `snapshot`.
pub(crate) fn merge(
    incoming: &Incoming,
    snapshot: &Snapshot,
    limits: &Limits,
    chord: &dyn Fn(&str) -> Option<String>,
    reserved: &[String],
    planned: Option<&HashSet<usize>>,
    now: i64,
) -> Decisions {
    let mut decisions = Decisions {
        history: HashMap::new(),
        permanents: HashMap::new(),
        groups: Vec::new(),
        summary: incoming.summary.clone(),
    };
    merge_history(incoming, snapshot, limits, planned, now, &mut decisions);
    merge_permanents(incoming, snapshot, chord, reserved, &mut decisions);
    decisions
}
