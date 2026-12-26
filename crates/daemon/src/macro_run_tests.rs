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
#[allow(clippy::struct_excessive_bools)] // Independent switches of one fake.
struct World {
    log: Vec<String>,
    clipboard: String,
    /// What the macro last put there.
    expected: String,
    saved: Option<String>,
    unfocused: bool,
    program: Option<String>,
    /// Lose the focus once this has been logged.
    focus_until: Option<&'static str>,
    refuse: Option<Fail>,
    /// Runs when the copy chord arrives.
    on_copy: Option<Hook>,
    /// Log each wait for the window to come back.
    note_returns: bool,
    /// Log each time the window is made ready.
    note_ready: bool,
    /// The window cannot be made ready (focus lost before the first step).
    fail_ready: bool,
    /// Set for a window that tells: it has a paste once asked this often.
    reads_after: Option<u32>,
    /// A target that never puts the clipboard back.
    cannot_restore: bool,
    /// Fail each paste after the text went out.
    fail_paste: bool,
    polls_left: u32,
    /// When each entry of the log was made.
    times: Vec<Instant>,
}

impl World {
    fn note(&mut self, entry: String) {
        if self.focus_until.is_some_and(|last| entry == last) {
            self.unfocused = true;
        }
        self.log.push(entry);
        self.times.push(Instant::now());
    }

