//! A deleted clip's content is erased at once; a tombstone keeps its identity.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clipmonger_core::config::HistoryConfig;
use clipmonger_core::hash::{content_hash, fnv1a64};
use clipmonger_core::model::{self, Clip};
use clipmonger_core::policy::Limits;
use clipmonger_core::store::Store;
use rusqlite::{params, Connection};
use uuid::Uuid;

const DAY_MS: i64 = 86_400_000;
const OLD_MS: i64 = 1_700_000_000_000;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removed when dropped, so repeated runs do not fill the disk.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

fn scratch() -> Scratch {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("cm-erase-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn default_limits() -> Limits {
    let history = HistoryConfig::default();
    Limits {
        max_items: history.max_items,
        max_images: history.max_images,
        max_store_bytes: history.max_store_bytes,
        max_age_days: history.max_age_days,
    }
}

fn db_path(profile: &Path) -> PathBuf {
    profile.join("clipstore.sqlite3")
}

fn wal_path(profile: &Path) -> PathBuf {
    profile.join("clipstore.sqlite3-wal")
}

fn sql(profile: &Path) -> Connection {
    let conn = Connection::open(db_path(profile)).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn
}

struct Sample {
    clip: Clip,
    payloads: Vec<(String, Vec<u8>)>,
    markers: Vec<String>,
}

impl Sample {
    fn id(&self) -> String {
        self.clip.id.to_string()
    }

    fn insert(&self, store: &Store) {
        store.insert_clip(&self.clip, &self.payloads).unwrap();
    }
}

fn base_clip(preview: &str, search_text: &str, source_app: &str, bytes: usize) -> Clip {
    let id = Uuid::now_v7();
    Clip {
        id,
        created_ms: OLD_MS,
        source_app: Some(source_app.to_string()),
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: preview.to_string(),
        search_text: search_text.to_string(),
        formats: Vec::new(),
        bytes_total: bytes as u64,
        content_hash: format!("hash{}", id.as_simple()),
        rev: model::Rev {
            wall_ms: OLD_MS,
            dev: "dev-test".to_string(),
            ctr: 0,
        },
        last_used_ms: OLD_MS,
        origin_dev: "dev-test".to_string(),
        origin: "x11".to_string(),
    }
}

/// Larger than the inline limit, with the marker in the middle.
fn blob_bytes(marker: &str) -> Vec<u8> {
    let mut data = vec![b'.'; 150 * 1024];
    data.extend_from_slice(marker.as_bytes());
    data.extend(vec![b':'; 150 * 1024]);
    data
}

fn sample(clip_markers: [String; 3], payloads: Vec<(&str, Vec<u8>)>, extra: &[&str]) -> Sample {
    let [preview, search, app] = clip_markers;
    let payloads: Vec<(String, Vec<u8>)> = payloads
        .into_iter()
        .map(|(m, b)| (m.to_string(), b))
        .collect();
    let bytes = payloads.iter().map(|(_, b)| b.len()).sum();
    let mut clip = base_clip(&preview, &search, &app, bytes);
    clip.content_hash = content_hash(&payloads);
    let mut markers = vec![preview, search, app];
    markers.extend(extra.iter().map(ToString::to_string));
    Sample {
        clip,
        payloads,
        markers,
    }
}

fn labels(tag: &str) -> [String; 3] {
    [
        format!("Ygn{tag}PreviewMk"),
        format!("Jpb{tag}SearchMk"),
        format!("Vdq{tag}SourceMk"),
    ]
}

/// Inline text only.
fn text_sample(tag: &str) -> Sample {
    let plain = format!("Qzv{tag}PlainMk");
    let body = format!("some {plain} words").into_bytes();
    sample(labels(tag), vec![("text/plain", body)], &[&plain])
}

fn blob_sample(tag: &str) -> Sample {
    let plain = format!("Qzv{tag}PlainMk");
    let blob = format!("Hmf{tag}BlobMk");
    sample(
        labels(tag),
        vec![
            ("text/plain", plain.clone().into_bytes()),
            ("application/octet-stream", blob_bytes(&blob)),
        ],
        &[&plain, &blob],
    )
}

fn files_sample(tag: &str) -> Sample {
    let file = format!("Xrt{tag}FileMk");
    let list = format!("file:///home/someone/{file}\r\n").into_bytes();
    sample(labels(tag), vec![("text/uri-list", list)], &[&file])
}

/// Every content location at once.
fn rich_sample(tag: &str) -> Sample {
    let plain = format!("Qzv{tag}PlainMk");
    let html = format!("Wkj{tag}HtmlMk");
    let file = format!("Xrt{tag}FileMk");
    let blob = format!("Hmf{tag}BlobMk");
    sample(
        labels(tag),
        vec![
            ("text/plain", plain.clone().into_bytes()),
            ("text/html", format!("<p>{html}</p>").into_bytes()),
            (
                "text/uri-list",
                format!("file:///home/someone/{file}\r\n").into_bytes(),
            ),
            ("application/octet-stream", blob_bytes(&blob)),
        ],
        &[&plain, &html, &file, &blob],
    )
}

fn stub_clip(tag: &str) -> (Clip, Vec<String>) {
    let preview = format!("Too large Stb{tag}PreviewMk");
    let app = format!("Vdq{tag}SourceMk");
    let mut clip = base_clip(&preview, &preview, &app, 0);
    clip.content_hash = format!("{:016x}", fnv1a64(preview.as_bytes()));
    (clip, vec![format!("Stb{tag}PreviewMk"), app])
}

fn blob_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().unwrap().is_dir() {
            blob_files(&entry.path(), out);
        } else {
            out.push(entry.path());
        }
    }
}

