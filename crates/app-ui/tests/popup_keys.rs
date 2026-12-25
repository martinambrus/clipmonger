//! Popup row keys, plain-text paste on Ctrl+Enter and key binding overrides.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::chord::display_chord;
use clipmonger_app_ui::ipc_bridge::{CompactRequest, UiCmd, UiEvent};
use clipmonger_app_ui::keymap::{Action, KeyEvent, Keymap, CONFIG_ACTIONS};
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_core::text_transform::TextTransform;
use clipmonger_ipc::proto::methods::ShowPopupEvent;
use serde_json::{json, Value};
use uuid::Uuid;

const CTRL: egui::Modifiers = egui::Modifiers {
    alt: false,
    ctrl: true,
    shift: false,
    mac_cmd: false,
    command: true,
};

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn row(n: u128) -> Value {
    json!({
        "id": id(n).to_string(), "pinned": false, "last_used_ms": 1,
        "preview": format!("clip {n}"), "preview_truncated": false,
        "kind": "text", "thumbnail_hash": null
    })
}

struct Painted {
    text: String,
    rect: egui::Rect,
    clip: egui::Rect,
}

fn collect(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<Painted>) {
    match shape {
        egui::Shape::Text(text) => out.push(Painted {
            text: text.galley.text().to_string(),
            rect: text.galley.rect.translate(text.pos.to_vec2()),
            clip,
        }),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, clip, out)),
        _ => {}
    }
}

struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    input: Vec<egui::Event>,
    cmds: mpsc::Receiver<UiCmd>,
    events: mpsc::Sender<UiEvent>,
    history: Option<CompactRequest>,
    /// The egui clock, so that clicks can be spaced.
    time: f64,
}

impl Rig {
    /// A popup opened with a paste target, its history reply still pending.
    fn new(sets: bool) -> Self {
        let (cmd_tx, cmds) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("popup-keys-rig"),
            cmds: cmd_tx,
            events: event_rx,
            tray: Box::new(|_, _| Vec::new()),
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
            cmds,
            events,
            history: None,
            time: 0.0,
        };
        rig.open();
        rig
    }

    fn open(&mut self) {
        self.push(UiEvent::ShowPopup(ShowPopupEvent {
            source: "request".to_string(),
            target: Some(7),
            gesture: Some(9),
            ..ShowPopupEvent::default()
        }));
        self.show();
        let commands = self.cmds();
        if let Some(tag) = commands.into_iter().rev().find_map(|cmd| match cmd {
            UiCmd::CompactHistory(tag) => Some(tag),
            _ => None,
        }) {
            self.history = Some(tag);
        }
    }

    fn with_rows(sets: bool, count: u128) -> Self {
        let mut rig = Self::new(sets);
        rig.rows(&(1..=count).map(row).collect::<Vec<_>>());
        rig
    }

    fn rows(&mut self, rows: &[Value]) {
        let tag = self.history.clone().expect("a history.compact request");
        self.push(UiEvent::CompactHistory(
            tag.clone(),
            Ok(json!({
                "owner": tag.params.owner, "generation": tag.params.generation,
                "rows": rows, "cursor": null, "done": true, "bytes_read": 0,
                "candidates": rows.len(), "unpinned_total": rows.len()
            })),
        ));
        self.show();
        self.show();
        let _ = self.cmds();
    }

    fn permanents(&mut self, count: u128) {
        let clips: Vec<Value> = (1..=count)
            .map(|n| {
                json!({
                    "id": id(1000 + n).to_string(), "group": "Work",
                    "name": format!("Permanent {n}"), "hotkey": null, "kind": "Paste",
                    "body": "Regards", "js": null,
                    "rev": {"wall_ms": 1, "dev": "test-dev", "ctr": 0}
                })
            })
            .collect();
        self.push(UiEvent::Permanents(json!({ "permanents": clips })));
        self.push(UiEvent::PermGroups(
            json!({"groups": [{"name": "Work", "system": false, "count": count}]}),
        ));
        self.show();
        self.show();
        let _ = self.cmds();
    }

    fn push(&self, event: UiEvent) {
        self.events.send(event).expect("receiver");
    }

    fn cmds(&self) -> Vec<UiCmd> {
        self.cmds.try_iter().map(timeless).collect()
    }

    fn show(&mut self) -> Vec<Painted> {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, 900.0),
            )),
            events: std::mem::take(&mut self.input),
            time: Some(self.time),
            ..egui::RawInput::default()
        };
        self.time += 1.0 / 60.0;
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx(), WindowKind::Popup);
            app.ui(ui, WindowKind::Popup);
        });
        output.textures_delta.clear();
        let mut painted = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, clipped.clip_rect, &mut painted);
        }
        painted
    }

    fn event(&mut self, key: egui::Key, physical: egui::Key, pressed: bool, mods: egui::Modifiers) {
        self.input.push(egui::Event::ModifiersChanged(mods));
        self.input.push(egui::Event::Key {
            key,
            physical_key: Some(physical),
            pressed,
            repeat: false,
            modifiers: mods,
        });
    }

    /// A key press with no release: the key stays held.
    fn down(&mut self, key: egui::Key, mods: egui::Modifiers) {
        self.event(key, key, true, mods);
        self.show();
    }

    fn up(&mut self, key: egui::Key) {
        self.event(key, key, false, egui::Modifiers::NONE);
        self.show();
    }

    /// What the daemon was asked to paste or run, once the popup has been
    /// hidden for long enough.
    fn sent(&mut self) -> Vec<UiCmd> {
        self.sent_and(|_| false)
    }

    fn sent_and(&mut self, also: fn(&UiCmd) -> bool) -> Vec<UiCmd> {
        self.show();
        thread::sleep(Duration::from_millis(170));
        self.show();
        self.cmds()
            .into_iter()
            .filter(|cmd| {
                also(cmd)
                    || matches!(
                        cmd,
                        UiCmd::PasteClipTo(..) | UiCmd::PasteClipAs(..) | UiCmd::ExecPermanent(..)
                    )
            })
            .collect()
    }

    fn keys(&mut self, pairs: &[(&str, &str)]) {
        let keys: BTreeMap<String, String> = pairs
            .iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect();
        self.app.vm_mut().apply_keys(&keys).expect("valid keys");
    }
}

