use super::{
    CoreError, PreparedRestore, RestoreFault, Store, DB_NAME, RESTORE_ENTRY_CAP, RESTORE_FAULTS,
};
use crate::model::{Clip, Rev};
use rusqlite::Connection;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("restore-tx-{}", Uuid::now_v7()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        RESTORE_FAULTS.with(|faults| faults.borrow_mut().clear());
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn clip(label: &str) -> Clip {
    let id = Uuid::now_v7();
    Clip {
        id,
        created_ms: 1_700_000_000_000,
        source_app: None,
        source_os: "test".into(),
        pinned: true,
        removed: false,
        preview: label.into(),
        search_text: label.into(),
        formats: vec!["image/png".into()],
        bytes_total: 300_000,
        content_hash: id.to_string(),
        rev: Rev {
            wall_ms: 1_700_000_000_000,
            dev: "test".into(),
            ctr: 0,
        },
        last_used_ms: 1_700_000_000_000,
        origin_dev: "test".into(),
        origin: "test".into(),
    }
}
fn seed(store: &Store, label: &str, byte: u8) -> Uuid {
    let clip = clip(label);
    store
        .insert_clip(&clip, &[("image/png".into(), vec![byte; 300_000])])
        .unwrap();
    clip.id
}
fn faults(points: &[RestoreFault]) {
    RESTORE_FAULTS.with(|faults| *faults.borrow_mut() = points.to_vec());
}
fn setup(scratch: &Scratch) -> (PathBuf, PathBuf, Uuid) {
    let source = Store::open(&scratch.0.join("source")).unwrap();
    seed(&source, "replacement", 7);
    let archive = scratch.0.join("source.zip");
    source.backup_zip(&archive).unwrap();
    let profile = scratch.0.join("destination");
    let original = Store::open(&profile).unwrap();
    let id = seed(&original, "original", 9);
    original.close().unwrap();
    for name in [
        "config.toml",
        "audit.log",
        "daemon.lock",
        "rendezvous.json",
        "clipstore.sqlite3.prev",
        "blobs.prev",
        ".clipstore.prev.sqlite3",
    ] {
        fs::write(profile.join(name), name.as_bytes()).unwrap();
    }
    fs::create_dir(profile.join(".blobs.prev")).unwrap();
    fs::write(profile.join(".blobs.prev/keep"), b"previous blobs").unwrap();
    fs::create_dir(profile.join(".restore-older")).unwrap();
    fs::write(profile.join(".restore-older/keep"), b"older recovery").unwrap();
    (archive, profile, id)
}
fn assert_original(store: &Store, id: Uuid, profile: &Path) {
    let (clip, payloads) = store.get_clip(id).unwrap().unwrap();
    assert_eq!(clip.preview, "original");
    assert!(clip.pinned);
    assert_eq!(payloads, vec![("image/png".into(), vec![9; 300_000])]);
    assert_eq!(store.list_history(100, 0, true).unwrap().len(), 1);
    for name in [
        "config.toml",
        "audit.log",
        "daemon.lock",
        "rendezvous.json",
        "clipstore.sqlite3.prev",
        "blobs.prev",
        ".clipstore.prev.sqlite3",
    ] {
        assert_eq!(fs::read(profile.join(name)).unwrap(), name.as_bytes());
    }
    assert_eq!(
        fs::read(profile.join(".blobs.prev/keep")).unwrap(),
        b"previous blobs"
    );
    assert_eq!(
        fs::read(profile.join(".restore-older/keep")).unwrap(),
        b"older recovery"
    );
}

#[test]
fn rollback_each_old_and_new_move_and_open_preserves_logical_data() {
    for fault in [
        RestoreFault::OldMove(0),
        RestoreFault::OldMove(1),
        RestoreFault::OldMove(2),
        RestoreFault::OldMove(3),
        RestoreFault::NewMove(0),
        RestoreFault::NewMove(1),
        RestoreFault::NewOpen,
    ] {
        let scratch = Scratch::new();
        let (archive, profile, _) = setup(&scratch);
        // A child exits without destructors, leaving committed original data in WAL.
        fs::remove_file(profile.join(DB_NAME)).unwrap();
        fs::remove_dir_all(profile.join("blobs")).unwrap();
        spawn_wal_child(&profile);
        assert!(
            fs::metadata(profile.join("clipstore.sqlite3-wal"))
                .unwrap()
                .len()
                > 0
        );
        assert!(profile.join("clipstore.sqlite3-shm").exists());
        let archive_before = fs::read(&archive).unwrap();
        let preparation = Store::prepare_restore(&archive, &profile).unwrap();
        faults(&[fault]);
        let failure = preparation.install_and_open().unwrap_err();
        assert!(failure.recovery_dir.is_none(), "{fault:?}: {failure:?}");
        let store = failure.store.unwrap();
        let id = store.list_history(100, 0, true).unwrap()[0].id;
        assert_original(&store, id, &profile);
        let new_id = seed(&store, "later capture", 11);
        assert!(store.get_clip(new_id).unwrap().is_some());
        assert_eq!(fs::read(&archive).unwrap(), archive_before);
    }
}

#[test]
fn real_later_move_failure_rolls_back_completed_moves() {
    for name in ["clipstore.sqlite3-wal", "clipstore.sqlite3-shm", "blobs"] {
        let scratch = Scratch::new();
        let (archive, profile, _) = setup(&scratch);
        fs::remove_file(profile.join(DB_NAME)).unwrap();
        fs::remove_dir_all(profile.join("blobs")).unwrap();
        spawn_wal_child(&profile);
        let prepared = Store::prepare_restore(&archive, &profile).unwrap();
        let blocked = prepared.old_dir.join(name);
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("block"), b"owned obstacle").unwrap();
        let failure = prepared.install_and_open().unwrap_err();
        assert!(matches!(failure.error, CoreError::Io(_)), "{failure:?}");
        let store = failure.store.unwrap();
        let id = store.list_history(100, 0, true).unwrap()[0].id;
        assert_original(&store, id, &profile);
    }
}

