//! Writing an export file.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use zip::write::{SimpleFileOptions, ZipWriter};
use zip::CompressionMethod;

use super::archive::{
    Manifest, FORMAT_NAME, FORMAT_VERSION, HISTORY_ENTRY, MANIFEST_ENTRY, PERMANENTS_ENTRY,
    SETTINGS_ENTRY,
};
use super::atomic::write_file;
use super::record::{
    HistoryRecord, PermanentRecord, Record, MAX_ENTRY_BYTES, MAX_RECORDS, MAX_SETTINGS_BYTES,
    MAX_TOTAL_BYTES,
};
use super::TransferError;
use crate::model::PermanentKind;
use crate::store::{PermGroup, PermanentRef};
use crate::{CoreError, Store};

/// Which permanent clips to export.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Permanents {
    #[default]
    None,
    All,
    /// These groups, by exact name.
    Groups(Vec<String>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Zip,
    /// The records alone, without manifest or settings.
    Jsonl,
}

/// What to export and how.
#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    pub history: bool,
    pub permanents: Permanents,
    /// The settings file's text, built by the caller.
    pub settings: Option<String>,
    /// Name the program each history clip came from.
    pub sources: bool,
    pub format: Format,
    /// Replace an existing target.
    pub overwrite: bool,
}

/// Clips that were not exported, by reason.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skipped {
    /// Deleted while the export ran.
    pub deleted: u64,
    /// The content is damaged or its file is gone.
    pub unreadable: u64,
    /// Only a record that something was copied; no content is kept.
    pub without_content: u64,
    /// Over a limit that import enforces.
    pub over_limit: u64,
    /// Permanent clips of a kind other than paste.
    pub not_paste: u64,
    /// Permanent clips moved out of the chosen groups while the export ran.
    pub changed: u64,
}

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportSummary {
    pub history: u64,
    pub permanents: u64,
    /// Names of the exported groups.
    pub groups: Vec<String>,
    pub settings: bool,
    pub skipped: Skipped,
}