fn pasted(commands: &[UiCmd]) -> Uuid {
    match commands {
        [UiCmd::PasteClipTo(clip, ..)] => *clip,
        other => panic!("expected one normal paste: {other:?}"),
    }
}

/// `cmd` without the wall-clock pick time, which no expectation can name.
fn timeless(cmd: UiCmd) -> UiCmd {
    match cmd {
        UiCmd::ExecPermanent(id, target, _, gesture) => {
            UiCmd::ExecPermanent(id, target, 0, gesture)
        }
        other => other,
    }
}

#[test]
fn ctrl_1_pastes_the_first_row_in_both_layouts() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 12);
        rig.down(egui::Key::Num1, CTRL);
        assert_eq!(pasted(&rig.sent()), id(1), "sets={sets}");
    }
}

#[test]
fn ctrl_0_pastes_the_tenth_row() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 12);
        rig.down(egui::Key::Num0, CTRL);
        assert_eq!(pasted(&rig.sent()), id(10), "sets={sets}");
    }
}

#[test]
fn a_row_key_without_its_row_does_nothing() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 2);
        rig.down(egui::Key::Num3, CTRL);
        assert_eq!(rig.sent(), vec![], "sets={sets}");
        assert_eq!(rig.app.vm().selected, 0);
        // The popup is still open and the selection has not moved.
        rig.up(egui::Key::Num3);
        rig.down(egui::Key::Enter, egui::Modifiers::NONE);
        assert_eq!(pasted(&rig.sent()), id(1), "sets={sets}");
    }
}

#[test]
fn ctrl_1_runs_the_first_permanent_clip_of_a_group_tab() {
    let mut rig = Rig::with_rows(false, 3);
    rig.permanents(3);
    rig.app.config().lock().expect("config").perm_source = Some(0);
    rig.show();
    rig.down(egui::Key::Num2, CTRL);
    assert_eq!(
        rig.sent(),
        vec![UiCmd::ExecPermanent(id(1002), Some(7), 0, None)]
    );
}

#[test]
fn row_keys_count_permanent_clips_of_the_open_group_in_the_sets_layout() {
    let mut rig = Rig::with_rows(true, 2);
    rig.permanents(3);
    // Alt+1 opens the first group.
    rig.down(egui::Key::Num1, egui::Modifiers::ALT);
    rig.up(egui::Key::Num1);
    rig.down(egui::Key::Num4, CTRL);
    assert_eq!(
        rig.sent(),
        vec![UiCmd::ExecPermanent(id(1002), Some(7), 0, None)]
    );
}

