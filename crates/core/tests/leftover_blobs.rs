//! Large-item files no clip owns are erased, wanted files are never removed,
//! and a purge that fails says so.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use clipmonger_core::model::{Clip, Rev};
use clipmonger_core::policy::Limits;
use clipmonger_core::store::Store;
use clipmonger_core::CoreError;
use rusqlite::Connection;
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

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
    let dir = std::env::temp_dir().join(format!("cm-leftover-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn sql(profile: &Path) -> Connection {
    Connection::open(profile.join("clipstore.sqlite3")).unwrap()
}

/// Larger than the inline limit, so it is stored as a file.
fn large(fill: u8) -> Vec<u8> {
    vec![fill; 256 * 1024 + 1]
}

/// The file name the store gives these bytes.
fn key(bytes: &[u8]) -> String {
    let hex = Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, b| {
            write!(hex, "{b:02x}").unwrap();
            hex
        });
    format!("{}-{}", &hex[..32], bytes.len())
}

fn insert(store: &Store, contents: &[&[u8]]) -> Result<(), CoreError> {
    let payloads: Vec<(String, Vec<u8>)> = contents
        .iter()
        .enumerate()
        .map(|(i, bytes)| (format!("application/x-test-{i}"), bytes.to_vec()))
        .collect();
    let clip = Clip {
        id: Uuid::now_v7(),
        created_ms: 1,
        source_app: None,
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: String::new(),
        search_text: String::new(),
        formats: Vec::new(),
        bytes_total: 0,
        content_hash: String::new(),
        rev: Rev {
            wall_ms: 1,
            dev: "dev-test".to_string(),
            ctr: 0,
        },
        last_used_ms: 1,
        origin_dev: "dev-test".to_string(),
        origin: "x11".to_string(),
    };
    store.insert_clip(&clip, &payloads).map(|_| ())
}

fn blob(profile: &Path, bytes: &[u8]) -> PathBuf {
    profile.join("blobs").join(key(bytes))
}

/// The name of a temp file a writer of `bytes` would have left.
fn temp_name(bytes: &[u8]) -> String {
    format!(".tmp-{}-4242-7", key(bytes))
}

fn plant_temp(profile: &Path, bytes: &[u8]) -> PathBuf {
    let path = profile.join("blobs").join(temp_name(bytes));
    std::fs::write(&path, bytes).unwrap();
    path
}

fn files(profile: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(profile.join("blobs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A second handle on the lock file behaves like another process.
fn lock_file(profile: &Path) -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(profile.join("blobs.lock"))
        .unwrap()
}

fn fail_inserts(profile: &Path) {
    sql(profile)
        .execute_batch(
            "CREATE TRIGGER no_payload BEFORE INSERT ON clip_payloads BEGIN SELECT RAISE(ABORT,'refused'); END;",
        )
        .unwrap();
}

fn allow_inserts(profile: &Path) {
    sql(profile)
        .execute_batch("DROP TRIGGER no_payload")
        .unwrap();
}

/// What a crash before the commit leaves: the finished file of `bytes`, with
/// no clip. The other writer's lock keeps the failed insert from cleaning up.
fn abandon(profile: &Path, store: &Store, bytes: &[u8]) {
    let writer = lock_file(profile);
    writer.lock_shared().unwrap();
    fail_inserts(profile);
    assert!(insert(store, &[bytes]).is_err());
    allow_inserts(profile);
    assert!(blob(profile, bytes).exists());
}

#[test]
fn an_abandoned_temp_file_is_erased_at_open() {
    let profile = scratch();
    drop(Store::open(&profile).unwrap());
    let temp = plant_temp(&profile, &large(1));
    drop(Store::open(&profile).unwrap());
    assert!(!temp.exists());
}

#[test]
fn a_temp_file_dated_in_the_future_is_erased_too() {
    let profile = scratch();
    drop(Store::open(&profile).unwrap());
    let temp = plant_temp(&profile, &large(2));
    std::fs::File::options()
        .write(true)
        .open(&temp)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(365 * 86_400))
        .unwrap();
    drop(Store::open(&profile).unwrap());
    assert!(!temp.exists());
}

#[test]
fn a_finished_file_left_without_a_clip_is_erased_at_the_next_open() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let bytes = large(3);
    abandon(&profile, &store, &bytes);
    drop(store);
    drop(Store::open(&profile).unwrap());
    assert_eq!(files(&profile), Vec::<String>::new());
}