#[test]
fn actual_failed_candidate_open_cleans_candidate_sidecars_before_old_wal() {
    let scratch = Scratch::new();
    let (archive, profile, _) = setup(&scratch);
    fs::remove_file(profile.join(DB_NAME)).unwrap();
    fs::remove_dir_all(profile.join("blobs")).unwrap();
    spawn_wal_child(&profile);
    let prepared = Store::prepare_restore(&archive, &profile).unwrap();
    Connection::open(prepared.incoming.join(DB_NAME))
        .unwrap()
        .execute_batch("PRAGMA user_version=99")
        .unwrap();
    let failure = prepared.install_and_open().unwrap_err();
    assert!(matches!(
        failure.error,
        CoreError::DowngradeRefused { found: 99, .. }
    ));
    let store = failure.store.unwrap();
    let id = store.list_history(100, 0, true).unwrap()[0].id;
    assert_original(&store, id, &profile);
}

#[test]
fn catastrophic_rollback_and_old_reopen_failures_retain_recoverable_files() {
    for second in [
        RestoreFault::RollbackRemove,
        RestoreFault::RollbackRename,
        RestoreFault::OldOpen,
    ] {
        let scratch = Scratch::new();
        let (archive, profile, id) = setup(&scratch);
        faults(&[RestoreFault::NewOpen, second]);
        let failure = Store::prepare_restore(&archive, &profile)
            .unwrap()
            .install_and_open()
            .unwrap_err();
        assert!(failure.store.is_none());
        let recovery = failure.recovery_dir.unwrap();
        assert!(recovery.is_dir());
        assert!(failure.error.to_string().contains("NewOpen"));
        assert!(failure.error.to_string().contains(&format!("{second:?}")));
        // Only a failed reopen leaves nothing in the stage: the rollback had
        // moved everything back, so the next open may erase it.
        let holds_old_data = fs::read_dir(recovery.join("old")).unwrap().next().is_some();
        assert_eq!(holds_old_data, second != RestoreFault::OldOpen);
        let original = if recovery.join("old").join(DB_NAME).exists() {
            recovery.join("old")
        } else {
            profile.clone()
        };
        let store = Store::open(&original).unwrap();
        assert_eq!(
            store.get_clip(id).unwrap().unwrap().1,
            vec![("image/png".into(), vec![9; 300_000])]
        );
        drop(store);
        Store::restore_zip(&archive, &profile).unwrap();
        assert_eq!(recovery.is_dir(), holds_old_data, "older recovery");
        assert_eq!(
            fs::read(profile.join(".blobs.prev/keep")).unwrap(),
            b"previous blobs"
        );
        assert_eq!(
            fs::read(profile.join(".clipstore.prev.sqlite3")).unwrap(),
            b".clipstore.prev.sqlite3"
        );
        assert_eq!(
            fs::read(profile.join("config.toml")).unwrap(),
            b"config.toml"
        );
    }
}