#[test]
fn ctrl_enter_pastes_a_history_clip_as_plain_text() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 2);
        rig.down(egui::Key::Enter, CTRL);
        let sent = rig.sent();
        assert!(
            matches!(sent.as_slice(),
                [UiCmd::PasteClipAs(clip, _, _, _, TextTransform::Plain)] if *clip == id(1)),
            "sets={sets}: {sent:?}"
        );
    }
}

#[test]
fn ctrl_enter_pastes_a_picture_only_clip_normally() {
    for sets in [true, false] {
        let mut rig = Rig::new(sets);
        let mut picture = row(1);
        picture["kind"] = "image".into();
        picture["preview"] = "".into();
        rig.rows(&[picture]);
        rig.down(egui::Key::Enter, CTRL);
        assert_eq!(pasted(&rig.sent()), id(1), "sets={sets}");
    }
}

#[test]
fn a_held_key_never_pastes() {
    for (key, mods) in [
        (egui::Key::Enter, egui::Modifiers::NONE),
        (egui::Key::Enter, CTRL),
        (egui::Key::Num1, CTRL),
    ] {
        for sets in [true, false] {
            let mut rig = Rig::new(sets);
            // Held since before there was anything to paste.
            rig.down(key, mods);
            rig.rows(&[row(1)]);
            // The sets layout had only a header to select until now.
            rig.down(egui::Key::ArrowDown, egui::Modifiers::NONE);
            rig.down(key, mods);
            assert_eq!(rig.sent(), vec![], "sets={sets} {key:?} {mods:?}");
            rig.up(key);
            rig.down(key, mods);
            assert_eq!(rig.sent().len(), 1, "sets={sets} {key:?} {mods:?}");
        }
    }
}

// Pins today's behaviour: hiding the popup swallows the release of the key
// that pasted, which must not make the next press look held.
#[test]
fn a_paste_key_released_after_the_popup_hid_works_again() {
    let mut rig = Rig::with_rows(true, 2);
    rig.down(egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(pasted(&rig.sent()), id(1));
    rig.open();
    rig.rows(&[row(1), row(2)]);
    rig.down(egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(pasted(&rig.sent()), id(1));
}

#[test]
fn a_digit_row_key_is_named_by_its_position_under_a_modifier() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 2);
        rig.event(egui::Key::Plus, egui::Key::Num1, true, CTRL);
        rig.show();
        assert_eq!(pasted(&rig.sent()), id(1), "sets={sets}");
    }
}

// With Num Lock off the keypad sends navigation keys from digit positions.
#[test]
fn a_keypad_navigation_key_stays_a_navigation_key() {
    let mut rig = Rig::with_rows(false, 3);
    rig.event(egui::Key::End, egui::Key::Num1, true, CTRL);
    rig.show();
    assert_eq!(rig.sent(), vec![]);
}

fn parse(pairs: &[(&str, &str)]) -> Result<Keymap, String> {
    Keymap::from_config_keys(
        &pairs
            .iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect(),
    )
}

fn ctrl(key: &str) -> KeyEvent {
    KeyEvent::new(key.to_string(), true, false, false)
}

#[test]
fn two_overrides_can_swap_chords() {
    let map = parse(&[("paste", "ctrl+p"), ("pin", "ctrl+k")]).expect("a consistent swap");
    assert_eq!(map.action_for(&ctrl("p")), Some(Action::Paste));
    assert_eq!(map.action_for(&ctrl("k")), Some(Action::Pin));
}

#[test]
fn two_overrides_on_one_chord_are_refused() {
    assert!(parse(&[("paste", "ctrl+k"), ("pin", "ctrl+k")]).is_err());
}

#[test]
fn an_override_may_take_a_row_key_and_that_row_has_none() {
    let mut rig = Rig::with_rows(false, 2);
    rig.keys(&[("pin", "ctrl+1")]);
    rig.down(egui::Key::Num1, CTRL);
    let commands = rig.cmds();
    assert_eq!(commands, vec![UiCmd::PinClip(id(1), true)]);
}

#[test]
fn a_row_key_can_be_configured() {
    let mut rig = Rig::with_rows(false, 2);
    rig.keys(&[("row_2", "ctrl+k")]);
    rig.down(egui::Key::K, CTRL);
    assert_eq!(pasted(&rig.sent()), id(2));
}

