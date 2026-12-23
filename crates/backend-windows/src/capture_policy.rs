//! Capture-only owner and sequence checks. No policy applies to clipboard restore.
use std::sync::Arc;
#[cfg(any(windows, test))]
use std::sync::{Mutex, MutexGuard, PoisonError};

#[cfg(any(windows, test))]
use clipmonger_platform::types::Error;

/// Live denylist, or None when configuration could not be read.
pub type CapturePolicy = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;

/// The copy that was last refused. It stays refused until somebody copies
/// again: its program closing or leaving the denylist does not change that.
#[cfg(any(windows, test))]
#[derive(Clone, Default)]
pub(crate) struct RefusedCopy(Arc<Memory>);

#[cfg(any(windows, test))]
#[derive(Default)]
struct Memory {
    held: Mutex<Option<Refusal>>,
    /// The last number whose owner was seen as it changed, and that owner.
    noted: Mutex<Option<(u32, u32)>>,
}

#[cfg(any(windows, test))]
pub(crate) struct Refusal {
    pub sequence: u32,
    pub owner_pid: Option<u32>,
    /// Ids of the formats it offered.
    pub formats: Vec<u32>,
    pub ignored_app: bool,
    /// The ignore list refused it, not only a mark on that one copy.
    pub by_list: bool,
}

#[cfg(any(windows, test))]
impl RefusedCopy {
    /// The one the monitor and the live clipboard of this process share.
    #[cfg(windows)]
    pub(crate) fn shared() -> Self {
        static SHARED: std::sync::OnceLock<RefusedCopy> = std::sync::OnceLock::new();
        SHARED.get_or_init(Self::default).clone()
    }

    fn lock(&self) -> MutexGuard<'_, Option<Refusal>> {
        self.0.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn noted(&self) -> MutexGuard<'_, Option<(u32, u32)>> {
        self.0.noted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn refuse(&self, refusal: Refusal) {
        *self.lock() = Some(refusal);
    }

    pub(crate) fn forget(&self) {
        *self.lock() = None;
    }

    /// Whether the copy numbered `sequence` is the refused one.
    pub(crate) fn holds(&self, sequence: u32) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|held| held.sequence == sequence)
    }

    /// The process that owned the clipboard at number `sequence`, seen as it
    /// changed. A program that copies and closes is gone a moment later.
    pub(crate) fn note_owner(&self, sequence: u32, pid: u32) {
        let mut noted = self.noted();
        if noted.is_none_or(|(number, _)| number != sequence) {
            *noted = Some((sequence, pid));
        }
    }

    /// `ignored_app` of the refused copy when the clipboard still is that
    /// copy. `formats` are those listed now. `owner_named` says the owner's
    /// program can be told, and then admission judges a new copy of its own.
    ///
    /// A new copy empties the clipboard and then sets each format, moving the
    /// number by more than it lists. A smaller step with nothing new on offer
    /// is the same copy being written out, as OLE does when its program
    /// closes. After a larger step the copy is refused only when its owner,
    /// present or noted at that number, is the refused process. Anything else
    /// ends the memory.
    pub(crate) fn still(
        &self,
        sequence: u32,
        formats: &[u32],
        owner_named: bool,
        owner_pid: Option<u32>,
    ) -> Option<bool> {
        let mut memory = self.lock();
        let held = memory.as_mut()?;
        if held.sequence == sequence {
            return Some(held.ignored_app);
        }
        // Emptied: nothing to store.
        if formats.is_empty() {
            return None;
        }
        let moved = sequence.wrapping_sub(held.sequence);
        let not_emptied = usize::try_from(moved).is_ok_and(|moved| moved <= formats.len())
            && formats.iter().all(|id| held.formats.contains(id));
        if !not_emptied {
            let seen = owner_pid.or_else(|| {
                self.noted()
                    .filter(|(number, _)| *number == sequence)
                    .map(|(_, pid)| pid)
            });
            if owner_named || !held.by_list || held.owner_pid.is_none() || seen != held.owner_pid {
                *memory = None;
                return None;
            }
            held.formats = formats.to_vec();
        }
        held.sequence = sequence;
        Some(held.ignored_app)
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    Allow,
    OwnerDenied,
    Stale,
}

#[cfg(any(windows, test))]
pub(crate) fn admission(
    expected: Option<u32>,
    actual: Option<u32>,
    owner: Option<&str>,
    entries: Option<&[String]>,
) -> Admission {
    if expected.is_none() || actual != expected {
        return Admission::Stale;
    }
    let Some(entries) = entries else {
        return Admission::OwnerDenied;
    };
    let Some(owner) = owner else {
        return Admission::Allow;
    };
    let entries: Vec<String> = entries
        .iter()
        .map(|entry| entry.trim().to_string())
        .collect();
    if clipmonger_platform::paste_policy::program_matches(&[owner], &entries) {
        Admission::OwnerDenied
    } else {
        Admission::Allow
    }
}

/// Why a read was refused. `listed`: the denylist was readable.
#[cfg(any(windows, test))]
pub(crate) fn read_error(denied: &Admission, listed: bool) -> Error {
    match denied {
        Admission::OwnerDenied if listed => Error::CaptureAppExcluded,
        Admission::OwnerDenied => Error::CaptureExcluded,
        Admission::Allow | Admission::Stale => Error::CaptureChanged,
    }
}

/// Gate the actual byte-producing operation after the caller opens the clipboard.
#[cfg(any(windows, test))]
pub(crate) fn guarded<T>(
    expected: Option<u32>,
    actual: Option<u32>,
    owner: Option<&str>,
    entries: Option<&[String]>,
    read: impl FnOnce() -> T,
) -> Result<T, Admission> {
    match admission(expected, actual, owner, entries) {
        Admission::Allow => Ok(read()),
        denied => Err(denied),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocked_or_changed_clipboard_never_calls_reader() {
        let reads = std::cell::Cell::new(0);
        let entries = vec!["secret.exe".to_string()];
        for (seq, owner) in [(7, "SECRET.EXE"), (8, "safe.exe")] {
            let result = guarded(Some(7), Some(seq), Some(owner), Some(&entries), || {
                reads.set(reads.get() + 1);
            });
            assert!(result.is_err());
        }
        assert_eq!(reads.get(), 0);
        assert!(
            guarded(Some(7), Some(7), Some("safe.exe"), Some(&entries), || reads
                .set(reads.get() + 1))
            .is_ok()
        );
        assert_eq!(reads.get(), 1);
    }
    #[test]
    fn a_read_refused_by_the_denylist_says_so() {
        let denied = Admission::OwnerDenied;
        assert!(matches!(
            read_error(&denied, true),
            Error::CaptureAppExcluded
        ));
        // An unreadable config is no ignore list.
        assert!(matches!(read_error(&denied, false), Error::CaptureExcluded));
        assert!(matches!(
            read_error(&Admission::Stale, true),
            Error::CaptureChanged
        ));
    }
    #[test]
    fn capture_guard_rejects_blocked_owner_and_stale_sequence() {
        let list = vec!["secret.exe".to_string()];
        assert_eq!(
            admission(Some(7), Some(7), Some(r"C:\\Apps\\SECRET.EXE"), Some(&list)),
            Admission::OwnerDenied
        );
        assert_eq!(
            admission(Some(7), Some(8), Some("other.exe"), Some(&list)),
            Admission::Stale
        );
        assert_eq!(
            admission(Some(7), Some(7), None, Some(&list)),
            Admission::Allow
        );
        assert_eq!(
            admission(Some(7), Some(7), None, None),
            Admission::OwnerDenied
        );
    }
}
