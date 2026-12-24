//! Ctrl+C while an export or import runs. The first one asks the command to
//! stop, so that it can cancel its job and remove its temporary files; the
//! second ends it at once.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::Duration;

/// The exit code of a command that Ctrl+C stopped.
pub(crate) const EXIT_CODE: u8 = 130;

static ASKED: AtomicBool = AtomicBool::new(false);

/// Whether the command was asked to stop.
pub(crate) fn asked() -> bool {
    ASKED.load(Ordering::Relaxed)
}

/// Take over Ctrl+C from here on. Where that cannot be done it keeps ending
/// the process.
pub(crate) fn watch() {
    let (ready, is_ready) = channel();
    std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        runtime.block_on(async move {
            #[cfg(unix)]
            let signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
            #[cfg(windows)]
            let signal = tokio::signal::windows::ctrl_c();
            let Ok(mut signal) = signal else {
                return;
            };
            let _ = ready.send(());
            while signal.recv().await.is_some() {
                if ASKED.swap(true, Ordering::Relaxed) {
                    std::process::exit(EXIT_CODE.into());
                }
                eprintln!(
                    "\n{}",
                    clipmonger_core::i18n::messages::text("cli.stopping")
                );
            }
        });
    });
    // Fails when the thread gave up, which leaves Ctrl+C as it was.
    let _ = is_ready.recv();
}

/// The result of `work`, which may block for as long as a pipe does, or
/// `None` when the command is asked to stop first. The work is then left
/// behind for the end of the process.
pub(crate) fn unless_asked<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (done, result) = channel();
    let worker = std::thread::spawn(move || {
        let _ = done.send(work());
    });
    while !asked() {
        match result.recv_timeout(Duration::from_millis(50)) {
            Ok(value) => return Some(value),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if let Err(panic) = worker.join() {
                    std::panic::resume_unwind(panic);
                }
                break;
            }
        }
    }
    None
}
