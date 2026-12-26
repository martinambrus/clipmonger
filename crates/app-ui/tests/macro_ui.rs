//! Running macros from the UI: the question before a program starts, stopping
//! a macro, and the entry points besides the popup's lists. Driven through the
//! daemon's pushes and read back as the requests the UI sends.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::ipc_bridge::{method_for, params_for, CompactRequest, UiCmd, UiEvent};
use clipmonger_app_ui::linux_tray::{linux_menu, LinuxMenuRow};
use clipmonger_app_ui::push::push_event;
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_app_ui::tray_logic::{menu_id_action, TrayAction, TrayInputs};
use serde_json::{json, Value};
use uuid::Uuid;

/// Longer than the time Run stays inactive.
const ARMED: Duration = Duration::from_millis(650);

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    input: Vec<egui::Event>,
    focused: Option<bool>,
    time: f64,
    screen: egui::Vec2,
    cmds: mpsc::Receiver<UiCmd>,
    events: mpsc::Sender<UiEvent>,
    tray: Arc<Mutex<Vec<TrayAction>>>,
    inputs: Arc<Mutex<Option<TrayInputs>>>,
    menu: Arc<Mutex<Vec<(Uuid, String)>>>,
    history: Option<CompactRequest>,
    sent: Vec<(&'static str, Value)>,
    texts: Vec<(String, egui::Rect)>,
}

impl Rig {
    /// A hidden popup over one history clip and the macros of the tests.
    fn new(sets: bool) -> Self {
        let (cmd_tx, cmds) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let tray = Arc::new(Mutex::new(Vec::new()));
        let inputs = Arc::new(Mutex::new(None));
        let menu = Arc::new(Mutex::new(Vec::new()));
        let (clicks, seen, listed) = (tray.clone(), inputs.clone(), menu.clone());
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("macro-rig"),
            cmds: cmd_tx,
            events: event_rx,
            tray: Box::new(move |now, permanents| {
                *seen.lock().unwrap() = Some(now);
                *listed.lock().unwrap() = permanents
                    .groups
                    .iter()
                    .flat_map(|group| group.clips.clone())
                    .collect();
                std::mem::take(&mut *clicks.lock().unwrap())
            }),
            hold: None,
            open: false,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        let app = if sets {
            app.with_sets_layout()
        } else {
            app.with_tabs_layout()
        };
        let mut rig = Self {
            app,
            ctx: egui::Context::default(),
            input: Vec::new(),
            focused: Some(true),
            time: 0.0,
            screen: egui::vec2(480.0, 1200.0),
            cmds,
            events,
            tray,
            inputs,
            menu,
            history: None,
            sent: Vec::new(),
            texts: Vec::new(),
        };
        rig.load();
        rig
    }

    fn load(&mut self) {
        let clip = |n: u128, group: &str, name: &str, kind: &str, body: &str| {
            json!({
                "id": id(n).to_string(), "group": group, "name": name, "kind": kind,
                "body": body, "js": null,
                "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
            })
        };
        self.send(UiEvent::Permanents(json!({"permanents": [
            clip(1, "Work", "Signature", "Paste", "Regards"),
            clip(2, "Work", "Sorter", "Macro", "[ENTER]"),
            clip(3, "Work", "Upper it", "Macro", "[INDEX=i][TOCLIPBOARD=i][UPPERCASE]"),
        ]})));
        self.send(UiEvent::PermGroups(json!({"groups": [
            {"name": "Work", "system": false, "count": 3}
        ]})));
        self.frame();
    }

    fn send(&self, event: UiEvent) {
        self.events.send(event).unwrap();
    }

    fn push(&mut self, topic: &str, params: Value) {
        if let Some(event) = push_event(topic, params) {
            self.send(event);
        }
        self.frame();
        self.frame();
    }

    fn open(&mut self) {
        self.push(
            "ui.show_popup",
            json!({"source": "hotkey", "target": 7, "gesture": 9, "toggle": false}),
        );
        let tag = self.history.clone().expect("a history.compact request");
        self.send(UiEvent::CompactHistory(
            tag.clone(),
            Ok(json!({
                "owner": tag.params.owner, "generation": tag.params.generation,
                "rows": [{
                    "id": id(50).to_string(), "pinned": false, "last_used_ms": 1,
                    "preview": "copied text", "preview_truncated": false,
                    "kind": "text", "thumbnail_hash": null
                }],
                "cursor": null, "done": true, "bytes_read": 0, "candidates": 1,
                "unpinned_total": 1
            })),
        ));
        self.frame();
        self.frame();
    }

