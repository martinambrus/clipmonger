//! Writing a whole file or nothing, readable by its owner only, and never
//! over an existing file unless asked to.

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::TransferError;

/// Create `target` with what `write` writes. The content goes to a temporary
/// file beside the target, which is renamed over it once it is on disk.
/// Without `overwrite` an existing target is left alone. On any failure,
/// cancel included, nothing this call made remains.
///
/// # Errors
///
/// [`TransferError::TargetExists`], whatever `write` returns, or an I/O error.
pub fn write_file<T>(
    target: &Path,
    overwrite: bool,
    write: impl FnOnce(&mut File) -> Result<T, TransferError>,
) -> Result<T, TransferError> {
    // Checked again when the name is claimed; this spares the work.
    if !overwrite && fs::symlink_metadata(target).is_ok() {
        return Err(TransferError::TargetExists);
    }
    let folder = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let temp = folder.join(format!(".cm-export-{}.tmp", uuid::Uuid::now_v7().simple()));
    let mut file = create_private(&temp)?;
    let mut temp = Remove(Some(temp));
    let out = write(&mut file)?;
    file.sync_all()?;
    // Windows renames closed files only.
    drop(file);
    let mut claim = Remove(None);
    if !overwrite {
        // Creating the name fails if it exists, where a rename would replace
        // it, and works where hard links do not, as on a USB stick.
        create_private(target).map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => TransferError::TargetExists,
            _ => e.into(),
        })?;
        claim.0 = Some(target.to_path_buf());
    }
    if let Some(from) = &temp.0 {
        fs::rename(from, target)?;
    }
    temp.0 = None;
    claim.0 = None;
    Ok(out)
}

/// A new file that only its owner can read, from the moment it exists.
fn create_private(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Removes a file this module made, unless it was disarmed.
struct Remove(Option<PathBuf>);

impl Drop for Remove {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::path::PathBuf;

    struct TestDir(PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dir(tag: &str) -> TestDir {
        let path = std::env::temp_dir().join(format!("cm-atomic-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        TestDir(path)
    }

    fn names(dir: &TestDir) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn put(target: &Path, overwrite: bool, text: &str) -> Result<(), TransferError> {
        write_file(target, overwrite, |file| {
            file.write_all(text.as_bytes())?;
            Ok(())
        })
    }

    #[test]
    fn existing_target_is_kept_unless_overwrite() {
        let dir = dir("keep");
        let target = dir.0.join("out");
        put(&target, false, "one").unwrap();
        assert!(matches!(
            put(&target, false, "two"),
            Err(TransferError::TargetExists)
        ));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "one");
        put(&target, true, "three").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "three");
        assert_eq!(names(&dir), ["out"]);
    }

    #[test]
    fn a_target_that_appears_while_writing_is_kept() {
        let dir = dir("race");
        let target = dir.0.join("out");
        let result = write_file(&target, false, |file| {
            file.write_all(b"ours")?;
            std::fs::write(&target, "theirs")?;
            Ok(())
        });
        assert!(matches!(result, Err(TransferError::TargetExists)));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "theirs");
        assert_eq!(names(&dir), ["out"]);
    }

    #[test]
    fn failure_and_cancel_leave_nothing_behind() {
        let dir = dir("fail");
        let target = dir.0.join("out");
        for overwrite in [false, true] {
            for cancel in [false, true] {
                let result: Result<(), _> = write_file(&target, overwrite, |file| {
                    file.write_all(b"half")?;
                    Err(if cancel {
                        TransferError::Cancelled
                    } else {
                        std::io::Error::other("disk full").into()
                    })
                });
                assert_eq!(matches!(result, Err(TransferError::Cancelled)), cancel);
                assert!(result.is_err());
                assert_eq!(names(&dir), Vec::<String>::new());
            }
        }
        std::fs::write(&target, "old").unwrap();
        let result: Result<(), _> = write_file(&target, true, |_| Err(TransferError::Cancelled));
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(names(&dir), ["out"]);
    }

    #[test]
    fn a_failed_rename_removes_the_temporary_file() {
        let dir = dir("rename");
        let target = dir.0.join("out");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("inside"), "x").unwrap();
        assert!(matches!(
            put(&target, true, "new"),
            Err(TransferError::Core(_))
        ));
        assert_eq!(names(&dir), ["out"]);
        assert!(target.join("inside").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_from_the_start() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = dir("mode");
        let target = dir.0.join("out");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        write_file(&target, false, |file| {
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
            Ok(())
        })
        .unwrap();
        assert_eq!(mode(&target), 0o600);
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        put(&target, true, "new").unwrap();
        assert_eq!(mode(&target), 0o600);
    }
}
