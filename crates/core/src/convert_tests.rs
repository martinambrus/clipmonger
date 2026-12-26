use std::collections::BTreeMap;
use std::process::Command;

use uuid::Uuid;

use super::*;
use crate::model::{Clip, Rev};
#[cfg(unix)]
use crate::store_files::{inspect, ProfileState};
use crate::store_files::{RefusedReason, KEYCHAIN_MARKER};
use crate::temp_folder::TempFolder;

const LOW: u8 = 2;
const PASS: &str = "correct horse";
const TEXT: &str = "text/plain;charset=utf-8";
const CHILD: &str = "CLIPMONGER_TEST_CONVERT";

#[path = "restore_encrypted_tests.rs"]
mod restore;

const ENCRYPT_STEPS: [Step; 20] = [
    Step::Journal,
    Step::KeyFile,
    Step::Copy,
    Step::Inline,
    Step::Verify,
    Step::Sync,
    Step::PlaceHistory,
    Step::PlaceKey,
    Step::SourceJournal,
    Step::SourceClose,
    Step::StubWritten,
    Step::Committed,
    Step::Marked,
    Step::CleanBlobs,
    Step::CleanCorrupt,
    Step::CleanStages,
    Step::CleanExports,
    Step::CleanTemp,
    Step::CleanAudit,
    Step::RemoveJournal,
];
const DECRYPT_STEPS: [Step; 11] = [
    Step::Journal,
    Step::Copy,
    Step::Verify,
    Step::Sync,
    Step::SourceClose,
    Step::Committed,
    Step::Marked,
    Step::RemoveHistory,
    Step::RemoveKey,
    Step::RemoveHotkeys,
    Step::RemoveJournal,
];

fn pass() -> SecretString {
    SecretString::from(PASS.to_string())
}

fn marker() -> String {
    format!("zqconv{:016x}", crate::entropy::random_u64().unwrap())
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

fn picture(marker: &str, len: usize) -> Vec<u8> {
    marker.bytes().cycle().take(len).collect()
}

fn add(store: &Store, marker: &str, mime: &str, bytes: Vec<u8>) -> Uuid {
    let clip = clip(&format!("{marker} {mime}"), crate::store::now_ms());
    store
        .insert_clip(&clip, &[(mime.to_string(), bytes)])
        .unwrap();
    clip.id
}

/// Text, a file list, pictures, permanents, a group, the auto-switch list and
/// a stub. Pictures of `sizes` go to files.
fn fill(store: &Store, marker: &str, sizes: &[usize]) {
    add(store, marker, TEXT, format!("{marker} text").into_bytes());
    add(
        store,
        marker,
        "text/uri-list",
        format!("file:///tmp/{marker}-file.txt\r\n").into_bytes(),
    );
    for size in sizes {
        add(store, marker, "image/png", picture(marker, *size));
    }
    let group = format!("{marker} group");
    store.create_perm_group(&group).unwrap();
    store
        .create_permanent(
            &group,
            &format!("{marker} name"),
            Some("ctrl+alt+7"),
            &format!("{marker} body"),
        )
        .unwrap();
    store
        .set_auto_switch(&[(format!("{marker} app"), group)])
        .unwrap();
    let mut stub = clip(&format!("{marker} stub"), 5);
    stub.bytes_total = 0;
    store.insert_metadata_capture(&stub).unwrap();
}

/// Every row of the tables that hold user data, and every payload's bytes.
fn snapshot(store: &Store) -> BTreeMap<String, Vec<String>> {
    let conn = store.lock();
    let mut found = BTreeMap::new();
    for table in [
        "clips",
        "permanents",
        "perm_groups",
        "perm_extras",
        "clip_extras",
        "clip_files",
        "tombstones",
        "clips_fts",
        "uri_search",
        "meta",
    ] {
        let filter = if table == "meta" {
            "WHERE k NOT LIKE '%scrub%'"
        } else {
            ""
        };
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} {filter}"))
            .unwrap();
        let columns = stmt.column_count();
        let mut rows: Vec<String> = stmt
            .query_map([], |row| {
                (0..columns)
                    .map(|n| row.get::<_, Value>(n))
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
            .map(|row| format!("{:?}", row.unwrap()))
            .collect();
        rows.sort();
        found.insert(table.to_string(), rows);
    }
    let ids: Vec<String> = conn
        .prepare("SELECT id FROM clips ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for id in ids {
        let payloads = Store::try_load_payloads(&conn, &store.blobs, &id).unwrap();
        found.insert(format!("payloads {id}"), vec![format!("{payloads:?}")]);
    }
    found
}

fn check_search(store: &Store, marker: &str) {
    assert_ne!(store.search(marker).unwrap().len(), 0);
    store
        .lock()
        .execute(
            "INSERT INTO clips_fts(clips_fts) VALUES('integrity-check')",
            [],
        )
        .unwrap();
}

/// Every file and folder below `root`, links not followed.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    files_of(root, |_| true)
}

/// As [`files`], of the entries directly in `root` whose names are `wanted`.
fn files_of(root: &Path, wanted: fn(&str) -> bool) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        // Other tests remove their own folders while this one looks.
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if folder == root && !wanted(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    found.insert(path.strip_prefix(root).unwrap().join(""), Vec::new());
                    folders.push(path);
                }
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

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w[0] == needle[0] && w == needle)
}

