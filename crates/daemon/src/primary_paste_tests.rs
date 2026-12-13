//! Private Xvfb: the real cached engine, monitor and daemon capture boundary.
use super::*;
use clipmonger_backend_x11::{MonitorOpts, X11Monitor, X11Paste, X11Transfer};
use clipmonger_platform::paste_policy::PasteMethod;
use clipmonger_platform::traits::ClipboardMonitor;
use clipmonger_platform::types::{
    AppId, CaptureOrigin, PasteTarget, PlatformHandle, SubscribeKind,
};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, WindowClass};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn real_primary_restore_events_never_enter_history_during_the_paste_window() {
    let Some((_server, display)) = private_server() else {
        return;
    };
    let (_conn, window) = scratch_window(&display);
    let primary = X11Transfer::connect_primary(Some(&display)).unwrap();
    primary
        .write(&[(
            "text/plain;charset=utf-8".into(),
            b"previous selected text".to_vec(),
        )])
        .unwrap();
    let mut monitor = primary_monitor(&display);
    let dir = std::env::temp_dir().join(format!("cm-primary-window-{}", uuid::Uuid::now_v7()));
    let state = DaemonState::new(Store::open(&dir).unwrap());
    let mut cfg = clipmonger_core::Config::default();
    cfg.monitor.capture_primary = true;
    cfg.popup.restore_clipboard = true;
    cfg.monitor.primary_debounce_ms = 1000;
    state.set_config(cfg);
    let target = PasteTarget {
        app: AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(window)),
        captured_ms: now_ms(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped = stop.clone();
    let worker = std::thread::spawn(move || {
        while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
            for event in monitor.poll(Duration::from_millis(20)).unwrap() {
                tx.send(event).unwrap();
            }
        }
    });
    let clip = [(
        "text/plain;charset=utf-8".into(),
        b"picked clipboard text".to_vec(),
    )];
    state
        .deliver_x11_resolved_with_factory(
            uuid::Uuid::now_v7(),
            &target,
            &clip,
            PasteMethod::ShiftInsert,
            || Ok(Box::new(X11Paste::connect(Some(&display))?)),
        )
        .unwrap();
    let transfer = X11Transfer::connect(Some(&display)).unwrap();
    let mut accepted = Vec::new();
    for _ in 0..2 {
        let event = rx
            .recv_timeout(Duration::from_secs(4))
            .expect("temp and restore PRIMARY events");
        assert_eq!(event.origin, CaptureOrigin::Primary);
        // Both delayed reads now see the restored bytes, reproducing the ordering race.
        accepted.push(
            state
                .capture_event("x11", &event, &transfer, |_| {})
                .unwrap(),
        );
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    worker.join().unwrap();
    assert_eq!(
        accepted,
        [false, false],
        "neither delayed restore observation belongs in history"
    );
    std::thread::sleep(Duration::from_millis(600));
    let event = clipmonger_platform::types::CaptureEvent {
        origin: CaptureOrigin::Primary,
        sensitive: false,
        native_sequence: None,
        offers: vec![clipmonger_platform::types::FormatOffer {
            mime: "text/plain;charset=utf-8".into(),
            bytes_hint: None,
        }],
        initial: false,
        source_apps: Vec::new(),
        selection_indicator: None,
    };
    primary
        .write(&[(
            "text/plain;charset=utf-8".into(),
            b"new user selection".to_vec(),
        )])
        .unwrap();
    assert!(
        state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap(),
        "user selections resume after debounce plus margin"
    );
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

fn private_server() -> Option<(Server, String)> {
    let child = match Command::new("Xvfb")
        .args([
            "-displayfd",
            "1",
            "-screen",
            "0",
            "640x480x24",
            "-nolisten",
            "tcp",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(reason) => {
            eprintln!("SKIP ALL (primary paste): {reason}");
            return None;
        }
    };
    let mut server = Server(child);
    let mut number = String::new();
    let output = server.0.stdout.take().unwrap();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = BufReader::new(output)
            .read_line(&mut number)
            .map(|_| number);
        let _ = ready_tx.send(result);
    });
    let number = match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(number)) if !number.trim().is_empty() => number,
        result => {
            eprintln!("SKIP ALL (primary paste): Xvfb startup failed: {result:?}");
            return None;
        }
    };
    let display = format!(":{}", number.trim());
    Some((server, display))
}

fn scratch_window(display: &str) -> (x11rb::rust_connection::RustConnection, u32) {
    let (conn, screen) = x11rb::connect(Some(display)).unwrap();
    let window = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        conn.setup().roots[screen].root,
        0,
        0,
        64,
        64,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(window).unwrap().check().unwrap();
    (conn, window)
}

fn primary_monitor(display: &str) -> X11Monitor {
    let mut monitor = X11Monitor::connect(
        Some(display),
        MonitorOpts {
            capture_primary: true,
            debounce_ms: 1000,
            denylist: vec![],
            max_bytes: 64 << 20,
        },
    )
    .unwrap();
    monitor.subscribe(&[SubscribeKind::Primary]).unwrap();
    // Drain the subscription snapshot before starting the paste.
    let until = Instant::now() + Duration::from_millis(1150);
    while Instant::now() < until {
        monitor.poll(Duration::from_millis(50)).unwrap();
    }
    monitor
}
