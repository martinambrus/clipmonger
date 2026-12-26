use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::*;
use crate::key_file::{self, SecretString};
use crate::store_files::{
    inspect, write_stub, ProfileState, RefusedReason, CONVERT_JOURNAL, ENCRYPTED_DB, KEY_FILE,
    PLAIN_DB,
};
use crate::transfer::import::{apply, plan, Policy};
use crate::transfer::source::FileSource;

/// Declared before any store of the test, so that it is removed after them.
struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let name = crate::entropy::random_u64().unwrap();
        let path = std::env::temp_dir().join(format!("cm-enc-{name:016x}"));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn profile(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn marker() -> String {
    format!("zqmark{:016x}", crate::entropy::random_u64().unwrap())
}

fn copy_of(key: &DataKey) -> DataKey {
    DataKey::from_vec(key.expose().to_vec()).unwrap()
}

fn write_key_file(profile: &Path, key: &DataKey) {
    let passphrase = SecretString::from("test".to_string());
    key_file::create(&profile.join(KEY_FILE), &passphrase, key, 2).unwrap();
}

fn encrypted(profile: &Path) -> (Store, DataKey) {
    let key = DataKey::generate().unwrap();
    let store = Store::create_encrypted(profile, copy_of(&key)).unwrap();
    write_key_file(profile, &key);
    (store, key)
}

/// Every file below `root`, by relative path.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        // Other tests remove their own folders while this one looks.
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(path),
                Ok(kind) if kind.is_file() => {
                    if let Ok(bytes) = fs::read(&path) {
                        found.insert(path.strip_prefix(root).unwrap().to_path_buf(), bytes);
                    }
                }
                _ => {}
            }
        }
    }
    found
}

fn holding(root: &Path, needle: &str) -> Vec<PathBuf> {
    let needle = needle.as_bytes();
    files(root)
        .into_iter()
        .filter(|(name, bytes)| {
            name.to_string_lossy()
                .as_bytes()
                .windows(needle.len())
                .any(|w| w == needle)
                || bytes
                    .windows(needle.len())
                    .any(|w| w[0] == needle[0] && w == needle)
        })
        .map(|(name, _)| name)
        .collect()
}

fn clip(text: &str, used: i64) -> Clip {
    let id = Uuid::now_v7();
    Clip {
        id,
        created_ms: used,
        source_app: None,
        source_os: "linux".to_string(),
        pinned: false,
        removed: false,
        preview: text.to_string(),
        search_text: text.to_string(),
        formats: Vec::new(),
        bytes_total: text.len() as u64,
        content_hash: id.as_simple().to_string(),
        rev: Rev {
            wall_ms: used,
            dev: "test".to_string(),
            ctr: 0,
        },
        last_used_ms: used,
        origin_dev: "test".to_string(),
        origin: "x11".to_string(),
    }
}

type Payloads = Vec<(String, Vec<u8>)>;

/// The files of a case and why it is refused.
type Case<'a> = (&'a [(&'a str, &'a [u8])], RefusedReason);

const TEXT: &str = "text/plain;charset=utf-8";

fn picture(marker: &str, len: usize) -> Vec<u8> {
    marker.bytes().cycle().take(len).collect()
}

const NO_LIMITS: Limits = Limits {
    max_items: 1_000,
    max_images: 0,
    max_store_bytes: 1 << 30,
    max_age_days: 0,
};