/// What may be ours in a temporary folder that everything else uses too.
fn ours_in_temp(name: &str) -> bool {
    ["cm-", ".cm-", "clipmonger", "etilqs"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// The files below `root` whose name, content or unpacked content has one of
/// `needles`, `skip` left out.
fn holding(root: &Path, wanted: fn(&str) -> bool, needles: &[String], skip: &Path) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    for (name, bytes) in files_of(root, wanted) {
        if root.join(&name) == skip {
            continue;
        }
        let mut contents = vec![name.to_string_lossy().into_owned().into_bytes()];
        if let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(&bytes)) {
            for index in 0..zip.len() {
                let mut entry = Vec::new();
                zip.by_index(index)
                    .unwrap()
                    .read_to_end(&mut entry)
                    .unwrap();
                contents.push(entry);
            }
        }
        contents.push(bytes);
        if needles
            .iter()
            .any(|n| contents.iter().any(|c| contains(c, n.as_bytes())))
        {
            hits.push(name);
        }
    }
    hits
}

fn quiet() -> impl FnMut(Phase, u64, u64) {
    |_, _, _| {}
}

fn turn_on(store: Store, approved: &[String]) -> Result<Converted, Failure> {
    encrypt(store, &pass(), LOW, approved, &mut quiet())
}

fn turn_off(store: Store) -> Result<Converted, Failure> {
    decrypt(store, &pass(), &mut quiet())
}

fn open_any(profile: &Path) -> Store {
    match Store::open(profile) {
        Ok(store) => store,
        Err(CoreError::Locked) => {
            let key = key_file::open(&profile.join(KEY_FILE), &pass()).unwrap();
            Store::open_encrypted(profile, key).unwrap()
        }
        Err(error) => panic!("no readable history: {error}"),
    }
}

/// The files that only one of the two forms has, and any leftover of a
/// conversion.
fn conversion_files(profile: &Path) -> Vec<String> {
    let mut names: Vec<String> = entries(profile)
        .unwrap()
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| {
            name.starts_with("clipstore.enc.")
                || name.starts_with("clipstore.key")
                || name.starts_with("clipstore.convert")
                || Path::new(name).extension().is_some_and(|e| e == "new")
        })
        // The daemon's to remove, after the keychain entry it stands for.
        .filter(|name| name != KEYCHAIN_MARKER)
        .collect();
    names.sort();
    names
}

const ENCRYPTED_FILES: [&str; 2] = ["clipstore.enc.sqlite3", "clipstore.key"];

/// Exactly one history, in the form `encrypted`, with nothing left over.
fn assert_settled(profile: &Path, encrypted: bool) {
    assert!(profile.join(PLAIN_DB).is_file());
    let kind = plain_kind(&profile.join(PLAIN_DB)).unwrap();
    let left: Vec<String> = conversion_files(profile)
        .into_iter()
        .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
        .collect();
    if encrypted {
        assert_eq!(kind, PlainFile::Stub);
        assert_eq!(left, ENCRYPTED_FILES);
    } else {
        assert_eq!(kind, PlainFile::Database);
        assert!(left.is_empty(), "{left:?}");
    }
}

