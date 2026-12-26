//! Backup and restore where either side is encrypted.

use super::*;
use crate::store::{PreparedRestore, RestoreFailure, RestoreSecrets};

const RESTORE_CHILD: &str = "CLIPMONGER_TEST_RESTORE";
const OTHER_PASS: &str = "another passphrase";

fn secret(text: &str) -> SecretString {
    SecretString::from(text.to_string())
}

fn key_of(profile: &Path, passphrase: &str) -> Result<DataKey, key_file::KeyFileError> {
    key_file::open(&profile.join(KEY_FILE), &secret(passphrase))
}

struct Backup {
    archive: PathBuf,
    marker: String,
    rows: BTreeMap<String, Vec<String>>,
}

/// A backup of a history of its own, which is removed: only the archive
/// holds its content.
fn backup(dir: &Path, name: &str, passphrase: Option<&str>) -> Backup {
    let source = dir.join(format!("source-{name}"));
    let marker = marker();
    let mut store = Store::open(&source).unwrap();
    fill(&store, &marker, &[300 * 1024, 6 * 1024 * 1024]);
    fs::write(source.join("config.toml"), "# from the backup\n").unwrap();
    if let Some(passphrase) = passphrase {
        store = encrypt(store, &secret(passphrase), LOW, &[], &mut quiet())
            .unwrap()
            .store;
    }
    let rows = snapshot(&store);
    let archive = dir.join(format!("{name}.zip"));
    store.backup_zip(&archive).unwrap();
    drop(store);
    fs::remove_dir_all(&source).unwrap();
    Backup {
        archive,
        marker,
        rows,
    }
}

/// A profile with a history of its own, encrypted with [`PASS`] on request.
fn target(dir: &Path, encrypted: bool) -> (PathBuf, String, BTreeMap<String, Vec<String>>) {
    let profile = dir.join("target");
    let marker = marker();
    let mut store = Store::open(&profile).unwrap();
    fill(&store, &marker, &[400 * 1024]);
    fs::write(profile.join("config.toml"), "# of the target\n").unwrap();
    if encrypted {
        store = turn_on(store, &[]).unwrap().store;
    }
    let rows = snapshot(&store);
    (profile, marker, rows)
}

#[allow(clippy::result_large_err)]
fn restore(
    archive: &Path,
    profile: &Path,
    passphrase: Option<&str>,
) -> Result<Result<Store, RestoreFailure>, CoreError> {
    let current = profile
        .join(KEY_FILE)
        .is_file()
        .then(|| key_of(profile, PASS).unwrap());
    let passphrase = passphrase.map(secret);
    Store::prepare_restore_with(
        archive,
        profile,
        RestoreSecrets {
            passphrase: passphrase.as_ref(),
            current: current.as_ref(),
        },
    )
    .map(PreparedRestore::install_and_open)
}

fn restored(archive: &Path, profile: &Path, passphrase: Option<&str>) -> Store {
    restore(archive, profile, passphrase).unwrap().unwrap()
}

/// What below `root` shows `marker`, unpacked archives included.
fn showing(root: &Path, marker: &str) -> Vec<PathBuf> {
    holding(root, |_| true, &[marker.to_string()], Path::new(""))
}

#[test]
fn an_encrypted_backup_holds_nothing_readable_and_restores_on_another_computer() {
    let dir = TempFolder::new("cm-rest-").unwrap();
    let plain = backup(dir.path(), "plain", None);
    assert_ne!(showing(dir.path(), &plain.marker), Vec::<PathBuf>::new());
    let sealed = backup(dir.path(), "sealed", Some(PASS));
    // The folder holds the archive; its entries are unpacked and searched.
    assert_eq!(showing(dir.path(), &sealed.marker), Vec::<PathBuf>::new());
    let mut zip = zip::ZipArchive::new(File::open(&sealed.archive).unwrap()).unwrap();
    let mut names: Vec<String> = (0..zip.len())
        .map(|n| zip.by_index(n).unwrap().name().unwrap().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [ENCRYPTED_DB, KEY_FILE, "config.toml", "manifest.toml"]
    );
    let mut manifest = String::new();
    zip.by_name("manifest.toml")
        .unwrap()
        .read_to_string(&mut manifest)
        .unwrap();
    assert!(manifest.starts_with("schema_version = 2\nencrypted = true\n"));

    let (profile, _, rows) = target(dir.path(), false);
    let before = data_files(&profile);
    let missing = dir.path().join("missing");
    for place in [&profile, &missing] {
        assert!(matches!(
            restore(&sealed.archive, place, None),
            Err(CoreError::PassphraseRequired)
        ));
        assert!(matches!(
            restore(&sealed.archive, place, Some("wrong")),
            Err(CoreError::WrongPassphrase)
        ));
    }
    assert_eq!(data_files(&profile), before);
    assert!(!missing.exists());
    assert_eq!(snapshot(&Store::open(&profile).unwrap()), rows);

    let new = dir.path().join("new");
    for place in [&new, &profile] {
        let store = restored(&sealed.archive, place, Some(PASS));
        assert_eq!(snapshot(&store), sealed.rows);
        check_search(&store, &sealed.marker);
        let key = store.data_key().unwrap();
        assert_eq!(key.expose(), key_of(place, PASS).unwrap().expose());
        drop(store);
        assert_settled(place, true);
        assert_eq!(
            fs::read(place.join("config.toml")).unwrap(),
            b"# from the backup\n"
        );
        assert_eq!(snapshot(&open_any(place)), sealed.rows);
        assert_eq!(showing(place, &sealed.marker), Vec::<PathBuf>::new());
    }
}