#[test]
fn a_group_key_can_be_configured() {
    let map = parse(&[("group_2", "ctrl+g")]).expect("group_2 is configurable");
    assert_eq!(map.action_for(&ctrl("g")), Some(Action::GroupTab(2)));
}

fn visible(painted: &Painted) -> egui::Rect {
    painted.rect.intersect(painted.clip)
}

#[test]
fn the_first_ten_rows_show_their_key_clear_of_the_preview() {
    for sets in [true, false] {
        let mut rig = Rig::new(sets);
        let long = "x".repeat(70);
        let rows: Vec<Value> = (1..=12)
            .map(|n| {
                let mut row = row(n);
                row["preview"] = format!("{n:02} {long}").into();
                row
            })
            .collect();
        rig.rows(&rows);
        let painted = rig.show();
        let hints: Vec<&Painted> = painted
            .iter()
            .filter(|p| p.text.starts_with("Ctrl+"))
            .collect();
        let labels: Vec<&str> = hints.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            labels,
            (1..=10)
                .map(|n| format!("Ctrl+{}", n % 10))
                .collect::<Vec<_>>(),
            "sets={sets}"
        );
        for (index, hint) in hints.iter().enumerate() {
            let preview = painted
                .iter()
                .find(|p| p.text.starts_with(&format!("{:02} x", index + 1)))
                .expect("preview painted");
            assert!((visible(hint).width() - hint.rect.width()).abs() < 0.5);
            assert!(hint.rect.right() <= 480.0, "sets={sets}: {:?}", hint.rect);
            assert!(
                visible(preview).right() <= hint.rect.left(),
                "sets={sets} row {index}: {:?} {:?}",
                visible(preview),
                hint.rect
            );
            assert!((preview.rect.center().y - hint.rect.center().y).abs() < 2.0);
        }
    }
}

#[test]
fn permanent_lines_show_their_key_and_an_unbound_row_shows_none() {
    let mut rig = Rig::with_rows(false, 1);
    rig.permanents(2);
    rig.keys(&[("pin", "ctrl+1"), ("row_2", "alt+shift+f2")]);
    rig.app.config().lock().expect("config").perm_source = Some(0);
    rig.show();
    let painted = rig.show();
    let hints: Vec<&str> = painted
        .iter()
        .map(|p| p.text.as_str())
        .filter(|t| t.starts_with("Ctrl+") || t.starts_with("Alt+"))
        .collect();
    assert_eq!(hints, ["Alt+Shift+F2"]);
}

#[test]
fn every_configurable_action_reports_its_chord_in_readable_form() {
    let map = parse(&[("row_3", "alt+shift+f2"), ("pin", "super+k")]).expect("valid keys");
    let shown = |name: &str| {
        let (_, action) = CONFIG_ACTIONS
            .iter()
            .find(|(known, _)| *known == name)
            .expect("listed action");
        map.chord_for(*action).map(|chord| display_chord(&chord))
    };
    let logo = if cfg!(target_os = "macos") {
        "Cmd+K"
    } else {
        "Super+K"
    };
    for (name, text) in [
        ("paste", "Enter"),
        ("paste_into", "Ctrl+Enter"),
        ("edit", "Ctrl+E"),
        ("navigate_up", "ArrowUp"),
        ("row_1", "Ctrl+1"),
        ("row_3", "Alt+Shift+F2"),
        ("row_10", "Ctrl+0"),
        ("group_9", "Alt+9"),
        ("pin", logo),
        ("menu", "Shift+F10"),
    ] {
        assert_eq!(shown(name).as_deref(), Some(text), "{name}");
    }
    assert_eq!(CONFIG_ACTIONS.len(), 34);
}

/// A popup whose saved `popup` settings are `popup`, with two rows.
fn configured(sets: bool, popup: &Value) -> Rig {
    let mut rig = Rig::new(sets);
    rig.push(UiEvent::Config(json!({"config": {"popup": popup}})));
    rig.show();
    rig.rows(&[row(1), row(2)]);
    rig
}

impl Rig {
    fn at(&mut self, label: &str) -> egui::Pos2 {
        self.show()
            .iter()
            .find(|p| p.text == label)
            .unwrap_or_else(|| panic!("{label} is painted"))
            .rect
            .center()
    }