/// Indexes of the needles that occur in `hay`, as written or ASCII-lowercased.
fn needles_in(hay: &[u8], needles: &[String]) -> BTreeSet<usize> {
    let mut first_two = vec![false; 1 << 16];
    let mut forms: HashMap<[u8; 2], Vec<(usize, Vec<u8>)>> = HashMap::new();
    for (index, needle) in needles.iter().enumerate() {
        for form in [needle.clone(), needle.to_ascii_lowercase()] {
            let form = form.into_bytes();
            let key = [form[0], form[1]];
            first_two[usize::from(u16::from_le_bytes(key))] = true;
            forms.entry(key).or_default().push((index, form));
        }
    }
    let mut found = BTreeSet::new();
    for at in 0..hay.len().saturating_sub(1) {
        let key = [hay[at], hay[at + 1]];
        if first_two[usize::from(u16::from_le_bytes(key))] {
            for (index, form) in &forms[&key] {
                if hay[at..].starts_with(form) {
                    found.insert(*index);
                }
            }
        }
    }
    found
}

/// `marker in file` for every marker found in the database, its WAL or a blob.
fn leftovers(profile: &Path, markers: &[String]) -> Vec<String> {
    let mut files = vec![db_path(profile), wal_path(profile)];
    blob_files(&profile.join("blobs"), &mut files);
    let mut out = Vec::new();
    for file in files {
        let Ok(data) = std::fs::read(&file) else {
            assert!(!file.exists(), "unreadable {}", file.display());
            continue;
        };
        for index in needles_in(&data, markers) {
            let name = file.file_name().unwrap().to_string_lossy();
            out.push(format!("{} in {name}", markers[index]));
        }
    }
    out
}

#[track_caller]
fn assert_all_present(profile: &Path, markers: &[String]) {
    let found = leftovers(profile, markers);
    for marker in markers {
        assert!(
            found
                .iter()
                .any(|f| f.starts_with(&format!("{marker} in "))),
            "control: the scan must find {marker} before erasure"
        );
    }
}

#[track_caller]
fn assert_none_present(profile: &Path, markers: &[String], what: &str) {
    let found = leftovers(profile, markers);
    assert!(found.is_empty(), "{what}: content left behind: {found:?}");
}

fn count(conn: &Connection, table: &str, column: &str, id: &str) -> i64 {
    conn.query_row(
        &format!("SELECT count(*) FROM {table} WHERE {column}=?1"),
        [id],
        |r| r.get(0),
    )
    .unwrap()
}

