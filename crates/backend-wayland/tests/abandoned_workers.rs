//! Workers given up on while a compositor stays silent are limited.
//!
//! Exactly one test lives in this binary: it points `WAYLAND_DISPLAY` at
//! its own socket, which is process-global.
#![cfg(unix)]

use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clipmonger_backend_wayland::WlTransfer;
use clipmonger_platform::traits::ClipboardTransfer as _;
use clipmonger_platform::types::{Error, Result};

/// Clients kept open and unanswered; `None` once the server has gone on to
/// hang up on every client.
type Held = Arc<Mutex<Option<Vec<UnixStream>>>>;

fn refused_at_the_limit(outcome: &Result<Vec<String>>) -> bool {
    matches!(outcome, Err(Error::Unavailable(why)) if why.contains("too many"))
}

#[test]
fn abandoned_workers_are_limited_until_the_compositor_answers() {
    let dir = std::env::temp_dir().join(format!("cm-abandoned-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("wayland-silent");
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let held: Held = Arc::new(Mutex::new(Some(Vec::new())));
    let server = Arc::clone(&held);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Some(held) = server.lock().unwrap().as_mut() {
                held.push(stream);
            }
        }
    });
    std::env::remove_var("WAYLAND_SOCKET");
    std::env::set_var("WAYLAND_DISPLAY", &socket);
    let transfer = WlTransfer::connect().expect("connecting needs no reply");

    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..4).map(|_| scope.spawn(|| transfer.formats())).collect();
        for call in calls {
            let outcome = call.join().unwrap();
            assert!(matches!(outcome, Err(Error::Timeout(_))), "{outcome:?}");
        }
    });

    let started = Instant::now();
    let read = transfer.formats();
    let write = transfer.write(&[("text/plain".to_string(), b"text".to_vec())]);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert!(refused_at_the_limit(&read), "{read:?}");
    assert!(
        matches!(&write, Err(Error::Unavailable(why)) if why.contains("too many")),
        "{write:?}"
    );
    assert_eq!(transfer.unchanged_indicator(), None);

    // The server goes on: the blocked workers finish and free their places.
    held.lock().unwrap().take();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut outcome = transfer.formats();
    while refused_at_the_limit(&outcome) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        outcome = transfer.formats();
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!refused_at_the_limit(&outcome), "{outcome:?}");
}