#[test]
fn a_round_trip_keeps_every_row_and_leaves_nothing_plain_behind() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let marker = marker();
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker, &[300 * 1024, 6 * 1024 * 1024]);
    let blob_names: Vec<String> = entries(&profile.join("blobs"))
        .unwrap()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(blob_names.len(), 2);
    let backup = profile.join("backup.zip");
    store.backup_zip(&backup).unwrap();
    let backup_bytes = fs::read(&backup).unwrap();
    fs::write(profile.join(".cm-export-1.tmp"), &marker).unwrap();
    fs::write(
        profile.join(AUDIT_LOG),
        "{\"action\":\"job\",\"op_hash\":\"abc\",\"ts\":1}\n{\"action\":\"x\"}\n{\"op_hash\":\"to",
    )
    .unwrap();
    let quarantine = profile.join("blobs/orphan-1");
    fs::create_dir(&quarantine).unwrap();
    fs::write(quarantine.join("old"), &marker).unwrap();
    let finished = profile.join(format!(".restore-1-{}", "a".repeat(32)));
    fs::create_dir_all(finished.join("incoming")).unwrap();
    fs::write(finished.join("incoming/data"), &marker).unwrap();
    let needed_stage = format!(".restore-2-{}", "b".repeat(32));
    fs::create_dir_all(profile.join(&needed_stage).join("old")).unwrap();
    fs::write(profile.join(&needed_stage).join("old/data"), "older").unwrap();
    let before = snapshot(&store);
    check_search(&store, &marker);

    let found = plan(&profile).unwrap();
    assert_eq!(found.backups, ["backup.zip"]);
    assert_eq!(found.restore_stages, std::slice::from_ref(&needed_stage));
    assert!(found.blob_bytes > 6 * 1024 * 1024 && found.db_bytes > 0);
    assert!(found.needed_bytes > found.blob_bytes && found.free_bytes > 0);

    let mut phases = Vec::new();
    let done = encrypt(store, &pass(), LOW, &[], &mut |phase, done, total| {
        phases.push((phase, done, total));
    })
    .unwrap();
    for phase in [Phase::Copying, Phase::Verifying, Phase::CleaningUp] {
        assert!(phases.iter().any(|p| p.0 == phase && p.1 == p.2));
    }
    assert_eq!(done.cleanup.failed, Vec::<String>::new());
    assert_eq!(
        done.cleanup.kept,
        [needed_stage.clone(), "backup.zip".into()]
    );
    assert!(done.key.is_some());
    assert_settled(&profile, true);
    assert_eq!(snapshot(&done.store), before);
    check_search(&done.store, &marker);
    assert!(profile.join("blobs").is_dir());
    assert_eq!(entries(&profile.join("blobs")).unwrap().len(), 0);
    assert!(!finished.exists());
    assert_eq!(fs::read(&backup).unwrap(), backup_bytes);
    assert_eq!(
        fs::read_to_string(profile.join(AUDIT_LOG)).unwrap(),
        "{\"action\":\"job\",\"ts\":1}\n{\"action\":\"x\"}\n"
    );
    let mut needles = blob_names;
    needles.push(marker.clone());
    let everything: fn(&str) -> bool = |_| true;
    for (root, wanted) in [
        (profile.clone(), everything),
        (std::env::temp_dir(), ours_in_temp),
    ] {
        assert_eq!(
            holding(&root, wanted, &needles, &backup),
            Vec::<PathBuf>::new()
        );
    }
    drop(done.store);
    let store = open_any(&profile);
    assert_eq!(snapshot(&store), before);

    fs::write(profile.join(HOTKEY_FILE), "chords").unwrap();
    fs::write(profile.join(KEYCHAIN_MARKER), "").unwrap();
    let done = turn_off(store).unwrap();
    assert_eq!(done.cleanup, Cleanup::default());
    assert!(done.key.is_none());
    assert_settled(&profile, false);
    assert!(!profile.join(HOTKEY_FILE).exists());
    assert!(profile.join(KEYCHAIN_MARKER).exists());
    assert_eq!(snapshot(&done.store), before);
    check_search(&done.store, &marker);
    drop(done.store);
    let store = Store::open(&profile).unwrap();
    assert_eq!(snapshot(&store), before);
    check_search(&store, &marker);
}

