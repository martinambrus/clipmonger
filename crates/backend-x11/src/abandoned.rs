//! Workers given up on while still blocked on a server that does not answer.
//! `x11rb` cannot interrupt a connection that is still being set up, so their
//! number per display is limited instead.

use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;

use clipmonger_platform::types::{Error, Result};

/// New workers for a display are refused while this many are still blocked.
const MAX_ABANDONED: usize = 4;

static ABANDONED: Mutex<Vec<(Option<String>, JoinHandle<()>)>> = Mutex::new(Vec::new());

/// Whether another worker for `display` may be started.
pub(crate) fn admit(display: Option<&str>) -> Result<()> {
    let mut workers = ABANDONED.lock().unwrap_or_else(PoisonError::into_inner);
    workers.retain(|(_, worker)| !worker.is_finished());
    let blocked = workers
        .iter()
        .filter(|(name, _)| name.as_deref() == display)
        .count();
    if blocked < MAX_ABANDONED {
        Ok(())
    } else {
        Err(Error::Unavailable(
            "x11 server not answering: too many workers still waiting".to_string(),
        ))
    }
}

/// Count `worker`, which its caller no longer waits for, until it finishes.
pub(crate) fn abandon(display: Option<String>, worker: JoinHandle<()>) {
    ABANDONED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((display, worker));
}