#[test]
fn actual_rollback_remove_and_rename_failures_are_reported_without_draining() {
    let scratch = Scratch::new();
    let file = scratch.0.join("component");
    fs::write(&file, b"file ancestor").unwrap();
    // A path under a regular file reads as "not a directory" on Unix (an
    // error to report); Windows calls it "not found", which rollback rightly
    // treats as already removed, so the remove failure is Unix-only here.
    #[cfg(unix)]
    {
        let mut installed = vec![file.join("child")];
        let mut moved = Vec::new();
        assert!(PreparedRestore::rollback_moves(&mut moved, &mut installed).is_err());
        assert_eq!(installed.len(), 1);
    }
    let backup = scratch.0.join("backup");
    fs::write(&backup, b"original").unwrap();
    let mut moved = vec![(backup.clone(), file.join("child"))];
    assert!(PreparedRestore::rollback_moves(&mut moved, &mut Vec::new()).is_err());
    assert_eq!(moved.len(), 1);
    assert_eq!(fs::read(backup).unwrap(), b"original");
}

#[test]
fn checked_close_failure_returns_original_usable_store() {
    let scratch = Scratch::new();
    let store = Store::open(&scratch.0).unwrap();
    let id = seed(&store, "original", 9);
    store.lock().execute_batch("CREATE INDEX idx_clips_compact_history ON clips(removed,last_used_ms DESC,id DESC); CREATE INDEX IF NOT EXISTS idx_compact_payload_clip ON clip_payloads(clip_id)").unwrap();
    let stale = store.begin_compact_scan(1, "query").unwrap();
    let _ = store.step_compact_scan(1, stale, 1, 1, 1).unwrap();
    faults(&[RestoreFault::Close]);
    let (store, error) = store.close().unwrap_err();
    assert!(error.to_string().contains("Close"));
    assert!(store.get_clip(id).unwrap().is_some());
    assert!(matches!(
        store.cancel_compact_scan(1, stale),
        Err(super::compact_scan::ScanError::Snapshot(
            super::compact_registry::SnapshotError::Unknown
        ))
    ));
    let fresh = store.begin_compact_scan(1, "query").unwrap();
    store.cancel_compact_scan(1, fresh).unwrap();
    store.close().unwrap();
}

#[test]
fn busy_checkpoint_returns_store_without_discarding_committed_wal() {
    let scratch = Scratch::new();
    let store = Store::open(&scratch.0).unwrap();
    seed(&store, "first", 9);
    let reader = Connection::open(scratch.0.join(DB_NAME)).unwrap();
    reader.execute_batch("BEGIN; SELECT * FROM clips").unwrap();
    let stale = store.begin_compact_snapshot(1, "query").unwrap();
    let id = seed(&store, "later", 11);
    store
        .lock()
        .busy_timeout(std::time::Duration::ZERO)
        .unwrap();
    let (store, error) = store.close().unwrap_err();
    assert!(error.to_string().contains("busy"));
    assert!(store.get_clip(id).unwrap().is_some());
    assert!(matches!(
        store.cancel_compact_snapshot(1, stale),
        Err(super::compact_registry::SnapshotError::Unknown)
    ));
    let fresh = store.begin_compact_snapshot(1, "query").unwrap();
    store.cancel_compact_snapshot(1, fresh).unwrap();
    reader.execute_batch("ROLLBACK").unwrap();
    store.close().unwrap();
}

fn spawn_wal_child(profile: &Path) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store::restore_tests::committed_wal_child",
            "--ignored",
        ])
        .env("CLIPMONGER_TEST_WAL_PROFILE", profile)
        .status()
        .unwrap();
    assert!(status.success());
}
#[test]
#[ignore = "owned subprocess helper: exits without SQLite destructors"]
fn committed_wal_child() {
    let profile = PathBuf::from(std::env::var_os("CLIPMONGER_TEST_WAL_PROFILE").unwrap());
    let store = Store::open(&profile).unwrap();
    seed(&store, "original", 9);
    std::process::exit(0);
}

