//! The paste queue: one clip per press of its hotkey.
use super::tests::fresh_state;
use super::*;
use serde_json::json;

const CHORD: &str = "ctrl+alt+q";

fn text_clip(state: &DaemonState, text: &str) -> uuid::Uuid {
    let IngestOutcome::Stored(id) = state
        .ingest_capture_id(
            "test",
            false,
            &[(
                "text/plain;charset=utf-8".to_string(),
                text.as_bytes().to_vec(),
            )],
            false,
        )
        .unwrap()
    else {
        panic!("stored clip")
    };
    id
}

fn set(state: &DaemonState, key: &str, value: &str) {
    state
        .handle("config.set", &json!({"key": key, "value": value}))
        .expect("config.set");
}

/// A state with the queue hotkey set and three clips "a", "b", "c".
fn queue_state(name: &str) -> (crate::test_dir::TestDir, DaemonState, [uuid::Uuid; 3]) {
    let (dir, state) = fresh_state(name);
    state.set_profile_dir(&dir.0);
    set(&state, "popup.queue_hotkey", CHORD);
    let ids = ["a", "b", "c"].map(|text| text_clip(&state, text));
    (dir, state, ids)
}

fn start(state: &DaemonState, ids: &[uuid::Uuid]) {
    state
        .handle("paste.queue_start", &json!({"clips": ids}))
        .expect("paste.queue_start");
}

fn remaining(state: &DaemonState) -> u64 {
    state.handle("status", &json!({})).unwrap()["paste_queue"]
        .as_u64()
        .expect("status counts the queue")
}

/// One press whose delivery succeeds or fails; the text it was handed.
fn press(state: &DaemonState, delivered: bool) -> Option<String> {
    let mut got = None;
    let _ = state.execute_hotkey_with(PASTE_QUEUE_ID, Some(CHORD), |_, payloads| {
        got = Some(String::from_utf8(payloads[0].1.clone()).unwrap());
        if delivered {
            Ok(())
        } else {
            Err(IpcError::new("unavailable", "no target".into()))
        }
    });
    got
}

fn pasted(state: &DaemonState) -> Option<String> {
    press(state, true)
}

#[test]
fn presses_paste_the_clips_in_marking_order() {
    let (_dir, state, [a, b, c]) = queue_state("queue-order");
    start(&state, &[c, a, b]);
    assert_eq!(remaining(&state), 3);
    for (text, left) in [("c", 2), ("a", 1), ("b", 0)] {
        assert_eq!(pasted(&state).as_deref(), Some(text));
        assert_eq!(remaining(&state), left);
    }
    assert_eq!(pasted(&state), None);
    assert!(!state.paste_queue_ready());
}

#[test]
fn a_deleted_clip_is_skipped_and_not_counted() {
    let (_dir, state, [a, b, c]) = queue_state("queue-deleted");
    start(&state, &[a, b, c]);
    state.handle("history.delete", &json!({"clip": b})).unwrap();
    assert_eq!(remaining(&state), 2);
    assert_eq!(pasted(&state).as_deref(), Some("a"));
    assert_eq!(pasted(&state).as_deref(), Some("c"));
    assert_eq!(remaining(&state), 0);
}

#[test]
fn a_failed_delivery_keeps_the_clip_next() {
    let (_dir, state, [a, b, _]) = queue_state("queue-failed");
    start(&state, &[a, b]);
    assert_eq!(press(&state, false).as_deref(), Some("a"));
    assert_eq!(remaining(&state), 2);
    assert_eq!(pasted(&state).as_deref(), Some("a"));
}

#[test]
fn a_press_during_a_delivery_pastes_nothing() {
    let (_dir, state, [a, b, _]) = queue_state("queue-busy");
    start(&state, &[a, b]);
    state
        .execute_hotkey_with(PASTE_QUEUE_ID, Some(CHORD), |_, _| {
            assert!(!state.paste_queue_ready());
            assert_eq!(pasted(&state), None);
            Ok(())
        })
        .unwrap();
    assert_eq!(remaining(&state), 1);
    assert_eq!(pasted(&state).as_deref(), Some("b"));
}