/// Write the chosen parts of `store` to `target`. `progress(done, total)`
/// counts clips and is called before each one and once at the end;
/// returning `false` cancels.
///
/// # Errors
///
/// See [`TransferError`]. The target is then as it was.
pub fn export(
    store: &Store,
    target: &Path,
    options: &ExportOptions,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<ExportSummary, TransferError> {
    if let Some(settings) = &options.settings {
        if options.format == Format::Jsonl {
            return Err(TransferError::SettingsNeedZip);
        }
        if settings.len() as u64 > MAX_SETTINGS_BYTES {
            return Err(TransferError::SettingsTooLarge);
        }
    }
    let (groups, permanents) = chosen_permanents(store, &options.permanents)?;
    let ids = if options.history {
        store.live_clip_ids()?
    } else {
        Vec::new()
    };
    let mut job = Job {
        store,
        options,
        progress,
        done: 0,
        total: (ids.len() + permanents.len()) as u64,
        budget: Budget::new(MAX_RECORDS as u64, MAX_TOTAL_BYTES),
        summary: ExportSummary {
            settings: options.settings.is_some(),
            ..ExportSummary::default()
        },
    };
    write_file(target, options.overwrite, |file| {
        match options.format {
            Format::Zip => job.zip(file, &groups, &permanents, &ids)?,
            Format::Jsonl => {
                let mut out = BufWriter::new(file);
                job.budget.entry = MAX_TOTAL_BYTES;
                job.permanents(&mut out, &groups, &permanents)?;
                job.history(&mut out, &ids)?;
                out.flush()?;
            }
        }
        job.step(0)?;
        Ok(())
    })?;
    Ok(job.summary)
}

/// Group names in their order, each with its system flag.
type ChosenGroups = Vec<(String, bool)>;

/// The group names that `chosen` names, and their permanent clips without
/// their content, which is read one clip at a time.
fn chosen_permanents(
    store: &Store,
    chosen: &Permanents,
) -> Result<(ChosenGroups, Vec<PermanentRef>), TransferError> {
    if *chosen == Permanents::None {
        return Ok((Vec::new(), Vec::new()));
    }
    let existing = store.list_perm_groups()?;
    if let Permanents::Groups(names) = chosen {
        if let Some(unknown) = names
            .iter()
            .find(|n| existing.iter().all(|g| g.name != **n))
        {
            return Err(TransferError::UnknownGroup(unknown.clone()));
        }
        let groups: Vec<(String, bool)> = existing
            .into_iter()
            .filter(|g| names.contains(&g.name))
            .map(record_of)
            .collect();
        let mut permanents = Vec::new();
        for (name, _) in &groups {
            permanents.extend(store.permanent_index(Some(name))?);
        }
        return Ok((groups, permanents));
    }
    let mut groups = Vec::new();
    let mut permanents = Vec::new();
    for group in existing {
        let rows = store.permanent_index(Some(&group.name))?;
        // A system group of nothing but clips that stay behind is not worth a
        // record.
        if !group.system || rows.is_empty() || rows.iter().any(|row| row.travels) {
            groups.push(record_of(group));
        }
        permanents.extend(rows);
    }
    Ok((groups, permanents))
}

/// The record that names a group.
fn record_of(group: PermGroup) -> (String, bool) {
    (group.name, group.system)
}

fn group_record(name: &str, system: bool) -> Record {
    let name = name.to_string();
    if system {
        Record::SystemGroup(name)
    } else {
        Record::Group(name)
    }
}

/// What may still be written without making a file that import refuses.
struct Budget {
    records: u64,
    total: u64,
    entry: u64,
}

impl Budget {
    fn new(records: u64, total: u64) -> Self {
        Self {
            records,
            total,
            entry: 0,
        }
    }

    /// Account for one line of `bytes`; `false` when there is no room.
    fn take(&mut self, bytes: u64) -> bool {
        if self.records == 0 || bytes > self.entry.min(self.total) {
            return false;
        }
        self.records -= 1;
        self.entry -= bytes;
        self.total -= bytes;
        true
    }
}

struct Job<'a> {
    store: &'a Store,
    options: &'a ExportOptions,
    progress: &'a mut dyn FnMut(u64, u64) -> bool,
    done: u64,
    total: u64,
    budget: Budget,
    summary: ExportSummary,
}