/// Fill the store and run what rewrites or copies its content. Returns the
/// clips that stay, with their payloads.
fn exercise(store: &Store, marker: &str) -> Vec<(Uuid, Payloads)> {
    let mut kept = Vec::new();
    let now = now_ms();
    for (n, (mime, bytes)) in [
        (TEXT, format!("{marker} one").into_bytes()),
        (TEXT, format!("{marker} two").into_bytes()),
        ("image/png", picture(marker, 300 * 1024)),
        ("image/png", picture(marker, 6 * 1024 * 1024)),
    ]
    .into_iter()
    .enumerate()
    {
        let clip = clip(
            &format!("{marker} clip{n}"),
            now + i64_from_usize(n).unwrap(),
        );
        let payloads = vec![(mime.to_string(), bytes)];
        store.insert_clip(&clip, &payloads).unwrap();
        kept.push((clip.id, payloads));
    }
    store.create_perm_group(&format!("{marker} group")).unwrap();
    store
        .create_permanent(
            &format!("{marker} group"),
            &format!("{marker} name"),
            Some("ctrl+alt+7"),
            &format!("{marker} body"),
        )
        .unwrap();
    let gone = clip(&format!("{marker} gone"), now - 1);
    store
        .insert_clip(&gone, &[(TEXT.to_string(), marker.as_bytes().to_vec())])
        .unwrap();
    store.soft_delete(gone.id).unwrap();
    store.purge_removed().unwrap();
    store.enforce_retention(&NO_LIMITS).unwrap();
    store.compact().unwrap();
    store.maintain_erasure().unwrap();
    assert_ne!(store.search(marker).unwrap().len(), 0);
    let index = store
        .prepare_compact_history_index(Duration::from_secs(5), Arc::new(AtomicBool::new(false)))
        .unwrap();
    assert_eq!(format!("{index:?}"), "Ready");
    let scan = store.begin_compact_scan(1, marker).unwrap();
    let chunk = store.step_compact_scan(1, scan, 1 << 16, 32, 50).unwrap();
    assert_ne!(chunk.rows.len(), 0);
    store.integrity_full().unwrap();
    assert!(store.diagnostics().unwrap().db_bytes > 0);
    assert_eq!(page_size(&store.lock()).unwrap(), 4096);
    kept
}

#[test]
fn nothing_of_an_encrypted_history_is_readable_on_disk() {
    let dir = TestDir::new();
    let plain_marker = marker();
    let plain = dir.profile("plain");
    let control = Store::open(&plain).unwrap();
    exercise(&control, &plain_marker);
    assert_ne!(holding(&plain, &plain_marker).len(), 0);
    assert!(holding(&plain, &plain_marker)
        .iter()
        .any(|name| name.starts_with("blobs")));

    let secret = marker();
    let profile = dir.profile("encrypted");
    let (store, _) = encrypted(&profile);
    exercise(&store, &secret);
    let temp = std::env::temp_dir();
    assert!(profile.starts_with(&temp));
    assert_eq!(holding(&temp, &secret), [] as [PathBuf; 0]);
    assert_eq!(files(&profile.join("blobs")).len(), 0);
    drop(store);
    assert_eq!(holding(&temp, &secret), [] as [PathBuf; 0]);
    assert_eq!(files(&profile.join("blobs")).len(), 0);
}

#[test]
fn an_import_into_an_encrypted_history_writes_no_blob_file() {
    let dir = TestDir::new();
    let secret = marker();
    let file = dir.0.join("import.jsonl");
    let text = secret.repeat(300 * 1024 / secret.len() + 1);
    fs::write(
        &file,
        format!("{{\"text\":\"{text}\",\"created_ms\":5,\"used_ms\":5}}\n"),
    )
    .unwrap();
    let profile = dir.profile("encrypted");
    let (store, _) = encrypted(&profile);
    let monitor = crate::config::MonitorConfig::default();
    let policy = Policy {
        limits: NO_LIMITS,
        monitor: &monitor,
        ignore_patterns: &[],
        wants: &|_| true,
        admit: &|_, _| Ok(()),
        chord: &|_| None,
        reserved_chords: &[],
        drop_source: false,
    };
    let source = FileSource::new(&file);
    let planned = plan(&store, &source, &policy, &mut |_, _| true).unwrap();
    apply(&store, &source, &planned.digest, &policy, &mut |_, _| true).unwrap();
    let clips = store.list_history(10, 0, false).unwrap();
    assert_eq!(clips.len(), 1);
    let (_, payloads) = store.get_clip(clips[0].id).unwrap().unwrap();
    assert_eq!(payloads[0].1, text.as_bytes());
    assert_eq!(files(&profile.join("blobs")).len(), 0);
    drop(store);
    // The imported file itself is the one place that may hold it.
    assert_eq!(holding(&dir.0, &secret), [PathBuf::from("import.jsonl")]);
}

#[test]
fn an_encrypted_history_reopens_with_everything() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    let (store, key) = encrypted(&profile);
    let kept = exercise(&store, &marker());
    let history = store.list_history(100, 0, true).unwrap();
    let permanents = store.list_permanents(None).unwrap();
    let groups = store.list_perm_groups().unwrap();
    drop(store);

    let store = Store::open_encrypted(&profile, key).unwrap();
    assert_eq!(store.list_history(100, 0, true).unwrap(), history);
    assert_eq!(store.list_permanents(None).unwrap(), permanents);
    assert_eq!(store.list_perm_groups().unwrap(), groups);
    assert_eq!(history.len(), kept.len());
    for (id, payloads) in kept {
        assert_eq!(store.get_clip(id).unwrap().unwrap().1, payloads);
        let (mime, bytes) = &payloads[0];
        let found = store.get_payload(id, mime, 8 << 20).unwrap().unwrap();
        assert_eq!(&found.data, bytes);
    }
}

