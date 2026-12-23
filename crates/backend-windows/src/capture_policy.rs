//! Capture-only owner and sequence checks. No policy applies to clipboard restore.
use std::sync::Arc;
#[cfg(any(windows, test))]
use std::sync::{Mutex, MutexGuard, PoisonError};
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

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
    held: Mutex<Option<Held>>,
    /// The last number whose owner was seen as it changed, and that owner.
    noted: Mutex<Option<(u32, u32)>>,
}

#[cfg(any(windows, test))]
struct Held {
    refusal: Refusal,
    /// When its program was last seen running.
    ran: Option<Instant>,
    /// A new number has been taken for this copy.
    renumbered: bool,
}

#[cfg(any(windows, test))]
impl Held {
    fn check(&mut self) {
        if self
            .refusal
            .owner
            .as_ref()
            .is_some_and(|(_, running)| running())
        {
            self.ran = Some(Instant::now());
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) struct Refusal {
    pub sequence: u32,
    /// The owner's process id and whether that process is still running.
    pub owner: Option<(u32, Box<dyn Fn() -> bool + Send>)>,
    /// Ids of the formats it offered.
    pub formats: Vec<u32>,
    pub ignored_app: bool,
}

/// A clipboard without a readable owner, possibly the refused program's last
/// write.
#[cfg(any(windows, test))]
pub(crate) struct Ownerless<'a> {
    pub owner_pid: Option<u32>,
    pub formats: &'a [u32],
    pub from_ole: bool,
}

/// How long after its program was last seen running an OLE flush is still
/// believed to be its own: the longest the monitor waits between two polls
/// (5 s) and a second for handling what a poll returned.
#[cfg(any(windows, test))]
pub(crate) const EXIT_WINDOW: Duration = Duration::from_secs(6);

#[cfg(any(windows, test))]
impl RefusedCopy {
    /// The one the monitor and the live clipboard of this process share.
    #[cfg(windows)]
    pub(crate) fn shared() -> Self {
        static SHARED: std::sync::OnceLock<RefusedCopy> = std::sync::OnceLock::new();
        SHARED.get_or_init(Self::default).clone()
    }

    fn lock(&self) -> MutexGuard<'_, Option<Held>> {
        self.0.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn noted(&self) -> MutexGuard<'_, Option<(u32, u32)>> {
        self.0.noted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn refuse(&self, refusal: Refusal) {
        let mut held = Held {
            refusal,
            ran: None,
            renumbered: false,
        };
        held.check();
        *self.lock() = Some(held);
    }

    pub(crate) fn forget(&self) {
        *self.lock() = None;
    }

    /// Whether the copy numbered `sequence` is the refused one.
    pub(crate) fn holds(&self, sequence: u32) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|held| held.refusal.sequence == sequence)
    }

    /// Look whether the refused program is still running.
    pub(crate) fn check(&self) {
        if let Some(held) = self.lock().as_mut() {
            held.check();
        }
    }

    /// The process that owned the clipboard at number `sequence`, seen as it
    /// changed. A program flushing its copy as it closes is gone a moment
    /// later.
    pub(crate) fn note_owner(&self, sequence: u32, pid: u32) {
        let mut noted = self.noted();
        if noted.is_none_or(|(number, _)| number != sequence) {
            *noted = Some((sequence, pid));
        }
    }

    /// As if the refused program had last been seen running `by` earlier.
    #[cfg(test)]
    pub(crate) fn age(&self, by: Duration) {
        if let Some(held) = self.lock().as_mut() {
            held.ran = held.ran.and_then(|at| at.checked_sub(by));
        }
    }

    /// `ignored_app` of the refused copy when the clipboard still is that
    /// copy. `ownerless` is `None` when the owner can be named.
    ///
    /// A new number without an owner is the refused program writing its copy
    /// out as it closes when it offers nothing new and the owner, now or as
    /// noted at that number, is that process. With no owner ever seen it must
    /// be an OLE flush: the first new number of a copy OLE wrote, while the
    /// program runs or just ran. Anything else is a new copy and ends the
    /// memory.
    pub(crate) fn still(&self, sequence: u32, ownerless: Option<Ownerless<'_>>) -> Option<bool> {
        let mut memory = self.lock();
        let held = memory.as_mut()?;
        if held.refusal.sequence == sequence {
            return Some(held.refusal.ignored_app);
        }
        if let Some(copy) = ownerless {
            // Emptied: nothing to store, and a flush may still follow.
            if copy.formats.is_empty() {
                return None;
            }
            held.check();
            let offers_nothing_new = copy
                .formats
                .iter()
                .all(|id| held.refusal.formats.contains(id));
            let seen = copy.owner_pid.or_else(|| {
                self.noted()
                    .filter(|(number, _)| *number == sequence)
                    .map(|(_, pid)| pid)
            });
            let by_the_refused = held.refusal.owner.as_ref().is_some_and(|(pid, _)| {
                if let Some(seen) = seen {
                    return seen == *pid;
                }
                // Nothing new is offered, so OLE wrote the refused copy too.
                copy.from_ole
                    && !held.renumbered
                    && held.ran.is_some_and(|at| at.elapsed() <= EXIT_WINDOW)
            });
            if offers_nothing_new && by_the_refused {
                held.refusal.sequence = sequence;
                held.renumbered = true;
                return Some(held.refusal.ignored_app);
            }
        }
        *memory = None;
        None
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