fn tombstone_ms(conn: &Connection, id: &str) -> Vec<i64> {
    let mut stmt = conn
        .prepare("SELECT deleted_ms FROM tombstones WHERE clip_id=?1")
        .expect("tombstones table");
    stmt.query_map([id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn content_hash_of(conn: &Connection, id: &str) -> String {
    conn.query_row("SELECT content_hash FROM clips WHERE id=?1", [id], |r| {
        r.get(0)
    })
    .unwrap()
}

type Row = (i64, String, String, Option<String>, i64, i64);

/// Shape a-c of an erased row, with its tombstone inside `window`.
#[track_caller]
fn assert_erased(profile: &Path, id: &str, window: (i64, i64)) {
    let conn = sql(profile);
    let row: Row = conn
        .query_row(
            "SELECT removed, preview, search_text, source_app, pinned, bytes_total \
             FROM clips WHERE id=?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        row,
        (1, String::new(), String::new(), None, 0, 0),
        "erased row (removed, preview, search_text, source_app, pinned, bytes_total)"
    );
    for table in ["clip_payloads", "uri_search", "clips_fts"] {
        assert_eq!(count(&conn, table, "clip_id", id), 0, "rows in {table}");
    }
    let stamps = tombstone_ms(&conn, id);
    assert_eq!(stamps.len(), 1, "one tombstone");
    assert!(
        (window.0..=window.1).contains(&stamps[0]),
        "deleted_ms {} outside {window:?}",
        stamps[0]
    );
}

fn delete_timed(store: &Store, id: Uuid) -> (i64, i64) {
    let before = now_ms();
    store.soft_delete(id).unwrap();
    (before, now_ms())
}

fn listed(store: &Store) -> Vec<Uuid> {
    store
        .list_history(10_000, 0, false)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect()
}

#[track_caller]
fn assert_healthy(profile: &Path) {
    let conn = sql(profile);
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1, "user_version");
    let check: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
}

fn mark_removed_the_old_way(profile: &Path, id: &str) {
    assert_eq!(
        sql(profile)
            .execute("UPDATE clips SET removed=1 WHERE id=?1", [id])
            .unwrap(),
        1
    );
}

#[test]
fn delete_leaves_only_the_identity_and_a_tombstone() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Aa");
    victim.insert(&store);
    let hash = content_hash_of(&sql(&profile), &victim.id());
    let window = delete_timed(&store, victim.clip.id);
    assert_erased(&profile, &victim.id(), window);
    assert_eq!(content_hash_of(&sql(&profile), &victim.id()), hash);
    assert_healthy(&profile);
}

#[test]
fn delete_leaves_no_content_bytes_on_disk() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Bb");
    let keeper = rich_sample("Cc");
    victim.insert(&store);
    keeper.insert(&store);
    assert_all_present(&profile, &victim.markers);
    store.soft_delete(victim.clip.id).unwrap();
    assert_none_present(&profile, &victim.markers, "after delete");
    assert_all_present(&profile, &keeper.markers);
    let (_, payloads) = store.get_clip(keeper.clip.id).unwrap().unwrap();
    assert_eq!(payloads, keeper.payloads);
    assert_healthy(&profile);
}

#[test]
fn shared_blob_lives_while_one_owner_lives() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let shared = "HmfSharedBlobMk".to_string();
    let make = |tag: &str| {
        let mut s = text_sample(tag);
        s.payloads
            .push(("application/octet-stream".into(), blob_bytes(&shared)));
        s.clip.content_hash = content_hash(&s.payloads);
        s
    };
    let (first, second) = (make("Dd"), make("Ee"));
    first.insert(&store);
    second.insert(&store);
    let mut files = Vec::new();
    blob_files(&profile.join("blobs"), &mut files);
    assert_eq!(files.len(), 1, "control: both clips share one blob file");
    let shared = [shared];

    store.soft_delete(first.clip.id).unwrap();
    let (_, payloads) = store.get_clip(second.clip.id).unwrap().unwrap();
    assert_eq!(payloads, second.payloads, "the living owner still reads");
    assert!(files[0].exists());
    assert_none_present(&profile, &first.markers, "first owner deleted");

    store.soft_delete(second.clip.id).unwrap();
    assert!(!files[0].exists(), "blob file gone with its last owner");
    assert_none_present(&profile, &shared, "both owners deleted");
    assert_none_present(&profile, &second.markers, "both owners deleted");
    assert_healthy(&profile);
}

fn pinned_delete_then(remove: impl FnOnce(&Store)) {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let mut victim = rich_sample("Ff");
    victim.clip.pinned = true;
    victim.insert(&store);
    assert_all_present(&profile, &victim.markers);
    let window = delete_timed(&store, victim.clip.id);
    assert_erased(&profile, &victim.id(), window);
    assert_none_present(&profile, &victim.markers, "pinned clip deleted");
    remove(&store);
    let conn = sql(&profile);
    assert_eq!(count(&conn, "clips", "id", &victim.id()), 0);
    assert_eq!(count(&conn, "tombstones", "clip_id", &victim.id()), 0);
    assert_healthy(&profile);
}

#[test]
fn clear_history_drops_the_tombstone_of_a_deleted_pinned_clip() {
    pinned_delete_then(|store| {
        store.clear_history().unwrap();
    });
}

#[test]
fn purge_removed_drops_the_tombstone_of_a_deleted_pinned_clip() {
    pinned_delete_then(|store| assert_eq!(store.purge_removed().unwrap(), 1));
}

fn failed_delete_changes_nothing(trigger: &str) {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Gg");
    victim.insert(&store);
    let stored = store.get_clip(victim.clip.id).unwrap().unwrap();
    let mut files = Vec::new();
    blob_files(&profile.join("blobs"), &mut files);
    assert_eq!(files.len(), 1);
    sql(&profile)
        .execute_batch(&format!(
            "CREATE TRIGGER fail_erase BEFORE {trigger} BEGIN SELECT RAISE(ABORT,'refused'); END"
        ))
        .unwrap();

    let result = store.soft_delete(victim.clip.id);
    assert!(result.is_err(), "the failed write must be reported");
    assert_eq!(store.get_clip(victim.clip.id).unwrap().unwrap(), stored);
    assert_eq!(listed(&store), vec![victim.clip.id]);
    assert!(files[0].exists(), "blob file intact");
    assert_all_present(&profile, &victim.markers);
    let conn = sql(&profile);
    assert_eq!(count(&conn, "clips_fts", "clip_id", &victim.id()), 1);
    assert_eq!(count(&conn, "uri_search", "clip_id", &victim.id()), 1);

    conn.execute_batch("DROP TRIGGER fail_erase").unwrap();
    let window = delete_timed(&store, victim.clip.id);
    assert_erased(&profile, &victim.id(), window);
    assert_none_present(&profile, &victim.markers, "retried delete");
    assert_healthy(&profile);
}

