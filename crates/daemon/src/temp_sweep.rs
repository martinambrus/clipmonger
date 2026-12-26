//! Removing what a killed import left in the temporary folder: plaintext
//! copies that their owner never got to delete.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// The folders of an `ArsClip` import (core) and of the CLI's stdin and
/// stdout spool.
const PREFIXES: [&str; 2] = ["cm-arsclip-", "cm-transfer-"];
/// Younger ones may be of a transfer that has not locked its folder yet.
const LEFT_AFTER: Duration = Duration::from_secs(60 * 60);

/// Remove the leftover folders of `temp` that were not written for an hour
/// before `now` and that no running transfer holds. Links are never followed. Errors are ignored: another user's
/// folders, for one, cannot be removed.
pub fn sweep_leftover_copies(temp: &Path, now: SystemTime) {
    sweep(temp, |written| {
        now.duration_since(written)
            .is_ok_and(|age| age > LEFT_AFTER)
    });
}

/// Like [`sweep_leftover_copies`] but of any age, for when no plain copy may
/// stay: the history was just encrypted.
pub(crate) fn sweep_every_leftover_copy(temp: &Path) {
    sweep(temp, |_| true);
}

fn sweep(temp: &Path, is_left: impl Fn(SystemTime) -> bool) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        // Of the entry itself: a link is not a directory here.
        let left = entry
            .metadata()
            .is_ok_and(|metadata| metadata.is_dir() && metadata.modified().is_ok_and(&is_left));
        if left && !clipmonger_core::temp_folder::in_use(&entry.path()) {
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
