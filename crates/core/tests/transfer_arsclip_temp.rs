//! The copy an `ArsClip` import works on is gone however the import ends. A
//! test binary of its own, so that no other import runs beside it.

mod transfer_rig;

#[path = "data/arsclip_sample.rs"]
mod arsclip_sample;

use std::path::PathBuf;

use clipmonger_core::transfer::import::apply;
use clipmonger_core::transfer::source::FileSource;
use clipmonger_core::transfer::TransferError;
use transfer_rig::{profile, rules};

/// The folders this process has in the system's temporary folder.
fn copies() -> Vec<PathBuf> {
    let ours = format!("cm-arsclip-{}-", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(&ours))
        })
        .collect()
}

#[test]
fn no_copy_is_left_after_success_error_or_cancel() {
    let to = profile("ars-temp");
    let file = to.path("clips.dat");
    arsclip_sample::sample(&file);
    let source = FileSource::new(&file);

    // There while the database is read, and only the user's.
    let mut seen = 0;
    let planned = rules().with(|policy| {
        clipmonger_core::transfer::import::plan(&to.store, &source, policy, &mut |_, _| {
            let there = copies();
            seen += there.len();
            for copy in &there {
                let lock = std::fs::File::open(copy.join("lock")).expect("a lock file");
                assert!(lock.try_lock().is_err(), "the folder is in use");
            }
            #[cfg(unix)]
            for copy in there {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700);
            }
            true
        })
    });
    let planned = planned.unwrap();
    assert!(seen > 0);
    assert_eq!(copies(), Vec::<PathBuf>::new());

    let cancelled = rules().with(|policy| {
        apply(
            &to.store,
            &source,
            &planned.digest,
            policy,
            &mut |done, _| done < 2,
        )
    });
    assert!(matches!(cancelled, Err(TransferError::Cancelled)));
    assert_eq!(copies(), Vec::<PathBuf>::new());

    rules().import(&to, &file);
    assert_eq!(copies(), Vec::<PathBuf>::new());

    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch("ALTER TABLE CLIPS DROP COLUMN CLIP_INDEX")
        .unwrap();
    assert!(rules().try_plan(&to, &file).is_err());
    assert_eq!(copies(), Vec::<PathBuf>::new());
}
