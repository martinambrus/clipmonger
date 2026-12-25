//! The writes of an import: large files ahead of time, then every row in one
//! transaction.

use std::collections::HashMap;

use super::{
    clip_ids, db_err, enforce_limits, group_names, i64_from_u64, i64_from_usize, native_id_of,
    now_ms, put_title, readonly_err, set_clip_pos, set_group_pos, validate_db_keys, write_tx,
    Connection, CoreError, Store, TransactionBehavior, INLINE_LIMIT, LEFTOVER_INTENTS,
    PICTURE_ONLY, TOMBSTONE_MS,
};
use crate::policy::Limits;
use crate::transfer::merge::{permanent_digest, HistoryCandidate, Snapshot, StoredPermanent};
use rusqlite::{params, Transaction};
use std::fs;
use std::sync::atomic::Ordering;
use uuid::Uuid;

/// Identities computed for clips stored before the content hash, by id, so
/// that each is loaded once.
pub(crate) type LegacyHashes = HashMap<String, Option<String>>;

impl Store {
    fn legacy_hash(&self, conn: &Connection, id: &str) -> Option<String> {
        Self::try_load_payloads(conn, &self.blobs, id)
            .map(|payloads| crate::hash::legacy_content_hash(&payloads))
    }

    /// What the merge rules ask about, as it is now. The lock is taken for
    /// one clip at a time where content has to be loaded.
    pub(crate) fn import_snapshot(&self, legacy: &mut LegacyHashes) -> Result<Snapshot, CoreError> {
        let old: Vec<String> = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare("SELECT id, content_hash FROM clips WHERE removed=0 AND bytes_total>0")
                .map_err(|e| db_err(&e))?;
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| db_err(&e))?
                .collect::<Result<_, _>>()
                .map_err(|e| db_err(&e))?;
            rows.into_iter()
                .filter(|(_, hash)| !crate::hash::is_canonical_hash(hash))
                .map(|(id, _)| id)
                .collect()
        };
        for id in old {
            legacy
                .entry(id)
                .or_insert_with_key(|id| self.legacy_hash(&self.lock(), id));
        }
        self.read_snapshot(&self.lock(), legacy)
    }

    /// [`Self::import_snapshot`] of what retention under `limits` would
    /// leave. Nothing is deleted.
    pub(crate) fn import_snapshot_after(
        &self,
        limits: &Limits,
        legacy: &mut LegacyHashes,
    ) -> Result<Snapshot, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        // Loads the old identities without holding the lock throughout.
        self.import_snapshot(legacy)?;
        let conn = self.lock();
        // Dropped without a commit, which rolls the trial run back.
        let tx = write_tx(&conn).map_err(|e| db_err(&e))?;
        validate_db_keys(&tx)?;
        enforce_limits(&tx, limits)?;
        self.read_snapshot(&tx, legacy)
    }

    fn read_snapshot(
        &self,
        conn: &Connection,
        legacy: &mut LegacyHashes,
    ) -> Result<Snapshot, CoreError> {
        let mut snapshot = Snapshot::default();
        let cutoff = now_ms().saturating_sub(TOMBSTONE_MS);
        let mut stmt = conn
            .prepare(&format!(
                "SELECT clips.id, content_hash, removed, pinned, bytes_total, last_used_ms, \
                 t.deleted_ms, {PICTURE_ONLY} \
                 FROM clips LEFT JOIN tombstones t ON t.clip_id=clips.id"
            ))
            .map_err(|e| db_err(&e))?;
        let mut rows = stmt.query([]).map_err(|e| db_err(&e))?;
        while let Some(row) = rows.next().map_err(|e| db_err(&e))? {
            let id: String = row.get(0).map_err(|e| db_err(&e))?;
            let hash: String = row.get(1).map_err(|e| db_err(&e))?;
            let removed: bool = row.get(2).map_err(|e| db_err(&e))?;
            let pinned: bool = row.get(3).map_err(|e| db_err(&e))?;
            let bytes: i64 = row.get(4).map_err(|e| db_err(&e))?;
            let used: i64 = row.get(5).map_err(|e| db_err(&e))?;
            let deleted: Option<i64> = row.get(6).map_err(|e| db_err(&e))?;
            let picture: bool = row.get(7).map_err(|e| db_err(&e))?;
            if removed {
                if deleted.is_none_or(|at| at > cutoff) {
                    snapshot.removed.insert(hash);
                }
                continue;
            }
            let bytes = u64::try_from(bytes).unwrap_or(0);
            if bytes > 0 && !crate::hash::is_canonical_hash(&hash) {
                let old = legacy
                    .entry(id.clone())
                    .or_insert_with(|| self.legacy_hash(conn, &id));
                snapshot.live.extend(old.clone());
            }
            snapshot.live.insert(hash);
            snapshot.bytes = snapshot.bytes.saturating_add(bytes);
            snapshot.newest_ms = snapshot.newest_ms.max(Some(used));
            if !pinned {
                snapshot.unpinned += 1;
                snapshot.unpinned_pictures += u64::from(picture);
            }
        }
        let mut stmt = conn
            .prepare("SELECT name FROM perm_groups")
            .map_err(|e| db_err(&e))?;
        snapshot.groups = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        let mut stmt = conn
            .prepare("SELECT grp, name, hotkey, kind, body, js FROM permanents")
            .map_err(|e| db_err(&e))?;
        snapshot.permanents = stmt
            .query_map([], |r| {
                let kind: String = r.get(3)?;
                let body: String = r.get(4)?;
                let js: Option<String> = r.get(5)?;
                Ok(StoredPermanent {
                    group: r.get(0)?,
                    name: r.get(1)?,
                    hotkey: r.get(2)?,
                    body: (kind != "System")
                        .then(|| permanent_digest(kind == "Macro", &body, js.as_deref())),
                })
            })
            .map_err(|e| db_err(&e))?
            .collect::<Result<_, _>>()
            .map_err(|e| db_err(&e))?;
        Ok(snapshot)
    }

    /// Start the writing side of an import. `None` when the content files
    /// cannot be locked.
    pub(crate) fn import_files(&self) -> Result<Option<ImportFiles<'_>>, CoreError> {
        if self.read_only {
            return Err(readonly_err());
        }
        Ok(self
            .blob_lock()
            .filter(|file| file.lock_shared().is_ok())
            .map(|lock| ImportFiles {
                store: self,
                lock,
                written: Vec::new(),
            }))
    }
}

