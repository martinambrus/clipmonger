//! Where the user last dragged the popup (`popup.placement = "last"`), kept in
//! the profile.

use std::path::Path;

use serde::{Deserialize, Serialize};

const FILE: &str = "ui-popup-position.json";

/// Top-left in desktop coordinates: physical pixels, points on macOS.
#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    x: i32,
    y: i32,
}

/// The stored spot; `None` when there is none or it cannot be read.
#[must_use]
pub fn load(profile: &Path) -> Option<(i32, i32)> {
    let data = std::fs::read(profile.join(FILE)).ok()?;
    let stored: Stored = serde_json::from_slice(&data).ok()?;
    (stored.version == 1).then_some((stored.x, stored.y))
}

/// Store the spot through a temporary file, so that a reader never sees half.
///
/// # Errors
/// The profile cannot be written.
pub fn save(profile: &Path, (x, y): (i32, i32)) -> std::io::Result<()> {
    let data = serde_json::to_vec(&Stored { version: 1, x, y })?;
    let path = profile.join(FILE);
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, data)?;
    std::fs::rename(&temporary, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    fn profile(name: &str) -> TestDir {
        let path =
            std::env::temp_dir().join(format!("clipmonger-spot-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create the profile");
        TestDir(path)
    }

    #[test]
    fn a_stored_spot_is_read_back_and_replaced_whole() {
        let dir = profile("round");
        assert_eq!(load(&dir.0), None);
        save(&dir.0, (-700, 40)).expect("save");
        assert_eq!(load(&dir.0), Some((-700, 40)));
        save(&dir.0, (5, 6)).expect("replace");
        assert_eq!(load(&dir.0), Some((5, 6)));
        let names: Vec<_> = std::fs::read_dir(&dir.0)
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names, [FILE], "no temporary file stays behind");
        assert_eq!(
            std::fs::read_to_string(dir.0.join(FILE)).expect("read"),
            r#"{"version":1,"x":5,"y":6}"#
        );
    }

    #[test]
    fn a_save_that_cannot_replace_the_file_leaves_nothing_behind() {
        let dir = profile("blocked");
        std::fs::create_dir_all(dir.0.join(FILE).join("held")).expect("a folder in the way");
        assert!(save(&dir.0, (1, 2)).is_err());
        assert!(!dir.0.join("ui-popup-position.json.tmp").exists());
        assert_eq!(load(&dir.0), None);
    }
}