    fn frame(&mut self) {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.screen)),
            events: std::mem::take(&mut self.input),
            time: Some(self.time),
            ..egui::RawInput::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .focused = self.focused;
        self.time += 0.5;
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx(), WindowKind::Popup);
            app.ui(ui, WindowKind::Popup);
        });
        output.textures_delta.clear();
        self.texts.clear();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut self.texts);
        }
        for cmd in self.cmds.try_iter() {
            if let UiCmd::CompactHistory(tag) = &cmd {
                self.history = Some(tag.clone());
            }
            self.sent.push((method_for(&cmd), params_for(&cmd)));
        }
    }

    /// Frames over `time`, for what waits for the popup to be hidden.
    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
        self.frame();
        self.frame();
    }

    fn key(&mut self, key: egui::Key) {
        for pressed in [true, false] {
            self.input.push(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            self.frame();
        }
        self.frame();
    }

    fn click(&mut self, label: &str, button: egui::PointerButton) {
        self.frame();
        let pos = self
            .texts
            .iter()
            .find(|(text, _)| text == label)
            // A submenu button also paints an arrow.
            .or_else(|| self.texts.iter().find(|(text, _)| text.starts_with(label)))
            .unwrap_or_else(|| panic!("{label:?} is not painted: {:?}", self.painted()))
            .1
            .center();
        self.input.push(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.frame();
        }
        self.frame();
    }

    fn painted(&self) -> Vec<&str> {
        self.texts.iter().map(|(text, _)| text.as_str()).collect()
    }

    fn shows(&self, part: &str) -> bool {
        self.texts.iter().any(|(text, _)| text.contains(part))
    }

    fn requests(&self, method: &str) -> Vec<Value> {
        self.sent
            .iter()
            .filter(|(name, _)| *name == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    fn open_now(&self) -> bool {
        self.app.desired().popup_open
    }

    fn ask(&mut self, command: &str) {
        self.push(
            "macro.confirm",
            json!({"id": "q1", "name": "Sorter", "command": command, "shell": true,
                "input": true, "output": "paste"}),
        );
    }

    fn click_tray(&mut self, menu_id: &str) {
        let action =
            menu_id_action(menu_id).unwrap_or_else(|| panic!("{menu_id} is not a menu entry"));
        self.tray.lock().unwrap().push(action);
        self.frame();
        self.frame();
    }

    fn stop_entry(&self) -> bool {
        let inputs = self.inputs.lock().unwrap().expect("tray inputs");
        linux_menu(&inputs)
            .iter()
            .any(|row| matches!(row, LinuxMenuRow::Item(item) if item.label == "Stop macro"))
    }

    fn state(&mut self, state: &str, code: Option<&str>) {
        self.push(
            "macro.state",
            json!({"state": state, "code": code, "message": "daemon words", "name": "Sorter"}),
        );
    }
}

fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
    match shape {
        egui::Shape::Text(text) => out.push((
            text.galley.text().to_string(),
            text.galley.rect.translate(text.pos.to_vec2()),
        )),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}

fn answer(run: bool) -> Vec<Value> {
    vec![json!({"id": "q1", "run": run})]
}

#[test]
fn the_question_opens_the_popup_and_says_what_the_program_does() {
    let mut rig = Rig::new(true);
    rig.ask("sort -u");
    assert!(rig.open_now());
    for part in [
        "Sorter",
        "sort -u",
        "shell",
        "on its input",
        "output is pasted",
    ] {
        assert!(rig.shows(part), "{part}: {:?}", rig.painted());
    }
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
}

#[test]
fn the_question_about_a_web_search_says_where_the_copied_text_goes() {
    let mut rig = Rig::new(true);
    rig.push(
        "macro.confirm",
        json!({"id": "q1", "name": "Search", "command": "https://example.org/?q=[CLIPBRD]",
            "shell": false, "input": false, "output": "none", "site": "example.org"}),
    );
    assert!(
        rig.shows("The copied text is sent to the website example.org."),
        "{:?}",
        rig.painted()
    );
    assert!(!rig.shows("stays open"), "{:?}", rig.painted());
}

#[test]
fn cancel_answers_no_and_hides_the_popup_again() {
    let mut rig = Rig::new(true);
    rig.ask("sort");
    rig.click("Cancel", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
    assert!(!rig.open_now());
}

#[test]
fn run_is_inactive_at_first_and_then_answers_yes() {
    let mut rig = Rig::new(true);
    rig.ask("sort");
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
    assert!(rig.open_now());
    rig.wait(ARMED);
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(true));
    assert!(!rig.open_now());
}

#[test]
fn a_popup_that_was_open_stays_open_after_a_cancel() {
    let mut rig = Rig::new(true);
    rig.open();
    rig.ask("sort");
    rig.click("Cancel", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
    assert!(rig.open_now());
}

/// A macro that types needs the window out of the way.
#[test]
fn run_hides_a_popup_that_was_open() {
    let mut rig = Rig::new(true);
    rig.open();
    rig.ask("sort");
    rig.wait(ARMED);
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(true));
    assert!(!rig.open_now());
}

#[test]
fn enter_and_escape_cancel_also_after_the_delay() {
    for key in [egui::Key::Enter, egui::Key::Escape] {
        let mut rig = Rig::new(true);
        rig.ask("sort");
        rig.wait(ARMED);
        rig.key(key);
        assert_eq!(
            rig.requests("macro.confirm_answer"),
            answer(false),
            "{key:?}"
        );
        assert!(!rig.open_now());
    }
}

#[test]
fn enter_and_space_on_the_focused_run_button_run() {
    for key in [egui::Key::Enter, egui::Key::Space] {
        let mut rig = Rig::new(true);
        rig.ask("sort");
        rig.wait(ARMED);
        rig.key(egui::Key::Tab);
        rig.key(key);
        assert_eq!(
            rig.requests("macro.confirm_answer"),
            answer(true),
            "{key:?}"
        );
    }
}

#[test]
fn escape_cancels_also_with_the_focus_on_run() {
    let mut rig = Rig::new(true);
    rig.ask("sort");
    rig.wait(ARMED);
    rig.key(egui::Key::Tab);
    rig.key(egui::Key::Escape);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
}

#[test]
fn an_enter_held_since_before_the_question_neither_runs_nor_cancels() {
    let mut rig = Rig::new(true);
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    // egui takes a second press without a release for auto-repeat.
    rig.input.push(enter.clone());
    rig.frame();
    rig.ask("sort");
    rig.wait(ARMED);
    rig.key(egui::Key::Tab);
    rig.input.push(enter);
    rig.frame();
    rig.frame();
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
}

/// The window closes on the press, so the release goes to another window.
#[test]
fn a_key_that_closed_one_question_works_in_the_next() {
    let press = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for (first, tab, run) in [
        (egui::Key::Enter, false, false),
        (egui::Key::Escape, false, false),
        (egui::Key::Enter, true, true),
        (egui::Key::Space, true, true),
    ] {
        let mut rig = Rig::new(true);
        for round in 1..=3 {
            rig.ask("sort");
            rig.wait(ARMED);
            if tab {
                rig.key(egui::Key::Tab);
            }
            rig.input.push(press(first));
            rig.frame();
            rig.frame();
            assert_eq!(
                rig.requests("macro.confirm_answer"),
                vec![answer(run)[0].clone(); round],
                "{first:?}, question {round}"
            );
            assert!(!rig.open_now(), "{first:?}, question {round}");
        }
        for round in 4..=5 {
            alert(&mut rig, "hello");
            rig.wait(ARMED);
            rig.input.push(press(egui::Key::Enter));
            rig.frame();
            rig.frame();
            assert_eq!(
                rig.requests("macro.confirm_answer").len(),
                round,
                "{first:?}, message {round}"
            );
        }
    }
}

#[test]
fn space_without_tab_cancels() {
    let mut rig = Rig::new(true);
    rig.ask("sort");
    rig.wait(ARMED);
    rig.key(egui::Key::Space);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
}

#[test]
fn losing_the_focus_cancels_once_the_window_had_it() {
    let mut rig = Rig::new(true);
    rig.focused = Some(false);
    rig.ask("sort");
    rig.wait(Duration::from_millis(250));
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
    rig.focused = Some(true);
    rig.frame();
    rig.focused = Some(false);
    rig.frame();
    rig.wait(Duration::from_millis(250));
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
    assert!(!rig.open_now());
}

#[test]
fn hiding_the_popup_from_the_tray_cancels() {
    let mut rig = Rig::new(true);
    rig.ask("sort");
    rig.tray.lock().unwrap().push(TrayAction::Toggle);
    rig.frame();
    rig.frame();
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
}

#[test]
fn the_command_shows_control_and_direction_characters_as_escapes() {
    let mut rig = Rig::new(true);
    rig.ask("echo \u{202E}txt.exe\nrm x");
    assert!(
        rig.shows("echo <U+202E>txt.exe<U+000A>rm x"),
        "{:?}",
        rig.painted()
    );
    assert!(!rig.shows("\u{202E}"));
}

#[test]
fn a_macro_that_ended_takes_its_question_with_it() {
    let mut rig = Rig::new(true);
    rig.ask("sort");
    assert!(rig.open_now());
    rig.state("done", None);
    assert!(!rig.open_now());
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
}

#[test]
fn escape_stops_a_running_macro_and_keeps_the_popup() {
    for sets in [true, false] {
        let mut rig = Rig::new(sets);
        rig.open();
        rig.state("running", None);
        assert!(rig.shows("Sorter” is running"), "{:?}", rig.painted());
        rig.key(egui::Key::Escape);
        assert_eq!(rig.requests("macro.stop"), vec![json!({})]);
        assert!(rig.open_now());
        rig.state("stopped", Some("cancelled"));
        assert!(!rig.shows("is running"));
        assert!(!rig.shows("daemon words"));
        rig.key(egui::Key::Escape);
        assert!(!rig.open_now());
        assert_eq!(rig.requests("macro.stop").len(), 1);
    }
}

#[test]
fn the_tray_stops_a_macro_only_while_one_runs() {
    let mut rig = Rig::new(true);
    assert!(!rig.stop_entry());
    rig.state("running", None);
    assert!(rig.stop_entry());
    rig.click_tray("tray.stop_macro");
    assert_eq!(rig.requests("macro.stop"), vec![json!({})]);
    rig.state("done", None);
    assert!(!rig.stop_entry());
}

#[test]
fn a_failed_macro_is_shown_with_no_window_open() {
    let mut rig = Rig::new(true);
    rig.state("failed", Some("focus_changed"));
    assert!(rig.open_now());
    let words = clipmonger_app_ui::macro_text::reason("focus_changed");
    assert!(rig.shows(words), "{:?}", rig.painted());
    assert!(!rig.shows("daemon words"));
}

#[test]
fn a_refused_macro_is_explained_in_the_catalog_words() {
    let mut rig = Rig::new(true);
    rig.open();
    rig.send(UiEvent::ExecFailed(
        id(2),
        clipmonger_ipc::proto::IpcError::new("paste_off", "daemon words".to_string()),
    ));
    rig.frame();
    rig.frame();
    let words = clipmonger_app_ui::macro_text::reason("paste_off");
    assert!(rig.shows(words), "{:?}", rig.painted());
    assert!(!rig.shows("daemon words"));
}

#[test]
fn the_tray_runs_a_macro_and_copies_a_paste_clip() {
    let mut rig = Rig::new(true);
    let names: Vec<_> = rig
        .menu
        .lock()
        .unwrap()
        .iter()
        .map(|(_, name)| name.clone())
        .collect();
    assert_eq!(names, ["Signature", "Sorter"], "one needs a clicked clip");
    rig.click_tray(&format!("macro:{}", id(2)));
    rig.click_tray(&format!("permanent:{}", id(1)));
    assert_eq!(
        rig.requests("permanent.exec"),
        vec![
            json!({"id": id(2).to_string()}),
            json!({"id": id(1).to_string(), "deliver": "clipboard", "notify": true}),
        ]
    );
}

#[test]
fn a_clip_menu_runs_a_macro_on_that_clip() {
    for sets in [true, false] {
        let mut rig = Rig::new(sets);
        rig.open();
        rig.click("copied text", egui::PointerButton::Secondary);
        rig.click("Run macro", egui::PointerButton::Primary);
        assert!(!rig.shows("Sorter"), "it needs no clicked clip");
        rig.click("Upper it", egui::PointerButton::Primary);
        assert!(!rig.open_now());
        rig.wait(Duration::from_millis(250));
        let sent = rig.requests("permanent.exec");
        assert_eq!(sent.len(), 1, "sets {sets}: {sent:?}");
        assert_eq!(sent[0]["id"], id(3).to_string());
        assert_eq!(sent[0]["clip"], id(50).to_string());
        assert_eq!(sent[0]["target_hwnd"], 7);
    }
}

#[test]
fn a_macro_that_needs_a_clip_is_not_run_from_the_list() {
    let mut rig = Rig::new(false);
    rig.open();
    rig.click("Work", egui::PointerButton::Primary);
    rig.click("Upper it", egui::PointerButton::Primary);
    rig.wait(Duration::from_millis(250));
    assert_eq!(rig.requests("permanent.exec"), Vec::<Value>::new());
    assert!(rig.open_now());
    let words = clipmonger_app_ui::macro_text::reason("needs_clip");
    assert!(rig.shows(words), "{:?}", rig.painted());
}

#[test]
fn a_macro_too_large_to_list_is_still_known_to_need_a_clip() {
    let rig = || {
        let mut rig = Rig::new(false);
        rig.send(UiEvent::Permanents(json!({"permanents": [{
            "id": id(4).to_string(), "group": "Work", "name": "Huge", "kind": "Macro",
            "body": "", "body_omitted": true, "needs_clip": true, "js": null,
            "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
        }]})));
        rig.frame();
        rig.open();
        rig
    };
    let mut menu = rig();
    assert_eq!(*menu.menu.lock().unwrap(), [], "the tray has no clip");
    menu.click("copied text", egui::PointerButton::Secondary);
    menu.click("Run macro", egui::PointerButton::Primary);
    assert!(menu.shows("Huge"), "{:?}", menu.painted());

    let mut list = rig();
    list.click("Work", egui::PointerButton::Primary);
    list.click("Huge", egui::PointerButton::Primary);
    list.wait(Duration::from_millis(250));
    assert_eq!(list.requests("permanent.exec"), Vec::<Value>::new());
    let words = clipmonger_app_ui::macro_text::reason("needs_clip");
    assert!(list.shows(words), "{:?}", list.painted());
}

#[test]
fn ui_open_shows_the_window_asked_for() {
    let mut rig = Rig::new(true);
    rig.push("ui.open", json!({"window": "popup", "search": "copied"}));
    assert!(rig.open_now());
    assert_eq!(rig.app.vm().query, "copied");

    let mut rig = Rig::new(true);
    rig.push("ui.open", json!({"window": "settings", "tab": "permanent"}));
    assert!(rig.app.desired().settings_open);
    assert_eq!(rig.app.config().lock().unwrap().tab, "PermanentClips");
    rig.push("ui.open", json!({"window": "settings"}));
    assert_eq!(rig.app.config().lock().unwrap().tab, "History");

    let mut rig = Rig::new(true);
    rig.push(
        "ui.open",
        json!({"window": "editor", "clip": id(50).to_string()}),
    );
    assert!(rig.open_now());
    assert_eq!(rig.requests("history.get")[0]["clip"], id(50).to_string());

    let mut rig = Rig::new(true);
    rig.push(
        "ui.open",
        json!({"window": "popup", "tab": "paste_selected"}),
    );
    assert!(rig.open_now());
}

#[test]
fn stay_open_reopens_only_after_a_run_from_the_popup() {
    let again = json!({"window": "popup", "stay_open": true});
    let mut rig = Rig::new(false);
    rig.state("running", None);
    rig.state("done", None);
    rig.push("ui.open", again.clone());
    assert!(!rig.open_now(), "started by a hotkey");

    rig.open();
    rig.click("Work", egui::PointerButton::Primary);
    rig.click("Sorter", egui::PointerButton::Primary);
    assert!(!rig.open_now());
    rig.wait(Duration::from_millis(250));
    assert_eq!(rig.requests("permanent.exec").len(), 1);
    rig.state("running", None);
    rig.state("done", None);
    rig.push("ui.open", again);
    assert!(rig.open_now());
}

#[test]
fn search_results_mark_macros() {
    for sets in [true, false] {
        let mut rig = Rig::new(sets);
        rig.open();
        rig.input.push(egui::Event::Text("Sorter".to_string()));
        rig.frame();
        rig.frame();
        let tag = rig.history.clone().expect("a search request");
        rig.send(UiEvent::CompactHistory(
            tag.clone(),
            Ok(json!({
                "owner": tag.params.owner, "generation": tag.params.generation,
                "rows": [], "cursor": null, "done": true, "bytes_read": 0,
                "candidates": 0, "unpinned_total": 0
            })),
        ));
        rig.frame();
        rig.frame();
        assert!(rig.shows("Sorter"), "{:?}", rig.painted());
        assert!(
            rig.painted().iter().any(|text| text.starts_with("macro")),
            "sets {sets}: {:?}",
            rig.painted()
        );
    }
}

#[test]
fn a_second_escape_closes_the_popup_when_no_state_push_came() {
    for sets in [true, false] {
        let mut rig = Rig::new(sets);
        rig.open();
        rig.state("running", None);
        rig.key(egui::Key::Escape);
        assert!(rig.open_now());
        rig.key(egui::Key::Escape);
        assert!(!rig.open_now(), "sets {sets}");
        assert_eq!(rig.requests("macro.stop").len(), 1);
    }
}

/// One page more than the popup of the rig can show.
fn long_command() -> String {
    "word ".repeat(1200)
}

#[test]
fn run_waits_until_the_end_of_a_long_command_was_shown() {
    let mut rig = Rig::new(true);
    rig.ask(&long_command());
    rig.wait(ARMED);
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
    rig.key(egui::Key::PageDown);
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(
        rig.requests("macro.confirm_answer"),
        Vec::<Value>::new(),
        "no time to read the end"
    );
    rig.wait(ARMED);
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(true));
}

#[test]
fn the_arrow_keys_scroll_a_long_command_to_its_end() {
    let mut rig = Rig::new(true);
    rig.ask(&long_command());
    rig.wait(ARMED);
    rig.key(egui::Key::ArrowDown);
    rig.wait(ARMED);
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(
        rig.requests("macro.confirm_answer"),
        Vec::<Value>::new(),
        "one line is not the end"
    );
    for _ in 0..40 {
        rig.key(egui::Key::ArrowDown);
    }
    rig.wait(ARMED);
    rig.click("Run", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(true));
}

#[test]
fn a_long_macro_name_stays_on_one_line() {
    let mut rig = Rig::new(true);
    rig.push(
        "macro.confirm",
        json!({"id": "q1", "name": "a long name ".repeat(30), "command": "sort",
            "shell": false, "input": false, "output": "paste"}),
    );
    let (_, rect) = rig
        .texts
        .iter()
        .find(|(text, _)| text.starts_with("Macro: "))
        .expect("the name");
    assert!(rect.height() < 30.0 && rect.right() <= 480.0, "{rect:?}");
}

#[test]
fn characters_that_show_as_nothing_are_written_out() {
    for c in [
        '\u{34f}',
        '\u{115f}',
        '\u{1160}',
        '\u{180e}',
        '\u{3164}',
        '\u{ffa0}',
        '\u{fe00}',
        '\u{fe0f}',
        '\u{e0000}',
        '\u{e0041}',
        '\u{e01ef}',
    ] {
        assert_eq!(
            clipmonger_app_ui::macro_text::visible(&format!("a{c}b")),
            format!("a<U+{:04X}>b", u32::from(c))
        );
    }
}

/// The longest website and a long command leave both buttons in a small popup.
#[test]
fn a_small_popup_keeps_cancel_and_run_inside_it() {
    let host = "a".repeat(253);
    let command = format!("https://{host}/?q=[CLIPBRD]&x={}end", "word+".repeat(200));
    for size in [egui::vec2(420.0, 500.0), egui::vec2(320.0, 160.0)] {
        let mut rig = Rig::new(true);
        rig.screen = size;
        rig.push(
            "macro.confirm",
            json!({"id": "q1", "name": "Search", "command": command, "shell": true,
                "input": true, "output": "paste", "site": host}),
        );
        rig.frame();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        for label in ["Cancel", "Run"] {
            let inside = rig
                .texts
                .iter()
                .any(|(text, rect)| text == label && screen.contains_rect(*rect));
            assert!(inside, "{label} at {size:?}: {:?}", rig.texts);
        }
        rig.wait(ARMED);
        rig.click("Run", egui::PointerButton::Primary);
        assert_eq!(
            rig.requests("macro.confirm_answer"),
            Vec::<Value>::new(),
            "armed before the end was shown at {size:?}"
        );
        for _ in 0..200 {
            rig.key(egui::Key::PageDown);
        }
        rig.wait(ARMED);
        rig.click("Run", egui::PointerButton::Primary);
        assert_eq!(
            rig.requests("macro.confirm_answer"),
            answer(true),
            "{size:?}"
        );
    }
}

fn alert(rig: &mut Rig, text: &str) {
    rig.push(
        "macro.confirm",
        json!({"id": "q1", "name": "Sorter", "alert": text}),
    );
}

#[test]
fn an_alert_is_a_message_with_its_control_characters_written_out() {
    let mut rig = Rig::new(true);
    alert(&mut rig, "Delete it?\r\nReally\u{202E}");
    for part in [
        "Message from a macro",
        "Sorter",
        "Delete it?\nReally<U+202E>",
        "Stop the macro",
        "OK",
    ] {
        assert!(rig.shows(part), "{part}: {:?}", rig.painted());
    }
    assert!(!rig.shows("Run a program?"), "{:?}", rig.painted());
}

#[test]
fn ok_of_an_alert_takes_a_click_only_after_the_delay() {
    let mut rig = Rig::new(true);
    alert(&mut rig, "Sure?");
    rig.click("OK", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
    rig.wait(ARMED);
    rig.click("OK", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(true));
    assert!(!rig.open_now());
}

#[test]
fn ok_of_an_alert_has_the_focus_and_enter_waits_for_the_delay() {
    for key in [egui::Key::Enter, egui::Key::Space] {
        let mut rig = Rig::new(true);
        alert(&mut rig, "Sure?");
        rig.key(key);
        assert_eq!(
            rig.requests("macro.confirm_answer"),
            Vec::<Value>::new(),
            "{key:?}"
        );
        rig.wait(ARMED);
        rig.key(key);
        assert_eq!(
            rig.requests("macro.confirm_answer"),
            answer(true),
            "{key:?}"
        );
    }
}

#[test]
fn escape_and_the_stop_button_stop_the_macro_at_once() {
    let mut rig = Rig::new(true);
    alert(&mut rig, "Sure?");
    rig.key(egui::Key::Escape);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));

    let mut rig = Rig::new(true);
    alert(&mut rig, "Sure?");
    rig.click("Stop the macro", egui::PointerButton::Primary);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
}