/// Leaving WAL mode moves the data version of a connection that has
/// checkpointed: a daemon that had stored a few hundred copies since it started
/// took its history for one changed by another program.
#[test]
fn a_history_written_a_lot_since_it_was_opened_can_be_encrypted() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let marker = marker();
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker, &[]);
    for n in 0..300 {
        add(&store, &marker, TEXT, format!("{marker} {n}").into_bytes());
    }
    let before = snapshot(&store);
    // Also after an attempt that got as far as leaving WAL mode.
    FAULT.with(|f| *f.borrow_mut() = Some(Fault::Fail(Step::SourceClose)));
    let failed = turn_on(store, &[]).unwrap_err();
    assert!(FAULT.with(|f| f.borrow().is_none()), "{:?}", failed.error);
    let store = *failed.store.expect("a usable store");
    let store = turn_on(store, &[]).unwrap().store;
    assert_eq!(snapshot(&store), before);
}

#[test]
fn a_returned_error_at_any_step_leaves_one_whole_history_and_recovery_finishes() {
    for (encrypting, steps) in [(true, &ENCRYPT_STEPS[..]), (false, &DECRYPT_STEPS[..])] {
        for &step in steps {
            let dir = TempFolder::new("cm-conv-").unwrap();
            let profile = dir.path().join("profile");
            let marker = marker();
            let mut store = Store::open(&profile).unwrap();
            fill(&store, &marker, &[300 * 1024]);
            let before = snapshot(&store);
            if !encrypting {
                store = turn_on(store, &[]).unwrap().store;
            }
            let corrupt = "clipstore.corrupt-1.sqlite3".to_string();
            if encrypting {
                fs::write(profile.join(&corrupt), "damaged").unwrap();
            }
            FAULT.with(|f| *f.borrow_mut() = Some(Fault::Fail(step)));
            let result = if encrypting {
                turn_on(store, std::slice::from_ref(&corrupt))
            } else {
                turn_off(store)
            };
            assert!(FAULT.with(|f| f.borrow().is_none()), "{step:?} not reached");
            let committed = result.is_ok();
            let store = match result {
                Ok(done) => {
                    assert!(!done.cleanup.failed.is_empty(), "{step:?}");
                    done.store
                }
                Err(failed) => *failed.store.expect("a usable store"),
            };
            assert_eq!(snapshot(&store), before, "{step:?}");
            assert_eq!(store.key.is_some(), encrypting == committed, "{step:?}");
            if !committed {
                assert_settled(&profile, !encrypting);
                add(&store, &marker, TEXT, b"still writable".to_vec());
            }
            drop(store);
            let store = open_any(&profile);
            assert_settled(&profile, encrypting == committed);
            if encrypting {
                assert_eq!(profile.join(&corrupt).exists(), !committed, "{step:?}");
            }
            if committed {
                assert_eq!(snapshot(&store), before, "{step:?}");
            }
        }
    }
}

#[test]
#[ignore = "owned subprocess helper: dies in the middle of a conversion"]
fn conversion_child() {
    let spec = std::env::var(CHILD).unwrap();
    let mut parts = spec.split('\n');
    let profile = PathBuf::from(parts.next().unwrap());
    let encrypting = parts.next().unwrap() == "encrypt";
    let name = parts.next().unwrap();
    let step = *ENCRYPT_STEPS
        .iter()
        .chain(&DECRYPT_STEPS)
        .find(|step| format!("{step:?}") == name)
        .unwrap();
    let store = open_any(&profile);
    FAULT.with(|f| *f.borrow_mut() = Some(Fault::Exit(step)));
    let _ = if encrypting {
        turn_on(store, &[])
    } else {
        turn_off(store)
    };
}

fn die_at(profile: &Path, encrypting: bool, step: Step) {
    let direction = if encrypting { "encrypt" } else { "decrypt" };
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store::convert::tests::conversion_child",
            "--ignored",
        ])
        .env(
            CHILD,
            format!("{}\n{direction}\n{step:?}", profile.display()),
        )
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(77), "{direction} {step:?}");
}

