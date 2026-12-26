//! Removing clips empties the clipboard that holds them. Uses only a private
//! Xvfb display and a temporary daemon profile.
use super::tests::fresh_state;
use super::*;
use clipmonger_backend_x11::{MonitorOpts, X11Live, X11Monitor, X11Transfer};
use clipmonger_platform::live::{LiveClipboard, LiveSelection, Replaced, Replacement};
use clipmonger_platform::traits::{ClipboardMonitor, ClipboardTransfer};
use clipmonger_platform::types::{CaptureEvent, SubscribeKind};
use serde_json::{json, Value};
use std::io::BufRead as _;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};

const TEXT: &str = "text/plain;charset=utf-8";
const CLEARED: &str = "x-os/application/x-clipmonger-cleared";

type Payloads = Vec<(String, Vec<u8>)>;

struct Display(Child, String);
impl Drop for Display {
    fn drop(&mut self) {
        // SIGTERM lets Xvfb remove its own lock and socket.
        let _ = Command::new("kill").arg(self.0.id().to_string()).status();
        let _ = self.0.wait();
    }
}

fn display() -> Option<Display> {
    let child = Command::new("Xvfb")
        .args(["-displayfd", "1", "-screen", "0", "800x600x24"])
        .args(["-nolisten", "tcp"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        let mut number = String::new();
        let out = child.stdout.take().unwrap();
        std::io::BufReader::new(out).read_line(&mut number).unwrap();
        if !number.trim().is_empty() {
            return Some(Display(child, format!(":{}", number.trim())));
        }
    }
    assert!(
        std::env::var_os("CLIPMONGER_XVFB_REQUIRED").is_none(),
        "required private Xvfb unavailable"
    );
    None
}

/// Counts replacements and lets a test act just before one.
#[derive(Default)]
struct Probe {
    replaced: AtomicUsize,
    read: AtomicUsize,
    /// Names each look by a sequence number, as macOS does.
    sequence: Option<u32>,
    /// Added to `sequence` after a write.
    writes: AtomicUsize,
    /// Recalls any token, as macOS and Windows do: only the write then finds
    /// the clipboard changed.
    any_token: bool,
    before_replace: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

struct Watched {
    inner: X11Live,
    probe: Arc<Probe>,
}

struct WatchedSelection<'a> {
    inner: Box<dyn LiveSelection + 'a>,
    probe: &'a Probe,
    event: CaptureEvent,
    /// The recalled token is not that of the clipboard.
    stale: bool,
}

impl LiveClipboard for Watched {
    fn open(
        &self,
        deadline: Instant,
    ) -> clipmonger_platform::types::Result<Option<Box<dyn LiveSelection + '_>>> {
        Ok(self.inner.open(deadline)?.map(|inner| {
            let mut event = inner.event().clone();
            let writes = u32::try_from(self.probe.writes.load(Ordering::SeqCst)).unwrap();
            event.native_sequence = self
                .probe
                .sequence
                .map(|sequence| sequence + writes)
                .or(event.native_sequence);
            Box::new(WatchedSelection {
                inner,
                probe: &self.probe,
                event,
                stale: false,
            }) as Box<dyn LiveSelection + '_>
        }))
    }
}

impl LiveSelection for WatchedSelection<'_> {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }
    fn read(&mut self, mime: &str, max: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        self.probe.read.fetch_add(1, Ordering::SeqCst);
        self.inner.read(mime, max)
    }
    fn token(&self) -> Option<String> {
        match self.probe.sequence {
            Some(_) => super::event_token(&self.event),
            None => self.inner.token(),
        }
    }
    fn holds(&self, token: &str) -> bool {
        match self.probe.sequence {
            Some(_) => super::event_token(&self.event).as_deref() == Some(token),
            None => self.inner.holds(token),
        }
    }
    fn recall(&mut self, token: &str) -> bool {
        if self.probe.any_token {
            self.stale = super::event_token(&self.event).as_deref() != Some(token);
            return true;
        }
        self.inner.recall(token)
    }
    fn replace_if_unchanged(self: Box<Self>, with: Replacement<'_>) -> Replaced {
        self.probe.replaced.fetch_add(1, Ordering::SeqCst);
        let hook = self.probe.before_replace.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        if self.stale {
            return Replaced::Changed;
        }
        self.inner.replace_if_unchanged(with)
    }
}

struct Desk {
    state: DaemonState,
    probe: Arc<Probe>,
    /// Another program's clipboard.
    app: Arc<X11Transfer>,
    reader: X11Transfer,
    monitor: X11Monitor,
    display: Display,
    // Dropped last: the store above holds files open.
    dir: super::test_dir::TestDir,
}

fn desk(name: &str) -> Option<Desk> {
    desk_with(name, Probe::default())
}

fn desk_with(name: &str, probe: Probe) -> Option<Desk> {
    let display = display()?;
    let (dir, state) = fresh_state(name);
    let probe = Arc::new(probe);
    state.set_live_clipboard(
        "x11",
        Arc::new(Watched {
            inner: X11Live::new(Some(&display.1), state.native_denylist()),
            probe: Arc::clone(&probe),
        }),
    );
    let mut monitor = X11Monitor::connect_with_capture_snapshot(
        Some(&display.1),
        MonitorOpts {
            capture_primary: false,
            debounce_ms: 0,
            denylist: vec![],
            max_bytes: 16 << 20,
        },
        state.native_denylist(),
        Arc::new(|_| None),
    )
    .unwrap();
    monitor.subscribe(&[SubscribeKind::Clipboard]).unwrap();
    let _ = monitor.poll(Duration::from_millis(100)).unwrap();
    Some(Desk {
        state,
        probe,
        app: Arc::new(X11Transfer::connect(Some(&display.1)).unwrap()),
        reader: X11Transfer::connect(Some(&display.1)).unwrap(),
        monitor,
        display,
        dir,
    })
}