#[test]
fn keyed_connections_keep_temporary_data_in_memory() {
    let dir = TestDir::new();
    let temp_store = |conn: &Connection| -> i64 {
        conn.query_row("PRAGMA temp_store", [], |r| r.get(0))
            .unwrap()
    };
    let (keyed, _) = encrypted(&dir.profile("keyed"));
    let plain = Store::open(&dir.profile("plain")).unwrap();
    for (store, expected) in [(&keyed, 2), (&plain, 1)] {
        assert_eq!(temp_store(&store.lock()), expected);
        let other = store.connect(OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(temp_store(&other), expected);
    }
}

#[test]
fn a_wrong_key_changes_nothing() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    let (store, _) = encrypted(&profile);
    store
        .insert_clip(&clip("kept", 1), &[(TEXT.to_string(), b"kept".to_vec())])
        .unwrap();
    // As a daemon that was killed leaves it: the last writes still in the WAL.
    let killed = dir.profile("killed");
    for (name, bytes) in files(&profile) {
        fs::create_dir_all(killed.join(&name).parent().unwrap()).unwrap();
        fs::write(killed.join(name), bytes).unwrap();
    }
    let wal = fs::read(killed.join("clipstore.enc.sqlite3-wal")).unwrap();
    assert_ne!(wal.len(), 0);
    drop(store);

    for profile in [profile, killed] {
        // The WAL index is rebuilt by any reader and holds no content.
        let content = || {
            let mut content = files(&profile);
            content.retain(|name, _| !name.to_string_lossy().ends_with("-shm"));
            content
        };
        let before = content();
        let wrong = DataKey::generate().unwrap();
        let error = Store::open_encrypted(&profile, wrong).unwrap_err();
        assert!(matches!(error, CoreError::WrongKey), "{error:?}");
        assert_eq!(content(), before);
        for error in [
            Store::open(&profile).unwrap_err(),
            Store::open_readonly_recovery(&profile).unwrap_err(),
        ] {
            assert!(matches!(error, CoreError::Locked), "{error:?}");
        }
        assert_eq!(content(), before);
    }
}

#[test]
fn an_empty_encrypted_file_is_not_taken_for_a_new_history() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    write_stub(&profile).unwrap();
    fs::write(profile.join(ENCRYPTED_DB), b"").unwrap();
    fs::write(profile.join(KEY_FILE), b"key").unwrap();
    let before = files(&profile);
    let error = Store::open_encrypted(&profile, DataKey::generate().unwrap()).unwrap_err();
    assert!(matches!(error, CoreError::WrongKey), "{error:?}");
    assert_eq!(files(&profile), before);
}