#[test]
fn enter_on_the_focused_stop_button_stops() {
    let mut rig = Rig::new(true);
    alert(&mut rig, "Sure?");
    rig.wait(ARMED);
    rig.input.push(egui::Event::Key {
        key: egui::Key::Tab,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::SHIFT,
    });
    rig.frame();
    rig.key(egui::Key::Enter);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(false));
}

/// Pins what the question about a program already does.
#[test]
fn an_alert_closes_when_the_macro_ends() {
    let mut rig = Rig::new(true);
    alert(&mut rig, "Sure?");
    rig.state("stopped", Some("cancelled"));
    assert!(!rig.shows("Sure?"), "{:?}", rig.painted());
    assert!(!rig.open_now());
    assert_eq!(rig.requests("macro.confirm_answer"), Vec::<Value>::new());
}

#[test]
fn the_question_about_a_declared_command_says_what_the_script_does_with_it() {
    let mut rig = Rig::new(true);
    rig.push(
        "macro.confirm",
        json!({"id": "q1", "name": "Sorter", "command": "sort", "shell": false,
            "input": false, "output": "script", "declared": true}),
    );
    for part in [
        "The script can give it text on its input.",
        "Its output goes back to the script. It is ended after 30 seconds.",
    ] {
        assert!(rig.shows(part), "{part}: {:?}", rig.painted());
    }
    assert!(!rig.shows("stays open"), "{:?}", rig.painted());
}