    fn click(&mut self, label: &str, button: egui::PointerButton) {
        let pos = self.at(label);
        self.input.push(egui::Event::PointerMoved(pos));
        self.show();
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.show();
        }
    }

    /// Commands that act on a clip, as sent so far.
    fn acted(&mut self) -> Vec<UiCmd> {
        self.sent_and(|cmd| matches!(cmd, UiCmd::PinClip(..) | UiCmd::DeleteClip(_)))
    }

    /// Let `seconds` of the egui clock pass.
    fn wait(&mut self, seconds: f64) {
        self.time += seconds;
        self.show();
    }
}

const PRIMARY: egui::PointerButton = egui::PointerButton::Primary;
const MIDDLE: egui::PointerButton = egui::PointerButton::Middle;

#[test]
fn a_click_pastes_whatever_enter_is_bound_to() {
    for sets in [true, false] {
        let mut rig = configured(
            sets,
            &json!({"keys": {"paste": "ctrl+k", "remove": "enter"}}),
        );
        rig.click("clip 2", PRIMARY);
        let sent = rig.acted();
        assert_eq!(pasted(&sent), id(2), "sets={sets}");
    }
}

#[test]
fn a_middle_click_does_nothing_by_default() {
    for sets in [true, false] {
        let mut rig = configured(sets, &json!({}));
        rig.click("clip 2", MIDDLE);
        assert_eq!(rig.acted(), vec![], "sets={sets}");
    }
}

#[test]
fn a_configured_middle_click_acts_on_its_row() {
    for sets in [true, false] {
        for (action, expected) in [
            ("pin", UiCmd::PinClip(id(2), true)),
            ("remove", UiCmd::DeleteClip(id(2))),
        ] {
            let mut rig = configured(sets, &json!({"middle_click": action}));
            rig.click("clip 2", MIDDLE);
            assert_eq!(rig.acted(), vec![expected], "sets={sets} {action}");
        }
        for action in ["paste", "paste_plain"] {
            let mut rig = configured(sets, &json!({"middle_click": action}));
            rig.click("clip 2", MIDDLE);
            let sent = rig.acted();
            match (action, sent.as_slice()) {
                ("paste", [UiCmd::PasteClipTo(clip, ..)])
                | ("paste_plain", [UiCmd::PasteClipAs(clip, _, _, _, TextTransform::Plain)]) => {
                    assert_eq!(*clip, id(2), "sets={sets}");
                }
                _ => panic!("sets={sets} {action}: {sent:?}"),
            }
        }
    }
}

#[test]
fn a_middle_click_runs_a_permanent_clip_but_never_deletes_it() {
    for (action, expected) in [
        (
            "paste",
            vec![UiCmd::ExecPermanent(id(1002), Some(7), 0, None)],
        ),
        (
            "paste_plain",
            vec![UiCmd::ExecPermanent(id(1002), Some(7), 0, None)],
        ),
        ("remove", vec![]),
        ("pin", vec![]),
    ] {
        let mut rig = configured(false, &json!({"middle_click": action}));
        rig.permanents(3);
        rig.app.config().lock().expect("config").perm_source = Some(0);
        rig.show();
        rig.click("Permanent 2", MIDDLE);
        assert_eq!(rig.acted(), expected, "{action}");
    }
}

#[test]
fn a_single_click_waits_when_a_double_click_has_its_own_action() {
    for sets in [true, false] {
        let mut rig = configured(sets, &json!({"double_click": "pin"}));
        rig.click("clip 2", PRIMARY);
        assert_eq!(rig.acted(), vec![], "sets={sets}: nothing before the delay");
        rig.wait(0.4);
        assert_eq!(pasted(&rig.acted()), id(2), "sets={sets}");
    }
}

#[test]
fn a_double_click_runs_its_action_and_does_not_paste() {
    for sets in [true, false] {
        let mut rig = configured(sets, &json!({"double_click": "remove"}));
        rig.click("clip 2", PRIMARY);
        rig.click("clip 2", PRIMARY);
        rig.wait(0.4);
        assert_eq!(rig.acted(), vec![UiCmd::DeleteClip(id(2))], "sets={sets}");
    }
}

#[test]
fn a_waiting_click_dies_with_the_popup() {
    let mut rig = configured(true, &json!({"double_click": "pin"}));
    rig.click("clip 2", PRIMARY);
    rig.down(egui::Key::Escape, egui::Modifiers::NONE);
    rig.up(egui::Key::Escape);
    rig.open();
    rig.rows(&[row(1), row(2)]);
    rig.wait(0.4);
    assert_eq!(rig.acted(), vec![]);
}

