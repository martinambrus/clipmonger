//! A test folder that is removed when the test that made it ends. Declare it
//! before whatever holds files in it, so that it drops last.

use std::path::{Path, PathBuf};

pub(crate) struct TestDir(pub(crate) PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

/// Where to make a profile that a test binds a Unix socket in: a socket path
/// has a short limit, which a long `TMPDIR` alone can exceed.
#[cfg(all(unix, feature = "gui"))]
// The integration tests that include this file bind no socket.
#[allow(dead_code)]
pub(crate) fn socket_root() -> PathBuf {
    PathBuf::from("/tmp")
}