#[test]
fn failed_row_update_leaves_the_clip_intact() {
    failed_delete_changes_nothing("UPDATE ON clips");
}

#[test]
fn failed_payload_removal_leaves_the_clip_intact() {
    failed_delete_changes_nothing("DELETE ON clip_payloads");
}

#[test]
fn upsert_of_a_deleted_clip_does_not_bring_content_back() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Hh");
    victim.insert(&store);
    store.soft_delete(victim.clip.id).unwrap();
    // Refusing and ignoring the stale write are both acceptable.
    let _ = store.insert_clip(&victim.clip, &victim.payloads);
    assert!(!listed(&store).contains(&victim.clip.id), "listed again");
    assert_none_present(&profile, &victim.markers, "after stale upsert");
    assert_healthy(&profile);
}

#[test]
fn startup_matching_works_from_tombstones() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let text = text_sample("Ii");
    text.insert(&store);
    let (stub, stub_markers) = stub_clip("Jj");
    store.insert_metadata_capture(&stub).unwrap();
    store.soft_delete(text.clip.id).unwrap();
    store.soft_delete(stub.id).unwrap();
    let check = |store: &Store, expected: bool, when: &str| {
        assert_eq!(
            store.contains_payloads(&text.payloads).unwrap(),
            expected,
            "payloads {when}"
        );
        assert_eq!(
            store
                .contains_stub(&stub.content_hash, None, "unrelated")
                .unwrap(),
            expected,
            "stub by identity {when}"
        );
        assert_eq!(
            store
                .contains_stub("unrelated", Some(&stub.content_hash), &stub.preview)
                .unwrap(),
            expected,
            "stub by legacy form {when}"
        );
        assert!(!store.contains_stub("unrelated", None, "unrelated").unwrap());
    };
    check(&store, true, "after delete");
    drop(store);
    let store = Store::open(&profile).unwrap();
    check(&store, true, "after reopen");
    assert_none_present(&profile, &text.markers, "matching needs no content");
    assert_none_present(&profile, &stub_markers, "matching needs no content");
    assert_eq!(store.purge_removed().unwrap(), 2);
    check(&store, false, "after purge");
    assert_healthy(&profile);
}

struct OldDatabase {
    removed: Vec<Sample>,
    stub: Clip,
    live: Sample,
    markers: Vec<String>,
}

/// Rows removed by the previous code: flagged, with all content still there.
fn old_database(profile: &Path) -> OldDatabase {
    let store = Store::open(profile).unwrap();
    let mut pinned = text_sample("Kk");
    pinned.clip.pinned = true;
    let removed = vec![
        text_sample("Ll"),
        blob_sample("Mm"),
        files_sample("Nn"),
        pinned,
    ];
    let live = text_sample("Oo");
    let mut markers = Vec::new();
    for s in &removed {
        s.insert(&store);
        markers.extend(s.markers.clone());
    }
    live.insert(&store);
    let (stub, stub_markers) = stub_clip("Pp");
    store.insert_metadata_capture(&stub).unwrap();
    markers.extend(stub_markers);
    drop(store);
    for s in &removed {
        mark_removed_the_old_way(profile, &s.id());
    }
    mark_removed_the_old_way(profile, &stub.id.to_string());
    OldDatabase {
        removed,
        stub,
        live,
        markers,
    }
}

#[test]
fn opening_an_old_database_erases_removed_rows() {
    let profile = scratch();
    let old = old_database(&profile);
    assert_all_present(&profile, &old.markers);
    let before = now_ms();
    let store = Store::open(&profile).unwrap();
    let window = (before, now_ms());
    assert_none_present(&profile, &old.markers, "after reopen");
    for s in &old.removed {
        assert_erased(&profile, &s.id(), window);
        assert!(store.contains_payloads(&s.payloads).unwrap());
    }
    assert_erased(&profile, &old.stub.id.to_string(), window);
    assert!(store
        .contains_stub(&old.stub.content_hash, None, "unrelated")
        .unwrap());
    assert!(store
        .contains_stub("unrelated", Some(&old.stub.content_hash), &old.stub.preview)
        .unwrap());
    assert_eq!(listed(&store), vec![old.live.clip.id]);
    let (_, payloads) = store.get_clip(old.live.clip.id).unwrap().unwrap();
    assert_eq!(payloads, old.live.payloads);
    assert_all_present(&profile, &old.live.markers);
    assert_healthy(&profile);
}