#[test]
fn a_script_failure_says_where_it_was() {
    let mut rig = Rig::new(true);
    rig.open();
    rig.push(
        "macro.state",
        json!({"state": "failed", "code": "script_type", "message": "daemon words",
            "name": "Sorter", "line": 3, "column": 5}),
    );
    assert!(rig.shows("Script line 3, column 5"), "{:?}", rig.painted());
}

/// A hidden window draws nothing, so the focus of the form before is still
/// there when the next one appears.
#[test]
fn ok_has_the_focus_also_after_the_question_about_a_program() {
    let mut rig = Rig::new(true);
    rig.ask("sort");
    alert(&mut rig, "Sure?");
    rig.wait(ARMED);
    rig.key(egui::Key::Space);
    assert_eq!(rig.requests("macro.confirm_answer"), answer(true));
}

#[test]
fn the_macro_name_cannot_reorder_or_break_the_question_or_the_message() {
    for shape in [json!({"command": "sort"}), json!({"alert": "hello"})] {
        let mut rig = Rig::new(true);
        let mut params = shape.clone();
        params["id"] = json!("q1");
        params["name"] = json!("Sorter\u{202E}txt\nexe");
        rig.push("macro.confirm", params);
        assert!(
            rig.shows("Sorter<U+202E>txt<U+000A>exe"),
            "{shape}: {:?}",
            rig.painted()
        );
        assert!(!rig.shows("\u{202E}"), "{shape}");
    }
}

