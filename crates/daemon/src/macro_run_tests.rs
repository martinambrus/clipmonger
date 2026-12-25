//! The macro runner against a pretend window and clipboard.
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use clipmonger_platform::chord::parse;
use clipmonger_platform::keys::KeyStroke;
use serde_json::{json, Value};

use super::macro_target::{Demands, Fail, MacroTarget, Payloads, Step, StepError};
use super::test_dir::TestDir;
use super::tests::fresh_state;
use super::*;

const SECRET: &str = "MACRO-BODY-SECRET";

type Hook = Box<dyn FnMut(&DaemonState) + Send>;

/// The window and the clipboard the macro sees.
#[derive(Default)]
struct World {
    log: Vec<String>,
    clipboard: String,
    /// What the macro last put there.
    expected: String,
    saved: Option<String>,
    unfocused: bool,
    /// Lose the focus once this has been logged.
    focus_until: Option<&'static str>,
    refuse: Option<Fail>,
    /// Runs when the copy chord arrives.
    on_copy: Option<Hook>,
    /// Log each wait for the window to come back.
    note_returns: bool,
    /// Log each time the window is made ready.
    note_ready: bool,
}

impl World {
    fn note(&mut self, entry: String) {
        if self.focus_until.is_some_and(|last| entry == last) {
            self.unfocused = true;
        }
        self.log.push(entry);
    }
}

type Shared = Arc<Mutex<World>>;

fn world(shared: &Shared) -> MutexGuard<'_, World> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text_of(payloads: &[(String, Vec<u8>)]) -> String {
    clipmonger_core::plain_text::plain_text(payloads).unwrap_or_default()
}

fn name(stroke: &KeyStroke) -> String {
    let mods = stroke.mods;
    let mut out = String::new();
    for (on, label) in [
        (mods.super_key, "cmd+"),
        (mods.ctrl, "ctrl+"),
        (mods.shift, "shift+"),
    ] {
        if on {
            out.push_str(label);
        }
    }
    out + &stroke.key
}

struct Fake(Shared);

impl MacroTarget for Fake {
    fn check(&mut self, _: &DaemonState, demands: &Demands<'_>) -> Result<(), Fail> {
        match world(&self.0).refuse {
            Some(fail) if demands.input => Err(fail),
            _ => Ok(()),
        }
    }

    fn ready(&mut self, _: &DaemonState) -> Step {
        let mut world = world(&self.0);
        if world.note_ready {
            world.note("ready".to_string());
        }
        Ok(())
    }

    fn returned(&mut self, _: &DaemonState, _: &mut dyn FnMut() -> bool) -> Step {
        let mut world = world(&self.0);
        if world.note_returns {
            world.note("returned".to_string());
        }
        Ok(())
    }

    fn focused(&mut self, _: &DaemonState) -> bool {
        !world(&self.0).unfocused
    }

    fn program(&self) -> Option<String> {
        None
    }

    fn save(&mut self, _: &DaemonState) -> Step {
        let mut world = world(&self.0);
        if world.saved.is_none() {
            world.saved = Some(world.clipboard.clone());
        }
        Ok(())
    }

    fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Step {
        self.save(state)?;
        let mut world = world(&self.0);
        let text = text_of(payloads);
        world.clipboard.clone_from(&text);
        world.expected.clone_from(&text);
        world.note(format!("write {text}"));
        Ok(())
    }

    fn paste(
        &mut self,
        state: &DaemonState,
        payloads: &[(String, Vec<u8>)],
        _: &dyn Fn() -> bool,
    ) -> Step {
        if !self.focused(state) {
            return Err(StepError::Focus);
        }
        self.save(state)?;
        let mut world = world(&self.0);
        let text = text_of(payloads);
        world.clipboard.clone_from(&text);
        world.expected.clone_from(&text);
        world.note(format!("paste {text}"));
        Ok(())
    }

    fn settle(&mut self, _: &DaemonState) {}