#[test]
fn files_that_do_not_belong_together_are_refused_untouched() {
    use RefusedReason as R;
    let dir = TestDir::new();
    let source = dir.profile("source");
    drop(Store::open(&source).unwrap());
    let plain = fs::read(source.join(PLAIN_DB)).unwrap();
    assert_eq!(
        inspect(&source).unwrap(),
        ProfileState::Plain {
            stray_encrypted_file: false
        }
    );
    // The stub never takes the place of a history.
    write_stub(&source).unwrap_err();
    assert_eq!(fs::read(source.join(PLAIN_DB)).unwrap(), plain);
    let stubbed = dir.profile("stubbed");
    write_stub(&stubbed).unwrap();
    let stub = fs::read(stubbed.join(PLAIN_DB)).unwrap();

    let junk: &[u8] = b"something else";
    let cases: [Case; 10] = [
        (&[(PLAIN_DB, &stub)], R::KeyAndHistoryMissing),
        (
            &[(ENCRYPTED_DB, junk), (PLAIN_DB, &stub)],
            R::KeyFileMissing,
        ),
        (&[(ENCRYPTED_DB, junk)], R::KeyFileMissing),
        (&[(ENCRYPTED_DB, junk), (PLAIN_DB, junk)], R::KeyFileMissing),
        (
            &[(ENCRYPTED_DB, junk), (PLAIN_DB, &stub[..50])],
            R::KeyFileMissing,
        ),
        (
            &[(KEY_FILE, junk), (PLAIN_DB, &stub)],
            R::HistoryFileMissing,
        ),
        (
            &[(KEY_FILE, junk), (PLAIN_DB, &plain)],
            R::HistoryFileMissing,
        ),
        (&[(KEY_FILE, junk)], R::HistoryFileMissing),
        (
            &[(KEY_FILE, junk), (ENCRYPTED_DB, junk), (PLAIN_DB, &plain)],
            R::TwoHistories,
        ),
        (
            &[(CONVERT_JOURNAL, junk), (PLAIN_DB, &plain)],
            R::UnfinishedConversion,
        ),
    ];
    for (n, (content, reason)) in cases.into_iter().enumerate() {
        let profile = dir.profile(&format!("case{n}"));
        for (name, bytes) in content {
            fs::write(profile.join(name), bytes).unwrap();
        }
        let before = files(&profile);
        let folders = fs::read_dir(&profile).unwrap().count();
        assert_eq!(inspect(&profile).unwrap(), ProfileState::Refused(reason));
        let key = || DataKey::generate().unwrap();
        for opened in [
            Store::open(&profile),
            Store::open_readonly_recovery(&profile),
            Store::open_encrypted(&profile, key()),
            Store::create_encrypted(&profile, key()),
        ] {
            let error = opened.unwrap_err();
            assert!(
                matches!(error, CoreError::Refused { reason: found } if found == reason),
                "case {n}: {error:?}"
            );
        }
        assert_eq!(files(&profile), before, "case {n}");
        assert_eq!(fs::read_dir(&profile).unwrap().count(), folders, "case {n}");
    }
}

#[test]
fn a_stray_encrypted_file_leaves_a_plain_history_plain() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    drop(Store::open(&profile).unwrap());
    fs::write(profile.join(ENCRYPTED_DB), b"left over").unwrap();
    assert_eq!(
        inspect(&profile).unwrap(),
        ProfileState::Plain {
            stray_encrypted_file: true
        }
    );
    drop(Store::open(&profile).unwrap());
    assert_eq!(fs::read(profile.join(ENCRYPTED_DB)).unwrap(), b"left over");
    let key = DataKey::generate().unwrap();
    let error = Store::open_encrypted(&profile, key).unwrap_err();
    assert!(matches!(error, CoreError::Unsupported { .. }), "{error:?}");
}

#[test]
fn a_lost_stub_is_written_again() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    let (store, key) = encrypted(&profile);
    drop(store);
    let history = fs::read(profile.join(ENCRYPTED_DB)).unwrap();
    let stub = fs::read(profile.join(PLAIN_DB)).unwrap();
    for empty in [false, true] {
        if empty {
            fs::write(profile.join(PLAIN_DB), b"").unwrap();
        } else {
            fs::remove_file(profile.join(PLAIN_DB)).unwrap();
        }
        assert_eq!(
            inspect(&profile).unwrap(),
            ProfileState::Encrypted {
                damaged_plain_file: false
            }
        );
        assert_eq!(fs::read(profile.join(PLAIN_DB)).unwrap(), stub);
        assert_eq!(fs::read(profile.join(ENCRYPTED_DB)).unwrap(), history);
    }
    let damaged = vec![b'x'; 100 * 1024];
    fs::write(profile.join(PLAIN_DB), &damaged).unwrap();
    assert_eq!(
        inspect(&profile).unwrap(),
        ProfileState::Encrypted {
            damaged_plain_file: true
        }
    );
    drop(Store::open_encrypted(&profile, key).unwrap());
    assert_eq!(fs::read(profile.join(PLAIN_DB)).unwrap(), damaged);
}

#[test]
fn a_write_ahead_log_without_its_plain_file_stops_the_stub() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    drop(encrypted(&profile));
    let plain = profile.join(PLAIN_DB);
    fs::write(profile.join(format!("{PLAIN_DB}-wal")), b"left over").unwrap();
    for empty_file in [false, true] {
        fs::remove_file(&plain).ok();
        if empty_file {
            fs::write(&plain, b"").unwrap();
        }
        let before = files(&profile);
        assert!(matches!(
            inspect(&profile).unwrap(),
            ProfileState::Encrypted { .. }
        ));
        assert_eq!(files(&profile), before, "empty file: {empty_file}");
    }
}