#[test]
fn early_move_plus_rollback_failure_keeps_all_committed_wal_material() {
    for component in 1..=3 {
        let scratch = Scratch::new();
        let (archive, profile, _) = setup(&scratch);
        fs::remove_file(profile.join(DB_NAME)).unwrap();
        fs::remove_dir_all(profile.join("blobs")).unwrap();
        spawn_wal_child(&profile);
        faults(&[
            RestoreFault::OldMove(component),
            RestoreFault::RollbackRename,
        ]);
        let failure = Store::prepare_restore(&archive, &profile)
            .unwrap()
            .install_and_open()
            .unwrap_err();
        assert!(failure.store.is_none());
        let recovery = failure.recovery_dir.unwrap();
        assert!(recovery.join("old").join(DB_NAME).is_file());
        assert!(failure
            .error
            .to_string()
            .contains(&format!("OldMove({component})")));
        assert!(failure.error.to_string().contains("RollbackRename"));
        // An incomplete rollback may split original components between old/ and
        // their original names. Reconstruct an owned copy to prove recoverability.
        let recovered = scratch.0.join("manual-recovery");
        fs::create_dir(&recovered).unwrap();
        for name in [
            DB_NAME,
            "clipstore.sqlite3-wal",
            "clipstore.sqlite3-shm",
            "blobs",
        ] {
            let saved = recovery.join("old").join(name);
            let source = if saved.exists() {
                saved
            } else {
                profile.join(name)
            };
            if name == "blobs" {
                fs::create_dir(recovered.join(name)).unwrap();
                for entry in fs::read_dir(source).unwrap().map(Result::unwrap) {
                    fs::copy(entry.path(), recovered.join(name).join(entry.file_name())).unwrap();
                }
            } else {
                fs::copy(source, recovered.join(name)).unwrap();
            }
        }
        let store = Store::open(&recovered).unwrap();
        let clips = store.list_history(100, 0, true).unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].preview, "original");
        assert_eq!(
            store.get_clip(clips[0].id).unwrap().unwrap().1,
            vec![("image/png".into(), vec![9; 300_000])]
        );
    }
}

#[test]
fn config_component_faults_restore_or_retain_all_original_components() {
    for points in [
        vec![RestoreFault::OldMove(4)],
        vec![RestoreFault::NewMove(2)],
        vec![RestoreFault::NewOpen],
        vec![RestoreFault::NewOpen, RestoreFault::RollbackRemove],
        vec![RestoreFault::NewOpen, RestoreFault::RollbackRename],
        vec![RestoreFault::NewOpen, RestoreFault::OldOpen],
        vec![RestoreFault::OldMove(4), RestoreFault::RollbackRename],
        vec![RestoreFault::NewMove(2), RestoreFault::RollbackRemove],
        vec![RestoreFault::NewMove(2), RestoreFault::RollbackRename],
        vec![RestoreFault::OldMove(4), RestoreFault::OldOpen],
    ] {
        let scratch = Scratch::new();
        let (archive, profile, id) = setup(&scratch);
        fs::write(
            scratch.0.join("source/config.toml"),
            b"# incoming\n[history]\nmax_items = 7\n",
        )
        .unwrap();
        Store::open(&scratch.0.join("source"))
            .unwrap()
            .backup_zip(&archive)
            .unwrap();
        let archive_before = fs::read(&archive).unwrap();
        let prepared = Store::prepare_restore(&archive, &profile).unwrap();
        faults(&points);
        let failure = prepared.install_and_open().unwrap_err();
        assert!(failure
            .error
            .to_string()
            .contains(&format!("{:?}", points[0])));
        if points.len() == 1 {
            assert!(failure.recovery_dir.is_none());
            let store = failure.store.unwrap();
            assert_original(&store, id, &profile);
            seed(&store, "usable original", 11);
        } else {
            assert!(failure.store.is_none());
            let recovery = failure.recovery_dir.unwrap();
            assert!(failure
                .error
                .to_string()
                .contains(&format!("{:?}", points[1])));
            // Reconstruct an owned profile from the actual retained originals.
            // A failed rollback can split originals between old/ and profile/.
            let recovered = scratch.0.join("recover-config");
            fs::create_dir(&recovered).unwrap();
            for name in [DB_NAME, "blobs", "config.toml"] {
                let saved = recovery.join("old").join(name);
                let source = if saved.exists() {
                    saved
                } else {
                    profile.join(name)
                };
                if name == "blobs" {
                    fs::create_dir(recovered.join(name)).unwrap();
                    for entry in fs::read_dir(source).unwrap().map(Result::unwrap) {
                        fs::copy(entry.path(), recovered.join(name).join(entry.file_name()))
                            .unwrap();
                    }
                } else {
                    fs::copy(source, recovered.join(name)).unwrap();
                }
            }
            let store = Store::open(&recovered).unwrap();
            assert_eq!(
                store.get_clip(id).unwrap().unwrap().1,
                vec![("image/png".into(), vec![9; 300_000])]
            );
            assert_eq!(
                fs::read(recovered.join("config.toml")).unwrap(),
                b"config.toml"
            );
            let old_config = recovery.join("old/config.toml");
            let old_config_before = fs::read(&old_config).ok();
            Store::restore_zip(&archive, &profile).unwrap();
            assert!(recovery.is_dir());
            assert_eq!(fs::read(&old_config).ok(), old_config_before);
        }
        assert_eq!(fs::read(&archive).unwrap(), archive_before);
        for name in [
            "audit.log",
            "daemon.lock",
            "rendezvous.json",
            "clipstore.sqlite3.prev",
            "blobs.prev",
            ".clipstore.prev.sqlite3",
        ] {
            assert_eq!(fs::read(profile.join(name)).unwrap(), name.as_bytes());
        }
        assert_eq!(
            fs::read(profile.join(".blobs.prev/keep")).unwrap(),
            b"previous blobs"
        );
        assert_eq!(
            fs::read(profile.join(".restore-older/keep")).unwrap(),
            b"older recovery"
        );
    }
}