impl Job<'_> {
    /// Report progress, then count `items` as done.
    fn step(&mut self, items: u64) -> Result<(), TransferError> {
        if !(self.progress)(self.done, self.total) {
            return Err(TransferError::Cancelled);
        }
        self.done += items;
        Ok(())
    }

    /// Write one record; `false` when an import would refuse it.
    fn put(&mut self, out: &mut impl Write, record: &Record) -> Result<bool, TransferError> {
        match record.encode() {
            Ok(mut line) if self.budget.take(line.len() as u64 + 1) => {
                line.push('\n');
                out.write_all(line.as_bytes())?;
                Ok(true)
            }
            _ => {
                self.summary.skipped.over_limit += 1;
                Ok(false)
            }
        }
    }

    fn zip(
        &mut self,
        file: &mut File,
        groups: &[(String, bool)],
        permanents: &[PermanentRef],
        ids: &[uuid::Uuid],
    ) -> Result<(), TransferError> {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut zip = ZipWriter::new(file);
        // Permanent clips go first, so that a huge history cannot use up the
        // record limit before them.
        if self.options.permanents != Permanents::None {
            zip.start_file(PERMANENTS_ENTRY, options)
                .map_err(std::io::Error::from)?;
            self.budget.entry = MAX_ENTRY_BYTES;
            self.permanents(&mut zip, groups, permanents)?;
        }
        if self.options.history {
            zip.start_file(HISTORY_ENTRY, options.large_file(true))
                .map_err(std::io::Error::from)?;
            self.budget.entry = MAX_ENTRY_BYTES;
            self.history(&mut zip, ids)?;
        }
        if let Some(settings) = &self.options.settings {
            zip.start_file(SETTINGS_ENTRY, options)
                .map_err(std::io::Error::from)?;
            zip.write_all(settings.as_bytes())?;
        }
        // Last, when the counts are known.
        let manifest = Manifest {
            format: FORMAT_NAME.to_string(),
            format_version: FORMAT_VERSION,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            created_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
            history: self.summary.history,
            permanents: self.summary.permanents,
            groups: self.summary.groups.clone(),
            settings: self.summary.settings,
            sources: self.options.history && self.options.sources,
        };
        let manifest = toml::to_string(&manifest).map_err(std::io::Error::other)?;
        zip.start_file(MANIFEST_ENTRY, options)
            .map_err(std::io::Error::from)?;
        zip.write_all(manifest.as_bytes())?;
        zip.finish().map_err(std::io::Error::from)?;
        Ok(())
    }

    fn permanents(
        &mut self,
        out: &mut impl Write,
        groups: &[(String, bool)],
        permanents: &[PermanentRef],
    ) -> Result<(), TransferError> {
        for (name, system) in groups {
            if self.put(out, &group_record(name, *system))? {
                self.summary.groups.push(name.clone());
            }
        }
        for row in permanents {
            // One body in memory, and a place to cancel before each.
            self.step(1)?;
            if !row.travels {
                self.summary.skipped.not_paste += 1;
                continue;
            }
            let Some(permanent) = self.store.get_permanent(row.id)? else {
                self.summary.skipped.deleted += 1;
                continue;
            };
            // The clips were chosen by the group they were in then.
            let group = permanent.group.clone();
            let listed = groups.iter().any(|(name, _)| *name == group);
            if !listed && self.options.permanents != Permanents::All {
                self.summary.skipped.changed += 1;
                continue;
            }
            let js = permanent.script().map(ToString::to_string);
            let record = Record::Permanent(PermanentRecord {
                js,
                group: permanent.group,
                name: permanent.name,
                hotkey: permanent.hotkey,
                text: permanent.body,
                is_macro: permanent.kind == PermanentKind::Macro,
            });
            if self.put(out, &record)? {
                self.summary.permanents += 1;
                // Moved to a group made since: it travels with the clip.
                if !listed && !self.summary.groups.contains(&group) {
                    let system = self
                        .store
                        .list_perm_groups()?
                        .iter()
                        .any(|g| g.system && g.name == group);
                    if self.put(out, &group_record(&group, system))? {
                        self.summary.groups.push(group);
                    }
                }
            }
        }
        Ok(())
    }

    /// One clip at a time, so that only its payloads are in memory.
    fn history(&mut self, out: &mut impl Write, ids: &[uuid::Uuid]) -> Result<(), TransferError> {
        for &id in ids {
            self.step(1)?;
            let (clip, mut payloads) = match self.store.get_clip(id) {
                Ok(Some((clip, payloads))) if !clip.removed => (clip, payloads),
                Ok(_) => {
                    self.summary.skipped.deleted += 1;
                    continue;
                }
                Err(CoreError::Corrupt { .. }) => {
                    self.summary.skipped.unreadable += 1;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            payloads.retain(|(mime, _)| !crate::hash::is_native(mime));
            if payloads.is_empty() {
                self.summary.skipped.without_content += 1;
                continue;
            }
            let sources = self.options.sources;
            let record = Record::History(HistoryRecord {
                created_ms: Some(clip.created_ms),
                used_ms: Some(clip.last_used_ms),
                pinned: clip.pinned,
                title: self.store.clip_title(id)?,
                payloads,
                source_app: clip.source_app.filter(|_| sources),
                source_os: sources.then_some(clip.source_os),
            });
            if self.put(out, &record)? {
                self.summary.history += 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Budget;

    #[test]
    fn budget_stops_at_the_record_entry_and_total_limits() {
        let mut budget = Budget::new(3, 25);
        budget.entry = 10;
        assert!(budget.take(10));
        assert!(!budget.take(1), "entry full");
        budget.entry = 100;
        assert!(!budget.take(16), "over the total");
        assert!(budget.take(5));
        assert!(budget.take(5));
        assert!(!budget.take(1), "no records left");
    }
}
