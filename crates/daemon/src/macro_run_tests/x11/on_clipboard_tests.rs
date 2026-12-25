// After the daemon's own clipboard writes, "paste as plain text" and a later
// macro's `[CLIPBRD]` give what is on the clipboard. The oracle is the text an
// independent X11 reader finds there; the consumers' output is what arrives in
// the window of a private Xvfb. A child of `macro_run_tests::x11` for its
// fixtures.

use super::*;
use clipmonger_backend_x11::{X11Foreground, X11Paste};
use clipmonger_platform::types::PASSWORD_HINT;

use crate::{PASTE_QUEUE_ID, PLAIN_PASTE_ID};

const A: &str = "clip-a-older";
const B: &str = "clip-b-newest";
const PERM: &str = "PERM-TEXT-own-write";
const MACRO: &str = "MACRO-TEXT-own-write";
const OTHER: &str = "other-client-copy";
const PASSWORD: &str = "pw-hunter2-secret";
const IGNORED: &str = "never-store-token-123";
const PAUSED: &str = "copied-while-paused";
const PLAIN_CHORD: &str = "ctrl+alt+v";
const QUEUE_CHORD: &str = "ctrl+alt+q";
const PERM_CHORD: &str = "ctrl+alt+j";

#[derive(Clone, Copy, Debug)]
enum Consumer {
    /// The "paste as plain text" hotkey.
    Plain,
    /// The next macro, whose text is `[CLIPBRD]`.
    Clipbrd,
}

/// What a consumer must deliver.
#[derive(Clone, Copy)]
enum Want {
    /// Exactly the clipboard's text.
    Clipboard,
    /// The clipboard's text, unless it is this one, which was never accepted.
    Never(&'static str),
    /// Nothing at all.
    Nothing,
}

type Operation = fn(&mut Screen, bool);

impl Screen {
    /// History `A`, `B`; `B` on the clipboard.
    fn ready(tag: &str, restore: bool) -> Option<Self> {
        let mut screen = Screen::new(tag, &[A, B])?;
        // As the daemon sets up its transfer: the report of a change that
        // another one has replaced already is not read.
        screen.reader =
            X11Transfer::connect_with_capture_policy(Some(&screen.display), Arc::new(|| true))
                .unwrap();
        screen.set_up(restore);
        Some(screen)
    }

    fn set_up(&self, restore: bool) {
        let mut config = clipmonger_core::Config::default();
        config.popup.delivery_dwell_ms = 10;
        config.popup.restore_clipboard = restore;
        config.popup.plain_paste_hotkey = PLAIN_CHORD.into();
        config.popup.queue_hotkey = QUEUE_CHORD.into();
        config.privacy.ignore_patterns = vec!["^never-store-".into()];
        self.desk.state.set_config(config);
    }

    /// Another daemon on the same store and screen: nothing is remembered.
    fn restart(&mut self, restore: bool) {
        drop(self.desk.runner.take());
        let store = clipmonger_core::Store::open(&self.desk.dir.0).unwrap();
        let state = Arc::new(DaemonState::new(store));
        state.set_live_clipboard(
            "x11",
            Arc::new(X11Live::new(Some(&self.display), state.native_denylist())),
        );
        let display = self.display.clone();
        *state.macros.factory.lock().unwrap() = Some(Arc::new(move |state, window| {
            Ok(
                Box::new(X11Target::new(state, window, Some(display.clone())))
                    as Box<dyn MacroTarget>,
            )
        }));
        self.desk.runner = Some(MacroRunner::start(&state));
        self.desk.state = state;
        self.set_up(restore);
    }

    /// Feed the monitor until it has been quiet for a while.
    fn quiet(&mut self) {
        let mut since = Instant::now();
        let deadline = since + Duration::from_secs(5);
        while since.elapsed() < Duration::from_millis(250) && Instant::now() < deadline {
            let events = self.monitor.poll(Duration::from_millis(20)).unwrap();
            if !events.is_empty() {
                since = Instant::now();
            }
            for event in events {
                self.desk
                    .state
                    .capture_event("x11", &event, &self.reader, |_| {})
                    .unwrap();
            }
        }
    }

    fn on_clipboard(&self) -> String {
        self.reader
            .read(TEXT, 1 << 20)
            .map(|bytes| String::from_utf8(bytes).unwrap())
            .unwrap_or_default()
    }