#[test]
fn a_death_at_any_step_is_settled_by_the_next_open() {
    for (encrypting, steps) in [(true, &ENCRYPT_STEPS[..]), (false, &DECRYPT_STEPS[..])] {
        // The switch is the last thing before the cleanup.
        let switch = steps.iter().position(|s| *s == Step::Committed).unwrap();
        for (at, &step) in steps.iter().enumerate() {
            let dir = TempFolder::new("cm-conv-").unwrap();
            let profile = dir.path().join("profile");
            let marker = marker();
            let mut store = Store::open(&profile).unwrap();
            fill(&store, &marker, &[300 * 1024]);
            let before = snapshot(&store);
            if !encrypting {
                store = turn_on(store, &[]).unwrap().store;
            }
            drop(store);
            die_at(&profile, encrypting, step);
            assert!(profile.join(PLAIN_DB).is_file(), "{step:?}");
            let store = open_any(&profile);
            assert_eq!(snapshot(&store), before, "{step:?}");
            assert_settled(&profile, encrypting == (at >= switch));
            check_search(&store, &marker);
        }
    }
}

#[test]
fn a_clip_added_after_a_death_before_the_switch_is_kept() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let marker = marker();
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker, &[300 * 1024]);
    drop(store);
    die_at(&profile, true, Step::StubWritten);
    // What an older version does: it opens the plain file and knows no journal.
    let added = {
        let conn = Connection::open(profile.join(PLAIN_DB)).unwrap();
        conn.execute(
            "INSERT INTO meta(k,v) VALUES('added by an older version', ?1)",
            [&marker],
        )
        .unwrap()
    };
    assert_eq!(added, 1);
    let store = Store::open(&profile).unwrap();
    assert_settled(&profile, false);
    let kept: String = store
        .lock()
        .query_row(
            "SELECT v FROM meta WHERE k='added by an older version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, marker);
}

/// The history and the key, without the files that any open may touch.
fn data_files(profile: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = files(profile);
    found.retain(|name, _| !name.to_string_lossy().ends_with("-shm"));
    found
}

#[test]
fn a_full_disk_or_a_read_only_folder_leaves_the_old_history() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let marker = marker();
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker, &[300 * 1024]);
    let before = snapshot(&store);

    PAGE_LIMIT.set(Some(8));
    let failed = turn_on(store, &[]).unwrap_err();
    PAGE_LIMIT.set(None);
    assert!(
        failed.error.to_string().contains("full"),
        "{}",
        failed.error
    );
    let store = *failed.store.unwrap();
    assert_settled(&profile, false);
    assert_eq!(snapshot(&store), before);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let held = data_files(&profile);
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o500)).unwrap();
        let failed = turn_on(store, &[]);
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        let store = *failed.unwrap_err().store.unwrap();
        assert_eq!(data_files(&profile), held);
        assert_eq!(snapshot(&store), before);
    }
}

#[test]
fn only_the_approved_corrupt_copies_go() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker(), &[]);
    let approved = "clipstore.corrupt-1.sqlite3";
    for name in [approved, "clipstore.corrupt-1.sqlite3-wal"] {
        fs::write(profile.join(name), "damaged").unwrap();
    }
    let listed = plan(&profile).unwrap().corrupt_copies;
    assert_eq!(listed, [approved]);
    let later = "clipstore.corrupt-2.sqlite3";
    fs::write(profile.join(later), "damaged later").unwrap();
    let done = turn_on(store, &listed).unwrap();
    assert!(!profile.join(approved).exists());
    assert!(!profile.join("clipstore.corrupt-1.sqlite3-wal").exists());
    assert!(profile.join(later).is_file());
    assert_eq!(done.cleanup.kept, [later]);
}

#[test]
fn a_wrong_passphrase_changes_no_file() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker(), &[]);
    let store = turn_on(store, &[]).unwrap().store;
    let held = data_files(&profile);
    let wrong = SecretString::from("wrong".to_string());
    let failed = decrypt(store, &wrong, &mut quiet()).unwrap_err();
    assert!(matches!(failed.error, ConvertError::WrongPassphrase));
    assert!(failed.store.is_some());
    assert_eq!(data_files(&profile), held);
}