#[test]
fn an_encrypted_profile_stays_encrypted_under_its_own_passphrase() {
    for passphrase in [None, Some(OTHER_PASS)] {
        let dir = TempFolder::new("cm-rest-").unwrap();
        let source = backup(dir.path(), "source", passphrase);
        let (profile, old, rows) = target(dir.path(), true);
        let aside = profile.join("blobs/set-aside");
        fs::write(&aside, "of another history").unwrap();
        let sealed = fs::read(profile.join(KEY_FILE)).unwrap();
        let current = key_of(&profile, PASS).unwrap();

        let before = data_files(&profile);
        let typed = passphrase.map(secret);
        let wrong = DataKey::generate().unwrap();
        for (key, locked) in [(None, true), (Some(&wrong), false)] {
            let refused = Store::prepare_restore_with(
                &source.archive,
                &profile,
                RestoreSecrets {
                    passphrase: typed.as_ref(),
                    current: key,
                },
            );
            match refused.map(drop) {
                Err(CoreError::Locked) => assert!(locked),
                Err(CoreError::WrongKey) => assert!(!locked),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(data_files(&profile), before);
        assert_eq!(snapshot(&open_any(&profile)), rows);

        let prepared = Store::prepare_restore_with(
            &source.archive,
            &profile,
            RestoreSecrets {
                passphrase: typed.as_ref(),
                current: Some(&current),
            },
        )
        .unwrap();
        // Nothing plain is left in the stage before a file of the profile moves.
        assert_eq!(
            showing(prepared.stage_root(), &source.marker),
            Vec::<PathBuf>::new()
        );
        let store = prepared.install_and_open().unwrap();
        assert_eq!(snapshot(&store), source.rows);
        check_search(&store, &source.marker);
        assert_eq!(store.data_key().unwrap().expose(), current.expose());
        drop(store);
        assert_settled(&profile, true);
        assert_eq!(fs::read(profile.join(KEY_FILE)).unwrap(), sealed);
        assert!(key_of(&profile, OTHER_PASS).is_err());
        assert_eq!(fs::read(&aside).unwrap(), b"of another history");
        assert_eq!(snapshot(&open_any(&profile)), source.rows);
        for marker in [&source.marker, &old] {
            assert_eq!(showing(&profile, marker), Vec::<PathBuf>::new());
        }
        assert_eq!(
            holding(
                &std::env::temp_dir(),
                ours_in_temp,
                std::slice::from_ref(&source.marker),
                &source.archive
            ),
            Vec::<PathBuf>::new()
        );
    }
}

/// Which side is encrypted, and the steps the restore passes.
#[derive(Debug, Clone, Copy)]
struct Route {
    backup: Option<&'static str>,
    encrypted_target: bool,
    steps: &'static [Step],
    /// The first step after which the restored history is in place.
    switch: Step,
}

const INTO_STEPS: [Step; 6] = [
    Step::RestoreStaged,
    Step::RestoreBuilt,
    Step::RestorePruned,
    Step::RestoreClosed,
    Step::RestoreKept,
    Step::RestoreSwapped,
];
const ADOPT_STEPS: [Step; 16] = [
    Step::RestoreStaged,
    Step::RestoreSettled,
    Step::Journal,
    Step::RestoreKeyPlaced,
    Step::RestoreHistoryPlaced,
    Step::RestoreStubWritten,
    Step::RestoreCommitted,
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

const PATHS: [Route; 3] = [
    Route {
        backup: None,
        encrypted_target: true,
        steps: &INTO_STEPS,
        switch: Step::RestoreSwapped,
    },
    Route {
        backup: Some(OTHER_PASS),
        encrypted_target: true,
        steps: &INTO_STEPS,
        switch: Step::RestoreSwapped,
    },
    Route {
        backup: Some(PASS),
        encrypted_target: false,
        steps: &ADOPT_STEPS,
        switch: Step::RestoreCommitted,
    },
];

/// Open what a cut-off restore left and see that it is one whole history,
/// with nothing plain once it is encrypted.
fn check_left(
    path: Route,
    profile: &Path,
    new: &Backup,
    old: (&str, &BTreeMap<String, Vec<String>>),
) {
    let new_in_place = match Store::open(profile) {
        Ok(store) => {
            assert!(!path.encrypted_target, "{path:?}");
            assert_eq!(&snapshot(&store), old.1, "{path:?}");
            false
        }
        Err(CoreError::Locked) => {
            // The open of the locked history has swept the stage.
            assert_eq!(showing(profile, &new.marker), Vec::<PathBuf>::new());
            let store = open_any(profile);
            let rows = snapshot(&store);
            assert!(rows == new.rows || &rows == old.1, "{path:?}");
            rows == new.rows
        }
        Err(error) => panic!("{path:?}: {error}"),
    };
    let encrypted = path.encrypted_target || new_in_place;
    assert_settled(profile, encrypted);
    if encrypted {
        for marker in [new.marker.as_str(), old.0] {
            assert_eq!(showing(profile, marker), Vec::<PathBuf>::new(), "{path:?}");
        }
    }
}

#[test]
fn a_returned_error_at_any_step_of_a_restore_leaves_a_whole_history() {
    for path in PATHS {
        for &step in path.steps {
            let dir = TempFolder::new("cm-rest-").unwrap();
            let source = backup(dir.path(), "source", path.backup);
            let (profile, old, rows) = target(dir.path(), path.encrypted_target);
            FAULT.with(|f| *f.borrow_mut() = Some(Fault::Fail(step)));
            let result = restore(&source.archive, &profile, path.backup);
            assert!(FAULT.with(|f| f.borrow().is_none()), "{step:?} not reached");
            let switched = path.steps.iter().position(|s| *s == step)
                > path.steps.iter().position(|s| *s == path.switch)
                || (!path.encrypted_target && step == path.switch);
            match result {
                Ok(Ok(store)) => {
                    assert!(switched, "{step:?}");
                    assert_eq!(snapshot(&store), source.rows);
                }
                Ok(Err(failed)) => {
                    let store = failed.store.expect("a usable store");
                    let expected = if switched { &source.rows } else { &rows };
                    assert_eq!(&snapshot(&store), expected, "{step:?}");
                }
                Err(_) => assert!(!switched, "{step:?}"),
            }
            check_left(path, &profile, &source, (&old, &rows));
        }
    }
}

/// The moves and the open that a restore into an encrypted profile shares with
/// a plain one, so that both files are rolled back.
#[test]
fn a_failed_move_or_open_in_an_encrypted_profile_is_rolled_back() {
    use crate::store::{RestoreFault, RESTORE_FAULTS};
    for fault in [
        RestoreFault::OldMove(0),
        RestoreFault::OldMove(1),
        RestoreFault::NewMove(0),
        RestoreFault::NewMove(1),
        RestoreFault::NewOpen,
    ] {
        let dir = TempFolder::new("cm-rest-").unwrap();
        let source = backup(dir.path(), "source", None);
        let (profile, _, rows) = target(dir.path(), true);
        RESTORE_FAULTS.with(|f| *f.borrow_mut() = vec![fault]);
        let failed = restore(&source.archive, &profile, None)
            .unwrap()
            .unwrap_err();
        assert!(failed.error.to_string().contains("injected"), "{fault:?}");
        assert_eq!(failed.recovery_dir, None, "{fault:?}");
        assert_eq!(snapshot(&failed.store.unwrap()), rows, "{fault:?}");
        assert_eq!(
            fs::read(profile.join("config.toml")).unwrap(),
            b"# of the target\n",
            "{fault:?}"
        );
        assert_settled(&profile, true);
        assert_eq!(snapshot(&open_any(&profile)), rows, "{fault:?}");
    }
}

#[test]
#[ignore = "owned subprocess helper: dies in the middle of a restore"]
fn restore_child() {
    let spec = std::env::var(RESTORE_CHILD).unwrap();
    let mut parts = spec.split('\n');
    let profile = PathBuf::from(parts.next().unwrap());
    let archive = PathBuf::from(parts.next().unwrap());
    let passphrase = parts.next().filter(|p| !p.is_empty());
    let name = parts.next().unwrap();
    let step = *INTO_STEPS
        .iter()
        .chain(&ADOPT_STEPS)
        .find(|step| format!("{step:?}") == name)
        .unwrap();
    FAULT.with(|f| *f.borrow_mut() = Some(Fault::Exit(step)));
    drop(restore(&archive, &profile, passphrase));
}

#[test]
fn a_death_at_any_step_of_a_restore_leaves_a_whole_history() {
    for path in PATHS {
        for &step in path.steps {
            let dir = TempFolder::new("cm-rest-").unwrap();
            let source = backup(dir.path(), "source", path.backup);
            let (profile, old, rows) = target(dir.path(), path.encrypted_target);
            let spec = format!(
                "{}\n{}\n{}\n{step:?}",
                profile.display(),
                source.archive.display(),
                path.backup.unwrap_or_default()
            );
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "store::convert::tests::restore::restore_child",
                    "--ignored",
                ])
                .env(RESTORE_CHILD, spec)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(77), "{path:?} {step:?}");
            check_left(path, &profile, &source, (&old, &rows));
        }
    }
}

