//! Private folders for plaintext copies in the system's temporary folder.
//! Each holds a lock while its owner runs, so that the sweep of leftover
//! folders can tell a slow owner from a killed one.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// The file of a folder that its owner keeps locked.
const LOCK: &str = "lock";

/// A folder only this user can read, removed on drop.
pub struct TempFolder {
    path: PathBuf,
    lock: Option<File>,
}

impl TempFolder {
    /// A new folder whose name starts with `prefix`.
    ///
    /// # Errors
    ///
    /// Returns why the folder or its lock cannot be made.
    pub fn new(prefix: &str) -> io::Result<Self> {
        let name = crate::entropy::random_u64().map_err(io::Error::other)?;
        let path = std::env::temp_dir().join(format!("{prefix}{name:016x}"));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path)?;
        let mut folder = Self { path, lock: None };
        let lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.path.join(LOCK))?;
        lock.lock()?;
        folder.lock = Some(lock);
        Ok(folder)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        // Windows removes no folder that holds an open file.
        self.lock = None;
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Whether the owner of `folder` still runs. A folder without a lock file,
/// as a process killed while making it leaves, is not in use.
#[must_use]
pub fn in_use(folder: &Path) -> bool {
    let path = folder.join(LOCK);
    // Only a plain file: opening another user's pipe would wait for ever.
    if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    // Closed again on return, before the caller removes the folder.
    File::open(&path).is_ok_and(|lock| lock.try_lock().is_err())
}
