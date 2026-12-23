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

pub(crate) struct Server(Child);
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
            false,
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
    let event = clipmonger_platform::types::CaptureEvent {
        ignored_app: false,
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
    assert_capture_resumes(&state, &event, &transfer);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

fn assert_capture_resumes(
    state: &DaemonState,
    event: &clipmonger_platform::types::CaptureEvent,
    transfer: &X11Transfer,
) {
    // The window ends on the daemon's own clock, so retry instead of
    // guessing how long a loaded machine takes to get there.
    let history = || {
        let store = state.store.read().unwrap();
        let store = store.as_ref().unwrap();
        store.list_history(10, 0, true).unwrap().len()
    };
    let before = history();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !state.capture_event("x11", event, transfer, |_| {}).unwrap() {
        assert_eq!(history(), before, "a suppressed selection is not stored");
        assert!(
            std::time::Instant::now() < deadline,
            "user selections resume after debounce plus margin"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(history(), before + 1);
}

pub(crate) fn private_server() -> Option<(Server, String)> {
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
        Err(reason) => return skip_without_xvfb(&reason.to_string()),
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
        result => return skip_without_xvfb(&format!("Xvfb startup failed: {result:?}")),
    };
    let display = format!(":{}", number.trim());
    Some((server, display))
}

/// Skips, unless the run requires Xvfb.
fn skip_without_xvfb(reason: &str) -> Option<(Server, String)> {
    assert!(
        std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
        "required Xvfb unavailable (primary paste): {reason}"
    );
    eprintln!("SKIP ALL (primary paste): {reason}");
    None
}

pub(crate) fn scratch_window(display: &str) -> (x11rb::rust_connection::RustConnection, u32) {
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

#[test]
fn transformed_paste_none_owns_uppercase_clipboard_without_changing_history() {
    // Keep DISPLAY private to a child process so parallel tests cannot use it.
    if std::env::var_os("CM_TRANSFORM_X11_CHILD").is_some() {
        transformed_paste_none_child();
        return;
    }
    let Some((_server, display)) = private_server() else {
        return;
    };
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "primary_paste_tests::transformed_paste_none_owns_uppercase_clipboard_without_changing_history",
            "--nocapture",
        ])
        .env("CM_TRANSFORM_X11_CHILD", "1")
        .env("DISPLAY", &display)
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn transformed_paste_none_child() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use serde_json::json;

    let display = std::env::var("DISPLAY").unwrap();
    let (_conn, window) = scratch_window(&display);
    let dir = std::env::temp_dir().join(format!("cm-transform-x11-{}", uuid::Uuid::now_v7()));
    let mut cfg = clipmonger_core::Config::default();
    cfg.popup.paste_chords = vec![clipmonger_core::config::PasteChord {
        app: "*".into(),
        chord: "none".into(),
    }];
    let state = DaemonState::with_config(Store::open(&dir).unwrap(), cfg);
    state.register_backend("x11", clipmonger_backend_x11::caps(Some(&display)));
    let original = vec![
        ("text/plain".into(), "straße ǆ".as_bytes().to_vec()),
        ("text/html".into(), b"<b>rich</b>".to_vec()),
    ];
    let IngestOutcome::Stored(id) = state
        .ingest_capture_id("test", false, &original, false)
        .unwrap()
    else {
        panic!("stored original")
    };
    let IngestOutcome::Stored(newer) = state
        .ingest_capture_id(
            "test",
            false,
            &[("text/plain".into(), b"newer".to_vec())],
            false,
        )
        .unwrap()
    else {
        panic!("stored newer")
    };
    {
        let store = state.store_read().unwrap();
        let store = store.as_ref().unwrap();
        store.bump_clip(id, 1).unwrap();
        store.bump_clip(newer, 2).unwrap();
    }
    let result = state
        .handle(
            "paste.execute",
            &json!({"clip":id,"transform":"upper","target_hwnd":window}),
        )
        .unwrap();
    assert_eq!(result["copied"], true);
    let reader = X11Transfer::connect(Some(&display)).unwrap();
    let formats = reader.formats().unwrap();
    assert!(
        formats.contains(&"text/plain;charset=utf-8".to_string()),
        "{formats:?}"
    );
    assert!(!formats.contains(&"text/html".to_string()), "{formats:?}");
    let bytes = reader.read("text/plain;charset=utf-8", 1024).unwrap();
    assert_eq!(bytes, "STRASSE Ǆ".as_bytes());
    // What an X11 capture of our write reads, independent of the daemon's own
    // projection: every advertised format with its bytes. That must be
    // recognised as our own write.
    let captured = formats
        .iter()
        .map(|mime| (mime.clone(), reader.read(mime, 1024).unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(captured, [("text/plain;charset=utf-8".to_string(), bytes)]);
    let hash = clipmonger_core::hash::content_hash(&captured);
    assert!(state.self_writes.lock().unwrap().should_suppress_from(
        &hash,
        None,
        state.self_write_now(),
        Some("x11")
    ));
    assert_eq!(
        state
            .store_read()
            .unwrap()
            .as_ref()
            .unwrap()
            .get_clip(id)
            .unwrap()
            .unwrap()
            .1,
        original
    );
    let history = state.handle("history.list", &json!({})).unwrap();
    assert_eq!(history["clips"][0]["id"], id.to_string());
    assert_eq!(history["clips"].as_array().unwrap().len(), 2);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{Affinity, CaptureEvent, FormatOffer, PayloadMap, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

struct Replaced {
    reader: X11Transfer,
    replacement: X11Transfer,
    changed: AtomicBool,
}
impl ClipboardTransfer for Replaced {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> Result<Vec<String>> {
        self.reader.formats()
    }
    fn read(&self, mime: &str, limit: u64) -> Result<Vec<u8>> {
        let bytes = self.reader.read(mime, limit)?;
        if !self.changed.swap(true, Ordering::SeqCst) {
            self.replacement.write(&[
                ("text/plain".into(), b"copy B".to_vec()),
                ("text/html".into(), b"<b>copy B</b>".to_vec()),
            ])?;
        }
        Ok(bytes)
    }
    fn write(&self, _: &PayloadMap) -> Result<()> {
        unreachable!()
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
    fn capture_read_guard(&self, event: &CaptureEvent) -> Result<Option<String>> {
        self.reader.capture_read_guard(event)
    }
    fn capture_read_guard_after(
        &self,
        event: &CaptureEvent,
        before: &str,
    ) -> Result<Option<String>> {
        self.reader.capture_read_guard_after(event, before)
    }
}

#[test]
fn real_x11_guard_discards_a_mid_read_owner_change_then_captures_the_next_event() {
    let Some((_server, display)) = private_server() else {
        return;
    };
    let reader =
        X11Transfer::connect_with_capture_policy(Some(&display), Arc::new(|| true)).unwrap();
    let owner = X11Transfer::connect(Some(&display)).unwrap();
    owner
        .write(&[
            ("text/plain".into(), b"copy A".to_vec()),
            ("text/html".into(), b"<b>copy A</b>".to_vec()),
        ])
        .unwrap();
    let transfer = Replaced {
        reader,
        replacement: X11Transfer::connect(Some(&display)).unwrap(),
        changed: AtomicBool::new(false),
    };
    let event = CaptureEvent {
        ignored_app: false,
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
        native_sequence: None,
        initial: false,
        source_apps: vec![],
        selection_indicator: None,
        offers: ["text/plain", "text/html"]
            .into_iter()
            .map(|mime| FormatOffer {
                mime: mime.into(),
                bytes_hint: None,
            })
            .collect(),
    };
    let (_dir, state) = tests::fresh_state("real-x11-guard");
    assert!(transfer
        .reader
        .capture_read_guard(&event)
        .unwrap()
        .is_some());
    assert!(!state
        .capture_event("x11", &event, &transfer, |_| {})
        .unwrap());
    assert_eq!(
        state
            .handle("history.list", &serde_json::json!({}))
            .unwrap()["clips"],
        serde_json::json!([])
    );
    assert!(state
        .capture_event("x11", &event, &transfer, |_| {})
        .unwrap());
    assert_eq!(
        state
            .handle("history.list", &serde_json::json!({}))
            .unwrap()["clips"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// Pins that putting every format back is still known as our own write.
#[test]
fn a_restored_rich_clipboard_does_not_enter_history() {
    let Some((_server, display)) = private_server() else {
        return;
    };
    let (_conn, window) = scratch_window(&display);
    // A format name the settings can ask to have captured: a write that
    // holds it cannot be told apart from a new copy.
    let native = "x-os/text/_moz_htmlcontext";
    for capture_native in [false, true] {
        let owner = X11Transfer::connect(Some(&display)).unwrap();
        let mut monitor = X11Monitor::connect(
            Some(&display),
            MonitorOpts {
                capture_primary: false,
                debounce_ms: 0,
                denylist: vec![],
                max_bytes: 16 << 20,
            },
        )
        .unwrap();
        monitor.subscribe(&[SubscribeKind::Clipboard]).unwrap();
        let _ = monitor.poll(Duration::from_millis(100)).unwrap();
        let dir = std::env::temp_dir().join(format!("cm-rich-restore-{}", uuid::Uuid::now_v7()));
        let _guard = crate::test_dir::TestDir(dir.clone());
        let state = std::sync::Arc::new(DaemonState::new(Store::open(&dir).unwrap()));
        let mut config = clipmonger_core::Config::default();
        config.popup.restore_clipboard = true;
        if capture_native {
            config.monitor.formats.push(native.into());
        }
        state.set_config(config);
        owner
            .write(&[
                ("text/plain;charset=utf-8".into(), b"rich".to_vec()),
                ("text/plain".into(), b"rich".to_vec()),
                ("text/html".into(), b"<b>rich</b>".to_vec()),
                (native.into(), b"<html></html>".to_vec()),
            ])
            .unwrap();
        // The copy is not ingested, as one that was refused: whatever enters
        // the history now was taken from our own writes.
        let _ = monitor.poll(Duration::from_secs(4)).unwrap();
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(u64::from(window)),
            captured_ms: now_ms(),
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (stopped, processing, server) = (stop.clone(), state.clone(), display.clone());
        // Each change is handled as it arrives, as the service does.
        let worker = std::thread::spawn(move || {
            let reader = X11Transfer::connect(Some(&server)).unwrap();
            let mut events = 0;
            while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                for event in monitor.poll(Duration::from_millis(5)).unwrap() {
                    events += 1;
                    assert!(
                        !processing
                            .capture_event("x11", &event, &reader, |_| {})
                            .unwrap(),
                        "our own writes are not copies (native captured: {capture_native})"
                    );
                }
            }
            events
        });
        state
            .deliver_x11_resolved_with_factory(
                uuid::Uuid::now_v7(),
                &target,
                &[("text/plain;charset=utf-8".into(), b"picked".to_vec())],
                PasteMethod::CtrlV,
                false,
                || Ok(Box::new(X11Paste::connect(Some(&display))?)),
            )
            .unwrap();
        std::thread::sleep(Duration::from_secs(2));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(worker.join().unwrap() > 0, "the restore was seen");
        let restored = X11Transfer::connect(Some(&display))
            .unwrap()
            .formats()
            .unwrap();
        assert!(
            restored.iter().any(|mime| mime == "text/html"),
            "{restored:?}"
        );
    }
}

/// Pins that putting a refused copy back after a paste does not store it: our
/// own process owns the clipboard then, so no rule for the program applies.
#[test]
#[allow(clippy::too_many_lines)]
fn restoring_a_refused_clipboard_stores_nothing_more() {
    let Some((_server, display)) = private_server() else {
        return;
    };
    let (_conn, window) = scratch_window(&display);
    let text = "text/plain;charset=utf-8";
    let rich: &[(&str, &[u8])] = &[(text, b"secret"), ("text/html", b"<b>secret</b>")];
    let picture: &[(&str, &[u8])] = &[("image/png", b"\x89PNG\r\n\x1a\nxxxx")];
    // An office copy, its text too large to be remembered as refused text.
    let big = vec![b'x'; (1 << 20) + 1];
    let office: &[(&str, &[u8])] = &[
        (text, &big),
        ("text/html", b"<b>x</b>"),
        ("image/png", b"\x89PNG\r\n\x1a\nxxxx"),
        ("x-os/Embed Source", b"document"),
    ];
    // Each rule with the formats copied and the rows the copy itself leaves.
    for (rule, formats, kept) in [
        (serde_json::json!({"app": "vault", "store": false}), rich, 0),
        (
            serde_json::json!({"app": "vault", "store": false}),
            picture,
            0,
        ),
        (
            serde_json::json!({"app": "vault", "ignore_patterns": ["secret"]}),
            rich,
            0,
        ),
        (
            serde_json::json!({"app": "vault", "skip": ["html"]}),
            rich,
            1,
        ),
        (
            serde_json::json!({"app": "vault", "store": false}),
            office,
            0,
        ),
    ] {
        let owner = X11Transfer::connect(Some(&display)).unwrap();
        let mut monitor = X11Monitor::connect(
            Some(&display),
            MonitorOpts {
                capture_primary: false,
                debounce_ms: 0,
                denylist: vec![],
                max_bytes: 16 << 20,
            },
        )
        .unwrap();
        monitor.subscribe(&[SubscribeKind::Clipboard]).unwrap();
        let _ = monitor.poll(Duration::from_millis(100)).unwrap();
        let dir = std::env::temp_dir().join(format!("cm-ruled-restore-{}", uuid::Uuid::now_v7()));
        let _guard = crate::test_dir::TestDir(dir.clone());
        let state = std::sync::Arc::new(DaemonState::new(Store::open(&dir).unwrap()));
        let mut config = clipmonger_core::Config::default();
        config.popup.restore_clipboard = true;
        config.privacy.rules = serde_json::from_value(serde_json::json!([rule.clone()])).unwrap();
        state.set_config(config);
        let items: Vec<(String, Vec<u8>)> = formats
            .iter()
            .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
            .collect();
        owner.write(&items).unwrap();
        let rows = |state: &DaemonState| {
            state
                .store
                .read()
                .unwrap()
                .as_ref()
                .unwrap()
                .list_history(20, 0, false)
                .unwrap()
                .len()
        };
        let reader = X11Transfer::connect(Some(&display)).unwrap();
        let events = monitor.poll(Duration::from_secs(4)).unwrap();
        assert!(!events.is_empty(), "the copy was not seen: {rule}");
        for mut event in events {
            // The restore's owner is this process; the copy's was the program.
            event.source_apps = vec!["vault".into()];
            state.capture_event("x11", &event, &reader, |_| {}).unwrap();
        }
        assert_eq!(rows(&state), kept, "{rule}");
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(u64::from(window)),
            captured_ms: now_ms(),
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (stopped, processing, server) = (stop.clone(), state.clone(), display.clone());
        let worker = std::thread::spawn(move || {
            let reader = X11Transfer::connect(Some(&server)).unwrap();
            let mut events = 0;
            while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                for event in monitor.poll(Duration::from_millis(5)).unwrap() {
                    events += 1;
                    processing
                        .capture_event("x11", &event, &reader, |_| {})
                        .unwrap();
                }
            }
            events
        });
        state
            .deliver_x11_resolved_with_factory(
                uuid::Uuid::now_v7(),
                &target,
                &[(text.into(), b"picked".to_vec())],
                PasteMethod::CtrlV,
                false,
                || Ok(Box::new(X11Paste::connect(Some(&display))?)),
            )
            .unwrap();
        std::thread::sleep(Duration::from_secs(2));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(worker.join().unwrap() > 0, "the restore was seen");
        assert_eq!(rows(&state), kept, "after the restore: {rule}");
        let restored = X11Transfer::connect(Some(&display))
            .unwrap()
            .formats()
            .unwrap();
        assert!(
            restored
                .iter()
                .any(|mime| mime == formats[formats.len() - 1].0),
            "{restored:?}"
        );
    }
}
