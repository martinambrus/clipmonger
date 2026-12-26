//! Removing what a killed import left in the temporary folder: plaintext
//! copies that their owner never got to delete.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The folders of an `ArsClip` import (core) and of the CLI's stdin and
/// stdout spool.
const PREFIXES: [&str; 2] = ["cm-arsclip-", "cm-transfer-"];
/// Younger ones may be of a transfer that has not locked its folder yet.
const LEFT_AFTER: Duration = Duration::from_secs(60 * 60);
/// Folder creation and acquiring its lock must finish before it can be swept.
const CREATION_GRACE: Duration = Duration::from_secs(60);

/// Remove the leftover folders of `temp` that were not written for an hour
/// before `now` and that no running transfer holds. Links are never followed. Errors are ignored: another user's
/// folders, for one, cannot be removed.
pub fn sweep_leftover_copies(temp: &Path, now: SystemTime) {
    sweep(temp, |_, written| {
        now.duration_since(written)
            .is_ok_and(|age| age > LEFT_AFTER)
    });
}

/// Remove abandoned plaintext copies immediately when the history is encrypted.
/// Empty folders get a short grace period for their owner to acquire the lock.
pub(crate) fn sweep_every_leftover_copy(temp: &Path, now: SystemTime) {
    let mut first_seen = HashMap::new();
    if !sweep_after_creation_grace(temp, now, &mut first_seen) {
        return;
    }
    let temp = temp.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("encrypted-temp-sweep".into())
        .spawn(move || {
            finish_encryption_sweep(
                &temp,
                &mut first_seen,
                || std::thread::sleep(CREATION_GRACE),
                SystemTime::now,
            );
        });
    if let Err(error) = spawned {
        eprintln!("daemon: temporary copy cleanup not started: {error}");
    }
}

fn finish_encryption_sweep(
    temp: &Path,
    first_seen: &mut HashMap<PathBuf, SystemTime>,
    mut wait: impl FnMut(),
    mut now: impl FnMut() -> SystemTime,
) {
    loop {
        wait();
        if !sweep_after_creation_grace(temp, now(), first_seen) {
            break;
        }
    }
}

/// Whether a folder still needs checking once its owner has had time to lock it.
fn sweep_after_creation_grace(
    temp: &Path,
    now: SystemTime,
    first_seen: &mut HashMap<PathBuf, SystemTime>,
) -> bool {
    let mut pending = false;
    sweep(temp, |path, written| {
        // Owners lock before writing, so any unheld content is abandoned.
        if std::fs::read_dir(path).is_ok_and(|mut entries| {
            entries.any(|entry| entry.is_ok_and(|entry| entry.file_name() != "lock"))
        }) {
            return true;
        }
        // A clock correction must not extend an empty folder's grace forever.
        let seen = first_seen.entry(path.to_path_buf()).or_insert(now);
        if now < *seen {
            *seen = now;
        }
        let since = written.min(*seen);
        let old = now
            .duration_since(since)
            .is_ok_and(|age| age >= CREATION_GRACE);
        pending |= !old;
        old
    });
    pending
}