fn text(value: &str) -> Payloads {
    vec![(TEXT.to_string(), value.as_bytes().to_vec())]
}

fn rich(value: &str) -> Payloads {
    let mut payloads = text(value);
    payloads.push((
        "text/html".to_string(),
        format!("<b>{value}</b>").into_bytes(),
    ));
    payloads
}

impl Desk {
    /// Feed every pending clipboard change to the daemon; `true` if one was
    /// stored.
    fn pump(&mut self) -> bool {
        let mut stored = false;
        let mut seen = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let events = self.monitor.poll(Duration::from_millis(100)).unwrap();
            if events.is_empty() && seen {
                return stored;
            }
            for event in events {
                seen = true;
                stored |= self
                    .state
                    .capture_event("x11", &event, &self.reader, |_| {})
                    .unwrap();
            }
        }
        stored
    }

    /// Another program copies `payloads` and the daemon captures them.
    fn copy(&mut self, payloads: &Payloads) -> uuid::Uuid {
        self.app.write(payloads).unwrap();
        assert!(self.pump(), "the copy is stored");
        // Not the listing: it leaves a very large clip out.
        self.state.last_captured.lock().unwrap().as_ref().unwrap().0
    }

    /// The same without the daemon seeing it, so only content can match.
    fn put(&mut self, payloads: &Payloads) {
        self.app.write(payloads).unwrap();
        let _ = self.monitor.poll(Duration::from_millis(100)).unwrap();
    }

    fn ids(&self) -> Vec<uuid::Uuid> {
        let listed = self.state.handle("history.list", &json!({})).unwrap();
        listed["clips"]
            .as_array()
            .unwrap()
            .iter()
            .map(|clip| clip["id"].as_str().unwrap().parse().unwrap())
            .collect()
    }

    fn delete(&self, id: uuid::Uuid) -> Value {
        self.state
            .handle("history.delete", &json!({ "clip": id }))
            .unwrap()
    }

    fn clear(&self) -> Value {
        self.state.handle("history.clear", &json!({})).unwrap()
    }

    fn formats(&self) -> Vec<String> {
        let mut formats = self.reader.formats().unwrap();
        formats.sort();
        formats
    }

    fn holds_text(&self) -> String {
        String::from_utf8(self.reader.read(TEXT, 1 << 24).unwrap()).unwrap()
    }

    fn assert_emptied(&self, reply: &Value) {
        assert_eq!(reply["clipboard"], "emptied", "{reply}");
        assert_eq!(self.holds_text(), "");
        assert!(
            self.formats().contains(&CLEARED.to_string()),
            "{:?}",
            self.formats()
        );
    }

    fn assert_kept(&self, reply: &Value, expected: &str) {
        assert_eq!(reply["clipboard"], "kept", "{reply}");
        assert_eq!(self.holds_text(), expected);
    }
}

#[test]
fn delete_empties_the_clipboard_holding_the_clip() {
    let Some(mut desk) = desk("live-delete") else {
        return;
    };
    let id = desk.copy(&rich("secret"));
    let reply = desk.delete(id);
    assert_eq!(reply["deleted"], true);
    desk.assert_emptied(&reply);
}

#[test]
fn delete_empties_a_clip_only_its_content_identifies() {
    let Some(mut desk) = desk("live-content") else {
        return;
    };
    let id = desk.copy(&rich("secret"));
    desk.copy(&text("other"));
    desk.put(&rich("secret"));
    let reply = desk.delete(id);
    desk.assert_emptied(&reply);
}

#[test]
fn clear_empties_without_a_new_clip_skip_or_spent_ignore() {
    let Some(mut desk) = desk("live-clear") else {
        return;
    };
    desk.copy(&text("secret"));
    desk.state
        .handle("monitor.set", &json!({"skip_next": true}))
        .unwrap();
    let reply = desk.clear();
    assert_eq!(reply["cleared"], 1);
    desk.assert_emptied(&reply);
    assert!(!desk.pump(), "the emptied clipboard is not a copy");
    assert_eq!(desk.ids(), Vec::<uuid::Uuid>::new());
    assert!(desk.state.last_skip.lock().unwrap().is_none());
    assert!(desk.state.skip_next_armed());
}

#[test]
fn clear_leaves_a_pinned_clip_on_the_clipboard() {
    let Some(mut desk) = desk("live-pinned") else {
        return;
    };
    desk.copy(&text("unpinned"));
    let pinned = desk.copy(&text("pinned"));
    desk.state
        .handle("history.pin", &json!({"clip": pinned, "pinned": true}))
        .unwrap();
    let reply = desk.clear();
    desk.assert_kept(&reply, "pinned");
}

#[test]
fn unrelated_content_stays() {
    let Some(mut desk) = desk("live-unrelated") else {
        return;
    };
    let id = desk.copy(&text("secret"));
    desk.put(&text("unrelated"));
    let reply = desk.delete(id);
    desk.assert_kept(&reply, "unrelated");
}

#[test]
fn the_same_text_with_fewer_formats_stays() {
    let Some(mut desk) = desk("live-fewer") else {
        return;
    };
    let id = desk.copy(&rich("secret"));
    desk.put(&text("secret"));
    let reply = desk.delete(id);
    desk.assert_kept(&reply, "secret");
}

#[test]
fn a_password_manager_copy_is_never_read_or_emptied() {
    let Some(mut desk) = desk("live-sensitive") else {
        return;
    };
    let id = desk.copy(&text("secret"));
    let mut hinted = text("secret");
    hinted.push((
        clipmonger_platform::types::PASSWORD_HINT.to_string(),
        b"secret".to_vec(),
    ));
    desk.put(&hinted);
    let reply = desk.delete(id);
    desk.assert_kept(&reply, "secret");
}