/// The colour each painted `text` shows in.
fn colours_of(shape: &egui::Shape, out: &mut Vec<(String, egui::Color32)>) {
    match shape {
        egui::Shape::Text(text) => {
            let own = text.galley.job.sections.first().map(|s| s.format.color);
            let colour = text.override_text_color.unwrap_or_else(|| {
                own.filter(|c| *c != egui::Color32::PLACEHOLDER)
                    .unwrap_or(text.fallback_color)
            });
            out.push((text.galley.text().to_string(), colour));
        }
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| colours_of(s, out)),
        _ => {}
    }
}

#[test]
fn row_key_hint_uses_the_row_colour_when_selected() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 2);
        let app = &mut rig.app;
        let output = rig.ctx.run_ui(egui::RawInput::default(), |ui| {
            app.ui(ui, WindowKind::Popup);
        });
        let mut colours = Vec::new();
        for clipped in &output.shapes {
            colours_of(&clipped.shape, &mut colours);
        }
        let colour = |wanted: &str| {
            colours
                .iter()
                .find(|(text, _)| text == wanted)
                .unwrap_or_else(|| panic!("{wanted} is painted"))
                .1
        };
        assert_eq!(colour("Ctrl+1"), colour("clip 1"), "sets={sets}: selected");
        assert_ne!(
            colour("Ctrl+2"),
            colour("clip 2"),
            "sets={sets}: not selected"
        );
    }
}

#[test]
fn a_third_quick_click_still_toggles_a_header() {
    let mut rig = configured(true, &json!({}));
    rig.permanents(2);
    assert!(rig.show().iter().all(|p| p.text != "Permanent 1"));
    for _ in 0..3 {
        rig.click("Work (2)", PRIMARY);
    }
    assert!(
        rig.show().iter().any(|p| p.text == "Permanent 1"),
        "three clicks toggle three times, leaving the group open"
    );
}

fn saved_keys(rig: &mut Rig, keys: &Value) {
    rig.push(UiEvent::Config(
        json!({"config": {"popup": {"keys": keys}}}),
    ));
    rig.show();
    let _ = rig.cmds();
}

#[test]
fn a_bad_override_is_skipped_and_the_others_apply() {
    let mut rig = Rig::with_rows(false, 2);
    saved_keys(
        &mut rig,
        &json!({
            "edit": "nonsense", "no_such_action": "ctrl+j",
            "pin": "ctrl+k", "refresh": "ctrl+k"
        }),
    );
    rig.down(egui::Key::K, CTRL);
    assert_eq!(rig.cmds(), vec![UiCmd::PinClip(id(1), true)]);
    // The skipped actions stay on their default keys.
    rig.up(egui::Key::K);
    rig.down(egui::Key::F5, egui::Modifiers::NONE);
    assert!(
        matches!(rig.cmds().as_slice(), [UiCmd::CompactHistory(_)]),
        "F5 refreshes"
    );
}

#[test]
fn an_override_onto_the_key_of_a_skipped_action_is_skipped_too() {
    let mut rig = Rig::with_rows(false, 2);
    // "pin" cannot take F5 from "refresh", so it keeps Ctrl+P, which leaves
    // "paste" nowhere to move to.
    saved_keys(
        &mut rig,
        &json!({"paste": "ctrl+p", "pin": "F5", "edit": "ctrl+g"}),
    );
    rig.down(egui::Key::P, CTRL);
    assert_eq!(rig.cmds(), vec![UiCmd::PinClip(id(1), true)]);
    rig.up(egui::Key::P);
    rig.down(egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(pasted(&rig.sent()), id(1));
}

/// Type into the focused search field and answer the search with `count` rows.
fn search(rig: &mut Rig, text: &str, count: u128) {
    rig.input.push(egui::Event::Text(text.to_string()));
    rig.show();
    rig.history = rig.cmds().into_iter().rev().find_map(|cmd| match cmd {
        UiCmd::CompactHistory(tag) => Some(tag),
        _ => None,
    });
    rig.rows(&(1..=count).map(row).collect::<Vec<_>>());
}

fn tap(rig: &mut Rig, key: egui::Key) {
    rig.down(key, egui::Modifiers::NONE);
    rig.up(key);
}

const NOTHING: [Uuid; 0] = [];

fn deleted(commands: &[UiCmd]) -> Vec<Uuid> {
    commands
        .iter()
        .filter_map(|cmd| match cmd {
            UiCmd::DeleteClip(clip) => Some(*clip),
            _ => None,
        })
        .collect()
}

#[test]
fn delete_on_a_freshly_opened_popup_removes_the_selected_clip() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 2);
        rig.down(egui::Key::Delete, egui::Modifiers::NONE);
        assert_eq!(deleted(&rig.cmds()), [id(1)], "sets={sets}");
    }
}