#[test]
fn macro_names_keep_emoji_in_running_and_failure_notices() {
    for sets in [false, true] {
        for state in ["running", "failed"] {
            let mut rig = Rig::new(sets);
            rig.open();
            rig.push(
                "macro.state",
                json!({
                    "state": state, "code": "failed", "name": "✔\u{fe0f} Do\u{202e}ne"
                }),
            );
            assert!(
                rig.shows("✔\u{fe0f} Do<U+202E>ne"),
                "{state}: {:?}",
                rig.painted()
            );
        }
    }
}

#[test]
fn macro_names_keep_emoji_and_the_menu_length_limit() {
    for sets in [false, true] {
        let mut rig = Rig::new(sets);
        rig.open();
        let name = format!("✔\u{fe0f} Do\u{202e}ne{}", "x".repeat(80));
        rig.send(UiEvent::Permanents(json!({"permanents": [{
            "id": id(3), "group": "Work", "name": name, "kind": "Macro",
            "body": "[INDEX=i][TOCLIPBOARD=i]", "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
        }]})));
        rig.frame();
        rig.click("copied text", egui::PointerButton::Secondary);
        rig.click("Run macro", egui::PointerButton::Primary);
        let label = rig
            .painted()
            .into_iter()
            .find(|text| text.starts_with('✔'))
            .expect("macro label");
        assert!(label.starts_with("✔\u{fe0f} Do<U+202E>ne"), "{label:?}");
        assert_eq!(
            label.chars().count(),
            clipmonger_app_ui::plugin_panel::LABEL_CHARS + 1
        );
        assert!(label.ends_with('…'));
    }
}