#[test]
fn recovery_open_of_an_old_database_changes_nothing() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Qq");
    victim.insert(&store);
    // Held open so closing the store cannot fold the WAL away.
    let holder = sql(&profile);
    holder.execute("UPDATE clips SET removed=1", []).unwrap();
    drop(store);
    let bytes = || {
        (
            std::fs::read(db_path(&profile)).unwrap(),
            std::fs::read(wal_path(&profile)).ok(),
        )
    };
    let before = bytes();
    assert!(before.1.as_ref().is_some_and(|w| !w.is_empty()), "WAL");
    let recovery = Store::open_readonly_recovery(&profile).unwrap();
    assert!(bytes() == before, "database or WAL bytes changed");
    assert_all_present(&profile, &victim.markers);
    drop(recovery);
    assert!(bytes() == before, "database or WAL bytes changed on close");
    drop(holder);
}

/// Everything the store keeps about one clip, for an untouched comparison.
fn row_state(profile: &Path, id: &str) -> String {
    let conn = sql(profile);
    let mut out = String::new();
    for query in [
        "SELECT * FROM clips WHERE id=?1",
        "SELECT * FROM clip_payloads WHERE clip_id=?1 ORDER BY mime",
        "SELECT * FROM clips_fts WHERE clip_id=?1",
        "SELECT * FROM uri_search WHERE clip_id=?1",
        "SELECT * FROM clip_blobs WHERE blob_key IN \
         (SELECT blob_key FROM clip_payloads WHERE clip_id=?1)",
    ] {
        let mut stmt = conn.prepare(query).unwrap();
        let columns = stmt.column_count();
        let mut rows = stmt.query([id]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for column in 0..columns {
                let value: rusqlite::types::Value = row.get(column).unwrap();
                write!(out, "{value:?};").unwrap();
            }
            out.push('\n');
        }
        out.push('|');
    }
    out
}

#[test]
fn interrupted_erasure_is_atomic_per_row_and_resumes() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let samples: Vec<Sample> = (0..20)
        .map(|i| {
            let tag = format!("R{i:02}r");
            match i % 4 {
                0 => blob_sample(&tag),
                1 => files_sample(&tag),
                _ => text_sample(&tag),
            }
        })
        .collect();
    for s in &samples {
        s.insert(&store);
    }
    drop(store);
    for s in &samples {
        mark_removed_the_old_way(&profile, &s.id());
    }
    let stuck = &samples[8];
    let before: Vec<String> = samples
        .iter()
        .map(|s| row_state(&profile, &s.id()))
        .collect();
    sql(&profile)
        .execute_batch(&format!(
            "CREATE TRIGGER fail_erase BEFORE DELETE ON clip_payloads \
             WHEN OLD.clip_id='{}' BEGIN SELECT RAISE(ABORT,'refused'); END",
            stuck.id()
        ))
        .unwrap();

    let start = now_ms();
    let store = Store::open(&profile).expect("open survives one failed erasure");
    let conn = sql(&profile);
    let has_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='tombstones')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for (s, old) in samples.iter().zip(&before) {
        if row_state(&profile, &s.id()) == *old {
            if has_table {
                assert_eq!(count(&conn, "tombstones", "clip_id", &s.id()), 0);
            }
            assert_all_present(&profile, &s.markers);
        } else {
            assert_ne!(s.clip.id, stuck.clip.id, "the refused row was altered");
            assert_erased(&profile, &s.id(), (start, now_ms()));
        }
    }
    assert!(store.get_clip(stuck.clip.id).unwrap().is_some());
    drop(store);
    conn.execute_batch("DROP TRIGGER fail_erase").unwrap();
    drop(conn);

    let store = Store::open(&profile).unwrap();
    let window = (start, now_ms());
    for s in &samples {
        assert_erased(&profile, &s.id(), window);
        assert_none_present(&profile, &s.markers, "after the second open");
    }
    drop(store);
    assert_healthy(&profile);
}

#[test]
fn open_cleans_a_blob_no_payload_refers_to() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = blob_sample("Ss");
    victim.insert(&store);
    drop(store);
    sql(&profile)
        .execute("DELETE FROM clip_payloads WHERE clip_id=?1", [victim.id()])
        .unwrap();
    let mut files = Vec::new();
    blob_files(&profile.join("blobs"), &mut files);
    assert_eq!(files.len(), 1);

    let _store = Store::open(&profile).unwrap();
    let rows: i64 = sql(&profile)
        .query_row("SELECT count(*) FROM clip_blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0, "unreferenced clip_blobs row");
    assert!(!files[0].exists(), "unreferenced blob file");
    assert_healthy(&profile);
}