#[test]
fn config_recheck_refuses_changed_type_before_any_old_move() {
    let scratch = Scratch::new();
    let (archive, profile, id) = setup(&scratch);
    fs::write(scratch.0.join("source/config.toml"), b"# incoming\n").unwrap();
    Store::open(&scratch.0.join("source"))
        .unwrap()
        .backup_zip(&archive)
        .unwrap();
    let prepared = Store::prepare_restore(&archive, &profile).unwrap();
    fs::remove_file(profile.join("config.toml")).unwrap();
    fs::create_dir(profile.join("config.toml")).unwrap();
    faults(&[RestoreFault::OldMove(0)]);
    let failure = prepared.install_and_open().unwrap_err();
    assert!(failure
        .error
        .to_string()
        .contains("wrong managed component type"));
    RESTORE_FAULTS.with(|faults| assert_eq!(*faults.borrow(), [RestoreFault::OldMove(0)]));
    let store = failure.store.unwrap();
    assert!(store.get_clip(id).unwrap().is_some());
    assert!(profile.join("config.toml").is_dir());
}

#[test]
fn extracted_file_sync_failures_leave_the_profile_untouched() {
    let scratch = Scratch::new();
    let (archive, profile, id) = setup(&scratch);
    let file_count = zip::ZipArchive::new(fs::File::open(&archive).unwrap())
        .unwrap()
        .len();
    for index in 0..file_count {
        faults(&[RestoreFault::ExtractSync(index)]);
        let error = Store::prepare_restore(&archive, &profile)
            .err()
            .expect("a file sync failure must stop restore before installation");
        assert!(error.to_string().contains("ExtractSync"));
        let store = Store::open(&profile).unwrap();
        assert_original(&store, id, &profile);
        store.close().unwrap();
        assert!(!fs::read_dir(&profile).unwrap().any(|entry| {
            let name = entry.unwrap().file_name();
            name.to_string_lossy().starts_with(".restore-") && name != ".restore-older"
        }));
    }
}