#[test]
fn nothing_is_overwritten_and_no_link_is_replaced() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker(), &[]);
    for name in [
        ENCRYPTED_DB,
        KEY_FILE,
        KEY_NEW,
        "clipstore.enc.sqlite3.new-wal",
    ] {
        fs::write(profile.join(name), "not ours").unwrap();
    }
    let held = data_files(&profile);
    assert!(matches!(plan(&profile), Err(ConvertError::Blocked { files }) if files.len() == 4));
    let failed = turn_on(store, &[]).unwrap_err();
    assert!(failed.error.to_string().contains(KEY_NEW));
    assert_eq!(data_files(&profile), held);
    drop(failed);

    #[cfg(unix)]
    {
        let profile = dir.path().join("linked");
        let store = Store::open(&profile).unwrap();
        drop(store);
        let target = dir.path().join("elsewhere.sqlite3");
        fs::rename(profile.join(PLAIN_DB), &target).unwrap();
        std::os::unix::fs::symlink(&target, profile.join(PLAIN_DB)).unwrap();
        let store = Store::open(&profile).unwrap();
        let failed = turn_on(store, &[]).unwrap_err();
        assert!(failed.error.to_string().contains(PLAIN_DB));
        assert!(fs::symlink_metadata(profile.join(PLAIN_DB))
            .unwrap()
            .is_symlink());
        assert_eq!(conversion_files(&profile), Vec::<String>::new());
    }
}

#[test]
fn a_running_conversion_is_left_alone() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker(), &[]);
    let seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let (inside, ran) = (profile.clone(), seen.clone());
    let pause = move || {
        let held = data_files(&inside);
        assert_eq!(recover(&inside).unwrap(), Recovery::Busy);
        assert!(matches!(
            Store::open(&inside),
            Err(CoreError::Refused {
                reason: RefusedReason::UnfinishedConversion
            })
        ));
        assert_eq!(data_files(&inside), held);
        ran.set(true);
    };
    FAULT.with(|f| *f.borrow_mut() = Some(Fault::Run(Step::Verify, Box::new(pause))));
    turn_on(store, &[]).unwrap();
    assert!(seen.get());
    assert_settled(&profile, true);
}

#[test]
fn an_unreadable_journal_deletes_nothing() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    drop(Store::open(&profile).unwrap());
    fs::write(
        profile.join(CONVERT_JOURNAL),
        "encrypt\ncorrupt ../x\nend\n",
    )
    .unwrap();
    fs::write(profile.join(ENCRYPTED_DB), "kept").unwrap();
    assert_eq!(recover(&profile).unwrap(), Recovery::Unreadable);
    assert!(Store::open(&profile).is_err());
    assert!(profile.join(ENCRYPTED_DB).is_file());
}

/// A cleanup that cannot finish: the history opens, every start tries again,
/// and a plain history put in its place costs the encrypted one nothing.
#[cfg(unix)]
#[test]
fn a_cleanup_that_is_still_owed_keeps_the_history_open_and_is_retried() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let marker = marker();
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker, &[300 * 1024]);
    let before = snapshot(&store);
    let stuck = profile.join("blobs/orphan-1");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("old"), &marker).unwrap();
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o500)).unwrap();
    let done = turn_on(store, &[]).unwrap();
    assert_eq!(done.cleanup.failed, ["blobs/orphan-1"]);
    drop(done.store);
    assert_eq!(
        inspect(&profile).unwrap(),
        ProfileState::Encrypted {
            damaged_plain_file: false
        }
    );
    let store = open_any(&profile);
    assert_eq!(snapshot(&store), before);
    assert!(profile.join(CONVERT_JOURNAL).is_file());
    // As after a power cut while the switch was being recorded.
    fs::write(profile.join(CONVERT_JOURNAL), "encrypt\nend\ncommi").unwrap();
    assert_eq!(
        inspect(&profile).unwrap(),
        ProfileState::Refused(RefusedReason::UnfinishedConversion)
    );
    drop(open_any(&profile));
    assert_eq!(committed_direction(&profile), Some(Direction::Encrypt));
    let store = open_any(&profile);
    // Turning it off would lose track of what is still to be removed.
    let failed = turn_off(store).unwrap_err();
    assert!(
        matches!(&failed.error, ConvertError::Blocked { files } if files == &["blobs/orphan-1"])
    );
    drop(failed);

    // The user sets the encrypted history's stub aside for a plain database.
    let stub = dir.path().join("stub");
    fs::rename(profile.join(PLAIN_DB), &stub).unwrap();
    Connection::open(profile.join(PLAIN_DB))
        .unwrap()
        .execute_batch("CREATE TABLE t(x); PRAGMA user_version=1")
        .unwrap();
    assert_eq!(
        recover(&profile).unwrap(),
        Recovery::Unresolved(Direction::Encrypt)
    );
    assert!(profile.join(ENCRYPTED_DB).is_file() && profile.join(KEY_FILE).is_file());
    fs::rename(&stub, profile.join(PLAIN_DB)).unwrap();

    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        recover(&profile).unwrap(),
        Recovery::Finished(Direction::Encrypt, Cleanup::default())
    );
    assert_settled(&profile, true);
}