    fn other_copies(&mut self, text: &str) {
        self.app
            .write(&[(TEXT.to_string(), text.as_bytes().to_vec())])
            .unwrap();
        self.quiet();
    }

    fn password_copy(&mut self) {
        let bytes = PASSWORD.as_bytes().to_vec();
        self.app
            .write(&[
                (TEXT.to_string(), bytes.clone()),
                (PASSWORD_HINT.to_string(), bytes),
            ])
            .unwrap();
        self.quiet();
    }

    fn set_paused(&self, paused: bool) {
        *self.desk.state.monitoring_paused.lock().unwrap() = paused;
    }

    /// Wait for the window to hold `text`; what it holds then.
    fn arrived(&self, text: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(4);
        while self.typed() != text && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Anything more would be a second paste.
        std::thread::sleep(Duration::from_millis(100));
        self.typed()
    }

    fn clear_window(&self) {
        self.field.lock().unwrap().text.clear();
    }

    fn deliver(
        state: &DaemonState,
        display: &str,
        window: u32,
        clip: uuid::Uuid,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<(), IpcError> {
        let target = X11Foreground::connect(Some(display))
            .and_then(|front| front.target_for_window(u64::from(window)))
            .map_err(|e| IpcError::new("unavailable", e.to_string()))?;
        state
            .deliver_x11_with_factory(clip, &target, payloads, || {
                Ok(Box::new(X11Paste::connect(Some(display))?))
            })
            .map_err(|e| IpcError::new("unavailable", e.to_string()))?;
        if let Some(store) = state.store_read()?.as_ref() {
            let _ = store.bump_clip(clip, crate::recency_ms());
        }
        Ok(())
    }

    /// One press of a hotkey, delivered by the real X11 engine.
    fn press(&self, id: uuid::Uuid, chord: &str) -> Result<(), IpcError> {
        let state = &self.desk.state;
        state.execute_hotkey_with(id, Some(chord), |clip, payloads| {
            Self::deliver(state, &self.display, self.window, clip.0, payloads)
        })
    }

    /// [`Self::press`] while the monitor is fed, as the daemon's monitor thread
    /// is: our write is then seen before a restore replaces it.
    fn press_fed(&mut self, id: uuid::Uuid, chord: &'static str) -> Result<(), IpcError> {
        let state = Arc::clone(&self.desk.state);
        let (display, window) = (self.display.clone(), self.window);
        self.fed(move || {
            state.execute_hotkey_with(id, Some(chord), |clip, payloads| {
                Self::deliver(&state, &display, window, clip.0, payloads)
            })
        })
    }

    /// A paste picked in the popup, with the monitor fed meanwhile.
    fn popup_paste(&mut self, params: &Value) {
        let state = Arc::clone(&self.desk.state);
        let (display, window) = (self.display.clone(), self.window);
        let params = params.clone();
        self.fed(move || {
            state.paste_execute_with(&params, |clip, payloads| {
                Self::deliver(&state, &display, window, clip.0, payloads)?;
                Ok(json!({"pasted": true}))
            })
        })
        .expect("paste.execute");
    }

    fn fed<T: Send + 'static>(&mut self, work: impl FnOnce() -> T + Send + 'static) -> T {
        let worker = std::thread::spawn(work);
        while !worker.is_finished() {
            self.pump();
        }
        worker.join().unwrap()
    }

    fn id_holding(&self, text: &str) -> String {
        let at = self.desk.history().iter().position(|t| t == text).unwrap();
        self.desk.id_of(at)
    }

    fn delete(&mut self, text: &str) {
        let id = self.id_holding(text);
        self.desk
            .state
            .handle("history.delete", &json!({ "clip": id }))
            .unwrap();
        self.quiet();
    }

    /// Run the consumer once; what the window received, and why not if refused.
    fn consume(&mut self, consumer: Consumer, want: &str) -> (String, String) {
        self.clear_window();
        let refused = match consumer {
            Consumer::Plain => self
                .press(PLAIN_PASTE_ID, PLAIN_CHORD)
                .err()
                .map(|e| e.message),
            Consumer::Clipbrd => {
                self.desk.state.macros.states.lock().unwrap().clear();
                let id = self.desk.create("[CLIPBRD]");
                let reply = self.desk.state.handle(
                    "permanent.exec",
                    &json!({"id": id, "target": u64::from(self.window)}),
                );
                match reply {
                    Err(e) => Some(e.message),
                    Ok(reply) => {
                        assert_eq!(reply["started"], true, "{reply}");
                        let states = self.ended();
                        (states.last().is_some_and(|s| s != "done")).then(|| states.join(", "))
                    }
                }
            }
        };
        let got = if refused.is_none() && !want.is_empty() {
            self.arrived(want)
        } else {
            std::thread::sleep(Duration::from_millis(300));
            self.typed()
        };
        (got, refused.unwrap_or_default())
    }