#[test]
fn opening_after_an_old_clear_history_scrubs_the_free_space() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let gone = text_sample("Vv");
    gone.insert(&store);
    drop(store);
    // What 0.5.0 left after "Clear history": rows deleted without secure
    // delete, the purge counter bumped, and no record of erasure.
    let conn = sql(&profile);
    conn.execute_batch(
        "PRAGMA secure_delete=OFF; \
         INSERT INTO clips_fts(clips_fts, rank) VALUES('secure-delete', 0); \
         DELETE FROM clips_fts; DELETE FROM clip_payloads; DELETE FROM clips; \
         DELETE FROM meta WHERE k IN ('erase_v1','scrub_owed','scrubbed_ms'); \
         INSERT INTO meta(k,v) VALUES('uri_purge_generation','1') ON CONFLICT(k) DO NOTHING;",
    )
    .unwrap();
    drop(conn);
    let found = leftovers(&profile, &gone.markers);
    assert!(
        !found.is_empty(),
        "control: free space still holds the clip"
    );

    let store = Store::open(&profile).unwrap();
    store.enforce_retention(&default_limits()).unwrap();
    assert_none_present(&profile, &gone.markers, "after an old clear history");
    drop(store);
    assert_healthy(&profile);
}

#[test]
fn tombstones_expire_after_a_week_without_counting_as_purged() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let (old, young) = (text_sample("Tt"), text_sample("Uu"));
    old.insert(&store);
    young.insert(&store);
    store.soft_delete(old.clip.id).unwrap();
    store.soft_delete(young.clip.id).unwrap();
    let conn = sql(&profile);
    for (s, days) in [(&old, 8), (&young, 6)] {
        let changed = conn
            .execute(
                "UPDATE tombstones SET deleted_ms=?2 WHERE clip_id=?1",
                params![s.id(), now_ms() - days * DAY_MS],
            )
            .expect("tombstones table");
        assert_eq!(changed, 1);
    }
    assert_eq!(store.enforce_retention(&default_limits()).unwrap(), 0);
    assert_eq!(count(&conn, "clips", "id", &old.id()), 0);
    assert_eq!(count(&conn, "tombstones", "clip_id", &old.id()), 0);
    assert_eq!(count(&conn, "clips", "id", &young.id()), 1);
    assert_eq!(count(&conn, "tombstones", "clip_id", &young.id()), 1);
    assert_healthy(&profile);
}

#[test]
fn old_removed_row_with_an_old_capture_time_does_not_expire_on_upgrade() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let mut victim = text_sample("Vv");
    victim.clip.created_ms = now_ms() - 30 * DAY_MS;
    victim.clip.last_used_ms = victim.clip.created_ms;
    victim.insert(&store);
    drop(store);
    mark_removed_the_old_way(&profile, &victim.id());
    let store = Store::open(&profile).unwrap();
    store.enforce_retention(&default_limits()).unwrap();
    assert_eq!(count(&sql(&profile), "clips", "id", &victim.id()), 1);
    assert!(store.contains_payloads(&victim.payloads).unwrap());
    assert_healthy(&profile);
}

fn zip_entries(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut entry = zip.by_index(i).unwrap();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            (entry.name().unwrap().into_owned(), data)
        })
        .collect()
}

#[test]
fn backup_after_a_delete_carries_no_content() {
    let profile = scratch();
    let out = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Ww");
    victim.insert(&store);
    let zip = out.join("backup.zip");
    let in_zip = |zip: &Path| -> Vec<String> {
        let mut found = Vec::new();
        for (name, data) in zip_entries(zip) {
            for i in needles_in(&data, &victim.markers) {
                found.push(format!("{} in {name}", victim.markers[i]));
            }
        }
        found
    };
    store.backup_zip(&zip).unwrap();
    assert!(
        !in_zip(&zip).is_empty(),
        "control: a live clip is backed up"
    );
    store.soft_delete(victim.clip.id).unwrap();
    store.backup_zip(&zip).unwrap();
    let found = in_zip(&zip);
    assert!(found.is_empty(), "content in the backup: {found:?}");
    assert_healthy(&profile);
}

#[test]
fn restoring_a_backup_with_old_removed_rows_erases_them() {
    let profile = scratch();
    let out = scratch();
    let target = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Xx");
    victim.insert(&store);
    mark_removed_the_old_way(&profile, &victim.id());
    let zip = out.join("backup.zip");
    store.backup_zip(&zip).unwrap();
    let before = now_ms();
    Store::restore_zip(&zip, &target).unwrap();
    let _restored = Store::open(&target).unwrap();
    assert_erased(&target, &victim.id(), (before, now_ms()));
    assert_none_present(&target, &victim.markers, "restored profile");
    assert_healthy(&target);
}

