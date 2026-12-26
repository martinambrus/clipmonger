//! The key file of an encrypted history: one random data key, wrapped by the
//! user's passphrase in the age format. Changing the passphrase rewrites only
//! this file; the data key, and so the database, stays as it is.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use age::secrecy::zeroize::{Zeroize as _, Zeroizing};
use age::secrecy::SecretBox;

pub use age::secrecy::{ExposeSecret, SecretString};

/// scrypt cost (log2 of N) of a new key file: 256 MiB per try.
pub const WORK_FACTOR: u8 = 18;
/// The highest cost a key file is opened with: 1 GiB.
pub const MAX_WORK_FACTOR: u8 = 20;

const KEY_LEN: usize = 32;
const VERSION: u8 = 1;
const MAX_FILE: u64 = 64 * 1024;

/// The random key of the encrypted history.
pub struct DataKey(SecretBox<[u8; KEY_LEN]>);

impl DataKey {
    /// A new random key.
    ///
    /// # Errors
    /// Returns the operating system entropy error.
    pub fn generate() -> Result<Self, KeyFileError> {
        let mut failed = None;
        let key = SecretBox::init_with_mut(|key: &mut [u8; KEY_LEN]| {
            failed = getrandom::fill(key).err();
        });
        match failed {
            None => Ok(Self(key)),
            Some(error) => Err(KeyFileError::Io(std::io::Error::other(error))),
        }
    }

    /// The key held in `bytes`, if they are exactly a key. The bytes are wiped.
    #[must_use]
    pub fn from_vec(bytes: Vec<u8>) -> Option<Self> {
        let bytes = Zeroizing::new(bytes);
        (bytes.len() == KEY_LEN).then(|| {
            Self(SecretBox::init_with_mut(|key: &mut [u8; KEY_LEN]| {
                key.copy_from_slice(&bytes);
            }))
        })
    }

    #[must_use]
    pub fn expose(&self) -> &[u8; KEY_LEN] {
        self.0.expose_secret()
    }

    /// The key as `SQLCipher` takes a raw key, `x'<64 hex>'`.
    #[must_use]
    pub fn sql_literal(&self) -> Zeroizing<String> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        // Sized once: growing would leave an unwiped copy behind.
        let mut literal = Zeroizing::new(String::with_capacity(2 * KEY_LEN + 3));
        literal.push_str("x'");
        for byte in self.expose() {
            literal.push(char::from(HEX[usize::from(byte >> 4)]));
            literal.push(char::from(HEX[usize::from(byte & 15)]));
        }
        literal.push('\'');
        literal
    }
}

impl std::fmt::Debug for DataKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DataKey")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KeyFileError {
    #[error("the key file is missing")]
    Missing,
    #[error("wrong passphrase")]
    WrongPassphrase,
    #[error("the key file is damaged")]
    Damaged,
    #[error("the key file asks for more memory than allowed")]
    TooCostly,
    #[error("the key file already exists")]
    Exists,
    #[error("the key file could not be read or written")]
    Io(#[source] std::io::Error),
}

/// Write a new key file that `passphrase` opens.
///
/// # Errors
/// [`KeyFileError::Exists`] when `path` or its `.new` file is there already;
/// neither is touched.
pub fn create(
    path: &Path,
    passphrase: &SecretString,
    key: &DataKey,
    work_factor: u8,
) -> Result<(), KeyFileError> {
    if exists(path)? {
        return Err(KeyFileError::Exists);
    }
    let new = new_path(path);
    let mut file = create_new(&new)?;
    let written = write_checked(&mut file, &new, passphrase, key, work_factor);
    // Windows renames and removes no open file.
    drop(file);
    let placed = written.and_then(|()| fs::rename(&new, path).map_err(KeyFileError::Io));
    match &placed {
        Ok(()) => sync_or_note(path),
        Err(_) => {
            let _ = fs::remove_file(&new);
        }
    }
    placed
}