#[test]
fn a_failed_insert_leaves_no_new_file() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    fail_inserts(&profile);
    assert!(insert(&store, &[&large(4), &large(5)]).is_err());
    assert_eq!(files(&profile), Vec::<String>::new());
}

#[test]
fn a_failed_insert_removes_only_the_file_it_added() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let (recorded, unrecorded, new) = (large(6), large(7), large(8));
    insert(&store, &[&recorded]).unwrap();
    std::fs::write(blob(&profile, &unrecorded), &unrecorded).unwrap();
    fail_inserts(&profile);
    assert!(insert(&store, &[&recorded, &unrecorded, &new]).is_err());
    assert_eq!(std::fs::read(blob(&profile, &recorded)).unwrap(), recorded);
    assert_eq!(
        std::fs::read(blob(&profile, &unrecorded)).unwrap(),
        unrecorded
    );
    assert!(!blob(&profile, &new).exists());
}

#[test]
fn files_of_a_database_set_aside_survive_a_fresh_one() {
    let profile = scratch();
    let bytes = large(9);
    insert(&Store::open(&profile).unwrap(), &[&bytes]).unwrap();
    let db = profile.join("clipstore.sqlite3");
    std::fs::write(&db, [0x5a_u8; 4096]).unwrap();
    assert!(matches!(
        Store::open(&profile),
        Err(CoreError::Corrupt { .. })
    ));
    for name in [
        "clipstore.sqlite3",
        "clipstore.sqlite3-wal",
        "clipstore.sqlite3-shm",
    ] {
        let _ = std::fs::remove_file(profile.join(name));
    }
    drop(Store::open(&profile).unwrap());
    drop(Store::open(&profile).unwrap());
    assert_eq!(std::fs::read(blob(&profile, &bytes)).unwrap(), bytes);
}

#[test]
fn a_database_from_another_profile_does_not_erase_this_profiles_files() {
    let other = scratch();
    insert(&Store::open(&other).unwrap(), &[&large(10)]).unwrap();
    let profile = scratch();
    let bytes = large(11);
    insert(&Store::open(&profile).unwrap(), &[&bytes]).unwrap();
    std::fs::copy(
        other.join("clipstore.sqlite3"),
        profile.join("clipstore.sqlite3"),
    )
    .unwrap();
    drop(Store::open(&profile).unwrap());
    assert_eq!(std::fs::read(blob(&profile, &bytes)).unwrap(), bytes);
}

#[test]
fn nothing_is_erased_while_another_writer_holds_the_lock() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let bytes = large(12);
    let writer = lock_file(&profile);
    writer.lock_shared().unwrap();
    abandon(&profile, &store, &bytes);
    let temp = plant_temp(&profile, &large(13));
    drop(Store::open(&profile).unwrap());
    assert!(temp.exists());
    assert!(blob(&profile, &bytes).exists());
    drop(writer);
    drop(Store::open(&profile).unwrap());
    assert_eq!(files(&profile), Vec::<String>::new());
}

#[test]
fn a_file_recorded_after_it_was_abandoned_is_kept() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let bytes = large(14);
    abandon(&profile, &store, &bytes);
    insert(&store, &[&bytes]).unwrap();
    drop(Store::open(&profile).unwrap());
    assert_eq!(std::fs::read(blob(&profile, &bytes)).unwrap(), bytes);
}

#[test]
fn a_large_insert_waits_for_a_running_cleanup() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let cleanup = lock_file(&profile);
    cleanup.lock().unwrap();
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| insert(&store, &[&large(15)]));
        std::thread::sleep(Duration::from_millis(700));
        let waited = !writer.is_finished() && files(&profile).is_empty();
        cleanup.unlock().unwrap();
        writer.join().unwrap().unwrap();
        assert!(waited);
    });
    assert!(blob(&profile, &large(15)).exists());
}