#[test]
fn sibling_display_keeps_emoji_in_macro_confirmation_names() {
    for shape in [json!({"command": "sort"}), json!({"alert": "hello"})] {
        let mut rig = Rig::new(false);
        let mut params = shape;
        params["id"] = json!("q1");
        params["name"] = json!("✔\u{fe0f} Do\u{202e}ne");
        rig.push("macro.confirm", params);
        assert!(rig.shows("✔\u{fe0f} Do<U+202E>ne"), "{:?}", rig.painted());
    }
}

#[test]
fn kept_flags_are_never_split_in_macro_menu_labels() {
    let flag = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}";
    for sets in [false, true] {
        for offset in 0..=7 {
            let mut rig = Rig::new(sets);
            rig.open();
            let prefix = "x".repeat(clipmonger_app_ui::plugin_panel::LABEL_CHARS - offset);
            let name = format!("{prefix}{flag}{}", "z".repeat(16));
            rig.send(UiEvent::Permanents(json!({"permanents": [{
                "id": id(3), "group": "Work", "name": name, "kind": "Macro",
                "body": "[INDEX=i][TOCLIPBOARD=i]", "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
            }]})));
            rig.frame();
            rig.click("copied text", egui::PointerButton::Secondary);
            rig.click("Run macro", egui::PointerButton::Primary);
            let expected = if offset < 7 {
                format!("{prefix}…")
            } else {
                format!("{prefix}{flag}…")
            };
            assert!(
                rig.painted().contains(&expected.as_str()),
                "sets={sets} offset={offset}: {:?}",
                rig.painted()
            );
        }
    }
}
