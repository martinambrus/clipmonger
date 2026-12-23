//! A compositor that accepts connections and never answers.
//!
//! Exactly one test lives in this binary: it points `WAYLAND_DISPLAY` at
//! its own socket, which is process-global.
#![cfg(unix)]

use std::os::unix::net::UnixListener;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use clipmonger_backend_wayland::{WlMonitor, WlMonitorOpts, WlTransfer};
use clipmonger_platform::traits::ClipboardTransfer as _;
use clipmonger_platform::types::Error;

#[test]
fn a_silent_compositor_fails_monitor_connect_and_transfers_in_time() {
    let dir = std::env::temp_dir().join(format!("cm-stalled-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("wayland-stalled");
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        // Keep every client open so that none of them sees an EOF.
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            held.push(stream);
        }
    });
    std::env::remove_var("WAYLAND_SOCKET");
    std::env::set_var("WAYLAND_DISPLAY", &socket);
    let transfer = Arc::new(WlTransfer::connect().expect("connecting needs no reply"));

    let started = Instant::now();
    let (send_monitor, monitor) = mpsc::channel();
    std::thread::spawn(move || {
        let outcome = WlMonitor::connect(WlMonitorOpts {
            primary: false,
            debounce_ms: 500,
            min_len: 3,
            capture_primary: false,
        });
        let _ = send_monitor.send(outcome.map(drop));
    });
    let (send_write, write) = mpsc::channel();
    let writer = Arc::clone(&transfer);
    std::thread::spawn(move || {
        let outcome = writer.write(&[("text/plain".to_string(), b"text".to_vec())]);
        let _ = send_write.send((outcome, writer.unchanged_indicator()));
    });
    let (send_clear, clear) = mpsc::channel();
    let clearer = Arc::clone(&transfer);
    std::thread::spawn(move || {
        let _ = send_clear.send(clearer.clear_primary());
    });
    let (send_formats, formats) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send_formats.send(transfer.formats());
    });

    let left = |budget: u64| Duration::from_secs(budget).saturating_sub(started.elapsed());
    let formats = formats.recv_timeout(left(8));
    let monitor = monitor.recv_timeout(left(10));
    let write = write.recv_timeout(left(11));
    let clear = clear.recv_timeout(left(12));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        matches!(monitor, Ok(Err(_))) && matches!(formats, Ok(Err(_))),
        "monitor connect: {monitor:?}; formats: {formats:?}"
    );
    // A write that was given up on is a failure and leaves no indicator.
    assert!(
        matches!(write, Ok((Err(Error::Timeout(_)), None)))
            && matches!(clear, Ok(Err(Error::Timeout(_)))),
        "write: {write:?}; clear: {clear:?}"
    );
}