/// The data key of the key file at `path`.
///
/// # Errors
/// See [`KeyFileError`].
pub fn open(path: &Path, passphrase: &SecretString) -> Result<DataKey, KeyFileError> {
    let file = fs::File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => KeyFileError::Missing,
        _ => KeyFileError::Io(error),
    })?;
    let mut sealed = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut sealed)
        .map_err(KeyFileError::Io)?;
    if sealed.len() as u64 > MAX_FILE {
        return Err(KeyFileError::Damaged);
    }
    open_sealed(&sealed, passphrase)
}

/// [`open`], of the content of a key file.
pub(crate) fn open_sealed(
    sealed: &[u8],
    passphrase: &SecretString,
) -> Result<DataKey, KeyFileError> {
    let mut identity = age::scrypt::Identity::new(passphrase.clone());
    identity.set_max_work_factor(MAX_WORK_FACTOR);
    // age's own error text is dropped: only the kind is passed on.
    let payload = age::decrypt(&identity, sealed).map_err(|error| match error {
        age::DecryptError::DecryptionFailed => KeyFileError::WrongPassphrase,
        age::DecryptError::ExcessiveWork { .. } => KeyFileError::TooCostly,
        _ => KeyFileError::Damaged,
    })?;
    let mut payload = Zeroizing::new(payload);
    match payload.split_first_mut() {
        Some((&mut VERSION, key)) => {
            let found = DataKey::from_vec(key.to_vec()).ok_or(KeyFileError::Damaged);
            key.zeroize();
            found
        }
        _ => Err(KeyFileError::Damaged),
    }
}

/// Wrap the same data key with `new`. The file that `old` opens stays in place
/// until its replacement has been read back.
///
/// # Errors
/// See [`KeyFileError`].
pub fn change_passphrase(
    path: &Path,
    old: &SecretString,
    new: &SecretString,
    work_factor: u8,
) -> Result<(), KeyFileError> {
    let key = open(path, old)?;
    let new_file = new_path(path);
    // Only a change that was cut off leaves this, and the old file opened.
    match fs::remove_file(&new_file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(KeyFileError::Io(error));
        }
        _ => {}
    }
    let mut file = create_new(&new_file)?;
    let written = write_checked(&mut file, &new_file, new, &key, work_factor);
    drop(file);
    let placed = written.and_then(|()| fs::rename(&new_file, path).map_err(KeyFileError::Io));
    match &placed {
        Ok(()) => sync_or_note(path),
        Err(_) => {
            let _ = fs::remove_file(&new_file);
        }
    }
    placed
}

fn new_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".new");
    PathBuf::from(name)
}

/// Whether anything is at `path`, a dangling link included.
fn exists(path: &Path) -> Result<bool, KeyFileError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(KeyFileError::Io(error)),
    }
}

fn create_new(path: &Path) -> Result<fs::File, KeyFileError> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => KeyFileError::Exists,
        _ => KeyFileError::Io(error),
    })
}