    /// The states of the running macro once it has ended.
    fn ended(&mut self) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.pump();
            let ended = self
                .desk
                .state
                .macros
                .states
                .lock()
                .unwrap()
                .iter()
                .any(|event| event["state"] != "running");
            if ended {
                self.pump();
                return self.desk.wait();
            }
            assert!(Instant::now() < deadline, "the macro did not end");
        }
    }
}

/// `operation` with restore off and on, each consumer on a screen of its own.
fn check(tag: &str, want: Want, operation: Operation) {
    let mut failures = Vec::new();
    for restore in [false, true] {
        for consumer in [Consumer::Plain, Consumer::Clipbrd] {
            let tag = format!("onclip-{tag}-{}-{consumer:?}", u8::from(restore));
            let Some(mut screen) = Screen::ready(&tag, restore) else {
                return;
            };
            operation(&mut screen, restore);
            let held = screen.on_clipboard();
            let expected = match want {
                Want::Never(secret) if held == secret => String::new(),
                Want::Clipboard | Want::Never(_) => held.clone(),
                Want::Nothing => String::new(),
            };
            let (got, refused) = screen.consume(consumer, &expected);
            let row = format!(
                "restore={} {consumer:?}: clipboard {held:?}, want {expected:?}, delivered {got:?} {refused}",
                if restore { "on" } else { "off" }
            );
            let ok = got == expected;
            println!("{} {tag}: {row}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                failures.push(row);
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

// The operations. Each makes sure it did happen.

fn pasted(screen: &mut Screen, text: &str) {
    assert_eq!(screen.arrived(text), text, "the operation did not paste");
    screen.quiet();
}

fn create_permanent(screen: &Screen) -> uuid::Uuid {
    let made = screen
        .desk
        .state
        .handle(
            "permanent.create",
            &json!({"group": "Work", "name": "perm", "hotkey": PERM_CHORD, "body": PERM}),
        )
        .unwrap();
    made["permanent"]["id"].as_str().unwrap().parse().unwrap()
}

/// O1 without the pumping afterwards, so another copy can come first.
fn permanent_paste_unread(screen: &mut Screen) {
    let id = create_permanent(screen);
    screen.press(id, PERM_CHORD).unwrap();
    assert_eq!(screen.arrived(PERM), PERM, "the operation did not paste");
}

fn permanent_paste(screen: &mut Screen, _: bool) {
    let id = create_permanent(screen);
    screen.press_fed(id, PERM_CHORD).unwrap();
    pasted(screen, PERM);
}

/// Two pastes before the monitor looks, so the report of the first is of a
/// change that was replaced already.
fn pasted_twice_reported_late(screen: &mut Screen, _: bool) {
    let id = create_permanent(screen);
    screen.press(id, PERM_CHORD).unwrap();
    assert_eq!(screen.arrived(PERM), PERM, "the operation did not paste");
    screen.press(id, PERM_CHORD).unwrap();
    let twice = PERM.repeat(2);
    assert_eq!(screen.arrived(&twice), twice, "the operation did not paste");
    screen.quiet();
}

fn run_macro(screen: &mut Screen, body: &str) {
    assert_eq!(screen.run(body), ["running", "done"]);
    screen.quiet();
}

fn macro_paste(screen: &mut Screen, _: bool) {
    run_macro(screen, MACRO);
    pasted(screen, MACRO);
}

fn macro_set(screen: &mut Screen, _: bool) {
    run_macro(screen, "[CLIPBOARDUPPER]");
}

fn macro_to_clipboard(screen: &mut Screen, _: bool) {
    run_macro(screen, "[TOCLIPBOARD=1]");
}

fn macro_clear(screen: &mut Screen, _: bool) {
    run_macro(screen, "[CLEAR]");
}

fn together(screen: &mut Screen, _: bool) {
    let ids = [screen.id_holding(A), screen.id_holding(B)];
    screen.popup_paste(&json!({ "clips": ids }));
    pasted(screen, &format!("{A}\n{B}"));
}

fn queue(screen: &mut Screen, _: bool) {
    let ids = [screen.id_holding(A), screen.id_holding(B)];
    screen
        .desk
        .state
        .handle("paste.queue_start", &json!({ "clips": ids }))
        .unwrap();
    screen.press_fed(PASTE_QUEUE_ID, QUEUE_CHORD).unwrap();
    pasted(screen, A);
}

/// `B` copied again with HTML beside the text, then pasted as plain text.
fn plain_rich(screen: &mut Screen, _: bool) {
    screen
        .app
        .write(&[
            (TEXT.to_string(), B.as_bytes().to_vec()),
            ("text/html".to_string(), format!("<b>{B}</b>").into_bytes()),
        ])
        .unwrap();
    screen.quiet();
    screen.press_fed(PLAIN_PASTE_ID, PLAIN_CHORD).unwrap();
    pasted(screen, B);
}

fn popup_upper(screen: &mut Screen, _: bool) {
    let id = screen.id_holding(B);
    screen.popup_paste(&json!({"clip": id, "transform": "upper"}));
    pasted(screen, &B.to_uppercase());
}

fn popup_older(screen: &mut Screen, _: bool) {
    let id = screen.id_holding(A);
    screen.popup_paste(&json!({ "clip": id }));
    pasted(screen, A);
}

macro_rules! cases {
    ($($name:ident: $want:expr, $operation:expr;)+) => {$(
        #[test]
        fn $name() {
            check(stringify!($name), $want, $operation);
        }
    )+};
}

cases! {
    o1_permanent_paste: Want::Clipboard, permanent_paste;
    o2_macro_text_paste: Want::Clipboard, macro_paste;
    o3_macro_set_clipboard: Want::Clipboard, macro_set;
    o3_macro_to_clipboard_older: Want::Clipboard, macro_to_clipboard;
    o4_macro_clear_clipboard: Want::Clipboard, macro_clear;
    o5_paste_together: Want::Clipboard, together;
    o6_paste_queue: Want::Clipboard, queue;
    o7_plain_paste_of_a_rich_clip: Want::Clipboard, plain_rich;
    o8_popup_paste_with_a_transform: Want::Clipboard, popup_upper;
    o9_popup_paste_of_the_older_clip: Want::Clipboard, popup_older;
    r1_restart_then_permanent_paste: Want::Clipboard, |screen, restore| {
        screen.restart(restore);
        permanent_paste(screen, restore);
    };
    p1_password_before_permanent_paste: Want::Never(PASSWORD), |screen, restore| {
        screen.password_copy();
        permanent_paste(screen, restore);
    };
    p1_password_before_macro_paste: Want::Never(PASSWORD), |screen, restore| {
        screen.password_copy();
        macro_paste(screen, restore);
    };
    p2_password_after_permanent_paste: Want::Nothing, |screen, restore| {
        permanent_paste(screen, restore);
        screen.password_copy();
        assert_eq!(screen.on_clipboard(), PASSWORD);
    };
    p3_never_stored_copy_after_permanent_paste: Want::Nothing, |screen, restore| {
        permanent_paste(screen, restore);
        screen.other_copies(IGNORED);
        assert!(!screen.desk.history().iter().any(|t| t == IGNORED));
    };
    p5_never_stored_copy_before_permanent_paste: Want::Never(IGNORED), |screen, restore| {
        screen.other_copies(IGNORED);
        assert!(!screen.desk.history().iter().any(|t| t == IGNORED));
        permanent_paste(screen, restore);
    };
    p6_paused_copy_before_permanent_paste: Want::Never(PAUSED), |screen, restore| {
        screen.set_paused(true);
        screen.other_copies(PAUSED);
        screen.set_paused(false);
        permanent_paste(screen, restore);
    };
    r2_restart_with_a_copy_it_never_saw: Want::Never(OTHER), |screen, restore| {
        // Copied while no daemon ran: its events are dropped unread.
        screen
            .app
            .write(&[(TEXT.to_string(), OTHER.as_bytes().to_vec())])
            .unwrap();
        for _ in 0..5 {
            let _ = screen.monitor.poll(Duration::from_millis(20)).unwrap();
        }
        screen.restart(restore);
        permanent_paste(screen, restore);
    };
    p4_paused_copy_after_permanent_paste: Want::Nothing, |screen, restore| {
        permanent_paste(screen, restore);
        screen.set_paused(true);
        screen.other_copies(PAUSED);
        screen.set_paused(false);
        screen.quiet();
        assert_eq!(screen.on_clipboard(), PAUSED);
    };
    w1_another_copy_right_after_our_write: Want::Clipboard, |screen, _| {
        permanent_paste_unread(screen);
        screen.other_copies(OTHER);
        assert_eq!(screen.on_clipboard(), OTHER);
    };
    w1_another_copy_after_our_write_was_seen: Want::Clipboard, |screen, restore| {
        permanent_paste(screen, restore);
        screen.other_copies(OTHER);
        assert_eq!(screen.on_clipboard(), OTHER);
    };
    w2_newest_clip_copied_again_after_our_write: Want::Clipboard, |screen, restore| {
        permanent_paste(screen, restore);
        screen.other_copies(B);
        assert_eq!(screen.on_clipboard(), B);
    };
    d1_rich_clip_deleted_after_plain_paste: Want::Nothing, |screen, restore| {
        plain_rich(screen, restore);
        screen.delete(B);
    };
    d1_sources_deleted_after_paste_together: Want::Nothing, |screen, restore| {
        together(screen, restore);
        screen.delete(A);
        screen.delete(B);
    };
}

/// `[CLIPBRD]` after the macro's own paste is still the value at its start.
#[test]
fn m1_clipbrd_after_the_macros_own_paste_is_the_start_value() {
    for restore in [false, true] {
        let tag = format!("onclip-m1-{}", u8::from(restore));
        let Some(mut screen) = Screen::ready(&tag, restore) else {
            return;
        };
        run_macro(&mut screen, &format!("{MACRO}[CLIPBRD]"));
        let want = format!("{MACRO}{B}");
        assert_eq!(screen.arrived(&want), want, "restore={restore}");
    }
}

/// Our own writes make no clip and their text is in no log. In a process of
/// its own: the runtime log is one per process, and its output is read.
#[test]
fn n1_own_writes_are_neither_stored_nor_logged() {
    const NAME: &str = concat!(
        module_path!(),
        "::n1_own_writes_are_neither_stored_nor_logged"
    );
    let written = [PERM, MACRO, &B.to_uppercase()];
    if std::env::var_os("CLIPMONGER_ON_CLIPBOARD_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                NAME.strip_prefix("clipmonger_daemon::").unwrap_or(NAME),
                "--nocapture",
            ])
            .env("CLIPMONGER_ON_CLIPBOARD_CHILD", "1")
            .output()
            .unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{all}");
        assert!(all.contains("running 1 test"), "no test ran: {all}");
        for text in written {
            assert!(!all.contains(text), "{text} was printed");
        }
        return;
    }
    let dir = TestDir(std::env::temp_dir().join(format!("cm-onclip-log-{}", std::process::id())));
    clipmonger_core::runtime_log::init_global(&dir.0, clipmonger_core::runtime_log::Role::Daemon)
        .unwrap();
    // Shows that the file read below is the one in use.
    super::super::super::daemon_runtime_emit(
        clipmonger_core::runtime_log::Severity::Warn,
        "capture.read_skipped",
        &[("operation", "capture_read"), ("class", "timeout")],
    );
    for restore in [false, true] {
        for (at, operation) in [permanent_paste, macro_paste, macro_set]
            .into_iter()
            .enumerate()
        {
            let tag = format!("onclip-n1-{at}-{}", u8::from(restore));
            let Some(mut screen) = Screen::ready(&tag, restore) else {
                return;
            };
            operation(&mut screen, restore);
            assert_eq!(screen.desk.history().len(), 2, "operation {at}");
            for text in written {
                assert!(!screen.desk.history().iter().any(|t| t == text));
            }
        }
    }
    let log = std::fs::read_to_string(dir.0.join("logs/daemon.log")).unwrap();
    assert!(
        log.contains("capture.read_skipped"),
        "the log is not in use"
    );
    for text in written {
        assert!(!log.contains(text), "{text} is in the log");
    }
}

#[test]
fn o10_a_late_report_of_a_replaced_write() {
    check("o10", Want::Clipboard, pasted_twice_reported_late);
}
