//! A typed passphrase: never printed, and overwritten when dropped.

use clipmonger_ipc::secret::wipe_string;

/// The longest passphrase the service takes, in characters.
pub const PASSPHRASE_CHARS: usize = 1024;

pub struct Secret(String);

impl Secret {
    /// Empty, with room for the longest passphrase: a text field that grows
    /// its buffer would leave copies of it behind.
    #[must_use]
    pub fn new() -> Self {
        Self(String::with_capacity(PASSPHRASE_CHARS * 4))
    }

    /// The buffer a password field edits.
    pub fn buffer(&mut self) -> &mut String {
        &mut self.0
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Hand the typed text on, without copying it, and start empty.
    #[must_use]
    pub fn take(&mut self) -> Self {
        std::mem::take(self)
    }

    pub fn clear(&mut self) {
        wipe_string(&mut self.0);
    }
}

impl Default for Secret {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for Secret {
    fn clone(&self) -> Self {
        let mut copy = Self::new();
        copy.0.push_str(&self.0);
        copy
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for Secret {}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.clear();
    }
}