fn sweep(temp: &Path, mut is_left: impl FnMut(&Path, SystemTime) -> bool) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        // Of the entry itself: a link is not a directory here. The lock is
        // asked last: an owner locks before it writes, so content seen first
        // and no lock held after it means the owner is gone.
        let left = entry.metadata().is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata
                    .modified()
                    .is_ok_and(|written| is_left(&entry.path(), written))
                && !clipmonger_core::temp_folder::in_use(&entry.path())
        });
        if left {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn only_old_folders_of_transfers_are_removed_and_no_link_is_followed() {
        let root = TestDir(std::env::temp_dir().join(format!("cm-sweep-{}", std::process::id())));
        let temp = root.0.join("temp");
        let kept = root.0.join("kept");
        for dir in [&temp, &kept] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let left = [
            "cm-arsclip-1-00000000000000aa",
            "cm-transfer-00000000000000bb",
        ];
        for name in left.into_iter().chain(["cm-other", "x-cm-transfer-1"]) {
            std::fs::create_dir(temp.join(name)).unwrap();
            std::fs::write(temp.join(name).join("copy"), "text").unwrap();
        }
        std::fs::write(temp.join("cm-transfer-file"), "text").unwrap();
        std::fs::write(kept.join("file"), "text").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&kept, temp.join("cm-arsclip-link")).unwrap();
            // Inside a folder that goes, too.
            std::os::unix::fs::symlink(&kept, temp.join(left[0]).join("link")).unwrap();
        }
        let names = || {
            let mut names: Vec<String> = std::fs::read_dir(&temp)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let before = names();

        sweep_leftover_copies(&temp, SystemTime::now());
        assert_eq!(names(), before, "a running transfer keeps its folder");

        sweep_leftover_copies(&temp, SystemTime::now() + 2 * LEFT_AFTER);
        let after: Vec<String> = before
            .into_iter()
            .filter(|name| !left.contains(&name.as_str()))
            .collect();
        assert_eq!(names(), after);
        assert!(kept.join("file").exists());
    }

    #[test]
    fn a_clock_set_back_during_the_grace_does_not_extend_it() {
        let root = TestDir(
            std::env::temp_dir().join(format!("cm-sweep-clock-back-{}", std::process::id())),
        );
        let left = root.0.join("cm-transfer-leftover");
        std::fs::create_dir_all(&left).unwrap();
        let written = std::fs::metadata(&left).unwrap().modified().unwrap();
        let mut first_seen = HashMap::new();
        // First seen while the folder is new, then the clock goes back an hour.
        assert!(sweep_after_creation_grace(
            &root.0,
            written,
            &mut first_seen
        ));
        let back = written - 60 * CREATION_GRACE;
        assert!(sweep_after_creation_grace(&root.0, back, &mut first_seen));
        assert!(left.exists());
        assert!(!sweep_after_creation_grace(
            &root.0,
            back + CREATION_GRACE,
            &mut first_seen
        ));
        assert!(!left.exists(), "one grace from when the clock went back");
    }

    #[test]
    fn a_folder_its_owner_locks_while_the_sweep_looks_at_it_is_kept() {
        let root =
            TestDir(std::env::temp_dir().join(format!("cm-sweep-racing-{}", std::process::id())));
        let folder = root.0.join("cm-transfer-racing");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::File::create(folder.join("lock")).unwrap();
        let mut held = None;
        // The owner takes its lock and writes while the sweep reads the folder.
        sweep(&root.0, |path, _| {
            let lock = std::fs::File::options()
                .write(true)
                .open(path.join("lock"))
                .unwrap();
            lock.lock().unwrap();
            held = Some(lock);
            std::fs::write(path.join("copy"), "text").unwrap();
            true
        });
        assert!(
            folder.join("copy").exists(),
            "a held folder is never removed"
        );
        drop(held);
    }

    #[test]
    fn encryption_sweep_preserves_folders_while_their_lock_is_being_created() {
        let root =
            TestDir(std::env::temp_dir().join(format!("cm-sweep-creating-{}", std::process::id())));
        let before_lock = root.0.join("cm-transfer-before-lock");
        let before_acquire = root.0.join("cm-arsclip-before-acquire");
        for dir in [&before_lock, &before_acquire] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::File::create(before_acquire.join("lock")).unwrap();

        let now = SystemTime::now();
        sweep_every_leftover_copy(&root.0, now);

        assert!(
            before_lock.exists(),
            "the owner has not created its lock file yet"
        );
        assert!(
            before_acquire.exists(),
            "the owner has not acquired its lock yet"
        );

        let live = root.0.join("cm-transfer-running");
        std::fs::create_dir(&live).unwrap();
        let held = std::fs::File::create(live.join("lock")).unwrap();
        held.lock().unwrap();
        sweep_every_leftover_copy(&root.0, now + 2 * CREATION_GRACE);
        assert!(
            !before_lock.exists(),
            "abandoned creation is swept after the grace period"
        );
        assert!(
            !before_acquire.exists(),
            "a recent abandoned copy need not wait an hour"
        );
        assert!(live.exists(), "a running transfer keeps its folder");
    }

    #[test]
    fn encryption_cleanup_rechecks_folders_skipped_during_creation() {
        let root =
            TestDir(std::env::temp_dir().join(format!("cm-sweep-retry-{}", std::process::id())));
        let left = root.0.join("cm-transfer-leftover");
        let live = root.0.join("cm-arsclip-running");
        for dir in [&left, &live] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let held = std::fs::File::create(live.join("lock")).unwrap();
        held.lock().unwrap();
        let now = SystemTime::now();
        let mut first_seen = HashMap::new();
        assert!(sweep_after_creation_grace(&root.0, now, &mut first_seen));
        let clock = std::cell::Cell::new(now);
        let mut waits = 0;
        finish_encryption_sweep(
            &root.0,
            &mut first_seen,
            || {
                assert!(
                    left.exists(),
                    "a new folder survives until its grace period ends"
                );
                waits += 1;
                clock.set(clock.get() + 2 * CREATION_GRACE);
            },
            || clock.get(),
        );
        assert_eq!(
            waits, 1,
            "cleanup stops once no folder is awaiting creation"
        );
        assert!(
            !left.exists(),
            "deferred cleanup removes abandoned creation"
        );
        assert!(live.exists(), "a running transfer keeps its folder");
    }

    #[test]
    fn encryption_sweep_removes_future_dated_folders_with_content() {
        let root = TestDir(
            std::env::temp_dir().join(format!("cm-sweep-future-content-{}", std::process::id())),
        );
        let left = root.0.join("cm-transfer-leftover");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("copy"), "text").unwrap();
        let written = std::fs::metadata(&left).unwrap().modified().unwrap();

        sweep_every_leftover_copy(&root.0, written - 10 * CREATION_GRACE);

        assert!(
            !left.exists(),
            "a future timestamp cannot preserve plaintext"
        );
    }

    #[test]
    fn encryption_cleanup_gives_future_dated_empty_folders_one_grace_period() {
        let root = TestDir(
            std::env::temp_dir().join(format!("cm-sweep-future-empty-{}", std::process::id())),
        );
        let left = root.0.join("cm-transfer-leftover");
        std::fs::create_dir_all(&left).unwrap();
        let written = std::fs::metadata(&left).unwrap().modified().unwrap();
        let now = written - 10 * CREATION_GRACE;
        let mut first_seen = HashMap::new();
        assert!(sweep_after_creation_grace(&root.0, now, &mut first_seen));
        assert!(
            left.exists(),
            "an empty folder gets time to acquire its lock"
        );
        let clock = std::cell::Cell::new(now);
        let mut waits = 0;
        finish_encryption_sweep(
            &root.0,
            &mut first_seen,
            || {
                waits += 1;
                assert_eq!(waits, 1, "a future timestamp must not renew the grace");
                clock.set(clock.get() + CREATION_GRACE);
            },
            || clock.get(),
        );
        assert!(!left.exists(), "the recheck removes abandoned creation");
    }

    #[test]
    fn a_folder_in_use_stays_however_old_and_the_one_of_a_killed_process_goes() {
        let root =
            TestDir(std::env::temp_dir().join(format!("cm-sweep-held-{}", std::process::id())));
        let make = |name: &str| {
            let dir = root.0.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("copy"), "text").unwrap();
            let lock = std::fs::File::create(dir.join("lock")).unwrap();
            lock.lock().unwrap();
            (dir, lock)
        };
        let (waiting, _held) = make("cm-transfer-00000000000000cc");
        // A process that ends lets go of its lock and leaves the file.
        let (killed, lock) = make("cm-transfer-00000000000000dd");
        drop(lock);

        sweep_leftover_copies(&root.0, SystemTime::now() + 2 * LEFT_AFTER);
        assert!(waiting.join("copy").exists());
        assert!(!killed.exists());
    }
}
