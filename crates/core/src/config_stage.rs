//! Stage configuration writes so failed writes cannot truncate the user's file.
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Explain the profile boundary when a config destination is a link.
pub const CONFIG_LINK_MESSAGE: &str = "config.toml is a link; Clipmonger does not replace links. Edit the target file, or replace the link with a normal file.";

/// A complete private config file waiting for atomic replacement.
pub struct ConfigStage {
    target: PathBuf,
    path: PathBuf,
    committed: bool,
}

impl ConfigStage {
    /// Check that an existing destination can be replaced without bypassing its permissions.
    ///
    /// # Errors
    /// Returns an I/O error for links, other non-files, or a file we cannot write.
    pub fn check_target(target: &Path) -> std::io::Result<()> {
        match fs::symlink_metadata(target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(std::io::Error::other(CONFIG_LINK_MESSAGE));
            }
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(std::io::Error::other("invalid config target"));
            }
            Ok(_) => {
                // A rename must not bypass file permissions or ACLs that forbid writing.
                let file = fs::OpenOptions::new()
                    .write(true)
                    .open(target)
                    .map_err(|error| write_probe_error(&error))?;
                drop(file);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Write and sync a private temporary file beside the destination.
    ///
    /// # Errors
    /// Returns an I/O error if staging cannot finish without touching the destination.
    pub fn create(target: &Path, bytes: &[u8]) -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self::check_target(target)?;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        for _ in 0..32 {
            let path = parent.join(format!(
                ".config.toml.stage-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    let stage = Self {
                        target: target.to_path_buf(),
                        path,
                        committed: false,
                    };
                    let written = (|| -> std::io::Result<()> {
                        file.write_all(bytes)?;
                        file.sync_all()
                    })();
                    drop(file);
                    written?;
                    return Ok(stage);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "stage names exhausted",
        ))
    }
    /// Atomically replace the destination, including existing files on Windows.
    /// Syncing the parent directory on Unix is best-effort after replacement.
    ///
    /// # Errors
    /// Returns an I/O error if replacement fails; the staged file is then removed.
    pub fn commit(mut self) -> std::io::Result<()> {
        fs::rename(&self.path, &self.target)?;
        self.committed = true;
        let parent = self
            .target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        // Callers treat an error as no replacement and may roll back OS settings.
        let _ = crate::store::fsync_dir(parent);
        Ok(())
    }
}
impl Drop for ConfigStage {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn write_probe_error(error: &std::io::Error) -> std::io::Error {
    // Windows sharing and lock violations describe a busy file, not its permissions.
    #[cfg(windows)]
    let busy = matches!(error.raw_os_error(), Some(32 | 33));
    #[cfg(not(windows))]
    let busy = false;
    if error.kind() == std::io::ErrorKind::PermissionDenied && !busy {
        std::io::Error::new(
            error.kind(),
            "config.toml is read-only; check its permissions",
        )
    } else {
        let kind = if busy {
            std::io::ErrorKind::ResourceBusy
        } else {
            error.kind()
        };
        std::io::Error::new(
            kind,
            format!(
                "config.toml could not be opened for writing ({:?})",
                error.kind()
            ),
        )
    }
}