/// The releases without encryption have only the schema version to go by.
#[test]
fn an_older_version_refuses_the_stub_untouched() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    write_stub(&profile).unwrap();
    let before = files(&profile);
    let budget = OpenBudget {
        started: Instant::now(),
        total: STORE_BUSY_TIMEOUT,
    };
    let db = profile.join(PLAIN_DB);
    let blobs = profile.join("blobs");
    let refused = Store::try_open_once(&profile, &db, &blobs, false, &budget, None);
    assert!(matches!(
        refused,
        Err(TypedOpenError::Fatal(CoreError::DowngradeRefused {
            found: 999_999,
            ..
        }))
    ));
    assert_eq!(files(&profile), before);
}

#[test]
fn backup_and_restore_of_an_encrypted_history_are_refused() {
    let dir = TestDir::new();
    let source = dir.profile("source");
    let plain = Store::open(&source).unwrap();
    let archive = dir.0.join("plain.zip");
    plain.backup_zip(&archive).unwrap();
    drop(plain);

    let profile = dir.profile("p");
    let (store, _) = encrypted(&profile);
    let target = dir.0.join("encrypted.zip");
    let error = store.backup_zip(&target).unwrap_err();
    assert!(matches!(error, CoreError::Unsupported { .. }), "{error:?}");
    assert!(!target.exists());
    let before = files(&profile);
    for error in [
        Store::restore_zip(&archive, &profile).unwrap_err(),
        Store::prepare_restore(&archive, &profile)
            .map(drop)
            .unwrap_err(),
    ] {
        assert!(matches!(error, CoreError::Unsupported { .. }), "{error:?}");
    }
    assert_eq!(files(&profile), before);
}

/// Plant what every sweep of a plain history takes: the rows, and files that
/// belong to a plain history lying beside the encrypted one.
fn plant_sweepable(store: &Store) {
    let conn = store.lock();
    for (bytes, table) in [(&b"announced"[..], "intents"), (b"unreferenced", "blobs")] {
        let (key, sha) = Store::blob_key_for(bytes);
        fs::write(store.blobs.join(&key), bytes).unwrap();
        if table == "intents" {
            conn.execute(
                "INSERT OR IGNORE INTO blob_intents(blob_key) VALUES(?1)",
                [&key],
            )
            .unwrap();
        } else {
            conn.execute(
                "INSERT OR IGNORE INTO clip_blobs(blob_key, sha256, bytes, codec, created_ms) \
                 VALUES(?1,?2,?3,'raw',0)",
                params![key, sha, i64_from_usize(bytes.len()).unwrap()],
            )
            .unwrap();
        }
    }
    let (key, _) = Store::blob_key_for(b"cut off");
    fs::write(store.blobs.join(format!(".tmp-{key}-1-0")), b"cut off").unwrap();
}

#[test]
fn an_encrypted_history_leaves_the_files_in_blobs_alone() {
    let dir = TestDir::new();
    let profile = dir.profile("p");
    let (store, key) = encrypted(&profile);
    plant_sweepable(&store);
    drop(store);
    let blobs = profile.join("blobs");
    let entries = || {
        let mut names: Vec<_> = fs::read_dir(&blobs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        (names, files(&blobs))
    };
    let before = entries();
    assert_eq!(before.0.len(), 3);

    let store = Store::open_encrypted(&profile, key).unwrap();
    assert_eq!(entries(), before, "open");
    let rows: i64 = store
        .lock()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM blob_intents) + (SELECT COUNT(*) FROM clip_blobs)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);

    let add = |used| {
        let clip = clip("text", used);
        store
            .insert_clip(&clip, &[(TEXT.to_string(), b"text".to_vec())])
            .unwrap();
        clip.id
    };
    let id = add(1);
    plant_sweepable(&store);
    store.soft_delete(id).unwrap();
    assert_eq!(entries(), before, "delete");
    plant_sweepable(&store);
    store.purge_removed().unwrap();
    assert_eq!(entries(), before, "purge");
    add(2);
    plant_sweepable(&store);
    let none = Limits {
        max_items: 0,
        ..NO_LIMITS
    };
    store.enforce_retention(&none).unwrap();
    assert_eq!(entries(), before, "retention");
    add(3);
    plant_sweepable(&store);
    store.clear_history().unwrap();
    assert_eq!(entries(), before, "clear");
    plant_sweepable(&store);
    store.compact().unwrap();
    store.maintain_erasure().unwrap();
    assert_eq!(entries(), before, "compact");
    let report = store.gc_blobs(5);
    assert_eq!(report.orphaned_files, 0);
    assert_eq!(entries(), before, "gc");
}