#[test]
fn extracted_directory_sync_failures_leave_the_profile_untouched() {
    use std::io::Write;
    for nested in [false, true] {
        let scratch = Scratch::new();
        let (archive, profile, id) = setup(&scratch);
        let directory_count = if nested {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&archive)
                .unwrap();
            let mut writer = zip::ZipWriter::new_append(file).unwrap();
            for name in ["blobs/nested/deeper/extra", "extra/branch/file"] {
                writer
                    .start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(b"private extra").unwrap();
            }
            writer.finish().unwrap();
            6
        } else {
            // Legacy archives without blobs still need the empty destination synced.
            let empty = Store::open(&scratch.0.join("empty")).unwrap();
            empty.backup_zip(&archive).unwrap();
            2
        };
        for index in 0..directory_count {
            faults(&[RestoreFault::ExtractDirSync(index)]);
            let error = Store::prepare_restore(&archive, &profile)
                .err()
                .expect("a directory sync failure must stop restore before installation");
            assert!(error.to_string().contains("ExtractDirSync"));
            let store = Store::open(&profile).unwrap();
            assert_original(&store, id, &profile);
            store.close().unwrap();
            assert!(!fs::read_dir(&profile).unwrap().any(|entry| {
                let name = entry.unwrap().file_name();
                name.to_string_lossy().starts_with(".restore-") && name != ".restore-older"
            }));
        }
        faults(&[RestoreFault::ExtractDirSync(directory_count)]);
        let prepared = Store::prepare_restore(&archive, &profile).unwrap();
        assert!(prepared.incoming().join("blobs").is_dir());
        RESTORE_FAULTS.with(|faults| {
            assert_eq!(
                *faults.borrow(),
                [RestoreFault::ExtractDirSync(directory_count)]
            );
        });
        prepared.install_and_open().unwrap();
        if nested {
            assert_eq!(
                fs::read(profile.join("blobs/nested/deeper/extra")).unwrap(),
                b"private extra"
            );
        }
    }
}

/// A stage as a killed restore leaves it behind.
fn leftover_stage(profile: &Path, old_data: bool) -> PathBuf {
    let stage = super::create_stage_root(profile).unwrap();
    fs::write(stage.join("incoming/clipstore.sqlite3"), b"incoming").unwrap();
    if old_data {
        fs::write(stage.join("old/clipstore.sqlite3"), b"old").unwrap();
    }
    stage
}

#[test]
fn open_erases_abandoned_restore_stages_but_keeps_an_unfinished_restore() {
    let scratch = Scratch::new();
    let (_, profile, id) = setup(&scratch);
    let untouched = leftover_stage(&profile, false);
    let no_old = leftover_stage(&profile, false);
    fs::remove_dir(no_old.join("old")).unwrap();
    let finished = leftover_stage(&profile, true);
    fs::write(finished.join("installed"), b"").unwrap();
    let unfinished = leftover_stage(&profile, true);
    let foreign = profile.join(".restore-1-notahexname");
    fs::create_dir(&foreign).unwrap();
    let file = profile.join(format!(".restore-1-{}", Uuid::now_v7().as_simple()));
    fs::write(&file, b"keep").unwrap();

    let store = Store::open(&profile).unwrap();
    assert_original(&store, id, &profile);
    assert!(!untouched.exists());
    assert!(!no_old.exists());
    assert!(!finished.exists());
    assert_eq!(
        fs::read(unfinished.join("old/clipstore.sqlite3")).unwrap(),
        b"old"
    );
    assert!(foreign.is_dir());
    assert!(file.is_file());
}

#[test]
fn restore_stages_stay_while_a_restore_holds_the_lock() {
    let scratch = Scratch::new();
    let (archive, profile, _) = setup(&scratch);
    let first = Store::prepare_restore(&archive, &profile).unwrap();
    let second = Store::prepare_restore(&archive, &profile).unwrap();
    let abandoned = leftover_stage(&profile, false);
    Store::open(&profile).unwrap().close().unwrap();
    assert!(first.stage_root().is_dir());
    assert!(second.stage_root().is_dir());
    assert!(abandoned.is_dir());
    drop(first);
    Store::open(&profile).unwrap().close().unwrap();
    assert!(abandoned.is_dir(), "one restore is still under way");
    drop(second);
    Store::open(&profile).unwrap();
    assert!(!abandoned.exists());
}

#[test]
fn stage_of_a_restore_that_died_after_opening_is_erased_at_the_next_open() {
    let scratch = Scratch::new();
    let (archive, profile, _) = setup(&scratch);
    let prepared = Store::prepare_restore(&archive, &profile).unwrap();
    let stage = prepared.stage_root().to_path_buf();
    faults(&[RestoreFault::CrashAfterOpen]);
    let store = prepared.install_and_open().unwrap();
    assert!(stage.join("installed").is_file());
    assert!(stage.join("old/clipstore.sqlite3").is_file());
    store.close().unwrap();
    Store::open(&profile).unwrap();
    assert!(!stage.exists());
}