#[test]
fn a_cleanup_owed_by_turning_off_cannot_take_the_restored_key() {
    let dir = TempFolder::new("cm-rest-").unwrap();
    let source = backup(dir.path(), "source", Some(PASS));
    let (profile, _, rows) = target(dir.path(), true);
    let store = open_any(&profile);
    FAULT.with(|f| *f.borrow_mut() = Some(Fault::Fail(Step::RemoveKey)));
    drop(turn_off(store).unwrap());
    assert!(profile.join(CONVERT_JOURNAL).is_file());

    // A cleanup that cannot finish refuses the restore before anything moves.
    fs::remove_file(profile.join(KEY_FILE)).unwrap();
    fs::create_dir(profile.join(KEY_FILE)).unwrap();
    let before = data_files(&profile);
    assert!(matches!(
        restore(&source.archive, &profile, Some(PASS)),
        Err(CoreError::Unsupported { .. })
    ));
    assert_eq!(data_files(&profile), before);
    assert_eq!(snapshot(&Store::open(&profile).unwrap()), rows);
    fs::remove_dir(profile.join(KEY_FILE)).unwrap();

    drop(restored(&source.archive, &profile, Some(PASS)));
    assert_settled(&profile, true);
    assert_eq!(snapshot(&open_any(&profile)), source.rows);
}

