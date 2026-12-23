//! Removing what a killed import left in the temporary folder: plaintext
//! copies that their owner never got to delete.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// The folders of an `ArsClip` import (core) and of the CLI's stdin and
/// stdout spool.
const PREFIXES: [&str; 2] = ["cm-arsclip-", "cm-transfer-"];
/// Younger ones may belong to a transfer that still runs.
const LEFT_AFTER: Duration = Duration::from_secs(60 * 60);

/// Remove the leftover folders of `temp` that were not written for an hour
/// before `now`. Links are never followed. Errors are ignored: another user's
/// folders, for one, cannot be removed.
pub fn sweep_leftover_copies(temp: &Path, now: SystemTime) {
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
        let old = entry.metadata().is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata
                    .modified()
                    .ok()
                    .and_then(|at| now.duration_since(at).ok())
                    .is_some_and(|age| age > LEFT_AFTER)
        });
        if old {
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
}