#[test]
fn concurrent_reader_neither_blocks_the_delete_nor_keeps_content() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Yy");
    victim.insert(&store);
    assert_all_present(&profile, &victim.markers);
    let reader = sql(&profile);
    reader.execute_batch("BEGIN").unwrap();
    let rows: i64 = reader
        .query_row("SELECT count(*) FROM clips", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);

    let started = Instant::now();
    store.soft_delete(victim.clip.id).unwrap();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "delete waited {took:?}");
    reader.execute_batch("COMMIT").unwrap();
    store.enforce_retention(&default_limits()).unwrap();
    assert_none_present(&profile, &victim.markers, "after the reader left");
    assert_healthy(&profile);
}

fn hard_delete_leaves_nothing(pin_keeper: bool, remove: impl FnOnce(&Store, Uuid)) {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Za");
    let mut keeper = text_sample("Zb");
    keeper.clip.pinned = pin_keeper;
    keeper.clip.last_used_ms = OLD_MS + 1;
    victim.insert(&store);
    keeper.insert(&store);
    assert_all_present(&profile, &victim.markers);
    remove(&store, victim.clip.id);
    assert_eq!(count(&sql(&profile), "clips", "id", &victim.id()), 0);
    assert_none_present(&profile, &victim.markers, "hard delete");
    assert_eq!(listed(&store), vec![keeper.clip.id]);
    assert_healthy(&profile);
}

#[test]
fn retention_leaves_no_content() {
    hard_delete_leaves_nothing(false, |store, _| {
        let limits = Limits {
            max_items: 1,
            ..default_limits()
        };
        assert_eq!(store.enforce_retention(&limits).unwrap(), 1);
    });
}

#[test]
fn purge_of_an_old_style_removed_row_leaves_no_content() {
    // Removed behind the open store, so the purge itself has to erase.
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let victim = rich_sample("Zc");
    victim.insert(&store);
    mark_removed_the_old_way(&profile, &victim.id());
    assert_all_present(&profile, &victim.markers);
    assert_eq!(store.purge_removed().unwrap(), 1);
    assert_none_present(&profile, &victim.markers, "purge");
    assert_healthy(&profile);
}

#[test]
fn clear_history_leaves_no_content() {
    hard_delete_leaves_nothing(true, |store, _| {
        assert_eq!(store.clear_history().unwrap(), 1);
    });
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % bound as u64).unwrap()
    }

    fn marker(&mut self) -> String {
        const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        (0..16)
            .map(|_| char::from(LETTERS[self.below(LETTERS.len())]))
            .collect()
    }
}