/// macOS may name no copier when asked live: then only the refusal says that
/// the content is off limits.
#[test]
fn a_refused_clipboard_is_not_read_when_a_clip_is_removed() {
    let probe = Probe {
        sequence: Some(7),
        ..Probe::default()
    };
    let Some(mut desk) = desk_with("live-refused", probe) else {
        return;
    };
    let id = desk.copy(&text("secret"));
    desk.copy(&text("other"));
    desk.put(&text("secret"));
    let live = Watched {
        inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
        probe: Arc::clone(&desk.probe),
    };
    let event = live
        .open(Instant::now() + Duration::from_secs(2))
        .unwrap()
        .unwrap()
        .event()
        .clone();
    desk.state.note_refused("x11", &event);
    let reply = desk.delete(id);
    assert_eq!(desk.probe.read.load(Ordering::SeqCst), 0);
    desk.assert_kept(&reply, "secret");
}

/// An X11 look names no change: the window owning the clipboard says that it
/// still holds the copy a rule refused.
#[test]
fn a_copy_refused_on_x11_is_not_read_when_a_clip_is_removed() {
    let Some(mut desk) = desk("live-refused-x11") else {
        return;
    };
    let id = desk.copy(&text("secret"));
    desk.copy(&text("other"));
    desk.app.write(&text("secret")).unwrap();
    let event = loop {
        if let Some(event) = desk.monitor.poll(Duration::from_secs(2)).unwrap().pop() {
            break event;
        }
    };
    desk.state.note_refused("x11", &event);
    let reply = desk.delete(id);
    assert_eq!(desk.probe.read.load(Ordering::SeqCst), 0);
    desk.assert_kept(&reply, "secret");
}