#[test]
fn only_regular_files_with_our_temp_names_are_erased() {
    let profile = scratch();
    drop(Store::open(&profile).unwrap());
    let blobs = profile.join("blobs");
    let k = key(&large(16));
    let mut kept = vec![
        "notes.txt".to_string(),
        k.clone(),
        format!("tmp-{k}-1-2"),
        format!(".tmp-{k}-1"),
        format!(".tmp-{k}-01-2"),
        format!(".tmp-{k}-1-+2"),
        format!(".tmp-{k}-1-2.bak"),
        format!(".tmp-{}-1-2", k.to_uppercase()),
        ".tmp-short-1-2".to_string(),
    ];
    for name in &kept {
        std::fs::write(blobs.join(name), b"keep").unwrap();
    }
    let directory = format!(".tmp-{k}-5-5");
    std::fs::create_dir(blobs.join(&directory)).unwrap();
    std::fs::write(blobs.join(&directory).join("inside"), b"keep").unwrap();
    kept.push(directory);
    std::fs::create_dir(blobs.join("orphan-1")).unwrap();
    let quarantined = blobs.join("orphan-1").join(temp_name(&large(16)));
    std::fs::write(&quarantined, b"keep").unwrap();
    kept.push("orphan-1".to_string());
    #[cfg(unix)]
    {
        let link = format!(".tmp-{k}-6-6");
        std::os::unix::fs::symlink(blobs.join("notes.txt"), blobs.join(&link)).unwrap();
        kept.push(link);
    }
    kept.sort();
    let temp = plant_temp(&profile, &large(17));
    drop(Store::open(&profile).unwrap());
    assert!(!temp.exists());
    assert_eq!(files(&profile), kept);
    assert!(quarantined.exists());
}

#[test]
fn a_recovery_open_erases_nothing() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let bytes = large(18);
    abandon(&profile, &store, &bytes);
    drop(store);
    let temp = plant_temp(&profile, &large(19));
    drop(Store::open_readonly_recovery(&profile).unwrap());
    assert!(temp.exists());
    assert!(blob(&profile, &bytes).exists());
    drop(Store::open(&profile).unwrap());
    assert_eq!(files(&profile), Vec::<String>::new());
}

#[test]
fn an_unusable_lock_file_only_stops_the_cleanup() {
    let profile = scratch();
    drop(Store::open(&profile).unwrap());
    let _ = std::fs::remove_file(profile.join("blobs.lock"));
    std::fs::create_dir(profile.join("blobs.lock")).unwrap();
    let temp = plant_temp(&profile, &large(20));
    let store = Store::open(&profile).unwrap();
    insert(&store, &[&large(21)]).unwrap();
    assert!(temp.exists());
    assert!(blob(&profile, &large(21)).exists());
}

#[cfg(unix)]
#[test]
fn the_lock_file_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let profile = scratch();
    insert(&Store::open(&profile).unwrap(), &[&large(22)]).unwrap();
    let mode = std::fs::metadata(profile.join("blobs.lock"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_failed_insert_leaves_no_new_file_without_a_usable_lock() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let _ = std::fs::remove_file(profile.join("blobs.lock"));
    std::fs::create_dir(profile.join("blobs.lock")).unwrap();
    fail_inserts(&profile);
    assert!(insert(&store, &[&large(23)]).is_err());
    assert_eq!(files(&profile), Vec::<String>::new());
}

#[test]
fn a_purge_that_fails_is_an_error() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    sql(&profile)
        .execute_batch(
            "INSERT INTO clips(id, created_ms, source_os, removed, content_hash, rev_ms, rev_dev, last_used_ms) \
             VALUES('00000000-0000-0000-0000-000000000001', 1, 'linux', 1, 'x', 1, 'd', 1);\
             CREATE TRIGGER no_delete BEFORE DELETE ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.purge_removed(),
        Err(CoreError::Backend { .. })
    ));
    drop(store);
    let store = Store::open_readonly_recovery(&profile).unwrap();
    assert!(matches!(
        store.purge_removed(),
        Err(CoreError::Unsupported { .. })
    ));
}

#[test]
fn garbage_collection_moves_nothing_while_a_writer_holds_the_lock() {
    let profile = scratch();
    let store = Store::open(&profile).unwrap();
    let bytes = large(24);
    std::fs::write(blob(&profile, &bytes), &bytes).unwrap();
    let writer = lock_file(&profile);
    writer.lock_shared().unwrap();
    let report = store.gc_blobs(1);
    assert_eq!((report.orphaned_files, report.dangling_blobs), (0, 0));
    assert!(blob(&profile, &bytes).exists());
    drop(writer);
    assert_eq!(store.gc_blobs(2).orphaned_files, 1);
    assert!(!blob(&profile, &bytes).exists());
}