#[test]
fn a_damaged_history_is_kept_beside_the_encrypted_restore() {
    let dir = TempFolder::new("cm-rest-").unwrap();
    let source = backup(dir.path(), "source", Some(PASS));
    let profile = dir.path().join("target");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join(PLAIN_DB), "not a database").unwrap();
    drop(restored(&source.archive, &profile, Some(PASS)));
    assert_settled(&profile, true);
    let kept = corrupt_copies(&profile).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read(profile.join(&kept[0])).unwrap(), b"not a database");
}

#[test]
fn an_encrypted_backup_is_no_import_source() {
    use crate::transfer::source::{FileSource, ImportSource as _};
    let dir = TempFolder::new("cm-rest-").unwrap();
    let source = backup(dir.path(), "source", Some(PASS));
    let plain = backup(dir.path(), "plain", None);
    let refusal = |archive: &Path| {
        let read = FileSource::new(archive).read(&mut |_, _| Ok(()));
        read.unwrap_err().to_string()
    };
    assert_eq!(refusal(&source.archive), refusal(&plain.archive));
}

#[test]
fn a_backup_does_not_overwrite_a_file_of_its_own_profile() {
    for encrypted in [false, true] {
        let dir = TempFolder::new("cm-rest-").unwrap();
        let (profile, _, _) = target(dir.path(), encrypted);
        let store = open_any(&profile);
        fs::create_dir(profile.join("sub")).unwrap();
        let detour = profile.join("sub").join("..");
        let before = data_files(&profile);
        for refused in [
            profile.join(KEY_FILE),
            profile.join(PLAIN_DB),
            profile.join(ENCRYPTED_DB),
            profile.join("config.toml"),
            profile.join("new-folder").join("copy.bak"),
            detour.join(PLAIN_DB),
        ] {
            let result = store.backup_zip(&refused);
            assert!(
                matches!(result, Err(CoreError::Unsupported { .. })),
                "{refused:?}: {result:?}"
            );
        }
        assert_eq!(data_files(&profile), before);
        assert!(!profile.join("new-folder").exists());
        for taken in [
            profile.join("backup.zip"),
            profile.join("sub").join("OLD.ZIP"),
            dir.path().join("elsewhere.bak"),
        ] {
            store.backup_zip(&taken).unwrap();
            assert!(taken.is_file(), "{taken:?}");
        }
    }
}