#[test]
fn a_queue_started_during_a_delivery_keeps_its_first_clip() {
    let (_dir, state, [a, b, _]) = queue_state("queue-replaced");
    start(&state, &[a, b]);
    state
        .execute_hotkey_with(PASTE_QUEUE_ID, Some(CHORD), |_, _| {
            start(&state, &[a, b]);
            Ok(())
        })
        .unwrap();
    assert_eq!(remaining(&state), 2);
    assert_eq!(pasted(&state).as_deref(), Some("a"));
}

#[test]
fn pause_and_cancel_end_the_queue() {
    let (_dir, state, [a, b, _]) = queue_state("queue-pause");
    for end in [
        ("monitor.set", json!({"state": "Off"})),
        ("monitor.set", json!({"toggle": true})),
        ("paste.queue_cancel", json!({})),
    ] {
        state
            .handle("monitor.set", &json!({"state": "On"}))
            .unwrap();
        start(&state, &[a, b]);
        state.handle(end.0, &end.1).unwrap();
        assert_eq!(remaining(&state), 0, "{end:?}");
        assert_eq!(pasted(&state), None, "{end:?}");
    }
}

#[test]
fn restoring_a_backup_ends_the_queue() {
    let (dir, state, [a, b, _]) = queue_state("queue-restore");
    let zip = dir.0.join("queue.zip");
    state
        .handle("backup.create", &json!({"dest": zip}))
        .unwrap();
    start(&state, &[a, b]);
    state
        .handle("backup.restore", &json!({"src": zip}))
        .unwrap();
    assert_eq!(remaining(&state), 0);
}

#[test]
fn ten_minutes_without_use_end_the_queue() {
    const TEN_MINUTES: i64 = 10 * 60 * 1000;
    let (_dir, state, [a, b, _]) = queue_state("queue-idle");
    let before = now_ms();
    start(&state, &[a, b]);
    assert_eq!(state.refresh_paste_queue(before + TEN_MINUTES - 1), 2);
    assert_eq!(state.refresh_paste_queue(now_ms() + TEN_MINUTES + 1), 0);
    assert_eq!(pasted(&state), None);
}

#[test]
fn the_queue_hotkey_is_listed_for_every_hotkey_owner() {
    let (dir, state) = fresh_state("queue-hotkey");
    state.set_profile_dir(&dir.0);
    assert!(
        state.permanent_hotkeys().unwrap().is_empty(),
        "off by default"
    );
    set(&state, "popup.queue_hotkey", CHORD);
    assert_eq!(
        state.permanent_hotkeys().unwrap(),
        [(PASTE_QUEUE_ID, CHORD.to_string())]
    );
    let listed = state.handle("permanent.list", &json!({})).unwrap();
    assert_eq!(
        listed["extra_hotkeys"],
        json!([{"id": PASTE_QUEUE_ID.to_string(), "hotkey": CHORD}])
    );
    #[cfg(linux_wayland)]
    {
        let bindings = crate::portal::plan_bindings("", &state.portal_permanents());
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].label, "Clipmonger: paste next queued clip");
    }
    set(&state, "popup.queue_hotkey", "");
    assert_eq!(state.permanent_hotkeys().unwrap(), []);
}

#[test]
fn an_empty_queue_press_does_nothing() {
    let (_dir, state, _) = queue_state("queue-empty");
    let mut unused = || -> bool { panic!("an empty queue needs no paste target") };
    state.press_permanent(PASTE_QUEUE_ID, CHORD, "x11", &mut unused);
    let reply = state
        .handle("permanent.exec", &json!({"id": PASTE_QUEUE_ID.to_string()}))
        .expect("permanent.exec");
    assert_eq!(reply, json!({"ok": true}));
}

#[cfg(linux_x11)]
fn x11_target(window: u64) -> clipmonger_platform::types::PasteTarget {
    clipmonger_platform::types::PasteTarget {
        app: clipmonger_platform::types::AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: clipmonger_platform::types::PlatformHandle::X11Window(window),
        captured_ms: now_ms(),
    }
}