#[test]
fn one_open_erases_every_announced_leftover() {
    let profile = scratch();
    drop(Store::open(&profile).unwrap());
    let mut db = sql(&profile);
    let tx = db.transaction().unwrap();
    for n in 0..2500_u32 {
        let bytes = n.to_le_bytes();
        std::fs::write(blob(&profile, &bytes), bytes).unwrap();
        tx.execute("INSERT INTO blob_intents VALUES(?1)", [key(&bytes)])
            .unwrap();
    }
    // A folder cannot be removed as a file, so its record stays.
    let stuck = key(b"stuck");
    std::fs::create_dir(profile.join("blobs").join(&stuck)).unwrap();
    tx.execute("INSERT INTO blob_intents VALUES(?1)", [&stuck])
        .unwrap();
    tx.commit().unwrap();
    drop(Store::open(&profile).unwrap());
    assert_eq!(files(&profile), vec![stuck.clone()]);
    let left: Vec<String> = db
        .prepare("SELECT blob_key FROM blob_intents")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(left, vec![stuck]);
}

/// A live clip of `text`, last used at `used`.
fn insert_text(store: &Store, text: &[u8], used: i64) -> Uuid {
    let id = Uuid::now_v7();
    let clip = Clip {
        id,
        created_ms: used,
        source_app: None,
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: String::new(),
        search_text: String::from_utf8(text.to_vec()).unwrap(),
        formats: Vec::new(),
        bytes_total: text.len() as u64,
        content_hash: String::new(),
        rev: Rev {
            wall_ms: used,
            dev: "dev-test".to_string(),
            ctr: 0,
        },
        last_used_ms: used,
        origin_dev: "dev-test".to_string(),
        origin: "x11".to_string(),
    };
    let payloads = vec![("text/plain;charset=utf-8".to_string(), text.to_vec())];
    store.insert_clip(&clip, &payloads).unwrap();
    id
}

fn limits(max_items: u64, max_store_bytes: u64, max_age_days: u64) -> Limits {
    Limits {
        max_items,
        max_images: 0,
        max_store_bytes,
        max_age_days,
    }
}

fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    i64::try_from(since.unwrap().as_millis()).unwrap()
}

/// Every way a clip is erased takes its file with it, at once: nothing is
/// left for [`Store::gc_blobs`], which the program never runs.
#[test]
fn every_way_of_erasing_a_clip_erases_its_file() {
    type Erase = fn(&Store, &Path, Uuid);
    let ways: [(&str, Erase); 9] = [
        ("delete", |store, _, id| {
            store.soft_delete(id).unwrap();
        }),
        ("edit", |store, _, id| {
            store.edit_clip(id, None, Some("short"), None).unwrap();
        }),
        ("edit that merges", |store, _, id| {
            let other = insert_text(store, b"short", now_ms());
            let merged = store.edit_clip(id, None, Some("short"), None).unwrap();
            assert_eq!(merged, Some(other));
        }),
        ("purge of a removed row", |store, profile, id| {
            sql(profile)
                .execute("UPDATE clips SET removed=1 WHERE id=?1", [id.to_string()])
                .unwrap();
            assert_eq!(store.purge_removed().unwrap(), 1);
        }),
        ("clear history", |store, _, _| {
            store.clear_history().unwrap();
        }),
        ("retention by count", |store, _, _| {
            insert_text(store, b"newer", now_ms() + 1);
            let purged = store.enforce_retention(&limits(1, u64::MAX, 0));
            assert_eq!(purged.unwrap(), 1);
        }),
        ("retention by bytes", |store, _, _| {
            let purged = store.enforce_retention(&limits(10, 1, 0));
            assert_eq!(purged.unwrap(), 1);
        }),
        ("retention by age", |store, profile, id| {
            sql(profile)
                .execute(
                    "UPDATE clips SET created_ms=1, last_used_ms=1 WHERE id=?1",
                    [id.to_string()],
                )
                .unwrap();
            let purged = store.enforce_retention(&limits(10, u64::MAX, 1));
            assert_eq!(purged.unwrap(), 1);
        }),
        ("tombstone expiry", |store, profile, id| {
            store.soft_delete(id).unwrap();
            sql(profile)
                .execute("UPDATE tombstones SET deleted_ms=0", [])
                .unwrap();
            store.enforce_retention(&limits(10, u64::MAX, 0)).unwrap();
        }),
    ];
    for (way, erase) in ways {
        let profile = scratch();
        let store = Store::open(&profile).unwrap();
        let id = insert_text(&store, &large(b'a'), now_ms());
        assert_eq!(files(&profile).len(), 1, "{way}");
        erase(&store, &profile, id);
        assert_eq!(files(&profile), Vec::<String>::new(), "{way}");
    }
}