#[test]
fn every_clip_with_a_damaged_picture_is_named_up_to_ten() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let marker = marker();
    let store = Store::open(&profile).unwrap();
    let ids: Vec<String> = (0..12)
        .map(|n| {
            let bytes = picture(&marker, 300 * 1024 + n);
            add(&store, &marker, "image/png", bytes).to_string()
        })
        .collect();
    let blobs = entries(&profile.join("blobs")).unwrap();
    assert_eq!(blobs.len(), 12);
    for (at, (_, path)) in blobs.iter().enumerate() {
        // Both wrong content and a wrong size.
        let len = fs::read(path).unwrap().len();
        fs::write(path, vec![0; len - at % 2]).unwrap();
    }

    let failed = turn_on(store, &[]).unwrap_err();
    let ConvertError::DamagedPictures { clips, total } = &failed.error else {
        panic!("{:?}", failed.error);
    };
    assert_eq!((clips.len(), *total), (DAMAGED_LISTED, 12));
    assert!(clips.iter().all(|clip| ids.contains(&clip.id)));
    assert_settled(&profile, false);
    assert_eq!(entries(&profile.join("blobs")).unwrap().len(), 12);
}

#[test]
fn a_missing_blob_stays_a_reference_and_a_damaged_one_stops_the_conversion() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let marker = marker();
    let store = Store::open(&profile).unwrap();
    add(&store, &marker, "image/png", picture(&marker, 300 * 1024));
    add(&store, &marker, "image/png", picture(&marker, 400 * 1024));
    let mut blobs = entries(&profile.join("blobs")).unwrap();
    blobs.sort();
    fs::remove_file(&blobs[0].1).unwrap();
    let bytes = fs::read(&blobs[1].1).unwrap();
    fs::write(&blobs[1].1, vec![0; bytes.len()]).unwrap();
    let held = data_files(&profile.join("blobs"));

    let failed = turn_on(store, &[]).unwrap_err();
    assert_settled(&profile, false);
    assert_eq!(data_files(&profile.join("blobs")), held);

    fs::write(&blobs[1].1, bytes).unwrap();
    let done = turn_on(*failed.store.unwrap(), &[]).unwrap();
    let dangling: i64 = done
        .store
        .lock()
        .query_row(
            "SELECT count(*) FROM clip_payloads p JOIN clip_blobs b USING(blob_key) \
             WHERE p.external=1 AND p.data IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dangling, 1);

    // A file whose record is gone cannot be checked, so it stays where it is.
    let profile = dir.path().join("unrecorded");
    let store = Store::open(&profile).unwrap();
    add(&store, &marker, "image/png", picture(&marker, 300 * 1024));
    store.lock().execute("DELETE FROM clip_blobs", []).unwrap();
    let held = data_files(&profile.join("blobs"));
    assert!(turn_on(store, &[]).is_err());
    assert_eq!(data_files(&profile.join("blobs")), held);
    assert_eq!(held.len(), 1);
}

