//! Capture-only owner and sequence checks. No policy applies to clipboard restore.
use std::sync::Arc;

#[cfg(any(windows, test))]
use clipmonger_platform::types::Error;

/// Live denylist, or None when configuration could not be read.
pub type CapturePolicy = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;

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