/// Fill the new file, flush it and open it again, so that only a file that
/// gives the key back replaces anything.
fn write_checked(
    file: &mut fs::File,
    path: &Path,
    passphrase: &SecretString,
    key: &DataKey,
    work_factor: u8,
) -> Result<(), KeyFileError> {
    let mut payload = Zeroizing::new([VERSION; 1 + KEY_LEN]);
    payload[1..].copy_from_slice(key.expose());
    let mut recipient = age::scrypt::Recipient::new(passphrase.clone());
    recipient.set_work_factor(work_factor);
    let sealed = age::encrypt(&recipient, payload.as_slice())
        .map_err(|_| KeyFileError::Io(std::io::Error::other("encryption failed")))?;
    file.write_all(&sealed).map_err(KeyFileError::Io)?;
    file.sync_all().map_err(KeyFileError::Io)?;
    if open(path, passphrase)?.expose() != key.expose() {
        return Err(KeyFileError::Damaged);
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static SYNC_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// After the rename. A folder that cannot be synced does not undo it, so the
/// caller must not be told that nothing changed.
fn sync_or_note(path: &Path) {
    if let Err(error) = sync_parent(path) {
        eprintln!("key file: written, but its folder could not be synced: {error:?}");
    }
}

fn sync_parent(path: &Path) -> Result<(), KeyFileError> {
    #[cfg(test)]
    if SYNC_FAILS.get() {
        return Err(KeyFileError::Io(std::io::Error::other("test")));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    crate::store::fsync_dir(parent).map_err(KeyFileError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOW: u8 = 2;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let name = crate::entropy::random_u64().unwrap();
            let path = std::env::temp_dir().join(format!("cm-keyfile-{name:016x}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn key(&self) -> PathBuf {
            self.0.join("clipstore.key")
        }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pass(text: &str) -> SecretString {
        SecretString::from(text.to_string())
    }

    fn made(dir: &TestDir) -> DataKey {
        let key = DataKey::generate().unwrap();
        create(&dir.key(), &pass("correct horse"), &key, LOW).unwrap();
        key
    }

    #[test]
    fn keys_are_random_and_print_nothing() {
        let a = DataKey::generate().unwrap();
        let b = DataKey::generate().unwrap();
        assert_ne!(a.expose(), b.expose());
        assert_eq!(format!("{a:?}"), "DataKey");
        assert!(DataKey::from_vec(vec![0; 31]).is_none());
        assert!(DataKey::from_vec(vec![0; 33]).is_none());
    }

    #[test]
    fn sql_literal_is_a_raw_key() {
        let mut bytes = vec![0; 32];
        bytes[0] = 0x0a;
        bytes[31] = 0xf1;
        let key = DataKey::from_vec(bytes).unwrap();
        assert_eq!(
            key.sql_literal().as_str(),
            format!("x'0a{}f1'", "00".repeat(30))
        );
    }

    #[test]
    fn created_file_gives_the_key_back() {
        let dir = TestDir::new();
        let key = made(&dir);
        let back = open(&dir.key(), &pass("correct horse")).unwrap();
        assert_eq!(back.expose(), key.expose());
        assert_eq!(dir.names(), ["clipstore.key"]);
        let raw = fs::read(dir.key()).unwrap();
        assert!(raw.starts_with(b"age-encryption.org/v1\n-> scrypt "));
        assert!(!raw.windows(32).any(|w| w == key.expose()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.key()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn wrong_passphrase_changes_nothing() {
        let dir = TestDir::new();
        made(&dir);
        let before = fs::read(dir.key()).unwrap();
        let error = open(&dir.key(), &pass("wrong")).unwrap_err();
        assert!(matches!(error, KeyFileError::WrongPassphrase), "{error:?}");
        assert!(matches!(
            change_passphrase(&dir.key(), &pass("wrong"), &pass("new"), LOW),
            Err(KeyFileError::WrongPassphrase)
        ));
        assert_eq!(fs::read(dir.key()).unwrap(), before);
        assert_eq!(dir.names(), ["clipstore.key"]);
    }

    #[test]
    fn missing_damaged_and_oversized_files() {
        let dir = TestDir::new();
        let p = pass("correct horse");
        assert!(matches!(open(&dir.key(), &p), Err(KeyFileError::Missing)));
        made(&dir);
        let good = fs::read(dir.key()).unwrap();
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 1;
        let oversized = vec![b'a'; 64 * 1024 + 1];
        for bad in [
            &b""[..],
            b"not a key file",
            &good[..good.len() - 1],
            &flipped,
            &oversized,
        ] {
            fs::write(dir.key(), bad).unwrap();
            let error = open(&dir.key(), &p).unwrap_err();
            assert!(matches!(error, KeyFileError::Damaged), "{error:?}");
        }
    }

    #[test]
    fn a_payload_that_is_not_a_key_is_damaged() {
        let dir = TestDir::new();
        let p = pass("correct horse");
        for payload in [&[1u8; 32][..], &[1u8; 34], &[2u8; 33]] {
            let mut recipient = age::scrypt::Recipient::new(p.clone());
            recipient.set_work_factor(LOW);
            fs::write(dir.key(), age::encrypt(&recipient, payload).unwrap()).unwrap();
            assert!(matches!(open(&dir.key(), &p), Err(KeyFileError::Damaged)));
        }
    }

    #[test]
    fn too_costly_a_file_is_refused() {
        let dir = TestDir::new();
        made(&dir);
        let raw = fs::read(dir.key()).unwrap();
        // The cost ends the second line: "-> scrypt <salt> <log_n>".
        let second = raw.iter().position(|b| *b == b'\n').unwrap() + 1;
        let end = second + raw[second..].iter().position(|b| *b == b'\n').unwrap();
        assert_eq!(&raw[end - 2..end], b" 2");
        let mut costly = raw[..end - 1].to_vec();
        costly.extend_from_slice(b"21");
        costly.extend_from_slice(&raw[end..]);
        fs::write(dir.key(), costly).unwrap();
        let error = open(&dir.key(), &pass("correct horse")).unwrap_err();
        assert!(matches!(error, KeyFileError::TooCostly), "{error:?}");
    }

    #[test]
    fn create_replaces_nothing() {
        let dir = TestDir::new();
        let key = DataKey::generate().unwrap();
        let p = pass("p");
        fs::write(dir.key(), b"mine").unwrap();
        assert!(matches!(
            create(&dir.key(), &p, &key, LOW),
            Err(KeyFileError::Exists)
        ));
        assert_eq!(fs::read(dir.key()).unwrap(), b"mine");
        fs::remove_file(dir.key()).unwrap();
        fs::write(dir.0.join("clipstore.key.new"), b"left over").unwrap();
        assert!(matches!(
            create(&dir.key(), &p, &key, LOW),
            Err(KeyFileError::Exists)
        ));
        assert_eq!(dir.names(), ["clipstore.key.new"]);
        assert_eq!(
            fs::read(dir.0.join("clipstore.key.new")).unwrap(),
            b"left over"
        );
    }

    #[test]
    fn changed_passphrase_keeps_the_data_key() {
        let dir = TestDir::new();
        let key = made(&dir);
        // Left by a change that was cut off; the next one must still work.
        fs::write(dir.0.join("clipstore.key.new"), b"left over").unwrap();
        change_passphrase(&dir.key(), &pass("correct horse"), &pass("battery"), LOW).unwrap();
        assert!(matches!(
            open(&dir.key(), &pass("correct horse")),
            Err(KeyFileError::WrongPassphrase)
        ));
        let back = open(&dir.key(), &pass("battery")).unwrap();
        assert_eq!(back.expose(), key.expose());
        assert_eq!(dir.names(), ["clipstore.key"]);
    }

    #[test]
    fn a_folder_that_cannot_be_synced_after_the_rename_is_no_failure() {
        let changed = TestDir::new();
        let key = made(&changed);
        let created = TestDir::new();
        SYNC_FAILS.set(true);
        let change = change_passphrase(
            &changed.key(),
            &pass("correct horse"),
            &pass("battery"),
            LOW,
        );
        let create = create(&created.key(), &pass("correct horse"), &key, LOW);
        SYNC_FAILS.set(false);
        change.unwrap();
        create.unwrap();
        for (dir, passphrase) in [(&changed, "battery"), (&created, "correct horse")] {
            let back = open(&dir.key(), &pass(passphrase)).unwrap();
            assert_eq!(back.expose(), key.expose());
            assert_eq!(dir.names(), ["clipstore.key"]);
        }
    }

    #[test]
    fn messages_carry_no_secret() {
        let dir = TestDir::new();
        made(&dir);
        let error = open(&dir.key(), &pass("hunter2")).unwrap_err();
        assert_eq!(error.to_string(), "wrong passphrase");
        assert!(!format!("{error:?}").contains("hunter2"));
    }
}
