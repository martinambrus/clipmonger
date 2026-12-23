//! The list of programs never recorded, as the native monitors see it.

use std::sync::{Arc, PoisonError, RwLock};

/// Shared by the daemon and the backends, so that a change applies to the
/// next copy. It always holds the last list that was set.
#[derive(Debug, Clone, Default)]
pub struct SharedDenylist(Arc<RwLock<Vec<String>>>);

impl SharedDenylist {
    /// Replace the list for every holder.
    pub fn set(&self, list: Vec<String>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = list;
    }

    /// The list as it is now.
    #[must_use]
    pub fn get(&self) -> Vec<String> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl From<Vec<String>> for SharedDenylist {
    fn from(list: Vec<String>) -> Self {
        Self(Arc::new(RwLock::new(list)))
    }
}