#[test]
fn delete_behind_the_search_text_removes_the_selected_clip() {
    for sets in [true, false] {
        let mut rig = Rig::with_rows(sets, 2);
        search(&mut rig, "clip", 2);
        rig.down(egui::Key::Delete, egui::Modifiers::NONE);
        assert_eq!(deleted(&rig.cmds()), [id(1)], "sets={sets}");
        assert_eq!(rig.app.vm().query, "clip");
    }
}

#[test]
fn delete_inside_the_search_text_only_edits_it() {
    let mut rig = Rig::with_rows(true, 2);
    search(&mut rig, "clip", 2);
    tap(&mut rig, egui::Key::ArrowLeft);
    let _ = rig.cmds();
    // This press leaves the caret at the end, and still only edits.
    rig.down(egui::Key::Delete, egui::Modifiers::NONE);
    let commands = rig.cmds();
    assert_eq!(rig.app.vm().query, "cli");
    assert_eq!(deleted(&commands), NOTHING);
    // Held down, it goes on editing and never reaches the list.
    rig.history = commands.into_iter().rev().find_map(|cmd| match cmd {
        UiCmd::CompactHistory(tag) => Some(tag),
        _ => None,
    });
    rig.rows(&[row(1), row(2)]);
    rig.down(egui::Key::Delete, egui::Modifiers::NONE);
    assert_eq!(deleted(&rig.cmds()), NOTHING);
}

#[test]
fn delete_with_a_selection_or_after_a_caret_move_only_edits() {
    let mut rig = Rig::with_rows(true, 2);
    search(&mut rig, "clip", 2);
    // Both presses arrive in one pass: the caret is no longer at the end.
    for key in [egui::Key::ArrowLeft, egui::Key::Delete] {
        rig.event(key, key, true, egui::Modifiers::NONE);
    }
    rig.show();
    assert_eq!(deleted(&rig.cmds()), NOTHING);
    assert_eq!(rig.app.vm().query, "cli");

    let mut rig = Rig::with_rows(true, 2);
    search(&mut rig, "clip", 2);
    rig.down(egui::Key::A, CTRL);
    rig.up(egui::Key::A);
    let _ = rig.cmds();
    rig.down(egui::Key::Delete, egui::Modifiers::NONE);
    assert_eq!(deleted(&rig.cmds()), NOTHING);
    assert_eq!(rig.app.vm().query, "");
}

#[test]
fn punctuation_and_insert_keys_can_be_bound() {
    let mut rig = Rig::with_rows(false, 2);
    saved_keys(&mut rig, &json!({"pin": "ctrl+,", "refresh": "Insert"}));
    rig.down(egui::Key::Comma, CTRL);
    assert_eq!(rig.cmds(), vec![UiCmd::PinClip(id(1), true)]);
    rig.up(egui::Key::Comma);
    rig.down(egui::Key::Insert, egui::Modifiers::NONE);
    assert!(
        matches!(rig.cmds().as_slice(), [UiCmd::CompactHistory(_)]),
        "Insert refreshes"
    );
}

#[test]
fn a_modifier_alone_leaves_the_error_line() {
    let mut rig = Rig::with_rows(true, 2);
    rig.push(UiEvent::Error("the daemon said no".to_string()));
    rig.show();
    let shown = |rig: &mut Rig| {
        rig.show()
            .iter()
            .any(|p| p.text.contains("the daemon said no"))
    };
    assert!(shown(&mut rig));
    for key in [
        egui::Key::ShiftLeft,
        egui::Key::ShiftRight,
        egui::Key::ControlLeft,
        egui::Key::ControlRight,
        egui::Key::AltLeft,
        egui::Key::AltRight,
        egui::Key::SuperLeft,
        egui::Key::SuperRight,
        egui::Key::CapsLock,
    ] {
        tap(&mut rig, key);
        assert!(shown(&mut rig), "{key:?}");
    }
    tap(&mut rig, egui::Key::ArrowDown);
    assert!(!shown(&mut rig), "another key clears it");
}