#[cfg(linux_x11)]
#[test]
fn an_x11_press_delivers_the_clip_and_moves_it_to_the_top() {
    let (_dir, state, [a, b, _]) = queue_state("queue-x11");
    start(&state, &[a, b]);
    let mut got = None;
    state.press_x11_with(
        PASTE_QUEUE_ID,
        CHORD,
        || Ok(x11_target(42)),
        &mut || true,
        || Ok(()),
        |_| true,
        |clip, _, payloads| {
            got = Some((clip.0, payloads[0].1.clone()));
            Ok(())
        },
    );
    assert_eq!(got, Some((a, b"a".to_vec())));
    let history = state.handle("history.list", &json!({})).unwrap();
    assert_eq!(history["clips"][0]["id"], json!(a));
    assert_eq!(remaining(&state), 1);
}

/// Real keys on a private server: the chord held well past the key repeat
/// delay pastes one clip, and only once its key is released.
#[cfg(linux_x11)]
#[test]
fn a_held_chord_pastes_once() {
    use crate::primary_paste_tests::private_server;
    use clipmonger_backend_x11::X11Hotkeys;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
    use x11rb::protocol::xtest::ConnectionExt as _;

    let Some((_server, display)) = private_server() else {
        return;
    };
    let (_dir, state, [a, b, c]) = queue_state("queue-held");
    start(&state, &[a, b, c]);
    let stop = AtomicBool::new(false);
    let ready = AtomicBool::new(false);
    let delivered = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            popup::run_hotkeys_with_activation(
                X11Hotkeys::connect(Some(&display)).ok(),
                &stop,
                || X11Hotkeys::connect(Some(&display)),
                || "ctrl+alt+h".into(),
                || ready.store(true, Ordering::SeqCst),
                |_| {},
                |_| {},
                |_| {},
                Some(&state),
                |id, chord, pause| {
                    state.press_x11_with(
                        id,
                        chord,
                        || Ok(x11_target(42)),
                        pause,
                        || {
                            clipmonger_backend_x11::paste::wait_keys_released(
                                Some(&display),
                                Duration::from_secs(5),
                            )
                        },
                        |_| true,
                        |_, _, payloads| {
                            delivered.lock().unwrap().push(payloads[0].1.clone());
                            Ok(())
                        },
                    );
                },
            );
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (conn, _) = x11rb::connect(Some(&display)).unwrap();
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = conn
            .get_keyboard_mapping(min, max - min + 1)
            .unwrap()
            .reply()
            .unwrap();
        let code = |keysym: u32| {
            let at = map
                .keysyms
                .chunks(usize::from(map.keysyms_per_keycode))
                .position(|syms| syms[0] == keysym)
                .unwrap();
            min + u8::try_from(at).unwrap()
        };
        let keys = [code(0xffe3), code(0xffe9), code(u32::from('q'))];
        let send = |kind, key| {
            conn.xtest_fake_input(kind, key, 0, x11rb::NONE, 0, 0, 0)
                .unwrap()
                .check()
                .unwrap();
        };
        for key in keys {
            send(KEY_PRESS_EVENT, key);
        }
        std::thread::sleep(Duration::from_millis(1500));
        // The modifiers go up first; the key itself stays down a while.
        let [ctrl, alt, q] = keys;
        send(KEY_RELEASE_EVENT, ctrl);
        send(KEY_RELEASE_EVENT, alt);
        std::thread::sleep(Duration::from_millis(500));
        let while_held = delivered.lock().unwrap().len();
        send(KEY_RELEASE_EVENT, q);
        std::thread::sleep(Duration::from_millis(1500));
        stop.store(true, Ordering::SeqCst);
        assert_eq!(while_held, 0, "nothing is pasted while the key is down");
    });
    assert_eq!(*delivered.lock().unwrap(), [b"a".to_vec()]);
    assert_eq!(remaining(&state), 2);
}

#[cfg(linux_wayland)]
#[test]
fn the_plain_text_shortcut_is_named_once_over_the_portal() {
    let (dir, state) = fresh_state("plain-hotkey-label");
    state.set_profile_dir(&dir.0);
    set(&state, "popup.plain_paste_hotkey", CHORD);
    let bindings = crate::portal::plan_bindings("", &state.portal_permanents());
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].label, "Clipmonger: paste as plain text");
}