/// Without the plain file nothing tells whether the switch was made.
#[test]
fn a_journal_without_the_history_file_deletes_no_history() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    fs::create_dir(&profile).unwrap();
    for name in [ENCRYPTED_DB, KEY_FILE] {
        fs::write(profile.join(name), "maybe the only copy").unwrap();
    }
    fs::write(profile.join(CONVERT_JOURNAL), "encrypt\nend\n").unwrap();
    assert_eq!(
        recover(&profile).unwrap(),
        Recovery::Unresolved(Direction::Encrypt)
    );
    assert!(matches!(
        Store::open(&profile),
        Err(CoreError::Refused {
            reason: RefusedReason::UnfinishedConversion
        })
    ));
    assert!(profile.join(ENCRYPTED_DB).is_file() && profile.join(KEY_FILE).is_file());
    assert!(!profile.join(PLAIN_DB).exists());

    // Turning it off: the stub goes back and the unfinished copy goes.
    fs::write(profile.join(CONVERT_JOURNAL), "decrypt\nend\n").unwrap();
    fs::write(profile.join(PLAIN_NEW), "half a copy").unwrap();
    assert_eq!(
        recover(&profile).unwrap(),
        Recovery::RolledBack(Direction::Decrypt)
    );
    assert_settled(&profile, true);
    assert!(!profile.join(PLAIN_NEW).exists());
}

#[test]
fn turning_off_removes_what_a_cut_off_passphrase_change_left() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker(), &[]);
    let store = turn_on(store, &[]).unwrap().store;
    for name in [KEY_NEW, KEY_NEW_NEW] {
        fs::write(profile.join(name), "half a key file").unwrap();
    }
    let done = turn_off(store).unwrap();
    assert_eq!(done.cleanup, Cleanup::default());
    assert_settled(&profile, false);
    turn_on(done.store, &[]).unwrap();
    assert_settled(&profile, true);
}

#[test]
fn a_plain_database_put_over_the_stub_before_the_switch_costs_nothing() {
    for step in [Step::Journal, Step::Sync] {
        let dir = TempFolder::new("cm-conv-").unwrap();
        let profile = dir.path().join("profile");
        let store = Store::open(&profile).unwrap();
        fill(&store, &marker(), &[]);
        drop(turn_on(store, &[]).unwrap());
        die_at(&profile, false, step);
        fs::remove_file(profile.join(PLAIN_DB)).unwrap();
        Connection::open(profile.join(PLAIN_DB))
            .unwrap()
            .execute_batch("CREATE TABLE t(x); PRAGMA user_version=1")
            .unwrap();
        assert_eq!(
            recover(&profile).unwrap(),
            Recovery::Unresolved(Direction::Decrypt),
            "{step:?}"
        );
        for name in ENCRYPTED_FILES {
            assert!(profile.join(name).is_file(), "{step:?} {name}");
        }
    }
}

#[test]
fn a_temporary_folder_that_is_not_there_holds_nothing_to_remove() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let mut cleanup = Cleanup::default();
    remove_backup_copies(&dir.path().join("gone"), &mut cleanup).unwrap();
    assert_eq!(cleanup, Cleanup::default());
}

#[test]
fn a_switch_that_was_given_up_is_never_taken_for_made() {
    let dir = TempFolder::new("cm-conv-").unwrap();
    let profile = dir.path().join("profile");
    let store = Store::open(&profile).unwrap();
    fill(&store, &marker(), &[]);
    let store = turn_on(store, &[]).unwrap().store;
    // The switch fails, and one leftover of the copy cannot be removed.
    let inside = profile.clone();
    let block = move || {
        fs::remove_file(inside.join(PLAIN_DB)).unwrap();
        fs::create_dir_all(inside.join(PLAIN_DB).join("x")).unwrap();
        fs::create_dir(inside.join(format!("{PLAIN_NEW}-journal"))).unwrap();
    };
    FAULT.with(|f| *f.borrow_mut() = Some(Fault::Run(Step::SourceClose, Box::new(block))));
    assert!(turn_off(store).is_err());
    assert!(profile.join(CONVERT_JOURNAL).is_file() && !profile.join(PLAIN_NEW).exists());

    fs::remove_dir_all(profile.join(PLAIN_DB)).unwrap();
    fs::remove_dir(profile.join(format!("{PLAIN_NEW}-journal"))).unwrap();
    Connection::open(profile.join(PLAIN_DB))
        .unwrap()
        .execute_batch("CREATE TABLE t(x); PRAGMA user_version=1")
        .unwrap();
    assert_eq!(
        recover(&profile).unwrap(),
        Recovery::Unresolved(Direction::Decrypt)
    );
    for name in ENCRYPTED_FILES {
        assert!(profile.join(name).is_file(), "{name}");
    }
}