/// A churned history written with plain SQL, so that the leftovers it holds do
/// not depend on how the store writes. Returns the clips to delete.
fn churned(profile: &Path) -> Vec<(Uuid, String)> {
    drop(Store::open(profile).unwrap());
    let mut conn = sql(profile);
    // Off, as for any history written before content was erased on delete.
    conn.execute_batch("PRAGMA secure_delete=OFF; PRAGMA foreign_keys=ON")
        .unwrap();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut live: Vec<(Uuid, String)> = Vec::new();
    let mut serial = 0_u128;
    let mut clock = OLD_MS;
    for _ in 0..10 {
        let tx = conn.transaction().unwrap();
        for _ in 0..60 {
            serial += 1;
            clock += 1;
            let id = Uuid::from_u128((u128::from(rng.below(1 << 30) as u64) << 64) | serial);
            let marker = rng.marker();
            let size = match rng.below(20) {
                0 => 3_000 + rng.below(6_000),
                1..=5 => 500 + rng.below(1_000),
                _ => 20 + rng.below(200),
            };
            let body = format!("{marker} {}", "-".repeat(size));
            let search = format!("{marker} {}", "=".repeat(size / 8));
            tx.execute(
                "INSERT INTO clips(id,created_ms,source_app,source_os,preview,search_text,\
                 bytes_total,content_hash,rev_ms,rev_dev,last_used_ms) \
                 VALUES(?1,?2,?3,'linux',?3,?4,?5,?6,?2,'dev',?2)",
                params![
                    id.to_string(),
                    clock,
                    marker,
                    search,
                    i64::try_from(body.len()).unwrap(),
                    format!("hash{serial}")
                ],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/plain',?2)",
                params![id.to_string(), body.as_bytes()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO clips_fts(clip_id,text) VALUES(?1,?2)",
                params![id.to_string(), search],
            )
            .unwrap();
            live.push((id, marker));
        }
        for _ in 0..35 {
            let (id, _) = live.swap_remove(rng.below(live.len()));
            for query in [
                "DELETE FROM clips_fts WHERE clip_id=?1",
                "DELETE FROM clip_payloads WHERE clip_id=?1",
                "DELETE FROM clips WHERE id=?1",
            ] {
                tx.execute(query, [id.to_string()]).unwrap();
            }
        }
        for _ in 0..40 {
            clock += 1;
            let (id, _) = &live[rng.below(live.len())];
            tx.execute(
                "UPDATE clips SET last_used_ms=?2 WHERE id=?1",
                params![id.to_string(), clock],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let size = std::fs::metadata(db_path(profile)).unwrap().len();
    assert!(size < 3 * 1024 * 1024, "database is {size} bytes");
    live.into_iter().step_by(10).collect()
}

#[test]
fn churned_history_keeps_no_copy_of_deleted_clips() {
    let control = scratch();
    let victims = churned(&control);
    let markers: Vec<String> = victims.iter().map(|(_, m)| m.clone()).collect();
    assert_all_present(&control, &markers);
    let conn = sql(&control);
    conn.execute_batch(
        "PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON; \
         INSERT INTO clips_fts(clips_fts, rank) VALUES('secure-delete', 1)",
    )
    .unwrap();
    for (id, _) in &victims {
        for query in [
            "DELETE FROM clip_payloads WHERE clip_id=?1",
            "UPDATE clips SET removed=1, preview='', search_text='', source_app=NULL, \
             bytes_total=0 WHERE id=?1",
            "DELETE FROM clips_fts WHERE clip_id=?1",
        ] {
            conn.execute(query, [id.to_string()]).unwrap();
        }
    }
    // Merged so that nothing left over can be blamed on the search index.
    conn.execute_batch(
        "INSERT INTO clips_fts(clips_fts) VALUES('optimize'); PRAGMA wal_checkpoint(TRUNCATE)",
    )
    .unwrap();
    let stale = needles_in(&std::fs::read(db_path(&control)).unwrap(), &markers);
    println!(
        "churn control: {} of {} deleted markers survive erasure by hand",
        stale.len(),
        markers.len()
    );
    assert!(
        !stale.is_empty(),
        "control: the data set must leave stale copies"
    );

    let profile = scratch();
    let again = churned(&profile);
    assert_eq!(again, victims, "the data set is deterministic");
    let store = Store::open(&profile).unwrap();
    for (id, _) in &victims {
        store.soft_delete(*id).unwrap();
    }
    assert_none_present(&profile, &markers, "churned history");
    assert_healthy(&profile);
}

#[test]
fn schema_version_and_integrity_survive_every_removal_path() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    for i in 0..12 {
        let s = rich_sample(&format!("H{i:02}h"));
        s.insert(&store);
        if i % 3 == 0 {
            store.soft_delete(s.clip.id).unwrap();
        }
    }
    store
        .enforce_retention(&Limits {
            max_items: 4,
            ..default_limits()
        })
        .unwrap();
    assert_eq!(store.purge_removed().unwrap(), 4);
    store.clear_history().unwrap();
    store.compact().unwrap();
    drop(store);
    drop(Store::open(&profile).unwrap());
    assert_healthy(&profile);
}

fn timed_delete(label: &str, clips: usize, size: usize) {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let mut ids = Vec::new();
    for i in 0..clips {
        let text = format!("clip{i} {}", "w ".repeat(size / 2));
        let clip = base_clip("preview", &text[..text.len().min(2_000)], "app", size);
        store
            .insert_clip(&clip, &[("text/plain".into(), text.into_bytes())])
            .unwrap();
        ids.push(clip.id);
    }
    let bytes = std::fs::metadata(db_path(&profile)).unwrap().len()
        + std::fs::metadata(wal_path(&profile)).map_or(0, |m| m.len());
    let started = Instant::now();
    store.soft_delete(ids[clips / 2]).unwrap();
    println!(
        "TIMING {label}: soft_delete {:?} ({clips} clips, {bytes} bytes on disk)",
        started.elapsed()
    );
}

#[test]
#[ignore = "timing report"]
fn timing_of_delete_and_upgrade() {
    timed_delete("small history", 750, 1_500);
    timed_delete("large history", 400, 100 * 1024);

    let profile = scratch();
    drop(Store::open(&profile).unwrap());
    let mut conn = sql(&profile);
    let tx = conn.transaction().unwrap();
    for i in 0..5_000_u128 {
        let id = Uuid::from_u128(i + 1).to_string();
        let text = format!("old clip {i} {}", "w ".repeat(200));
        tx.execute(
            "INSERT INTO clips(id,created_ms,source_os,preview,search_text,bytes_total,\
             content_hash,rev_ms,rev_dev,last_used_ms,removed) \
             VALUES(?1,1,'linux','old',?2,?3,?1,1,'dev',1,1)",
            params![id, text, i64::try_from(text.len()).unwrap()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO clip_payloads(clip_id,mime,data) VALUES(?1,'text/plain',?2)",
            params![id, text.as_bytes()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO clips_fts(clip_id,text) VALUES(?1,?2)",
            params![id, text],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    drop(conn);
    let started = Instant::now();
    let _store = Store::open(&profile).unwrap();
    println!(
        "TIMING open with 5000 removed rows: {:?}",
        started.elapsed()
    );
}