    fn when(&self, entry: &str) -> Instant {
        let at = self.log.iter().position(|logged| logged == entry);
        self.times[at.unwrap_or_else(|| panic!("no {entry} in {:?}", self.log))]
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
        if world.fail_ready {
            return Err(StepError::Focus);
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
        world(&self.0).program.clone()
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
        world.polls_left = world.reads_after.unwrap_or(0);
        if world.fail_paste {
            return Err(StepError::Failed);
        }
        Ok(())
    }

    fn restores(&self) -> bool {
        !world(&self.0).cannot_restore
    }

    fn tells_reads(&self) -> bool {
        world(&self.0).reads_after.is_some()
    }

    fn paste_taken(&mut self, _: &DaemonState) -> bool {
        let mut world = world(&self.0);
        if world.reads_after.is_none() {
            return false;
        }
        if world.polls_left > 0 {
            world.polls_left -= 1;
            if world.polls_left == 0 {
                world.note("read".to_string());
            }
        }
        world.polls_left == 0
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
        if !self.restores() {
            return;
        }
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

/// As [`configure`], with a paste given `dwell` milliseconds to be read.
fn configure_dwell(state: &DaemonState, restore: bool, dwell: u64) {
    let mut config = clipmonger_core::Config::default();
    config.popup.delivery_dwell_ms = dwell;
    config.popup.restore_clipboard = restore;
    state.set_config(config);
}

/// The pretend desktop for a daemon another test made; the closure reads
/// what the macros did.
pub(super) fn pretend_desktop(state: &Arc<DaemonState>) -> (MacroRunner, impl Fn() -> Vec<String>) {
    let shared = Shared::default();
    let target = Arc::clone(&shared);
    *state.macros.factory.lock().unwrap() = Some(Arc::new(move |_, _| {
        Ok(Box::new(Fake(Arc::clone(&target))) as Box<dyn MacroTarget>)
    }));
    (MacroRunner::start(state), move || {
        world(&shared).log.clone()
    })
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
fn keys_after_a_paste_wait_until_it_was_read() {
    let desk = Desk::new("macro-keys-read", &["kept"]);
    configure_dwell(&desk.state, true, 3000);
    world(&desk.world).reads_after = Some(3);
    assert_eq!(desk.run("a[TAB]"), ["running", "done"]);
    assert_eq!(desk.log(), ["paste a", "read", "key Tab", "restore kept"]);

    // Never read, they follow once the dwell is over.
    configure_dwell(&desk.state, true, 500);
    world(&desk.world).reads_after = Some(u32::MAX);
    world(&desk.world).log.clear();
    world(&desk.world).times.clear();
    assert_eq!(desk.run("a[TAB]"), ["running", "done"]);
    let world = world(&desk.world);
    assert!(world.when("key Tab") - world.when("paste a") >= Duration::from_millis(500));
}

/// Pins today's behaviour.
#[test]
fn a_window_that_cannot_tell_gets_keys_after_the_usual_pause() {
    let desk = Desk::new("macro-keys-pause", &["kept"]);
    configure_dwell(&desk.state, true, 3000);
    assert_eq!(desk.run("a[TAB]"), ["running", "done"]);
    let world = world(&desk.world);
    let pause = world.when("key Tab") - world.when("paste a");
    assert!(pause >= Duration::from_millis(200), "{pause:?}");
    assert!(pause < Duration::from_millis(1500), "{pause:?}");
}

#[test]
fn without_restore_the_next_write_waits_for_the_last_paste_to_be_read() {
    let desk = Desk::new("macro-left-read", &["kept"]);
    configure_dwell(&desk.state, false, 3000);
    world(&desk.world).reads_after = Some(3);
    assert_eq!(desk.run("a"), ["running", "done"]);
    assert_eq!(desk.log(), ["paste a"]);
    assert_eq!(desk.run("[TOCLIPBOARD=0]"), ["running", "done"]);
    assert_eq!(desk.log(), ["paste a", "read", "write kept"]);

    // The window's own copy replaces the clipboard as a write does.
    assert_eq!(desk.run("b"), ["running", "done"]);
    world(&desk.world).log.clear();
    assert_eq!(desk.run("[CUT]"), ["running", "done"]);
    assert_eq!(desk.log()[0], "read", "{:?}", desk.log());
}

#[test]
fn without_restore_a_paste_from_the_popup_waits_for_the_last_one() {
    let desk = Desk::new("macro-left-popup", &["kept"]);
    configure_dwell(&desk.state, false, 3000);
    world(&desk.world).reads_after = Some(3);
    assert_eq!(desk.run("a"), ["running", "done"]);
    // No backend pastes here; the wait comes before that is found out.
    let _ = desk
        .state
        .handle("paste.execute", &json!({"clip": desk.id_of(0)}));
    assert_eq!(desk.log(), ["paste a", "read"]);
}

#[cfg(linux_x11)]
#[test]
fn without_restore_a_hotkey_paste_on_x11_waits_for_the_last_one() {
    let desk = Desk::new("macro-left-hotkey", &["kept"]);
    configure_dwell(&desk.state, false, 3000);
    world(&desk.world).reads_after = Some(3);
    assert_eq!(desk.run("a"), ["running", "done"]);
    let target = clipmonger_platform::types::PasteTarget {
        app: clipmonger_platform::types::AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: clipmonger_platform::types::PlatformHandle::X11Window(1),
        captured_ms: 0,
    };
    let none = || {
        Err(clipmonger_platform::types::Error::Unavailable(
            "no engine".into(),
        ))
    };
    let _ = desk
        .state
        .deliver_x11_with_factory(uuid::Uuid::nil(), &target, &[], none);
    assert_eq!(desk.log(), ["paste a", "read"]);
}

#[test]
fn without_restore_a_window_that_cannot_tell_is_given_the_dwell() {
    let desk = Desk::new("macro-left-dwell", &["kept"]);
    configure_dwell(&desk.state, false, 700);
    assert_eq!(desk.run("a"), ["running", "done"]);
    assert_eq!(desk.run("[TOCLIPBOARD=0]"), ["running", "done"]);
    let world = world(&desk.world);
    let gap = world.when("write kept") - world.when("paste a");
    assert!(gap >= Duration::from_millis(700), "{gap:?}");
}

#[test]
fn a_failed_paste_is_given_the_time_to_be_read_before_the_restore() {
    let desk = Desk::new("macro-failed-paste", &["kept"]);
    configure_dwell(&desk.state, true, 700);
    world(&desk.world).fail_paste = true;
    assert_eq!(desk.run("a")[0], "running");
    let world = world(&desk.world);
    let gap = world.when("restore kept") - world.when("paste a");
    assert!(gap >= Duration::from_millis(700), "{gap:?}");
}

#[test]
fn a_target_that_cannot_restore_ends_at_once_and_the_next_write_waits() {
    let desk = Desk::new("macro-no-restore-target", &["kept"]);
    configure_dwell(&desk.state, true, 2000);
    world(&desk.world).cannot_restore = true;
    assert_eq!(desk.run("a"), ["running", "done"]);
    let ended = world(&desk.world).when("paste a").elapsed();
    assert!(ended < Duration::from_millis(1500), "{ended:?}");
    assert_eq!(desk.run("[TOCLIPBOARD=0]"), ["running", "done"]);
    let world = world(&desk.world);
    let gap = world.when("write kept") - world.when("paste a");
    assert!(gap >= Duration::from_millis(2000), "{gap:?}");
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
    // Only an older version bound those, so they go straight into the store.
    for hotkey in ["ctrl+c", "cmd+c"] {
        desk.state
            .with_store(|store| {
                store
                    .create_permanent("Work", hotkey, Some(hotkey), "x")
                    .map_err(|e| IpcError::new(e.code(), e.to_string()))
            })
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

fn plain_paste(desk: &Desk) -> Result<String, String> {
    desk.state
        .plain_paste_payloads()
        .map(|payloads| text_of(&payloads))
        .map_err(|e| e.code)
}

#[test]
fn plain_paste_takes_the_clipboard_and_not_the_top_of_the_history() {
    let desk = Desk::new("plain-paste-moved", &["older", "copied"]);
    desk.run("[MOVECLIP=1 TO=0]");
    assert_eq!(desk.history(), ["older", "copied"]);
    assert_eq!(plain_paste(&desk).as_deref(), Ok("copied"));
}

#[test]
fn plain_paste_is_refused_while_capture_is_paused() {
    let desk = Desk::new("plain-paste-paused", &["kept"]);
    desk.state
        .handle("monitor.set", &json!({"toggle": true}))
        .unwrap();
    assert_eq!(plain_paste(&desk), Err("unavailable".to_string()));
}

#[cfg(linux_wayland)]
#[test]
fn a_macros_shortcut_says_that_it_runs_it() {
    let desk = Desk::new("macro-shortcut", &["kept"]);
    desk.create("[TAB]");
    let mut clip =
        desk.state.handle("permanent.list", &json!({})).unwrap()["permanents"][0].clone();
    clip["hotkey"] = json!("ctrl+alt+m");
    let name = clip["name"].as_str().unwrap().to_string();
    desk.state
        .handle("permanent.update", &json!({ "permanent": clip }))
        .unwrap();
    let bindings = crate::portal::plan_bindings("", &desk.state.portal_permanents());
    assert_eq!(bindings[0].label, format!("Clipmonger: run {name}"));
}

#[test]
fn a_test_of_a_clip_menu_macro_uses_the_newest_clip() {
    let desk = Desk::new("macro-test-index", &["older", "newest"]);
    let body = "[INDEX=$i][TOCLIPBOARD=$i][CLIPBRDCURRENT]";
    let test = |params: Value| desk.state.handle("macro.test", &params).unwrap();
    let reply = test(json!({ "body": body }));
    assert_eq!(reply["refused"], Value::Null, "{reply}");
    assert_eq!(reply["text"], "newest", "{reply}");
    assert_eq!(reply["newest_clip"], true, "{reply}");
    // A clip that is named wins.
    let reply = test(json!({ "body": body, "clip": desk.id_of(1) }));
    assert_eq!(reply["text"], "older", "{reply}");
    assert_eq!(reply["newest_clip"], false, "{reply}");
    let reply = test(json!({ "body": "[CLIPBRD]" }));
    assert_eq!(reply["newest_clip"], false, "{reply}");
    let empty = Desk::new("macro-test-index-empty", &[]);
    let reply = empty
        .state
        .handle("macro.test", &json!({ "body": body }))
        .unwrap();
    assert_eq!(reply["refused"]["code"], "needs_clip", "{reply}");
    assert_eq!(reply["newest_clip"], false, "{reply}");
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

    mod on_clipboard_tests;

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

    /// How long the wait after a macro paste lasts, against an app that reads
    /// the clipboard on the connection that owns its window, as programs do.
    mod wait {
        use std::collections::VecDeque;

        use x11rb::protocol::xproto::Atom;

        use super::*;

        const FIVE: &str = "f1[TAB]f2[TAB]f3[TAB]f4[TAB]f5";
        /// Sooner than this, an app that has not read is left without its text.
        const FULL_WAIT: Duration = Duration::from_millis(1150);
        /// The full wait and the pause before the next Ctrl+V take longer, so
        /// a shorter gap means the wait ended early.
        const EARLY: Duration = Duration::from_millis(1350);

        /// Eight bytes a number, so that a lost or repeated piece shows.
        fn numbered(count: u32) -> String {
            use std::fmt::Write as _;
            (0..count).fold(String::new(), |mut out, n| {
                write!(out, "{n:08}").unwrap();
                out
            })
        }

        /// What the app does on Ctrl+V.
        #[derive(Clone, Copy)]
        enum Paste {
            Ignore,
            /// Asks what is offered and never for the text.
            Targets,
            /// Asks for the text this long after the key.
            Read(Duration),
        }

        #[derive(Clone, Copy)]
        struct Habit {
            paste: Paste,
            /// Ask once more this long after the text arrived.
            again: Option<Duration>,
            /// Another program reads the clipboard as soon as the key arrives.
            onlooker: bool,
            /// What the app takes to deal with each piece of a large transfer.
            chunk_pause: Duration,
            /// Ask for the old Latin-1 form as soon as the key arrives.
            string_first: bool,
        }

        impl Habit {
            fn new(paste: Paste) -> Self {
                Self {
                    paste,
                    again: None,
                    onlooker: false,
                    chunk_pause: Duration::from_millis(100),
                    string_first: false,
                }
            }

            fn reads_after(millis: u64) -> Self {
                Self::new(Paste::Read(Duration::from_millis(millis)))
            }
        }

        /// One Ctrl+V and what the app did about it.
        struct Pasted {
            at: Instant,
            asked: Vec<Instant>,
            got: Vec<(Instant, String)>,
        }

        #[derive(Default)]
        struct Seen {
            pastes: Vec<Pasted>,
            onlooker: Vec<String>,
            targets: usize,
            busy: bool,
        }

        enum Next {
            Ask,
            /// Accept the piece of a large transfer, which asks for the next.
            Delete,
        }

        struct App {
            conn: Arc<RustConnection>,
            window: u32,
            other: Option<String>,
            habit: Habit,
            seen: Arc<Mutex<Seen>>,
            field: Arc<Mutex<Field>>,
            clipboard: Atom,
            utf8: Atom,
            string: Atom,
            targets: Atom,
            incr: Atom,
            property: Atom,
            /// Keys not yet acted on: a program handles them after its paste.
            keys: VecDeque<(Instant, u32, Option<u32>)>,
            due: Option<(Instant, Next)>,
            /// The pieces of a large transfer received so far.
            parts: Option<Vec<u8>>,
            awaiting_part: bool,
            busy: bool,
        }

        impl App {
            fn atom(conn: &RustConnection, name: &str) -> Atom {
                conn.intern_atom(false, name.as_bytes())
                    .unwrap()
                    .reply()
                    .unwrap()
                    .atom
            }

            fn serve(mut self, stop: &AtomicBool) {
                let setup = self.conn.setup();
                let (min, max) = (setup.min_keycode, setup.max_keycode);
                let map = self
                    .conn
                    .get_keyboard_mapping(min, max - min + 1)
                    .unwrap()
                    .reply()
                    .unwrap();
                let per = usize::from(map.keysyms_per_keycode);
                while !stop.load(Ordering::SeqCst) {
                    let event = self.conn.poll_for_event().unwrap();
                    let idle = event.is_none();
                    match event {
                        Some(Event::KeyPress(press)) if press.event == self.window => {
                            let keysym = map.keysyms[usize::from(press.detail - min) * per];
                            let ctrl = u16::from(press.state) & 4 != 0;
                            let at = Instant::now();
                            let number = (ctrl && keysym == 0x76).then(|| self.pressed_paste(at));
                            let paste = number.map(|n| u32::try_from(n).unwrap());
                            self.keys.push_back((at, keysym, paste));
                        }
                        Some(Event::SelectionNotify(notify)) => self.answered(notify.property),
                        Some(Event::PropertyNotify(notify))
                            if notify.atom == self.property
                                && notify.state == xproto::Property::NEW_VALUE
                                && self.awaiting_part =>
                        {
                            self.part();
                        }
                        _ => {}
                    }
                    if self.due.as_ref().is_some_and(|due| Instant::now() >= due.0) {
                        match self.due.take().unwrap().1 {
                            Next::Ask => self.ask(self.utf8),
                            Next::Delete => self.delete(),
                        }
                    }
                    while !self.busy {
                        let Some((_, keysym, paste)) = self.keys.pop_front() else {
                            break;
                        };
                        if paste.is_some() {
                            self.paste();
                        } else if keysym == 0xff09 {
                            self.field.lock().unwrap().text.push('\t');
                        }
                    }
                    self.seen.lock().unwrap().busy = self.busy || !self.keys.is_empty();
                    if idle {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
            }

            /// Logged on arrival, however long the key then waits its turn.
            fn pressed_paste(&mut self, at: Instant) -> usize {
                if let Some(other) = &self.other {
                    let reader = X11Transfer::connect(Some(other)).unwrap();
                    let text = String::from_utf8(reader.read(TEXT, 4 << 20).unwrap()).unwrap();
                    self.seen.lock().unwrap().onlooker.push(text);
                }
                let mut seen = self.seen.lock().unwrap();
                seen.busy = true;
                seen.pastes.push(Pasted {
                    at,
                    asked: Vec::new(),
                    got: Vec::new(),
                });
                seen.pastes.len() - 1
            }

            /// The paste whose turn it is: the earliest one not queued.
            fn current(&self, seen: &Seen) -> usize {
                let queued = self.keys.iter().filter(|key| key.2.is_some()).count();
                seen.pastes.len() - 1 - queued
            }

            fn paste(&mut self) {
                match self.habit.paste {
                    Paste::Ignore => {}
                    Paste::Targets => {
                        self.busy = true;
                        self.ask(self.targets);
                    }
                    Paste::Read(after) => {
                        self.busy = true;
                        // Counted from the key's arrival, not from its turn.
                        let at = {
                            let seen = self.seen.lock().unwrap();
                            seen.pastes[self.current(&seen)].at
                        };
                        self.due = Some((at + after, Next::Ask));
                        if self.habit.string_first {
                            self.ask(self.string);
                        }
                    }
                }
            }

            fn ask(&mut self, target: Atom) {
                {
                    let mut seen = self.seen.lock().unwrap();
                    let current = self.current(&seen);
                    seen.pastes[current].asked.push(Instant::now());
                }
                self.conn
                    .convert_selection(
                        self.window,
                        self.clipboard,
                        target,
                        self.property,
                        x11rb::CURRENT_TIME,
                    )
                    .unwrap()
                    .check()
                    .unwrap();
            }

            fn take(&self, delete: bool) -> xproto::GetPropertyReply {
                self.conn
                    .get_property(
                        delete,
                        self.window,
                        self.property,
                        xproto::AtomEnum::ANY,
                        0,
                        1 << 22,
                    )
                    .unwrap()
                    .reply()
                    .unwrap()
            }

            fn delete(&mut self) {
                self.awaiting_part = self.parts.is_some();
                self.conn
                    .delete_property(self.window, self.property)
                    .unwrap()
                    .check()
                    .unwrap();
            }

            fn answered(&mut self, property: Atom) {
                if property == x11rb::NONE {
                    // Then the app waits for its turn to ask for UTF-8.
                    if !self.habit.string_first {
                        self.received(b"<refused>".to_vec());
                    }
                    return;
                }
                let reply = self.take(false);
                if reply.type_ == self.incr {
                    self.parts = Some(Vec::new());
                    self.due = Some((Instant::now() + self.habit.chunk_pause, Next::Delete));
                    return;
                }
                self.delete();
                if reply.type_ == u32::from(xproto::AtomEnum::ATOM) {
                    self.seen.lock().unwrap().targets += 1;
                    self.busy = false;
                } else {
                    self.received(reply.value);
                }
            }

            fn part(&mut self) {
                let reply = self.take(false);
                if reply.type_ == x11rb::NONE {
                    return;
                }
                self.awaiting_part = false;
                if reply.value.is_empty() {
                    let value = self.parts.take().unwrap();
                    self.delete();
                    self.received(value);
                } else {
                    self.parts.as_mut().unwrap().extend(reply.value);
                    self.due = Some((Instant::now() + self.habit.chunk_pause, Next::Delete));
                }
            }

            fn received(&mut self, value: Vec<u8>) {
                let value = String::from_utf8(value).unwrap();
                let mut seen = self.seen.lock().unwrap();
                let current = self.current(&seen);
                let got = &mut seen.pastes[current].got;
                got.push((Instant::now(), value.clone()));
                if got.len() == 1 {
                    self.field.lock().unwrap().text.push_str(&value);
                    if let Some(again) = self.habit.again {
                        self.due = Some((Instant::now() + again, Next::Ask));
                        return;
                    }
                }
                self.busy = false;
            }
        }

        /// A `Screen` with this app in its window and the shipped dwell.
        fn screen(
            tag: &str,
            clips: &[&str],
            habit: Habit,
            restore: bool,
        ) -> Option<(Screen, Arc<Mutex<Seen>>)> {
            let mut screen = Screen::new(tag, clips)?;
            let mut config = clipmonger_core::Config::default();
            config.popup.delivery_dwell_ms = 1200;
            config.popup.restore_clipboard = restore;
            screen.desk.state.set_config(config);

            screen.stop.store(true, Ordering::SeqCst);
            screen.worker.take().unwrap().join().unwrap();
            screen.stop.store(false, Ordering::SeqCst);
            let conn = Arc::clone(&screen.conn);
            conn.change_window_attributes(
                screen.window,
                &xproto::ChangeWindowAttributesAux::new()
                    .event_mask(EventMask::KEY_PRESS | EventMask::PROPERTY_CHANGE),
            )
            .unwrap()
            .check()
            .unwrap();
            let seen = Arc::new(Mutex::new(Seen::default()));
            let app = App {
                window: screen.window,
                other: habit.onlooker.then(|| screen.display.clone()),
                habit,
                seen: Arc::clone(&seen),
                field: Arc::clone(&screen.field),
                clipboard: App::atom(&conn, "CLIPBOARD"),
                utf8: App::atom(&conn, "UTF8_STRING"),
                string: xproto::AtomEnum::STRING.into(),
                targets: App::atom(&conn, "TARGETS"),
                incr: App::atom(&conn, "INCR"),
                property: App::atom(&conn, "APP_PASTE"),
                keys: VecDeque::new(),
                due: None,
                parts: None,
                awaiting_part: false,
                busy: false,
                conn,
            };
            let stop = Arc::clone(&screen.stop);
            screen.worker = Some(std::thread::spawn(move || app.serve(&stop)));
            Some((screen, seen))
        }

        /// Run `body` and wait for the app to finish its `pastes`.
        fn run(screen: &mut Screen, seen: &Mutex<Seen>, body: &str, pastes: usize) -> Duration {
            let started = Instant::now();
            assert_eq!(screen.run(body), ["running", "done"]);
            let took = started.elapsed();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                {
                    let seen = seen.lock().unwrap();
                    if seen.pastes.len() >= pastes && !seen.busy {
                        assert_eq!(seen.pastes.len(), pastes);
                        return took;
                    }
                }
                assert!(Instant::now() < deadline, "the app did not finish");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn gaps(label: &str, seen: &Seen) -> Vec<Duration> {
            let gaps: Vec<Duration> = seen
                .pastes
                .windows(2)
                .map(|pair| pair[1].at - pair[0].at)
                .collect();
            let millis: Vec<u128> = gaps.iter().map(Duration::as_millis).collect();
            eprintln!("{label}: gaps {millis:?} ms");
            gaps
        }

        /// The values the app received, paste by paste.
        fn values(seen: &Seen) -> Vec<Vec<&str>> {
            seen.pastes
                .iter()
                .map(|paste| paste.got.iter().map(|got| got.1.as_str()).collect())
                .collect()
        }

        #[test]
        fn c1_five_fields_are_filled_quickly() {
            let Some((mut screen, seen)) = screen(
                "macro-wait-five",
                &["original"],
                Habit::reads_after(0),
                false,
            ) else {
                return;
            };
            let took = run(&mut screen, &seen, FIVE, 5);
            eprintln!("five fields: {} ms", took.as_millis());
            gaps("C1", &seen.lock().unwrap());
            assert_eq!(screen.typed(), "f1\tf2\tf3\tf4\tf5");
            assert!(took < Duration::from_millis(4000), "{took:?}");
        }

        #[test]
        fn c2_a_slow_reader_gets_every_value_without_the_full_wait() {
            let Some((mut screen, seen)) = screen(
                "macro-wait-slow",
                &["original"],
                Habit::reads_after(600),
                false,
            ) else {
                return;
            };
            run(&mut screen, &seen, FIVE, 5);
            let seen = seen.lock().unwrap();
            let gaps = gaps("C2", &seen);
            assert_eq!(values(&seen), [["f1"], ["f2"], ["f3"], ["f4"], ["f5"]]);
            assert_eq!(screen.typed(), "f1\tf2\tf3\tf4\tf5");
            for gap in gaps {
                assert!(gap >= Duration::from_millis(600), "{gap:?}");
                assert!(gap < EARLY, "{gap:?}");
            }
        }

        #[test]
        fn c3_a_second_read_gets_the_same_value() {
            let habit = Habit {
                again: Some(Duration::from_millis(120)),
                ..Habit::reads_after(0)
            };
            let Some((mut screen, seen)) = screen("macro-wait-twice", &["original"], habit, false)
            else {
                return;
            };
            run(&mut screen, &seen, "f1[TAB]f2[TAB]f3", 3);
            let seen = seen.lock().unwrap();
            let gaps = gaps("C3", &seen);
            assert_eq!(values(&seen), [["f1", "f1"], ["f2", "f2"], ["f3", "f3"]]);
            assert_eq!(screen.typed(), "f1\tf2\tf3");
            for gap in gaps {
                assert!(gap < EARLY, "{gap:?}");
            }
        }

        #[test]
        fn c4_a_large_value_is_transferred_before_the_next_paste() {
            let big: String = numbered(131_072);
            let Some((mut screen, seen)) = screen(
                "macro-wait-incr",
                &[&big, "newer"],
                Habit::reads_after(0),
                false,
            ) else {
                return;
            };
            run(&mut screen, &seen, "[TOCLIPBOARD=1][PASTEDEFAULT]x", 2);
            let seen = seen.lock().unwrap();
            let gap = gaps("C4", &seen)[0];
            let first = &seen.pastes[0];
            assert_eq!(first.got.len(), 1);
            let (done, value) = &first.got[0];
            let transfer = *done - first.asked[0];
            eprintln!("C4: transfer {} ms", transfer.as_millis());
            assert!(*value == big, "received {} bytes", value.len());
            assert_eq!(values(&seen)[1], ["x"]);
            assert!(transfer >= Duration::from_millis(400), "{transfer:?}");
            assert!(seen.pastes[1].at >= *done);
            assert!(gap < EARLY, "{gap:?}");
        }

        #[test]
        fn c4b_a_pause_between_pieces_does_not_end_the_wait() {
            // Just over one request, so two pieces and three slow deletes.
            let big: String = numbered(38_400);
            let habit = Habit {
                chunk_pause: Duration::from_millis(300),
                ..Habit::reads_after(0)
            };
            let Some((mut screen, seen)) =
                screen("macro-wait-incr-pauses", &[&big, "newer"], habit, false)
            else {
                return;
            };
            run(&mut screen, &seen, "[TOCLIPBOARD=1][PASTEDEFAULT]x", 2);
            let seen = seen.lock().unwrap();
            gaps("C4b", &seen);
            let first = &seen.pastes[0];
            assert_eq!(first.got.len(), 1);
            let (done, value) = &first.got[0];
            let transfer = *done - first.asked[0];
            eprintln!("C4b: transfer {} ms", transfer.as_millis());
            assert!(*value == big, "received {} bytes", value.len());
            assert_eq!(values(&seen)[1], ["x"]);
            assert!(transfer >= Duration::from_millis(900), "{transfer:?}");
            assert!(seen.pastes[1].at >= *done);
        }

        #[test]
        fn c5_an_app_that_never_reads_keeps_the_full_wait() {
            let habit = Habit::new(Paste::Ignore);
            let Some((mut screen, seen)) = screen("macro-wait-ignore", &["original"], habit, false)
            else {
                return;
            };
            run(&mut screen, &seen, "f1[TAB]f2", 2);
            let seen = seen.lock().unwrap();
            let gap = gaps("C5", &seen)[0];
            assert_eq!(screen.typed(), "\t");
            assert!(gap >= FULL_WAIT, "{gap:?}");
        }

        #[test]
        fn c6_asking_for_the_targets_is_not_reading() {
            let habit = Habit::new(Paste::Targets);
            let Some((mut screen, seen)) =
                screen("macro-wait-targets", &["original"], habit, false)
            else {
                return;
            };
            run(&mut screen, &seen, "f1[TAB]f2", 2);
            let seen = seen.lock().unwrap();
            let gap = gaps("C6", &seen)[0];
            assert_eq!(seen.targets, 2);
            assert_eq!(screen.typed(), "\t");
            assert!(gap >= FULL_WAIT, "{gap:?}");
        }

        #[test]
        fn c7_another_programs_read_does_not_stand_for_the_apps() {
            let habit = Habit {
                onlooker: true,
                ..Habit::reads_after(700)
            };
            let Some((mut screen, seen)) =
                screen("macro-wait-onlooker", &["original"], habit, false)
            else {
                return;
            };
            run(&mut screen, &seen, "f1[TAB]f2", 2);
            let seen = seen.lock().unwrap();
            let gap = gaps("C7", &seen)[0];
            assert_eq!(seen.onlooker, ["f1", "f2"]);
            assert_eq!(values(&seen), [["f1"], ["f2"]]);
            assert_eq!(screen.typed(), "f1\tf2");
            assert!(gap >= Duration::from_millis(700), "{gap:?}");
        }

        #[test]
        fn c10_a_refused_request_is_not_reading() {
            // Latin-1 cannot carry this text, so the first request is refused.
            let habit = Habit {
                string_first: true,
                ..Habit::reads_after(700)
            };
            let Some((mut screen, seen)) =
                screen("macro-wait-refused", &["original"], habit, false)
            else {
                return;
            };
            run(&mut screen, &seen, "č1[TAB]č2", 2);
            let seen = seen.lock().unwrap();
            let gap = gaps("C10", &seen)[0];
            assert_eq!(values(&seen), [["č1"], ["č2"]]);
            assert_eq!(screen.typed(), "č1\tč2");
            assert!(gap >= Duration::from_millis(700), "{gap:?}");
        }

        #[test]
        fn c8_the_restore_waits_for_a_slow_reader() {
            let Some((mut screen, seen)) = screen(
                "macro-wait-restore",
                &["original"],
                Habit::reads_after(700),
                true,
            ) else {
                return;
            };
            let took = run(&mut screen, &seen, "value", 1);
            eprintln!("C8: run {} ms", took.as_millis());
            assert_eq!(values(&seen.lock().unwrap()), [["value"]]);
            assert_eq!(screen.typed(), "value");
            assert_eq!(screen.clipboard(), "original");
        }

        #[test]
        fn c9_only_another_program_reading_keeps_the_full_wait() {
            let habit = Habit {
                onlooker: true,
                ..Habit::new(Paste::Ignore)
            };
            let Some((mut screen, seen)) =
                screen("macro-wait-onlooker-only", &["original"], habit, false)
            else {
                return;
            };
            run(&mut screen, &seen, "f1[TAB]f2", 2);
            let seen = seen.lock().unwrap();
            let gap = gaps("C9", &seen)[0];
            assert_eq!(seen.onlooker, ["f1", "f2"]);
            assert_eq!(screen.typed(), "\t");
            assert!(gap >= FULL_WAIT, "{gap:?}");
        }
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
