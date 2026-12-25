//! The system keychain as an optional holder of the data key. The key file and
//! the passphrase always work without it, so every failure here only means
//! that the passphrase is asked for.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use clipmonger_core::key_file::DataKey;
use sha2::{Digest as _, Sha256};

const SERVICE: &str = "Clipmonger";

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeychainError {
    #[error("the system keychain is not available")]
    Unavailable,
    #[error("the system keychain holds no usable key")]
    Damaged,
}

pub type Result<T> = std::result::Result<T, KeychainError>;

/// Calls block, possibly on a prompt of the system: keep them off async and
/// interface threads.
pub trait Keychain {
    /// The stored key, `None` when there is none.
    ///
    /// # Errors
    /// See [`KeychainError`].
    fn load(&self) -> Result<Option<DataKey>>;
    /// # Errors
    /// See [`KeychainError`].
    fn store(&self, key: &DataKey) -> Result<()>;
    /// Removing a key that is not there succeeds.
    ///
    /// # Errors
    /// See [`KeychainError`].
    fn remove(&self) -> Result<()>;
}

/// Secret Service, macOS Keychain or Windows Credential Manager.
pub struct SystemKeychain {
    account: String,
}

impl SystemKeychain {
    /// The entry of one profile.
    ///
    /// # Errors
    /// Returns why the profile's path cannot be resolved.
    pub fn new(profile: &Path) -> std::io::Result<Self> {
        Ok(Self {
            account: account(profile)?,
        })
    }
}

/// One entry per profile, so that profiles never read each other's key.
fn account(profile: &Path) -> std::io::Result<String> {
    let path = profile.canonicalize()?;
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    let mut account = String::from("history-key-");
    for byte in &digest[..16] {
        let _ = write!(account, "{byte:02x}");
    }
    Ok(account)
}

/// `None` when there is no entry. The keychain's own error is dropped, since
/// some of its kinds carry the secret.
fn found<T>(result: keyring::Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err(KeychainError::Unavailable),
    }
}

impl SystemKeychain {
    /// Run `call` on the profile's entry, on a thread of its own: keyring
    /// blocks, and on Linux it panics inside an async runtime.
    fn on_thread<T: Send + 'static>(
        &self,
        call: impl FnOnce(&keyring::Entry) -> keyring::Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        let account = self.account.clone();
        std::thread::Builder::new()
            .name("keychain".to_string())
            .spawn(move || {
                found(keyring::Entry::new(SERVICE, &account).and_then(|entry| call(&entry)))
            })
            .map_err(|_| KeychainError::Unavailable)?
            .join()
            .map_err(|_| KeychainError::Unavailable)?
    }
}

impl Keychain for SystemKeychain {
    fn load(&self) -> Result<Option<DataKey>> {
        match self.on_thread(keyring::Entry::get_secret)? {
            None => Ok(None),
            Some(secret) => DataKey::from_vec(secret)
                .map(Some)
                .ok_or(KeychainError::Damaged),
        }
    }

    fn store(&self, key: &DataKey) -> Result<()> {
        let key = copy(key);
        self.on_thread(move |entry| entry.set_secret(key.expose()))?
            .ok_or(KeychainError::Unavailable)
    }

    fn remove(&self) -> Result<()> {
        self.on_thread(keyring::Entry::delete_credential)?;
        Ok(())
    }
}

/// A keychain in memory, for tests.
#[derive(Default)]
pub struct MemoryKeychain(Mutex<Option<DataKey>>);

impl Keychain for MemoryKeychain {
    fn load(&self) -> Result<Option<DataKey>> {
        Ok(self.entry()?.as_ref().map(copy))
    }

    fn store(&self, key: &DataKey) -> Result<()> {
        *self.entry()? = Some(copy(key));
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        *self.entry()? = None;
        Ok(())
    }
}

impl MemoryKeychain {
    fn entry(&self) -> Result<MutexGuard<'_, Option<DataKey>>> {
        self.0.lock().map_err(|_| KeychainError::Unavailable)
    }
}

fn copy(key: &DataKey) -> DataKey {
    DataKey::from_vec(key.expose().to_vec()).expect("a key has a key's length")
}

// SystemKeychain itself is never called here: it is the user's real keychain.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_keychain_stores_and_removes() {
        let keychain = MemoryKeychain::default();
        assert!(keychain.load().unwrap().is_none());
        keychain.remove().unwrap();
        let key = DataKey::generate().unwrap();
        keychain.store(&key).unwrap();
        assert_eq!(keychain.load().unwrap().unwrap().expose(), key.expose());
        let second = DataKey::generate().unwrap();
        keychain.store(&second).unwrap();
        assert_eq!(keychain.load().unwrap().unwrap().expose(), second.expose());
        keychain.remove().unwrap();
        assert!(keychain.load().unwrap().is_none());
    }

    #[test]
    fn each_profile_has_its_own_account() {
        let here = std::env::temp_dir();
        let name = account(&here).unwrap();
        let hex = name.strip_prefix("history-key-").unwrap();
        assert_eq!(hex.len(), 32);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
        // Another spelling of the same folder is the same profile.
        assert_eq!(account(&here.join(".")).unwrap(), name);
        assert_ne!(account(here.parent().unwrap()).unwrap(), name);
        assert!(account(&here.join("cm-no-such-profile")).is_err());
    }

    #[test]
    fn no_entry_is_not_a_failure() {
        assert_eq!(found(Ok(1)), Ok(Some(1)));
        assert_eq!(found::<u8>(Err(keyring::Error::NoEntry)), Ok(None));
        let failure = keyring::Error::PlatformFailure("secret detail".into());
        assert_eq!(found::<u8>(Err(failure)), Err(KeychainError::Unavailable));
        let encoding = keyring::Error::BadEncoding(vec![7; 32]);
        let error = found::<u8>(Err(encoding)).unwrap_err();
        assert!(!format!("{error} {error:?}").contains('7'));
    }
}