/// macOS and Windows paste over the clipboard and restore it under a new
/// sequence number.
#[test]
fn a_refused_copy_restored_after_a_paste_is_still_refused() {
    for restore in [true, false] {
        let probe = Probe {
            sequence: Some(7),
            ..Probe::default()
        };
        let Some(mut desk) = desk_with(&format!("live-refused-paste-{restore}"), probe) else {
            return;
        };
        desk.copy(&text("older"));
        desk.put(&text("private"));
        let live = Watched {
            inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
            probe: Arc::clone(&desk.probe),
        };
        let event = live
            .open(Instant::now() + Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .event()
            .clone();
        desk.state.note_refused("x11", &event);
        desk.state.keeping_refusal(|| {
            desk.state.forget_last_capture();
            desk.probe.writes.fetch_add(1, Ordering::SeqCst);
            if restore {
                desk.state
                    .restore_write(&text("private"), true, || Ok::<(), ()>(()))
                    .unwrap();
                desk.state.restore_numbered(8);
            }
        });
        let token = desk.state.refusal().and_then(|refused| refused.token);
        assert_eq!(token.as_deref(), restore.then_some("8"), "{restore}");
    }
}

#[test]
fn a_failed_numbered_paste_restores_the_clear_offer() {
    for (failure, restore, newer) in [
        (false, true, false),
        (true, true, false),
        (true, true, true),
        (true, false, false),
    ] {
        let probe = Probe {
            sequence: Some(7),
            any_token: true,
            ..Probe::default()
        };
        let Some(mut desk) = desk_with("live-failed-numbered-paste", probe) else {
            return;
        };
        desk.copy(&text("older"));
        desk.put(&text("private"));
        let live = Watched {
            inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
            probe: Arc::clone(&desk.probe),
        };
        let event = live
            .open(Instant::now() + Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .event()
            .clone();
        desk.state.note_refused("x11", &event);
        let result = desk.state.keeping_refusal(|| {
            desk.state.with_numbered_restore(|restored| {
                desk.state.forget_last_capture();
                desk.app.write(&text("selected")).unwrap();
                desk.probe.writes.fetch_add(1, Ordering::SeqCst);
                if restore {
                    desk.state.restore_write(&text("private"), true, || {
                        desk.app.write(&text("private")).unwrap();
                        desk.probe.writes.fetch_add(1, Ordering::SeqCst);
                        *restored = Some(9);
                        Ok::<(), ()>(())
                    })?;
                }
                if newer {
                    desk.app.write(&text("newer")).unwrap();
                    desk.probe.writes.fetch_add(1, Ordering::SeqCst);
                }
                if failure {
                    Err(())
                } else {
                    Ok(())
                }
            })
        });
        assert_eq!(result.is_err(), failure);
        let token = desk.state.refusal().and_then(|refused| refused.token);
        assert_eq!(token.as_deref(), restore.then_some("9"));
        let reply = desk
            .state
            .handle("clipboard.clear_refused", &json!({}))
            .unwrap();
        let expected = if !restore || newer {
            "changed"
        } else {
            "emptied"
        };
        assert_eq!(reply["clipboard"], expected, "{reply}");
        if !restore || newer {
            assert_eq!(desk.holds_text(), if newer { "newer" } else { "selected" });
        }
    }
}

/// macOS numbers the restore's own write: a copy made before anything looks
/// at the clipboard again is not the refused one.
#[test]
fn a_copy_made_right_after_a_restore_is_not_what_clear_empties() {
    let probe = Probe {
        sequence: Some(7),
        any_token: true,
        ..Probe::default()
    };
    let Some(mut desk) = desk_with("live-refused-newer", probe) else {
        return;
    };
    desk.copy(&text("older"));
    desk.put(&text("private"));
    let live = Watched {
        inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
        probe: Arc::clone(&desk.probe),
    };
    let event = live
        .open(Instant::now() + Duration::from_secs(2))
        .unwrap()
        .unwrap()
        .event()
        .clone();
    desk.state.note_refused("x11", &event);
    desk.state.keeping_refusal(|| {
        desk.state.forget_last_capture();
        desk.probe.writes.fetch_add(1, Ordering::SeqCst);
        desk.state
            .restore_write(&text("private"), true, || Ok::<(), ()>(()))
            .unwrap();
        desk.state.restore_numbered(8);
        desk.app.write(&text("newer")).unwrap();
        desk.probe.writes.fetch_add(1, Ordering::SeqCst);
    });
    let token = desk.state.refusal().and_then(|refused| refused.token);
    assert_eq!(token.as_deref(), Some("8"), "the restore's own number");
    let reply = desk
        .state
        .handle("clipboard.clear_refused", &json!({}))
        .unwrap();
    assert_eq!(reply["clipboard"], "changed", "{reply}");
    assert_eq!(desk.holds_text(), "newer");
}

/// The offer for a copy refused while the paste was still going on is the
/// newer one: the restored copy must not take its place.
#[test]
fn a_copy_refused_after_a_restore_keeps_its_offer() {
    let probe = Probe {
        sequence: Some(7),
        ..Probe::default()
    };
    let Some(mut desk) = desk_with("live-refused-during-paste", probe) else {
        return;
    };
    desk.copy(&text("older"));
    desk.put(&text("private"));
    let live = Watched {
        inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
        probe: Arc::clone(&desk.probe),
    };
    let refuse = || {
        let event = live
            .open(Instant::now() + Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .event()
            .clone();
        desk.state.note_refused("x11", &event);
    };
    refuse();
    let mut newer = None;
    desk.state.keeping_refusal(|| {
        desk.state.forget_last_capture();
        desk.probe.writes.fetch_add(1, Ordering::SeqCst);
        desk.state
            .restore_write(&text("private"), true, || Ok::<(), ()>(()))
            .unwrap();
        desk.state.restore_numbered(8);
        desk.app.write(&text("newer private")).unwrap();
        desk.probe.writes.fetch_add(1, Ordering::SeqCst);
        refuse();
        newer = desk.state.refusal();
    });
    assert!(newer.is_some());
    assert_eq!(desk.state.refusal(), newer);
}

/// A paste restores PRIMARY and CLIPBOARD each on its own, and leaves
/// CLIPBOARD alone when something was copied during the paste.
#[test]
fn a_restore_of_primary_alone_does_not_retake_the_offer() {
    let probe = Probe {
        sequence: Some(7),
        ..Probe::default()
    };
    let Some(mut desk) = desk_with("live-refused-primary", probe) else {
        return;
    };
    desk.copy(&text("older"));
    desk.put(&text("private"));
    let live = Watched {
        inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
        probe: Arc::clone(&desk.probe),
    };
    let event = live
        .open(Instant::now() + Duration::from_secs(2))
        .unwrap()
        .unwrap()
        .event()
        .clone();
    desk.state.note_refused("x11", &event);
    desk.state.keeping_refusal(|| {
        desk.state.forget_last_capture();
        // Another program's copy, which the restore does not replace.
        desk.probe.writes.fetch_add(1, Ordering::SeqCst);
        desk.state
            .restore_write(&text("selected"), false, || Ok::<(), ()>(()))
            .unwrap();
    });
    let token = desk.state.refusal().and_then(|refused| refused.token);
    assert_eq!(token, None);
}

/// Windows asks first, then writes on its own, which can fail.
#[test]
fn a_refused_copy_takes_the_token_of_a_restore_that_was_written() {
    for written in [None, Some(77)] {
        let probe = Probe {
            sequence: Some(7),
            ..Probe::default()
        };
        let Some(mut desk) = desk_with(&format!("live-refused-restore-{written:?}"), probe) else {
            return;
        };
        desk.copy(&text("older"));
        desk.put(&text("private"));
        let live = Watched {
            inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
            probe: Arc::clone(&desk.probe),
        };
        let event = live
            .open(Instant::now() + Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .event()
            .clone();
        desk.state.note_refused("x11", &event);
        desk.state.keeping_refusal(|| {
            desk.state.forget_last_capture();
            // The pasted clip is on the clipboard, under a number of its own.
            desk.probe.writes.fetch_add(1, Ordering::SeqCst);
            assert!(desk.state.restore_allowed(&text("private")));
            if let Some(sequence) = written {
                desk.state.restore_made(&text("private"), Some(sequence));
            }
        });
        // Without a restore the offer stays withdrawn: the pasted clip must
        // not be what "Clear clipboard" empties.
        let token = desk.state.refusal().and_then(|refused| refused.token);
        let expected = written.map(|sequence: u32| sequence.to_string());
        assert_eq!(token, expected, "{written:?}");
    }
}

/// Windows numbers a restore higher on closing than it had while written, and
/// its capture names no source program.
#[test]
fn a_refused_copy_put_back_after_a_paste_is_not_stored() {
    // `described` is empty when the put back content has no identity.
    for (name, described) in [("text", text("private")), ("unnamed", Vec::new())] {
        let probe = Probe {
            sequence: Some(7),
            ..Probe::default()
        };
        let Some(mut desk) = desk_with(&format!("live-refused-number-{name}"), probe) else {
            return;
        };
        desk.copy(&text("older"));
        desk.put(&text("private"));
        let live = Watched {
            inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
            probe: Arc::clone(&desk.probe),
        };
        let mut event = live
            .open(Instant::now() + Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .event()
            .clone();
        desk.state.note_refused("x11", &event);
        desk.state.keeping_refusal(|| {
            let id = desk.state.expect_restore().unwrap();
            desk.state
                .self_writes
                .lock()
                .unwrap()
                .finalize_pending_span(id, 10, 3);
            desk.state.restore_made(&described, Some(13));
        });
        let refused_as = |desk: &Desk| desk.state.refusal().and_then(|refused| refused.token);
        assert_eq!(refused_as(&desk).as_deref(), Some("13"), "{name}");

        let transfer = clipmonger_platform::fakes::FakeTransfer::new(
            vec![TEXT.to_string()],
            text("private").into_iter().collect(),
            None,
        );
        event.native_sequence = Some(13);
        event.source_apps = Vec::new();
        event.ignored_app = false;
        event.sensitive = false;
        event.selection_indicator = None;
        let history = |desk: &Desk| {
            desk.state.handle("history.list", &json!({})).unwrap()["clips"]
                .as_array()
                .unwrap()
                .len()
        };
        assert!(!desk
            .state
            .capture_event("windows", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(history(&desk), 1, "{name}");
        assert_eq!(refused_as(&desk).as_deref(), Some("13"), "{name}");

        // Reported a second time, and by a daemon so slow that the restore
        // is no longer expected.
        for waited in [0, 3] {
            desk.state.self_write_clock = desk
                .state
                .self_write_clock
                .checked_sub(Duration::from_secs(waited))
                .unwrap();
            assert!(!desk
                .state
                .capture_event("windows", &event, &transfer, |_| {})
                .unwrap());
            assert_eq!(history(&desk), 1, "{name} after {waited} s");
        }
        assert_eq!(refused_as(&desk).as_deref(), Some("13"), "{name}");

        // The same text copied again by the user is judged as any copy.
        event.native_sequence = Some(14);
        assert!(desk
            .state
            .capture_event("windows", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(history(&desk), 2, "{name}");
    }
}

/// A recalled token that is stale must not lead to a write: that would
/// withdraw the refusal, and the refused copy would then be read.
#[test]
fn a_refused_copy_stays_unread_when_an_old_token_is_recalled() {
    let probe = Probe {
        any_token: true,
        sequence: Some(7),
        ..Probe::default()
    };
    let Some(mut desk) = desk_with("live-refused-recall", probe) else {
        return;
    };
    put_back(&desk);
    desk.copy(&text("older"));
    let newest = desk.copy(&text("newest"));
    desk.put(&text("private"));
    let live = Watched {
        inner: X11Live::new(Some(&desk.display.1), desk.state.native_denylist()),
        probe: Arc::clone(&desk.probe),
    };
    let event = live
        .open(Instant::now() + Duration::from_secs(2))
        .unwrap()
        .unwrap()
        .event()
        .clone();
    desk.state.note_refused("x11", &event);
    let offered = desk.state.refusal();
    assert!(offered.is_some(), "the refusal is offered");
    let reply = desk.delete(newest);
    assert_eq!(desk.probe.read.load(Ordering::SeqCst), 0);
    desk.assert_kept(&reply, "private");
    assert_eq!(desk.state.refusal(), offered);
}

#[test]
fn a_copy_made_between_the_check_and_the_write_survives() {
    for captured in [true, false] {
        let Some(mut desk) = desk("live-race") else {
            return;
        };
        let id = desk.copy(&text("secret"));
        let second;
        if !captured {
            desk.copy(&text("other"));
            second = X11Transfer::connect(Some(&desk.display.1)).unwrap();
            second.write(&text("secret")).unwrap();
        }
        let app = Arc::clone(&desk.app);
        *desk.probe.before_replace.lock().unwrap() = Some(Box::new(move || {
            std::thread::sleep(Duration::from_millis(20));
            app.write(&text("newer")).unwrap();
        }));
        let reply = desk.delete(id);
        desk.assert_kept(&reply, "newer");
    }
}

#[test]
fn an_owner_that_never_answers_is_left_alone() {
    let Some(mut desk) = desk("live-silent") else {
        return;
    };
    let id = desk.copy(&text("secret"));
    desk.copy(&text("other"));
    let (conn, screen) = x11rb::connect(Some(&desk.display.1)).unwrap();
    let window = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        conn.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    let clipboard = conn
        .intern_atom(false, b"CLIPBOARD")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    conn.set_selection_owner(window, clipboard, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    let started = Instant::now();
    let reply = desk.delete(id);
    // What is checked is that the wait for the owner ends at all; a loaded
    // machine takes longer than the daemon's own timeouts.
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(reply["deleted"], true);
    assert_eq!(reply["clipboard"], "unknown", "{reply}");
    let owner = conn
        .get_selection_owner(clipboard)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(owner.owner, window);
}

#[test]
fn a_clip_above_the_incr_threshold_is_recognised() {
    let Some(mut desk) = desk("live-incr") else {
        return;
    };
    let big = text(&"x".repeat(3 << 20));
    let id = desk.copy(&big);
    desk.copy(&text("other"));
    desk.put(&big);
    let reply = desk.delete(id);
    desk.assert_emptied(&reply);
}

#[test]
fn a_multi_delete_writes_the_clipboard_once() {
    let Some(mut desk) = desk("live-multi") else {
        return;
    };
    let first = desk.copy(&text("first"));
    let second = desk.copy(&text("second"));
    let third = desk.copy(&text("third"));
    let reply = desk
        .state
        .handle("history.delete", &json!({"clips": [third, first, second]}))
        .unwrap();
    desk.assert_emptied(&reply);
    assert_eq!(desk.probe.replaced.load(Ordering::SeqCst), 1);
}

type EngineRun = Box<
    dyn Fn(&mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>) -> Result<(), ()> + Send,
>;

struct Engine(EngineRun);

impl PermanentX11Engine for Engine {
    fn serving_health(&self) -> clipmonger_platform::types::Result<bool> {
        Ok(true)
    }
    fn deliver(
        &self,
        _: &clipmonger_platform::types::PasteTarget,
        _: uuid::Uuid,
        _: &[(String, Vec<u8>)],
    ) -> clipmonger_platform::types::Result<()> {
        unreachable!("deliver_with carries the restore flag")
    }
    fn deliver_with(
        &self,
        _: &clipmonger_platform::types::PasteTarget,
        _: uuid::Uuid,
        _: &[(String, Vec<u8>)],
        _: bool,
        write: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
    ) -> clipmonger_platform::types::Result<()> {
        (self.0)(write).unwrap();
        Ok(())
    }
}

/// A paste of `pasted` that puts `saved` back afterwards, with `during` run
/// while the restore is pending.
fn paste_and_restore(
    state: &Arc<DaemonState>,
    app: &Arc<X11Transfer>,
    pasted: Payloads,
    saved: Payloads,
    during: impl Fn() + Send + 'static,
) {
    use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle};
    let app = Arc::clone(app);
    let engine = Engine(Box::new(move |write| {
        let first = pasted.clone();
        write(false, &first, &mut || app.write(&first)).unwrap();
        during();
        let second = saved.clone();
        write(false, &second, &mut || app.write(&second)).unwrap();
        Ok(())
    }));
    let target = PasteTarget {
        app: AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(42),
        captured_ms: now_ms(),
    };
    state
        .deliver_x11_with_factory(uuid::Uuid::now_v7(), &target, &[], move || {
            Ok(Box::new(engine))
        })
        .unwrap();
}

#[test]
fn a_pending_paste_restore_does_not_bring_a_removed_clip_back() {
    let Some(mut desk) = desk("live-restore-pending") else {
        return;
    };
    let mut config = clipmonger_core::Config::default();
    config.popup.restore_clipboard = true;
    desk.state.set_config(config);
    desk.copy(&text("pasted"));
    let removed = desk.copy(&rich("secret"));
    let state = Arc::new(desk.state);
    let during = Arc::clone(&state);
    paste_and_restore(
        &state,
        &desk.app,
        text("pasted"),
        text("secret"),
        move || {
            during
                .handle("history.delete", &json!({ "clip": removed }))
                .unwrap();
        },
    );
    let held = desk.reader.read(TEXT, 64).unwrap();
    assert_eq!(held, b"pasted");
}

#[test]
fn a_pending_paste_restore_does_not_bring_a_removed_picture_back() {
    for copied_again in [false, true] {
        let Some(mut desk) = desk("live-restore-picture") else {
            return;
        };
        let mut config = clipmonger_core::Config::default();
        config.popup.restore_clipboard = true;
        desk.state.set_config(config);
        // A one-pixel PNG.
        let picture = vec![(
            "image/png".to_string(),
            b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x00\x00\x00\x00\x3a\x7e\x9b\x55\x00\x00\x00\x0a\x49\x44\x41\x54\x78\x9c\x63\x60\x00\x00\x00\x02\x00\x01\x48\xaf\xa4\x71\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82".to_vec(),
        )];
        desk.copy(&text("pasted"));
        let removed = desk.copy(&picture);
        if copied_again {
            desk.delete(removed);
            assert!(!desk.pump(), "the emptied clipboard is not a copy");
            // Sooner, the same content counts as one observation.
            std::thread::sleep(Duration::from_millis(2100));
            assert_ne!(desk.copy(&picture), removed, "a new clip");
        }
        let state = Arc::new(desk.state);
        let during = Arc::clone(&state);
        paste_and_restore(
            &state,
            &desk.app,
            text("pasted"),
            picture.clone(),
            move || {
                if !copied_again {
                    during
                        .handle("history.delete", &json!({ "clip": removed }))
                        .unwrap();
                }
            },
        );
        let restored = desk.reader.formats().unwrap().contains(&"image/png".into());
        assert_eq!(restored, copied_again);
    }
}

#[test]
fn a_restored_clip_is_emptied_when_removed_later() {
    let Some(mut desk) = desk("live-restored") else {
        return;
    };
    let mut config = clipmonger_core::Config::default();
    config.popup.restore_clipboard = true;
    desk.state.set_config(config);
    desk.copy(&text("pasted"));
    let removed = desk.copy(&rich("secret"));
    let state = Arc::new(desk.state);
    paste_and_restore(&state, &desk.app, text("pasted"), text("secret"), || {});
    let reply = state
        .handle("history.delete", &json!({ "clip": removed }))
        .unwrap();
    assert_eq!(reply["clipboard"], "emptied", "{reply}");
    assert_eq!(desk.reader.read(TEXT, 64).unwrap(), b"");
}

fn put_back(desk: &Desk) {
    let mut config = clipmonger_core::Config::default();
    config.popup.put_back_after_delete = true;
    desk.state.set_config(config);
}

#[test]
fn deleting_the_newest_clip_puts_the_next_one_back() {
    let Some(mut desk) = desk("live-put-back") else {
        return;
    };
    put_back(&desk);
    let oldest = desk.copy(&text("oldest"));
    let next = desk.copy(&rich("next"));
    let newest = desk.copy(&text("newest"));
    desk.state
        .handle("monitor.set", &json!({"skip_next": true}))
        .unwrap();
    let reply = desk.delete(newest);
    assert_eq!(reply["clipboard"], "put_back", "{reply}");
    assert_eq!(desk.holds_text(), "next");
    assert!(desk.formats().contains(&"text/html".to_string()));
    assert!(!desk.pump(), "our own write is not stored again");
    assert_eq!(desk.ids(), [next, oldest]);
    assert!(desk.state.last_skip.lock().unwrap().is_none());
    assert!(desk.state.skip_next_armed());
    // The clip put back is recognised when it is deleted in turn.
    let reply = desk.delete(next);
    assert_eq!(reply["clipboard"], "put_back", "{reply}");
    assert_eq!(desk.holds_text(), "oldest");
    let reply = desk.delete(oldest);
    desk.assert_emptied(&reply);
}

#[test]
fn deleting_an_older_clip_on_the_clipboard_only_empties_it() {
    let Some(mut desk) = desk("live-put-back-older") else {
        return;
    };
    put_back(&desk);
    let older = desk.copy(&text("older"));
    desk.copy(&text("newest"));
    desk.put(&text("older"));
    let reply = desk.delete(older);
    desk.assert_emptied(&reply);
}

#[test]
fn content_another_clip_still_holds_stays() {
    let Some(mut desk) = desk("live-survivor") else {
        return;
    };
    let formatted = desk.copy(&rich("secret"));
    desk.copy(&text("other"));
    let plain = desk.copy(&text("secret"));
    assert_ne!(formatted, plain);
    // What a plain paste of the formatted clip leaves behind.
    desk.state.remember_written(&[formatted], &text("secret"));
    desk.put(&text("secret"));
    let reply = desk.delete(formatted);
    desk.assert_kept(&reply, "secret");
}

impl Desk {
    /// Give the other program's clipboard window a `WM_CLASS`, through its
    /// client leader as toolkits do.
    /// The name lasts as long as the returned connection.
    #[must_use]
    fn name_app(&mut self, class: &str) -> x11rb::rust_connection::RustConnection {
        use x11rb::protocol::xproto::{AtomEnum, PropMode};
        self.put(&text("before the program has a name"));
        let (conn, screen) = x11rb::connect(Some(&self.display.1)).unwrap();
        let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let owner = conn
            .get_selection_owner(atom(b"CLIPBOARD"))
            .unwrap()
            .reply()
            .unwrap()
            .owner;
        let leader = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            leader,
            conn.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        let class = format!("{class}\0{class}\0");
        x11rb::wrapper::ConnectionExt::change_property8(
            &conn,
            PropMode::REPLACE,
            leader,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            class.as_bytes(),
        )
        .unwrap()
        .check()
        .unwrap();
        x11rb::wrapper::ConnectionExt::change_property32(
            &conn,
            PropMode::REPLACE,
            owner,
            atom(b"WM_CLIENT_LEADER"),
            AtomEnum::WINDOW,
            &[leader],
        )
        .unwrap()
        .check()
        .unwrap();
        conn
    }

    /// Copy and report why it was not stored, if it was not.
    fn try_copy(&mut self, value: &str) -> Option<&'static str> {
        *self.state.last_skip.lock().unwrap() = None;
        self.app.write(&text(value)).unwrap();
        let stored = self.pump();
        let reason = self
            .state
            .last_skip
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.reason);
        assert_eq!(stored, reason.is_none(), "{value}: {reason:?}");
        reason
    }
}

#[test]
fn a_program_rule_applies_to_x11_copies() {
    let Some(mut desk) = desk("live-rule") else {
        return;
    };
    let _editor = desk.name_app("editor");
    assert_eq!(desk.try_copy("no rules"), None);
    desk.state.config.lock().unwrap().privacy.rules =
        serde_json::from_value(json!([{"app": "editor", "store": false}])).unwrap();
    assert_eq!(desk.try_copy("refused"), Some("rule"));
    desk.state.config.lock().unwrap().privacy.rules =
        serde_json::from_value(json!([{"app": "editor"}])).unwrap();
    desk.state
        .config
        .lock()
        .unwrap()
        .privacy
        .only_listed_programs = true;
    assert_eq!(desk.try_copy("listed"), None);
}

#[test]
fn a_denylist_change_applies_to_the_next_x11_copy() {
    let Some(mut desk) = desk("live-denylist") else {
        return;
    };
    let _editor = desk.name_app("editor");
    desk.state.set_profile_dir(&desk.dir.0);
    // Made once, as at start-up.
    let live = X11Live::new(Some(&desk.display.1), desk.state.native_denylist());
    let live_ignores = || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let selection = live.open(deadline).unwrap().unwrap();
        selection.event().ignored_app
    };
    let set = |state: &DaemonState, key: &str, value: Value| {
        state
            .handle("config.set", &json!({"key": key, "value": value}))
            .unwrap();
    };
    for (turn, key) in ["privacy.denylist", "monitor.ignores"].iter().enumerate() {
        assert_eq!(desk.try_copy(&format!("open {turn}")), None, "{key}");
        set(&desk.state, key, json!(["editor"]));
        assert_eq!(desk.try_copy(&format!("shut {turn}")), Some("app"), "{key}");
        assert!(live_ignores(), "{key}");
        set(&desk.state, key, json!([]));
        assert_eq!(desk.try_copy(&format!("again {turn}")), None, "{key}");
        assert!(!live_ignores(), "{key}");
    }
}

/// An office-like copy is stored as a text clip and a picture clip; removing
/// the picture must also stop a restore of the whole copy.
#[test]
fn a_pending_paste_restore_does_not_bring_a_removed_companion_picture_back() {
    let Some(mut desk) = desk("live-restore-companion") else {
        return;
    };
    let mut config = clipmonger_core::Config::default();
    config.popup.restore_clipboard = true;
    desk.state.set_config(config);
    let picture = vec![(
        "image/png".to_string(),
        b"\x89PNG\r\n\x1a\ncompanion".to_vec(),
    )];
    desk.copy(&text("pasted"));
    let removed = desk.copy(&picture);
    let mut saved = text("office");
    saved.extend(picture);
    let state = Arc::new(desk.state);
    let during = Arc::clone(&state);
    paste_and_restore(&state, &desk.app, text("pasted"), saved, move || {
        during
            .handle("history.delete", &json!({ "clip": removed }))
            .unwrap();
    });
    assert_eq!(desk.reader.read(TEXT, 64).unwrap(), b"pasted");
    let formats = desk.reader.formats().unwrap();
    assert!(
        !formats.iter().any(|mime| mime == "image/png"),
        "{formats:?}"
    );
}

/// The real X11 paste engine; `then` copies something once it has restored,
/// before the daemon looks at the clipboard again.
struct ThenCopy {
    paste: clipmonger_backend_x11::X11Paste,
    then: Option<Box<dyn Fn() + Send>>,
}

impl PermanentX11Engine for ThenCopy {
    fn serving_health(&self) -> clipmonger_platform::types::Result<bool> {
        self.paste.serving_health()
    }
    fn restore_writer(&self) -> Option<String> {
        Some(self.paste.restore_writer())
    }
    fn deliver(
        &self,
        _: &clipmonger_platform::types::PasteTarget,
        _: uuid::Uuid,
        _: &[(String, Vec<u8>)],
    ) -> clipmonger_platform::types::Result<()> {
        unreachable!("deliver_with carries the restore flag")
    }
    fn deliver_with(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
        id: uuid::Uuid,
        payloads: &[(String, Vec<u8>)],
        restore: bool,
        write: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
    ) -> clipmonger_platform::types::Result<()> {
        self.paste
            .deliver_with(target, id, payloads, restore, write)?;
        if let Some(then) = &self.then {
            then();
        }
        Ok(())
    }
}

/// A refused copy, then a paste over it that restores it, with `newer` copied
/// right after the restore. Returns the refused token from before the paste.
fn x11_paste_over_refused(
    desk: &mut Desk,
    newer: Option<&'static str>,
    stored: &mut bool,
) -> String {
    let mut config = clipmonger_core::Config::default();
    config.popup.restore_clipboard = true;
    desk.state.set_config(config);
    desk.copy(&text("older"));
    desk.app.write(&text("private")).unwrap();
    let event = loop {
        if let Some(event) = desk.monitor.poll(Duration::from_secs(2)).unwrap().pop() {
            break event;
        }
    };
    desk.state.note_refused("x11", &event);
    let refused_as = |desk: &Desk| desk.state.refusal().and_then(|refused| refused.token);
    let before = refused_as(desk).unwrap();

    let (conn, screen) = x11rb::connect(Some(&desk.display.1)).unwrap();
    let window = conn.generate_id().unwrap();
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        conn.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    let target = clipmonger_platform::types::PasteTarget {
        app: clipmonger_platform::types::AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: clipmonger_platform::types::PlatformHandle::X11Window(u64::from(window)),
        captured_ms: super::now_ms(),
    };
    let display = desk.display.1.clone();
    let app = Arc::clone(&desk.app);
    let copied = Arc::new(AtomicBool::new(false));
    let then = newer.map(|newer| {
        let copied = Arc::clone(&copied);
        Box::new(move || {
            // The monitor stops first: capturing the newer copy is not what
            // is tested.
            copied.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            app.write(&text(newer)).unwrap();
        }) as Box<dyn Fn() + Send>
    });
    // The monitor runs beside the paste, as in the daemon: read late, the
    // event of the pasted clip would show what was restored since.
    let state = &desk.state;
    std::thread::scope(|scope| {
        let paste = scope.spawn(|| {
            state.deliver_x11_with_factory(uuid::Uuid::now_v7(), &target, &text("pasted"), || {
                Ok(Box::new(ThenCopy {
                    paste: clipmonger_backend_x11::X11Paste::connect(Some(&display))?,
                    then,
                }))
            })
        });
        while !paste.is_finished() {
            if copied.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            for event in desk.monitor.poll(Duration::from_millis(10)).unwrap() {
                *stored |= state
                    .capture_event("x11", &event, &desk.reader, |_| {})
                    .unwrap();
            }
        }
        paste.join().unwrap().unwrap();
    });
    before
}

/// The X11 paste engine restores what was there, a refused copy included.
#[test]
fn a_refused_copy_put_back_by_an_x11_paste_keeps_its_offer() {
    let Some(mut desk) = desk("live-refused-x11-paste") else {
        return;
    };
    let mut stored = false;
    let before = x11_paste_over_refused(&mut desk, None, &mut stored);
    let refused_as = |desk: &Desk| desk.state.refusal().and_then(|refused| refused.token);
    assert_eq!(desk.holds_text(), "private");

    // Named anew: the restore is another claim of the clipboard.
    let restored = refused_as(&desk);
    assert!(
        restored.is_some() && restored.as_ref() != Some(&before),
        "{restored:?}"
    );
    for event in desk.monitor.poll(Duration::from_millis(300)).unwrap() {
        stored |= desk
            .state
            .capture_event("x11", &event, &desk.reader, |_| {})
            .unwrap();
    }
    assert!(!stored, "neither the paste nor the restore is a copy");
    assert_eq!(desk.ids().len(), 1);
    assert_eq!(refused_as(&desk), restored);
    let reply = desk
        .state
        .handle("clipboard.clear_refused", &json!({}))
        .unwrap();
    assert_eq!(reply["clipboard"], "emptied", "{reply}");
}

/// An X11 copy made right after the restore has another owner: the offer
/// must not move on to it.
#[test]
fn an_x11_copy_made_right_after_a_restore_is_not_what_clear_empties() {
    let Some(mut desk) = desk("live-refused-x11-newer") else {
        return;
    };
    x11_paste_over_refused(&mut desk, Some("newer"), &mut false);
    assert_eq!(desk.holds_text(), "newer");
    let token = desk.state.refusal().and_then(|refused| refused.token);
    let reply = desk
        .state
        .handle("clipboard.clear_refused", &json!({}))
        .unwrap();
    assert_eq!(reply["clipboard"], "changed", "{reply} {token:?}");
    assert_eq!(desk.holds_text(), "newer");
}
