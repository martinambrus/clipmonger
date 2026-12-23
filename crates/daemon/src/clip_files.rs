//! Looking, at capture, at what a copied file list names.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use clipmonger_core::store::Store;
use clipmonger_core::uri_search::file_list;
use uuid::Uuid;

/// Capture waits no longer than this for a slow or hung file system.
const LOOK_WAIT: Duration = Duration::from_millis(200);
/// Looks that may still be hanging before no more are started.
const MAX_LOOKS: usize = 4;
static LOOKS: AtomicUsize = AtomicUsize::new(0);

/// Record a stored clip's file count and whether it is one folder.
pub(super) fn record(store: &Store, id: Uuid, payloads: &[(String, Vec<u8>)]) {
    let Some(list) = payloads
        .iter()
        .find(|(mime, _)| mime == "text/uri-list")
        .and_then(|(_, bytes)| file_list(bytes, cfg!(windows)))
    else {
        return;
    };
    let folder = list
        .local
        .is_some_and(|path| within(LOOK_WAIT, move || is_folder(&path)));
    // Without the record the row only loses its folder icon.
    let _ = store.set_clip_files(id, list.entries, folder);
}

fn is_folder(path: &str) -> bool {
    // A Windows link may lead to another computer, so none is followed there.
    #[cfg(windows)]
    let found = std::fs::symlink_metadata(path);
    #[cfg(not(windows))]
    let found = std::fs::metadata(path);
    found.is_ok_and(|found| found.is_dir())
}

/// The answer of `look`, or `false` when it does not come in `wait`.
fn within(wait: Duration, look: impl FnOnce() -> bool + Send + 'static) -> bool {
    if LOOKS.fetch_add(1, Ordering::SeqCst) >= MAX_LOOKS {
        LOOKS.fetch_sub(1, Ordering::SeqCst);
        return false;
    }
    let (answer, answered) = mpsc::sync_channel(1);
    let started = std::thread::Builder::new()
        .name("file-look".into())
        .spawn(move || {
            let found = look();
            LOOKS.fetch_sub(1, Ordering::SeqCst);
            let _ = answer.send(found);
        });
    if started.is_err() {
        LOOKS.fetch_sub(1, Ordering::SeqCst);
        return false;
    }
    answered.recv_timeout(wait).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hung_look_does_not_hold_up_capture() {
        let (release, held) = mpsc::channel::<()>();
        let started = std::time::Instant::now();
        assert!(!within(Duration::from_millis(50), move || held
            .recv()
            .is_err()));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(release);
    }
}