#[cfg(unix)]
#[test]
fn restore_stage_cleanup_never_follows_symlinks() {
    use std::os::unix::fs::symlink;
    let scratch = Scratch::new();
    let (_, profile, _) = setup(&scratch);
    let outside = scratch.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"keep").unwrap();
    fs::write(outside.join("installed"), b"").unwrap();
    let link = profile.join(format!(".restore-1-{}", Uuid::now_v7().as_simple()));
    symlink(&outside, &link).unwrap();
    let inner = leftover_stage(&profile, false);
    symlink(&outside, inner.join("incoming/link")).unwrap();
    // An `old` that is not the directory the restore made proves nothing.
    let odd = leftover_stage(&profile, false);
    fs::remove_dir(odd.join("old")).unwrap();
    let empty = scratch.0.join("empty");
    fs::create_dir(&empty).unwrap();
    symlink(&empty, odd.join("old")).unwrap();

    Store::open(&profile).unwrap();
    assert!(!inner.exists());
    assert!(fs::symlink_metadata(&link).is_ok());
    assert!(odd.is_dir());
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"keep");
}

fn backup_leftover(temp: &Path, name: &str) -> PathBuf {
    let dir = temp.join(name);
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("clipstore.sqlite3"), b"copy").unwrap();
    dir
}
fn backup_name() -> String {
    format!("cm-backup-12-0-{}", Uuid::now_v7().as_simple())
}

#[test]
fn only_abandoned_backup_copies_are_erased() {
    let scratch = Scratch::new();
    let temp = &scratch.0;
    let abandoned = backup_leftover(temp, &backup_name());
    fs::write(abandoned.join("lock"), b"").unwrap();
    let running = backup_leftover(temp, &backup_name());
    let held = super::lock_backup_dir(&running).unwrap();
    assert!(running.join("lock").is_file());
    assert!(!running.join("lock.new").exists());
    let unlocked_layout = backup_leftover(temp, &backup_name());
    let odd_lock = backup_leftover(temp, &backup_name());
    fs::create_dir(odd_lock.join("lock")).unwrap();
    let compat = backup_leftover(temp, &format!("cm-backup-compat-{}", Uuid::now_v7()));
    fs::write(compat.join("lock"), b"").unwrap();

    super::erase_abandoned_backup_copies_in(temp);
    assert!(!abandoned.exists());
    assert!(running.is_dir());
    assert!(unlocked_layout.is_dir());
    assert!(odd_lock.is_dir());
    assert!(compat.is_dir());

    drop(held);
    super::erase_abandoned_backup_copies_in(temp);
    assert!(!running.exists());
}

#[cfg(unix)]
#[test]
fn backup_cleanup_never_follows_symlinks() {
    use std::os::unix::fs::symlink;
    let scratch = Scratch::new();
    let temp = scratch.0.join("temp");
    fs::create_dir(&temp).unwrap();
    let outside = backup_leftover(&scratch.0, "outside");
    fs::write(outside.join("lock"), b"").unwrap();
    let link = temp.join(backup_name());
    symlink(&outside, &link).unwrap();
    let linked_lock = backup_leftover(&temp, &backup_name());
    symlink(outside.join("lock"), linked_lock.join("lock")).unwrap();
    let inner = backup_leftover(&temp, &backup_name());
    fs::write(inner.join("lock"), b"").unwrap();
    symlink(&outside, inner.join("link")).unwrap();

    super::erase_abandoned_backup_copies_in(&temp);
    assert!(!inner.exists());
    assert!(fs::symlink_metadata(&link).is_ok());
    assert!(linked_lock.is_dir());
    assert_eq!(
        fs::read(outside.join("clipstore.sqlite3")).unwrap(),
        b"copy"
    );
}

#[test]
fn an_archive_with_too_many_entries_is_refused_before_anything_is_written() {
    let scratch = Scratch::new();
    let source = Store::open(&scratch.0.join("source")).unwrap();
    seed(&source, "incoming", 7);
    let archive = scratch.0.join("backup.zip");
    source.backup_zip(&archive).unwrap();
    let profile = scratch.0.join("profile");
    // The manifest, the database and one blob are more than two.
    RESTORE_ENTRY_CAP.with(|cap| cap.set(2));
    let result = Store::restore_zip(&archive, &profile);
    RESTORE_ENTRY_CAP.with(|cap| cap.set(super::RESTORE_MAX_ENTRIES));
    let error = result.expect_err("too many entries").to_string();
    assert!(error.contains("too many entries"), "{error}");
    assert!(!profile.exists());
}
