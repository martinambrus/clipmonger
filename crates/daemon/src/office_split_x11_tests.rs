//! Uses only a private Xvfb display and a temporary daemon profile.
use super::*;
use clipmonger_backend_x11::{MonitorOpts, X11Monitor, X11Transfer};
use clipmonger_platform::denylist::SharedDenylist;
use clipmonger_platform::traits::ClipboardMonitor;
use clipmonger_platform::types::SubscribeKind;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{self, AtomEnum, CreateWindowAux, PropMode, WindowClass};
use x11rb::wrapper::ConnectionExt as _;

struct Display(Child, String);
impl Drop for Display {
    fn drop(&mut self) {
        let pid = self.0.id();
        let _ = self.0.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(self.0.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let number = self.1.trim_start_matches(':');
        let lock = format!("/tmp/.X{number}-lock");
        let ours = std::fs::read_to_string(&lock)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            == Some(pid);
        if ours {
            let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{number}"));
            let _ = std::fs::remove_file(lock);
        }
    }
}

fn display() -> Option<Display> {
    for number in 201..211 {
        let name = format!(":{number}");
        if std::path::Path::new(&format!("/tmp/.X11-unix/X{number}")).exists() {
            continue;
        }
        let Ok(child) = Command::new("Xvfb")
            // Or it resets when the check below disconnects, and drops the
            // next connection.
            .args([&name, "-noreset", "-screen", "0", "800x600x24"])
            .args(["-nolisten", "tcp"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            break;
        };
        let mut display = Display(child, name);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if x11rb::connect(Some(&display.1)).is_ok() {
                return Some(display);
            }
            if display.0.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(
        std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
        "required private Xvfb unavailable"
    );
    eprintln!("SKIP: private Xvfb unavailable; session must run office_split_x11_helper_leader");
    None
}

#[test]
#[allow(clippy::too_many_lines)]
fn office_split_x11_helper_leader() {
    let Some(display) = display() else {
        return;
    };
    let (_dir, state) = tests::fresh_state("office-split-x11-leader");
    configure(&state, &["soffice"]);
    let owner = X11Transfer::connect(Some(&display.1)).unwrap();
    let payloads = vec![
        ("text/plain".into(), b"slide".to_vec()),
        ("image/png".into(), PNG.to_vec()),
        ("x-os/Embed Source".into(), vec![1]),
    ];
    owner.write(&payloads).unwrap();
    let (conn, screen) = x11rb::connect(Some(&display.1)).unwrap();
    let atom = |name: &[u8]| {
        xproto::intern_atom(&conn, false, name)
            .unwrap()
            .reply()
            .unwrap()
            .atom
    };
    let clipboard = atom(b"CLIPBOARD");
    let helper = xproto::get_selection_owner(&conn, clipboard)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    let leader = conn.generate_id().unwrap();
    xproto::create_window(
        &conn,
        x11rb::COPY_DEPTH_FROM_PARENT,
        leader,
        conn.setup().roots[screen].root,
        0,
        0,
        10,
        10,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"soffice\0Soffice\0",
    )
    .unwrap()
    .check()
    .unwrap();
    conn.change_property32(
        PropMode::REPLACE,
        helper,
        atom(b"WM_CLIENT_LEADER"),
        AtomEnum::WINDOW,
        &[leader],
    )
    .unwrap()
    .check()
    .unwrap();
    let opts = MonitorOpts {
        capture_primary: false,
        debounce_ms: 0,
        denylist: vec![],
        max_bytes: 4096,
    };
    let transfer = Arc::new(
        X11Transfer::connect_with_capture_policy(Some(&display.1), Arc::new(|| true)).unwrap(),
    );
    let snapshot: Arc<dyn Fn(u32) -> Option<String> + Send + Sync> = {
        let transfer = Arc::clone(&transfer);
        Arc::new(move |owner| transfer.capture_subscription_indicator(owner))
    };
    let mut monitor = X11Monitor::connect_with_capture_snapshot(
        Some(&display.1),
        opts.clone(),
        SharedDenylist::default(),
        Arc::clone(&snapshot),
    )
    .unwrap();
    monitor.subscribe(&[SubscribeKind::Clipboard]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let event = loop {
        if let Some(event) = monitor
            .poll(Duration::from_millis(50))
            .unwrap()
            .into_iter()
            .next()
        {
            break event;
        }
        assert!(Instant::now() < deadline, "no subscription capture");
    };
    assert!(
        event.source_apps.iter().any(|id| id == "soffice"),
        "{event:?}"
    );
    assert!(
        event.selection_indicator.is_some(),
        "subscription must carry a token"
    );
    assert!(state
        .capture_event("x11", &event, transfer.as_ref(), |_| {})
        .unwrap());
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].formats, ["text/plain"]);
    assert_eq!(clips[1].formats, ["image/png"]);
    assert_eq!(clips[1].source_app.as_deref(), Some("soffice"));
    // The daemon resubscribes with a new monitor (main.rs), which snapshots
    // the owner that is already there.
    drop(monitor);
    let mut monitor = X11Monitor::connect_with_capture_snapshot(
        Some(&display.1),
        opts.clone(),
        SharedDenylist::default(),
        snapshot,
    )
    .unwrap();
    monitor.subscribe(&[SubscribeKind::Clipboard]).unwrap();
    let again = monitor
        .poll(Duration::from_secs(5))
        .unwrap()
        .pop()
        .expect("resubscription capture");
    assert!(again.initial, "resubscription is a start snapshot");
    assert!(!state
        .capture_event("x11", &again, transfer.as_ref(), |_| {})
        .unwrap());
    assert_eq!(rows(&state), clips);
    let (_other_dir, other) = tests::fresh_state("office-split-x11-resubscribe");
    configure(&other, &["soffice"]);
    assert!(other
        .capture_event("x11", &again, transfer.as_ref(), |_| {})
        .unwrap());
    assert_eq!(rows(&other).len(), 2);
    // The identical resolver also supplies monitor.ignores and sensitive matching.
    let mut ignored = X11Monitor::connect(
        Some(&display.1),
        MonitorOpts {
            denylist: vec!["soffice".into()],
            ..opts
        },
    )
    .unwrap();
    ignored.subscribe(&[SubscribeKind::Clipboard]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(event) = ignored
            .poll(Duration::from_millis(50))
            .unwrap()
            .into_iter()
            .next()
        {
            assert!(event.sensitive);
            break;
        }
        assert!(Instant::now() < deadline, "no ignored capture");
    }
}