/// The content files an import has written. The lock is held until this is
/// dropped, which erases those no clip records, so that no other process
/// takes them for leftovers meanwhile.
pub(crate) struct ImportFiles<'a> {
    store: &'a Store,
    lock: fs::File,
    /// Keys that were announced in `blob_intents`.
    written: Vec<String>,
}

impl ImportFiles<'_> {
    /// Announce and write the files of one clip's large payloads.
    pub(crate) fn write(&mut self, payloads: &[(String, Vec<u8>)]) -> Result<(), CoreError> {
        let mut large = Vec::new();
        let mut ext = Vec::new();
        for (mime, bytes) in payloads {
            if bytes.len() > INLINE_LIMIT {
                let (key, sha) = Store::blob_key_for(bytes);
                large.push((key.clone(), bytes));
                ext.push((mime.clone(), key, sha));
            }
        }
        let _gate = self.store.gate();
        self.written.extend(self.store.announce_blobs(&ext)?);
        for (key, bytes) in large {
            self.store.write_blob_file(&key, bytes)?;
        }
        Ok(())
    }

    /// Run `add` in one transaction, committed when it succeeds.
    pub(crate) fn transaction<T, E: From<CoreError>>(
        &mut self,
        add: impl FnOnce(&mut ImportTx<'_, '_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let store = self.store;
        let mut rewritten = Vec::new();
        let _gate = store.gate();
        let mut conn = store.lock();
        store.uri_epoch.fetch_add(1, Ordering::SeqCst);
        store.uri_incomplete.store(true, Ordering::SeqCst);
        let result = (|| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| db_err(&e))?;
            let out = add(&mut ImportTx {
                store,
                tx: &tx,
                rewritten: &mut rewritten,
                next_group: None,
                next_clip: HashMap::new(),
            })?;
            tx.commit().map_err(|e| db_err(&e))?;
            Ok(out)
        })();
        if result.is_err() {
            // The rollback took any record of these files with it.
            for key in &rewritten {
                let _ = conn.execute(
                    "INSERT OR IGNORE INTO blob_intents(blob_key) VALUES(?1)",
                    params![key],
                );
            }
        }
        self.written.append(&mut rewritten);
        result
    }
}