    fn send(
        &mut self,
        state: &DaemonState,
        strokes: &[KeyStroke],
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Step<usize> {
        for (sent, stroke) in strokes.iter().enumerate() {
            if !keep_going() || !self.focused(state) {
                return Ok(sent);
            }
            let key = name(stroke);
            world(&self.0).note(format!("key {key}"));
            if *stroke == self.copy_stroke() {
                let hook = world(&self.0).on_copy.take();
                if let Some(mut hook) = hook {
                    hook(state);
                }
            }
        }
        Ok(strokes.len())
    }

    fn copy_stroke(&self) -> KeyStroke {
        KeyStroke::from(&parse("ctrl+c").unwrap())
    }

    fn copied(&mut self, _: &DaemonState, payloads: &[(String, Vec<u8>)]) {
        world(&self.0).expected = text_of(payloads);
    }

    fn restore(&mut self, state: &DaemonState, value: Option<Payloads>) {
        let (saved, unchanged) = {
            let mut world = world(&self.0);
            let unchanged = world.clipboard == world.expected;
            (world.saved.take(), unchanged)
        };
        let Some(saved) = saved.filter(|_| unchanged) else {
            return;
        };
        let value = value.map_or(saved, |payloads| text_of(&payloads));
        let payloads = vec![("text/plain;charset=utf-8".to_string(), value.clone().into())];
        let _ = state.restore_write(&payloads, true, || {
            let mut world = world(&self.0);
            world.clipboard.clone_from(&value);
            world.note(format!("restore {value}"));
            Ok::<_, ()>(())
        });
    }
}

struct Desk {
    state: Arc<DaemonState>,
    world: Shared,
    runner: Option<MacroRunner>,
    // Dropped last: the store above holds files open.
    #[cfg_attr(not(linux_wayland), allow(dead_code))]
    dir: TestDir,
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (0..3).fold(0_u32, |n, i| {
            n << 8 | u32::from(chunk.get(i).copied().unwrap_or(0))
        });
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(ABC[(n >> (18 - 6 * i) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

fn report(state: &DaemonState, text: &str, sensitive: bool) {
    static REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    // A repeated token is taken for a resent report.
    let token = REPORTS
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        .to_string();
    state
        .handle(
            "capture.report",
            &json!({
                "event": {"sensitive": sensitive},
                "payloads": {"text/plain;charset=utf-8": base64(text.as_bytes())},
                "token": token,
            }),
        )
        .unwrap();
}

fn configure(state: &DaemonState, restore: bool) {
    let mut config = clipmonger_core::Config::default();
    config.popup.delivery_dwell_ms = 10;
    config.popup.restore_clipboard = restore;
    state.set_config(config);
}

impl Desk {
    /// A history with `clips` copied in order; the last one is the clipboard.
    fn new(tag: &str, clips: &[&str]) -> Self {
        let (dir, state) = fresh_state(tag);
        let state = Arc::new(state);
        configure(&state, true);
        for text in clips {
            report(&state, text, false);
            std::thread::sleep(Duration::from_millis(3));
        }
        let shared = Shared::default();
        world(&shared).clipboard = clips.last().copied().unwrap_or_default().to_string();
        let target = Arc::clone(&shared);
        *state.macros.factory.lock().unwrap() = Some(Arc::new(move |_, _| {
            Ok(Box::new(Fake(Arc::clone(&target))) as Box<dyn MacroTarget>)
        }));
        let runner = Some(MacroRunner::start(&state));
        Self {
            state,
            world: shared,
            runner,
            dir,
        }
    }

    fn history(&self) -> Vec<String> {
        let listed = self.state.handle("history.list", &json!({})).unwrap();
        listed["clips"]
            .as_array()
            .unwrap()
            .iter()
            .map(|clip| {
                let id = clip["id"].as_str().unwrap().parse().unwrap();
                let store = self.state.store_read().unwrap();
                let (_, payloads) = store.as_ref().unwrap().get_clip(id).unwrap().unwrap();
                text_of(&payloads)
            })
            .collect()
    }

    fn id_of(&self, at: usize) -> String {
        let listed = self.state.handle("history.list", &json!({})).unwrap();
        listed["clips"][at]["id"].as_str().unwrap().to_string()
    }

    fn create(&self, body: &str) -> String {
        static NAMES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NAMES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let made = self
            .state
            .handle(
                "permanent.create",
                &json!({"group": "Work", "name": format!("m{n}"), "body": "x"}),
            )
            .unwrap();
        let mut clip = made["permanent"].clone();
        clip["kind"] = json!("Macro");
        clip["body"] = json!(body);
        self.state
            .handle("permanent.update", &json!({ "permanent": clip }))
            .unwrap();
        clip["id"].as_str().unwrap().to_string()
    }

    fn exec(&self, body: &str) -> Result<Value, IpcError> {
        let id = self.create(body);
        self.state.handle("permanent.exec", &json!({ "id": id }))
    }

    /// The states published once the macro has ended.
    fn wait(&self) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let states: Vec<String> = self
                .state
                .macros
                .states
                .lock()
                .unwrap()
                .iter()
                .map(|event| {
                    let state = event["state"].as_str().unwrap();
                    event["code"]
                        .as_str()
                        .map_or_else(|| state.to_string(), |code| format!("{state} {code}"))
                })
                .collect();
            if states.last().is_some_and(|last| last != "running") {
                return states;
            }
            assert!(
                Instant::now() < deadline,
                "the macro did not end: {states:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn run(&self, body: &str) -> Vec<String> {
        self.state.macros.states.lock().unwrap().clear();
        let reply = self.exec(body).unwrap();
        assert_eq!(reply["started"], true, "{reply}");
        self.wait()
    }

    fn log(&self) -> Vec<String> {
        world(&self.world).log.clone()
    }

    fn clipboard(&self) -> String {
        world(&self.world).clipboard.clone()
    }

    fn assert_untouched(&self) {
        assert_eq!(self.log(), Vec::<String>::new());
    }
}

#[test]
fn a_macro_pastes_presses_and_waits_in_order_and_restores_once() {
    let desk = Desk::new("macro-order", &["kept"]);
    assert_eq!(
        desk.run("a[TAB=2][WAIT=20]b[SELECTALL][ENTER]"),
        ["running", "done"]
    );
    assert_eq!(
        desk.log(),
        [
            "paste a",
            "key Tab",
            "key Tab",
            "paste b",
            if cfg!(target_os = "macos") {
                "key cmd+a"
            } else {
                "key ctrl+a"
            },
            "key Enter",
            "restore kept"
        ]
    );
    assert_eq!(desk.history(), ["kept"]);
}

#[test]
fn the_clipboard_is_not_taken_for_the_clip_moved_to_the_top() {
    let desk = Desk::new("macro-moved", &["older", "copied"]);
    desk.run("[MOVECLIP=1 TO=0]");
    assert_eq!(desk.history(), ["older", "copied"]);
    desk.run("<[CLIPBRD]>");
    assert_eq!(desk.log(), ["paste <copied>", "restore copied"]);

    // Copied again, the moved one is on the clipboard.
    report(&desk.state, "older", false);
    world(&desk.world).log.clear();
    desk.run("<[CLIPBRD]>");
    assert_eq!(desk.log()[0], "paste <older>");
}

#[test]
fn a_written_and_a_restored_clipboard_are_known_by_their_clip() {
    let desk = Desk::new("macro-written", &["older", "copied"]);
    let text = |text: &str| vec![("text/plain;charset=utf-8".to_string(), text.into())];
    let id = |at| desk.id_of(at).parse().unwrap();
    let copied: uuid::Uuid = id(0);
    let older: uuid::Uuid = id(1);
    let known = || desk.state.clip_on_clipboard().unwrap();
    assert_eq!(known(), Some(copied));
    // As a monitor that reads the copy itself notes it.
    desk.state.live.note_content(&text("copied"));
    desk.state.remember_capture(None);
    for _ in 0..40 {
        // A paste of ours that puts the clipboard back afterwards.
        desk.state.remember_written(&[older], &text("older"));
        desk.state.forget_last_capture();
        assert_eq!(known(), Some(older));
        // The mouse selection put back is not the clipboard.
        desk.state
            .restore_write(&text("selected"), false, || Ok::<_, ()>(()))
            .unwrap();
        assert_eq!(known(), Some(older));
        desk.state
            .restore_write(&text("copied"), true, || Ok::<_, ()>(()))
            .unwrap();
        assert_eq!(known(), Some(copied));
    }
    // Several clips joined are none of them.
    desk.state.remember_written(&[older, copied], &text("both"));
    assert_eq!(known(), None);
}

#[test]
fn without_the_restore_setting_the_last_paste_stays() {
    let desk = Desk::new("macro-norestore", &["kept"]);
    configure(&desk.state, false);
    assert_eq!(desk.run("a[TAB]b"), ["running", "done"]);
    assert_eq!(desk.clipboard(), "b");
}

#[test]
fn a_changed_macro_clipboard_is_what_stays() {
    let desk = Desk::new("macro-clipboard", &["older", "new"]);
    assert_eq!(
        desk.run("[CLIPBOARDUPPER]x[PASTEDEFAULT]y"),
        ["running", "done"]
    );
    assert_eq!(
        desk.log(),
        [
            "write NEW",
            "paste x",
            "paste NEW",
            "paste y",
            "restore NEW"
        ]
    );
    world(&desk.world).log.clear();
    assert_eq!(
        desk.run("[TOCLIPBOARD=1][PASTEDEFAULT]"),
        ["running", "done"]
    );
    assert_eq!(desk.log(), ["write older", "paste older"]);
    // Neither write reordered or added to the history.
    assert_eq!(desk.history(), ["new", "older"]);
}

#[test]
fn a_pick_reaches_the_target_under_either_name_of_the_window() {
    let desk = Desk::new("macro-window", &["kept"]);
    let asked: Arc<Mutex<Vec<Option<u64>>>> = Arc::default();
    let (seen, shared) = (Arc::clone(&asked), Arc::clone(&desk.world));
    *desk.state.macros.factory.lock().unwrap() = Some(Arc::new(move |_, window| {
        seen.lock().unwrap().push(window);
        Ok(Box::new(Fake(Arc::clone(&shared))) as Box<dyn MacroTarget>)
    }));
    let id = desk.create("[TAB]");
    // What the popup sends on Windows and macOS, and what the CLI sends.
    for params in [
        json!({"id": id, "target_hwnd": 41, "picked_ms": 1, "gesture": 7}),
        json!({"id": id, "target": 42}),
        json!({"id": id}),
    ] {
        desk.state.macros.states.lock().unwrap().clear();
        desk.state.handle("permanent.exec", &params).unwrap();
        assert_eq!(desk.wait(), ["running", "done"]);
    }
    assert_eq!(*asked.lock().unwrap(), [Some(41), Some(42), None]);
}

#[test]
fn a_clipboard_unknown_for_want_of_settings_is_not_read() {
    let desk = Desk::new("macro-nothing", &["older"]);
    let mut config = desk.state.config.lock().unwrap().clone();
    config.file_fallback = Some(clipmonger_core::config::FileFallback::Nothing);
    desk.state.set_config(config);
    let error = desk
        .exec("[CLIPBRDCURRENT]")
        .expect_err("the latest copy may not have been stored");
    assert_eq!(error.code, "no_clipboard");
    desk.assert_untouched();
    let test = desk
        .state
        .handle("macro.test", &json!({"body": "[CLIPBRDCURRENT]"}))
        .unwrap();
    assert_eq!(test["text"], "", "{test}");
}

#[test]
fn a_second_trigger_is_ignored_while_one_runs() {
    let desk = Desk::new("macro-one", &["kept"]);
    let first = desk.create("a[WAIT=2000]b");
    let second = desk.create("other");
    let exec = |id: &str| {
        desk.state
            .handle("permanent.exec", &json!({ "id": id }))
            .unwrap()
    };
    assert_eq!(exec(&first)["started"], true);
    assert_eq!(exec(&second)["ignored"], true);
    assert_eq!(desk.wait(), ["running", "done"]);
    assert_eq!(desk.log(), ["paste a", "paste b", "restore kept"]);
}

#[test]
fn stop_and_shutdown_end_the_macro() {
    let mut desk = Desk::new("macro-stop", &["kept"]);
    let id = desk.create("a[WAIT=9000][TAB]");
    let exec = |state: &DaemonState| {
        state
            .handle("permanent.exec", &json!({ "id": id }))
            .unwrap()
    };
    exec(&desk.state);
    let started = Instant::now();
    while desk.log().is_empty() {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        desk.state.handle("macro.stop", &json!({})).unwrap()["stopped"],
        true
    );
    assert_eq!(desk.wait(), ["running", "stopped cancelled"]);
    assert_eq!(desk.log(), ["paste a", "restore kept"]);
    desk.state.macros.states.lock().unwrap().clear();
    exec(&desk.state);
    drop(desk.runner.take());
    assert_eq!(desk.wait(), ["running", "stopped cancelled"]);
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(desk.log().iter().all(|entry| entry != "key Tab"));
}

#[test]
fn a_lost_focus_stops_everything_after_it() {
    for (tag, last) in [
        ("macro-focus-keys", "key Tab"),
        ("macro-focus-paste", "paste a"),
    ] {
        let desk = Desk::new(tag, &["kept"]);
        world(&desk.world).focus_until = Some(last);
        assert_eq!(
            desk.run("a[TAB=3]b"),
            ["running", "failed focus_changed"],
            "{tag}"
        );
        let log = desk.log();
        assert_eq!(log.iter().filter(|e| *e == "paste b").count(), 0, "{log:?}");
        assert!(
            log.iter().filter(|e| *e == "key Tab").count() <= 1,
            "{log:?}"
        );
        assert_eq!(desk.clipboard(), "kept");
    }
}

#[test]
fn what_is_known_to_fail_is_refused_before_anything_happens() {
    let desk = Desk::new("macro-refused", &["kept"]);
    let refused = |body: &str| {
        let body = format!("{SECRET}[WAIT=1]{body}");
        let err = desk.exec(&body).expect_err(&body);
        assert!(!err.message.contains(SECRET), "{}", err.message);
        err.code
    };
    assert_eq!(refused("[TAB=201]"), "too_many_keys");
    assert_eq!(refused("[INDEX=$i][DELETECLIP=$i]"), "needs_clip");
    world(&desk.world).refuse = Some(Fail::new("bad_key", "no"));
    assert_eq!(refused("[TAB]"), "bad_key");
    world(&desk.world).refuse = None;
    desk.state
        .handle("monitor.set", &json!({"skip_next": true}))
        .unwrap();
    assert_eq!(refused("[COPYWAIT]"), "not_capturing");
    desk.state.take_skip_next();
    desk.state
        .handle("monitor.set", &json!({"toggle": true}))
        .unwrap();
    assert_eq!(refused("[COPYWAIT]"), "not_capturing");
    assert_eq!(refused("[CLIPBRD]"), "no_clipboard");
    desk.state
        .handle("monitor.set", &json!({"toggle": true}))
        .unwrap();
    report(&desk.state, "password", true);
    assert_eq!(refused("[CLIPBOARDUPPER]"), "no_clipboard");
    let err = desk
        .state
        .handle(
            "permanent.exec",
            &json!({"id": desk.create("[TAB]"), "deliver": "clipboard"}),
        )
        .expect_err("a macro is not copied");
    assert_eq!(err.code, "unsupported");
    desk.assert_untouched();
    // It does not need the clipboard it replaces first.
    assert_eq!(
        desk.run("[TOCLIPBOARD=0][PASTEDEFAULT]"),
        ["running", "done"]
    );
}

#[test]
fn a_desktop_without_a_backend_refuses_typing_but_opens_windows() {
    let desk = Desk::new("macro-stub", &["kept"]);
    *desk.state.macros.factory.lock().unwrap() = None;
    let err = desk.exec("a[TAB]").expect_err("nothing to type with");
    assert_eq!(err.code, "unavailable");
    assert_eq!(
        desk.run("[WINDOWSEARCH=\"[CLIPBRD]\"][STAYOPEN]"),
        ["running", "done"]
    );
    let windows = desk.state.macros.windows.lock().unwrap().clone();
    assert_eq!(
        windows,
        [
            json!({"window": "popup", "search": "kept"}),
            json!({"window": "popup", "stay_open": true})
        ]
    );
}

fn copying(desk: &Desk, text: &'static str, sensitive: bool) {
    let shared = Arc::clone(&desk.world);
    world(&desk.world).on_copy = Some(Box::new(move |state| {
        world(&shared).clipboard = text.to_string();
        report(state, text, sensitive);
    }));
}

#[test]
fn copywait_takes_only_a_stored_copy() {
    let desk = Desk::new("macro-copywait", &["kept"]);
    copying(&desk, "selected", false);
    assert_eq!(
        desk.run("[COPYWAIT=2000][CLIPBOARDUPPER]x[PASTEDEFAULT]"),
        ["running", "done"]
    );
    assert_eq!(
        desk.log(),
        ["key ctrl+c", "write SELECTED", "paste x", "paste SELECTED"]
    );
    assert_eq!(desk.history(), ["selected", "kept"]);

    // A copy of a text copied a moment ago is a copy too.
    world(&desk.world).log.clear();
    copying(&desk, "kept", false);
    assert_eq!(
        desk.run("[TOCLIPBOARD=1][COPYWAIT=2000][PASTEDEFAULT]"),
        ["running", "done"]
    );

    world(&desk.world).log.clear();
    copying(&desk, "password", true);
    assert_eq!(
        desk.run("[COPYWAIT=2000][PASTEDEFAULT]"),
        ["running", "failed copy_refused"]
    );
    assert_eq!(desk.log(), ["key ctrl+c"]);
    assert_eq!(desk.clipboard(), "password");

    let desk = Desk::new("macro-copytimeout", &["kept"]);
    assert_eq!(
        desk.run("[COPYWAIT=100]x"),
        ["running", "failed copy_timeout"]
    );
    assert_eq!(desk.log(), ["key ctrl+c"]);
}

#[test]
fn history_commands_delete_and_move() {
    let desk = Desk::new("macro-history", &["three", "two", "one"]);
    assert_eq!(
        desk.run("[MOVECLIP=2 TO=0][DELETECLIP=1][DELETECLIP=9][POPUPITEM=0]"),
        ["running", "done"]
    );
    assert_eq!(desk.history(), ["three", "two"]);
    // Items are fixed at the start.
    assert_eq!(desk.log()[0], "paste one");

    // A clip's menu binds to the clip, not its position.
    let id =
        desk.create("[INDEX=$i][MOVECLIP=1 TO=0][TOCLIPBOARD=$i][PASTEDEFAULT][DELETECLIP=$i]");
    world(&desk.world).log.clear();
    desk.state.macros.states.lock().unwrap().clear();
    desk.state
        .handle("permanent.exec", &json!({"id": id, "clip": desk.id_of(0)}))
        .unwrap();
    assert_eq!(desk.wait(), ["running", "done"]);
    assert_eq!(desk.log()[..2], ["write three", "paste three"]);
    assert_eq!(desk.history(), ["two"]);
}

#[test]
fn a_deleted_current_clip_is_never_put_back() {
    let desk = Desk::new("macro-delete-current", &["older", "current"]);
    assert_eq!(desk.run("a[DELETECLIP=0]"), ["running", "done"]);
    assert_eq!(desk.history(), ["older"]);
    assert_eq!(desk.clipboard(), "", "{:?}", desk.log());
    assert!(desk.log().iter().all(|entry| entry != "restore current"));
}

#[test]
fn a_macro_that_presses_one_of_our_hotkeys_is_refused() {
    let desk = Desk::new("macro-own-hotkey", &["kept"]);
    desk.state
        .handle(
            "permanent.create",
            &json!({"group": "Work", "name": "bound", "body": "x", "hotkey": "shift+ctrl+s"}),
        )
        .unwrap();
    // Ctrl+Shift+S, and the popup's own.
    desk.state.config.lock().unwrap().popup.hotkey = "ctrl+alt+h".into();
    // The pretend window copies with Ctrl+C, a test on macOS with Cmd+C.
    for hotkey in ["ctrl+c", "cmd+c"] {
        desk.state
            .handle(
                "permanent.create",
                &json!({"group": "Work", "name": hotkey, "body": "x", "hotkey": hotkey}),
            )
            .unwrap();
    }
    for body in [
        r#"a[KEY="011053"]"#,
        r#"a[KEY="110048"]"#,
        "a[COPY]",
        "a[COPYWAIT]",
    ] {
        assert_eq!(desk.exec(body).expect_err(body).code, "own_hotkey");
        let reply = desk
            .state
            .handle("macro.test", &json!({ "body": body }))
            .unwrap();
        assert_eq!(reply["refused"]["code"], "own_hotkey", "{reply}");
    }
    desk.assert_untouched();
    assert_eq!(desk.run(r#"[KEY="010053"]"#).last().unwrap(), "done");
}

#[test]
fn a_test_run_reads_the_clipboard_as_a_run_does() {
    let desk = Desk::new("macro-test-moved", &["older", "copied"]);
    desk.run("[MOVECLIP=1 TO=0]");
    let reply = desk
        .state
        .handle("macro.test", &json!({"body": "[CLIPBRD],[POPUPITEM=0]"}))
        .unwrap();
    assert_eq!(reply["text"], "copied,older", "{reply}");
}

#[test]
fn a_test_run_reports_and_changes_nothing() {
    let desk = Desk::new("macro-test", &["older", "new"]);
    let reply = desk
        .state
        .handle(
            "macro.test",
            &json!({"body": "[CLIPBRD] [NOPE][DELETECLIP=0][TAB]end", "clip": desk.id_of(1)}),
        )
        .unwrap();
    assert_eq!(reply["text"], "new [NOPE]end", "{reply}");
    assert_eq!(reply["warnings"][0]["name"], "NOPE", "{reply}");
    assert_eq!(reply["actions"][1]["action"], "delete_clip", "{reply}");
    assert_eq!(reply["refused"], Value::Null);
    let reply = desk
        .state
        .handle("macro.test", &json!({"body": "[RUN]x[ENDRUN]"}))
        .unwrap();
    assert_eq!(reply["actions"][0]["command"], "x", "{reply}");
    assert_eq!(desk.history(), ["new", "older"]);
    assert!(desk.state.macros.states.lock().unwrap().is_empty());
    desk.assert_untouched();
}

/// The real X11 target against a private Xvfb and a window that takes pastes
/// and copies as a text field does.
#[cfg(linux_x11)]
mod x11 {
    use std::io::BufRead as _;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};

    use clipmonger_backend_x11::{MonitorOpts, X11Live, X11Monitor, X11Transfer};
    use clipmonger_platform::traits::{ClipboardMonitor as _, ClipboardTransfer as _};
    use clipmonger_platform::types::SubscribeKind;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{self, ConnectionExt as _, EventMask, WindowClass};
    use x11rb::protocol::Event;
    use x11rb::rust_connection::RustConnection;

    use super::super::macro_target::x11::X11Target;
    use super::*;

    const TEXT: &str = "text/plain;charset=utf-8";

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

    #[derive(Default)]
    struct Field {
        text: String,
        /// What a copy chord puts on the clipboard.
        selection: String,
        /// Move the focus away when Tab arrives.
        leave_on_tab: bool,
        /// Keys pressed in the other window.
        stray: usize,
    }

    fn make_window(conn: &RustConnection, screen: usize) -> u32 {
        let window = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            conn.setup().roots[screen].root,
            0,
            0,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &xproto::CreateWindowAux::new().event_mask(EventMask::KEY_PRESS),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(window).unwrap().check().unwrap();
        window
    }

    fn focus(conn: &RustConnection, window: u32) {
        conn.set_input_focus(xproto::InputFocus::PARENT, window, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
    }

    fn serve(
        conn: &RustConnection,
        display: &str,
        windows: (u32, u32),
        field: &Mutex<Field>,
        stop: &AtomicBool,
    ) {
        let clipboard = X11Transfer::connect(Some(display)).unwrap();
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = conn
            .get_keyboard_mapping(min, max - min + 1)
            .unwrap()
            .reply()
            .unwrap();
        let per = usize::from(map.keysyms_per_keycode);
        while !stop.load(Ordering::SeqCst) {
            let Some(event) = conn.poll_for_event().unwrap() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            let Event::KeyPress(press) = event else {
                continue;
            };
            let keysym = map.keysyms[usize::from(press.detail - min) * per];
            let ctrl = u16::from(press.state) & 4 != 0;
            let mut field = field.lock().unwrap();
            if press.event != windows.0 {
                field.stray += 1;
                continue;
            }
            match (ctrl, keysym) {
                (true, 0x76) => {
                    let pasted = clipboard.read(TEXT, 1 << 20).unwrap();
                    field.text.push_str(&String::from_utf8(pasted).unwrap());
                }
                (true, 0x63) => {
                    let selection = field.selection.clone().into_bytes();
                    clipboard.write(&[(TEXT.to_string(), selection)]).unwrap();
                }
                (false, 0xff09) => {
                    field.text.push('\t');
                    if field.leave_on_tab {
                        focus(conn, windows.1);
                    }
                }
                _ => {}
            }
        }
    }

    struct Screen {
        desk: Desk,
        monitor: X11Monitor,
        reader: X11Transfer,
        app: X11Transfer,
        field: Arc<Mutex<Field>>,
        window: u32,
        conn: Arc<RustConnection>,
        stop: Arc<AtomicBool>,
        worker: Option<std::thread::JoinHandle<()>>,
        _server: Display,
        display: String,
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            drop(self.desk.runner.take());
            self.stop.store(true, Ordering::SeqCst);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    impl Screen {
        /// `clips` copied in order by another program.
        fn new(tag: &str, clips: &[&str]) -> Option<Self> {
            let server = display()?;
            let name = server.1.clone();
            let desk = Desk::new(tag, &[]);
            desk.state.set_live_clipboard(
                "x11",
                Arc::new(X11Live::new(Some(&name), desk.state.native_denylist())),
            );
            let (conn, screen) = x11rb::connect(Some(&name)).unwrap();
            let conn = Arc::new(conn);
            let window = make_window(&conn, screen);
            let other = make_window(&conn, screen);
            focus(&conn, window);
            let field = Arc::new(Mutex::new(Field::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let worker = {
                let (conn, name) = (Arc::clone(&conn), name.clone());
                let (field, stop) = (Arc::clone(&field), Arc::clone(&stop));
                std::thread::spawn(move || serve(&conn, &name, (window, other), &field, &stop))
            };
            let target = name.clone();
            *desk.state.macros.factory.lock().unwrap() = Some(Arc::new(move |state, window| {
                Ok(
                    Box::new(X11Target::new(state, window, Some(target.clone())))
                        as Box<dyn MacroTarget>,
                )
            }));
            let mut monitor = X11Monitor::connect_with_capture_snapshot(
                Some(&name),
                MonitorOpts {
                    capture_primary: false,
                    debounce_ms: 0,
                    denylist: vec![],
                    max_bytes: 16 << 20,
                },
                desk.state.native_denylist(),
                Arc::new(|_| None),
            )
            .unwrap();
            monitor.subscribe(&[SubscribeKind::Clipboard]).unwrap();
            let _ = monitor.poll(Duration::from_millis(100)).unwrap();
            let mut screen = Self {
                desk,
                monitor,
                reader: X11Transfer::connect(Some(&name)).unwrap(),
                app: X11Transfer::connect(Some(&name)).unwrap(),
                field,
                window,
                conn,
                stop,
                worker: Some(worker),
                display: name,
                _server: server,
            };
            for text in clips {
                screen
                    .app
                    .write(&[(TEXT.to_string(), text.as_bytes().to_vec())])
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while screen.desk.history().first().map(String::as_str) != Some(*text) {
                    screen.pump();
                    assert!(Instant::now() < deadline, "the copy was not stored");
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            Some(screen)
        }

        fn pump(&mut self) {
            for event in self.monitor.poll(Duration::from_millis(20)).unwrap() {
                self.desk
                    .state
                    .capture_event("x11", &event, &self.reader, |_| {})
                    .unwrap();
            }
        }

        /// Run `body` in the window, feeding the daemon's monitor meanwhile.
        fn run(&mut self, body: &str) -> Vec<String> {
            self.desk.state.macros.states.lock().unwrap().clear();
            let id = self.desk.create(body);
            let reply = self
                .desk
                .state
                .handle(
                    "permanent.exec",
                    &json!({"id": id, "target": u64::from(self.window)}),
                )
                .unwrap();
            assert_eq!(reply["started"], true, "{reply}");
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

        fn clipboard(&self) -> String {
            String::from_utf8(self.reader.read(TEXT, 1 << 20).unwrap()).unwrap()
        }

        fn typed(&self) -> String {
            self.field.lock().unwrap().text.clone()
        }

        fn no_key_down(&self) -> bool {
            let keys = self.conn.query_keymap().unwrap().reply().unwrap().keys;
            keys.iter().all(|byte| *byte == 0)
        }
    }

    #[test]
    fn a_macro_types_into_the_window_and_restores_the_clipboard() {
        let Some(mut screen) = Screen::new("macro-x11", &["original"]) else {
            return;
        };
        assert_eq!(screen.run("hello[TAB]world"), ["running", "done"]);
        assert_eq!(screen.typed(), "hello\tworld");
        assert_eq!(screen.clipboard(), "original");
        assert_eq!(screen.desk.history(), ["original"]);
        assert!(screen.no_key_down());
    }

    #[test]
    fn a_refused_copy_that_a_macro_puts_back_is_still_refused() {
        let Some(mut screen) = Screen::new("macro-x11-refused", &["original"]) else {
            return;
        };
        screen
            .app
            .write(&[(TEXT.to_string(), b"private".to_vec())])
            .unwrap();
        // Refused, as for an ignored program: the daemon never stores it.
        let deadline = Instant::now() + Duration::from_secs(5);
        let event = loop {
            let mut seen = screen.monitor.poll(Duration::from_millis(50)).unwrap();
            if let Some(event) = seen.pop() {
                break event;
            }
            assert!(Instant::now() < deadline, "the copy was not seen");
        };
        let live = X11Live::new(Some(&screen.display), screen.desk.state.native_denylist());
        let open = || {
            clipmonger_platform::live::LiveClipboard::open(
                &live,
                Instant::now() + Duration::from_secs(2),
            )
            .unwrap()
            .unwrap()
        };
        screen.desk.state.note_refused("x11", &event);
        assert_eq!(screen.run("a[TAB]b"), ["running", "done"]);
        assert_eq!(screen.clipboard(), "private");
        let token = screen
            .desk
            .state
            .refusal()
            .and_then(|refused| refused.token)
            .expect("the refused copy is no longer offered for clearing");
        let held = open().holds(&token);
        assert!(
            held,
            "the offer names another selection than the restored one"
        );
        assert_eq!(screen.desk.history(), ["original"]);
    }

    #[test]
    fn a_focus_moved_halfway_gets_nothing() {
        let Some(mut screen) = Screen::new("macro-x11-focus", &["original"]) else {
            return;
        };
        screen.field.lock().unwrap().leave_on_tab = true;
        assert_eq!(
            screen.run("a[TAB][WAIT=200][TAB=3]b"),
            ["running", "failed focus_changed"]
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(screen.typed(), "a\t");
        assert_eq!(screen.field.lock().unwrap().stray, 0);
        assert_eq!(screen.clipboard(), "original");
        assert!(screen.no_key_down());
    }

    #[test]
    fn a_copy_equal_to_the_macros_own_write_is_taken() {
        let Some(mut screen) = Screen::new("macro-x11-copy", &["same", "newest"]) else {
            return;
        };
        screen.field.lock().unwrap().selection = "same".into();
        assert_eq!(
            screen.run("[TOCLIPBOARD=1][COPYWAIT=3000][CLIPBOARDUPPER][PASTEDEFAULT]"),
            ["running", "done"]
        );
        assert_eq!(screen.typed(), "SAME");
        assert_eq!(screen.clipboard(), "SAME");
        assert_eq!(screen.desk.history(), ["same", "newest"]);
    }

    #[test]
    fn deleting_the_current_clip_leaves_nothing_of_it_on_the_clipboard() {
        let Some(mut screen) = Screen::new("macro-x11-delete", &["older", "current"]) else {
            return;
        };
        assert_eq!(screen.run("a[DELETECLIP=0]"), ["running", "done"]);
        assert_eq!(screen.typed(), "a");
        assert_eq!(screen.clipboard(), "");
        assert_eq!(screen.desk.history(), ["older"]);
        assert_eq!(screen.run("[DELETECLIP=0]"), ["running", "done"]);
        assert_eq!(screen.desk.history(), Vec::<String>::new());
    }
}

#[cfg(target_os = "linux")]
#[path = "macro_run_program_tests.rs"]
mod programs;

#[cfg(unix)]
#[path = "macro_run_script_tests.rs"]
mod scripts;

#[cfg(linux_wayland)]
#[path = "macro_target_tests.rs"]
mod targets;
