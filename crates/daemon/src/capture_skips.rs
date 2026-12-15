//! Digests of explicitly skipped copies survive relay and daemon restarts.
use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use clipmonger_ipc::proto::IpcError;

const MAX_SKIPS: usize = 128;

#[derive(Default)]
pub(super) struct CaptureSkips {
    profile: PathBuf,
    hashes: VecDeque<String>,
}

fn unavailable() -> IpcError {
    IpcError::new("unavailable", "capture skip memory unavailable".into())
}

impl CaptureSkips {
    fn load(&mut self, profile: &Path) -> Result<(), IpcError> {
        if self.profile == profile {
            return Ok(());
        }
        let path = profile.join("capture-skips");
        let mut bytes = Vec::new();
        match std::fs::File::open(path) {
            Ok(file) => {
                file.take((MAX_SKIPS * 65 + 1) as u64)
                    .read_to_end(&mut bytes)
                    .map_err(|_| unavailable())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(unavailable()),
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| unavailable())?;
        let hashes: VecDeque<String> = text.lines().map(str::to_owned).collect();
        if hashes.len() > MAX_SKIPS
            || hashes
                .iter()
                .any(|hash| !clipmonger_core::hash::is_canonical_hash(hash))
        {
            return Err(unavailable());
        }
        self.hashes = hashes;
        self.profile = profile.to_path_buf();
        Ok(())
    }

    pub(super) fn contains(&mut self, profile: &Path, hash: &str) -> Result<bool, IpcError> {
        self.load(profile)?;
        Ok(self.hashes.iter().any(|known| known == hash))
    }

    pub(super) fn remember(&mut self, profile: &Path, hash: String) -> Result<(), IpcError> {
        self.load(profile)?;
        if self.hashes.contains(&hash) {
            return Ok(());
        }
        let mut hashes = self.hashes.clone();
        if hashes.len() == MAX_SKIPS {
            hashes.pop_front();
        }
        hashes.push_back(hash);
        // Tests without a serving profile still exercise in-memory reconnects.
        if !profile.as_os_str().is_empty() {
            let temp = profile.join(format!(".capture-skips-{}", uuid::Uuid::now_v7()));
            let result = (|| {
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    options.mode(0o600);
                }
                let mut file = options.open(&temp)?;
                for hash in &hashes {
                    writeln!(file, "{hash}")?;
                }
                file.sync_all()?;
                std::fs::rename(&temp, profile.join("capture-skips"))?;
                #[cfg(unix)]
                std::fs::File::open(profile)?.sync_all()?;
                Ok::<(), std::io::Error>(())
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(temp);
                return Err(unavailable());
            }
        }
        self.hashes = hashes;
        Ok(())
    }
}