impl Drop for ImportFiles<'_> {
    fn drop(&mut self) {
        // Refused while another writer holds the lock: the next open erases
        // them.
        if self.written.is_empty() || self.lock.unlock().is_err() || self.lock.try_lock().is_err() {
            return;
        }
        let _gate = self.store.gate();
        for keys in self.written.chunks(LEFTOVER_INTENTS) {
            let _ = self.store.erase_announced(Some(keys));
        }
    }
}

/// A count of rows as the position after them.
fn position(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// The open transaction of an import.
pub(crate) struct ImportTx<'a, 't> {
    store: &'a Store,
    tx: &'a Transaction<'t>,
    rewritten: &'a mut Vec<String>,
    /// The position the next new group gets, once one is added.
    next_group: Option<i64>,
    /// Likewise for the clips of each group that receives some.
    next_clip: HashMap<String, i64>,
}

impl ImportTx<'_, '_> {
    /// What the merge rules ask about, unchanged until the commit.
    pub(crate) fn snapshot(&self, legacy: &mut LegacyHashes) -> Result<Snapshot, CoreError> {
        self.store.read_snapshot(self.tx, legacy)
    }

    fn run(&self, sql: &str, values: impl rusqlite::Params) -> Result<(), CoreError> {
        self.tx
            .prepare_cached(sql)
            .and_then(|mut stmt| stmt.execute(values))
            .map(drop)
            .map_err(|e| db_err(&e))
    }

    /// Add a group after the ones there are.
    pub(crate) fn add_group(&mut self, name: &str, system: bool) -> Result<(), CoreError> {
        // Unplaced groups sort after placed ones, so those there are get
        // places first and keep their order.
        let next = if let Some(next) = self.next_group {
            next
        } else {
            let names = group_names(self.tx)?;
            for (pos, name) in (0..).zip(&names) {
                set_group_pos(self.tx, name, pos)?;
            }
            position(names.len())
        };
        self.run(
            "INSERT OR IGNORE INTO perm_groups(name, system) VALUES(?1, ?2)",
            params![name, system],
        )?;
        set_group_pos(self.tx, name, next)?;
        self.next_group = Some(next + 1);
        Ok(())
    }

    /// Add a permanent clip after the ones its group has.
    pub(crate) fn add_permanent(
        &mut self,
        group: &str,
        name: &str,
        hotkey: Option<&str>,
        is_macro: bool,
        body: &str,
        js: Option<&str>,
    ) -> Result<(), CoreError> {
        let next = if let Some(&next) = self.next_clip.get(group) {
            next
        } else {
            let ids = clip_ids(self.tx, group)?;
            for (pos, id) in (0..).zip(&ids) {
                set_clip_pos(self.tx, id, pos)?;
            }
            position(ids.len())
        };
        let id = Uuid::now_v7().to_string();
        self.run(
            "INSERT INTO permanents(id, grp, name, hotkey, kind, body, js, rev_ms, rev_dev, rev_ctr) \
             VALUES(?1,?2,?3,?4,?5,?6,?9,?7,?8,0)",
            params![
                id,
                group,
                name,
                hotkey,
                if is_macro { "Macro" } else { "Paste" },
                body,
                now_ms(),
                super::machine_name(),
                js.filter(|js| !js.trim().is_empty())
            ],
        )?;
        set_clip_pos(self.tx, &id, next)?;
        self.next_clip.insert(group.to_string(), next + 1);
        Ok(())
    }

    /// Insert a clip under a new id. Nothing exists under it, so nothing is
    /// deleted first: the search index is not indexed by clip.
    pub(crate) fn add_clip(
        &mut self,
        clip: &HistoryCandidate,
        used_ms: i64,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<(), CoreError> {
        let id = Uuid::now_v7().to_string();
        let (preview, search_text) = crate::plain_text::preview_and_search_text(payloads);
        let bytes_total: u64 = payloads.iter().map(|(_, b)| b.len() as u64).sum();
        self.run(
            "INSERT INTO clips(id, created_ms, source_app, source_os, pinned, removed, \
             preview, search_text, bytes_total, content_hash, rev_ms, rev_dev, rev_ctr, \
             last_used_ms, origin_dev, origin) \
             VALUES(?1,?2,?3,?4,?5,0,?6,?7,?8,?9,?10,'daemon',0,?11,'daemon','import')",
            params![
                id,
                clip.created_ms,
                clip.source_app,
                clip.source_os,
                clip.pinned,
                preview,
                search_text,
                i64_from_u64(bytes_total)?,
                // Hashed when it was read; a picture is not decoded again
                // while the store is locked.
                clip.hashes.first(),
                now_ms(),
                used_ms,
            ],
        )?;
        for (mime, bytes) in payloads {
            let native = native_id_of(mime);
            if bytes.len() <= INLINE_LIMIT {
                self.run(
                    "INSERT INTO clip_payloads(clip_id, mime, external, data, blob_key, native_id) \
                     VALUES(?1,?2,0,?3,NULL,?4)",
                    params![id, mime, bytes, native],
                )?;
                continue;
            }
            let (key, sha) = Store::blob_key_for(bytes);
            // A clip that used the same file may have been erased since.
            if fs::symlink_metadata(self.store.blobs.join(&key)).is_err() {
                self.rewritten.push(key.clone());
                self.store.write_blob_file(&key, bytes)?;
            }
            let size = i64_from_usize(bytes.len())?;
            self.run(
                "INSERT OR IGNORE INTO clip_blobs(blob_key, sha256, bytes, codec, created_ms) \
                 VALUES(?1,?2,?3,'raw',?4)",
                params![key, sha, size, clip.created_ms],
            )?;
            let stored: (String, i64) = self
                .tx
                .query_row(
                    "SELECT sha256, bytes FROM clip_blobs WHERE blob_key=?1",
                    params![key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|e| db_err(&e))?;
            if stored != (sha, size) {
                return Err(CoreError::Corrupt {
                    message: "external blob metadata mismatch".to_string(),
                });
            }
            self.run(
                "INSERT INTO clip_payloads(clip_id, mime, external, data, blob_key, native_id) \
                 VALUES(?1,?2,1,NULL,?3,?4)",
                params![id, mime, key, native],
            )?;
            self.run("DELETE FROM blob_intents WHERE blob_key=?1", params![key])?;
        }
        let uris = payloads.iter().find(|(mime, _)| mime == "text/uri-list");
        if let Some((_, list)) = uris {
            if let Ok(names) = crate::uri_search::basenames(list) {
                self.run(
                    "INSERT INTO uri_search(clip_id, version, parser_version, names) \
                     VALUES(?1, COALESCE((SELECT version FROM uri_payload_versions \
                     WHERE clip_id=?1),0), 3, ?2)",
                    params![id, names],
                )?;
            }
            // Counted only: the listed paths come from the file and are not
            // looked at.
            if let Some(files) = crate::uri_search::file_list(list, cfg!(windows)) {
                self.run(
                    "INSERT INTO clip_files(clip_id, files, folder) VALUES(?1,?2,0)",
                    params![id, files.entries],
                )?;
            }
        }
        self.run(
            "INSERT INTO clips_fts(clip_id, text) VALUES(?1,?2)",
            params![id, search_text],
        )?;
        if !clip.title.is_empty() {
            put_title(self.tx, &id, &clip.title)?;
        }
        Ok(())
    }
}
