//! Marking several clips in the popup, pasting them together and deleting
//! them.

use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::ipc_bridge::{method_for, params_for, CompactRequest, UiCmd, UiEvent};
use clipmonger_app_ui::keymap::CONFIG_ACTIONS;
use clipmonger_app_ui::runner::{App, WindowKind};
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
}

fn collect(shape: &egui::Shape, out: &mut Vec<Painted>) {
    match shape {
        egui::Shape::Text(text) => out.push(Painted {
            text: text.galley.text().to_string(),
            rect: text.galley.rect.translate(text.pos.to_vec2()),
        }),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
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
            source: "hotkey".to_string(),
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
        self.cmds.try_iter().collect()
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
            collect(&clipped.shape, &mut painted);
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
}

const SHIFT: egui::Modifiers = egui::Modifiers::SHIFT;
const NONE: egui::Modifiers = egui::Modifiers::NONE;
const PRIMARY: egui::PointerButton = egui::PointerButton::Primary;
const SECONDARY: egui::PointerButton = egui::PointerButton::Secondary;
const BOTH: [bool; 2] = [false, true];

impl Rig {
    fn painted(&mut self, label: &str) -> Option<egui::Rect> {
        self.show().iter().find(|p| p.text == label).map(|p| p.rect)
    }

    fn click(&mut self, label: &str, mods: egui::Modifiers, button: egui::PointerButton) {
        let pos = self
            .painted(label)
            .unwrap_or_else(|| panic!("{label} is painted"))
            .center();
        // Past the double-click time, so that clicks stay single.
        self.time += 1.0;
        self.input.push(egui::Event::ModifiersChanged(mods));
        self.input.push(egui::Event::PointerMoved(pos));
        self.show();
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: mods,
            });
            self.show();
        }
        self.input.push(egui::Event::ModifiersChanged(NONE));
        self.show();
    }

    fn mark(&mut self, clips: &[u128]) {
        for n in clips {
            self.click(&format!("clip {n}"), CTRL, PRIMARY);
        }
    }

    fn press(&mut self, key: egui::Key, mods: egui::Modifiers) {
        self.down(key, mods);
        self.up(key);
    }

    /// The order number painted on the row of clip `n`.
    fn number(&mut self, n: u128) -> Option<String> {
        let painted = self.show();
        let label = format!("clip {n}");
        let row = painted.iter().find(|p| p.text == label)?.rect;
        painted
            .iter()
            .find(|p| p.text.starts_with('#') && (p.rect.center().y - row.center().y).abs() < 4.0)
            .map(|p| p.text.clone())
    }

    fn open_popup(&self) -> bool {
        self.app.shell().desired().popup_open
    }

    /// Every paste and delete sent, as method and params.
    fn requests(&mut self) -> Vec<(&'static str, Value)> {
        self.show();
        thread::sleep(Duration::from_millis(170));
        self.show();
        self.cmds()
            .iter()
            .map(|cmd| (method_for(cmd), params_for(cmd)))
            .filter(|(method, _)| {
                matches!(
                    *method,
                    "paste.execute" | "permanent.exec" | "history.delete" | "history.pin"
                )
            })
            .collect()
    }

    /// Answer the newest history request with `rows`.
    fn answer(&mut self, rows: &[u128]) {
        self.show();
        let tag = self.cmds().into_iter().rev().find_map(|cmd| match cmd {
            UiCmd::CompactHistory(tag) => Some(tag),
            _ => None,
        });
        self.history = Some(tag.expect("a new history request"));
        self.rows(&rows.iter().map(|n| row(*n)).collect::<Vec<_>>());
    }
}

fn ids(clips: &[u128]) -> Value {
    json!(clips.iter().map(|n| id(*n).to_string()).collect::<Vec<_>>())
}

/// The one request sent, which pastes `clips` together.
fn assert_together(rig: &mut Rig, clips: &[u128], context: &str) {
    let sent = rig.requests();
    assert_eq!(sent.len(), 1, "{context}: {sent:?}");
    assert_eq!(sent[0].0, "paste.execute", "{context}");
    assert_eq!(sent[0].1["clips"], ids(clips), "{context}");
    assert_eq!(sent[0].1["target_hwnd"], 7, "{context}");
    assert_eq!(sent[0].1["gesture"], 9, "{context}");
}

fn assert_one(rig: &mut Rig, clip: u128, context: &str) {
    let sent = rig.requests();
    assert_eq!(sent.len(), 1, "{context}: {sent:?}");
    assert_eq!(sent[0].0, "paste.execute", "{context}");
    assert_eq!(sent[0].1["clip"], id(clip).to_string(), "{context}");
}

#[test]
fn ctrl_clicks_number_the_rows_and_enter_pastes_them_in_that_order() {
    for sets in BOTH {
        for mods in [NONE, CTRL] {
            let mut rig = Rig::with_rows(sets, 4);
            rig.mark(&[3, 1, 2]);
            assert!(rig.painted("3 selected").is_some(), "sets={sets}");
            assert_eq!(rig.number(3).as_deref(), Some("#1"), "sets={sets}");
            assert_eq!(rig.number(1).as_deref(), Some("#2"), "sets={sets}");
            assert_eq!(rig.number(2).as_deref(), Some("#3"), "sets={sets}");
            assert_eq!(rig.number(4), None, "sets={sets}");
            assert!(rig.requests().is_empty(), "sets={sets}");
            rig.press(egui::Key::Enter, mods);
            assert_together(&mut rig, &[3, 1, 2], &format!("sets={sets}"));
            assert!(!rig.open_popup());
        }
    }
}

#[test]
fn ctrl_click_again_unmarks_and_renumbers() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 4);
        rig.mark(&[3, 1, 2, 3]);
        assert_eq!(rig.number(3), None, "sets={sets}");
        assert_eq!(rig.number(1).as_deref(), Some("#1"), "sets={sets}");
        rig.press(egui::Key::Enter, NONE);
        assert_together(&mut rig, &[1, 2], &format!("sets={sets}"));
    }
}

#[test]
fn marks_outlast_a_new_query_and_a_history_refresh() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 4);
        rig.mark(&[3, 1, 2]);
        rig.press(egui::Key::X, NONE);
        rig.answer(&[2]);
        assert!(rig.painted("3 selected").is_some(), "sets={sets}");
        rig.down(egui::Key::F5, NONE);
        rig.answer(&[4, 2]);
        rig.up(egui::Key::F5);
        assert_eq!(rig.number(2).as_deref(), Some("#3"), "sets={sets}");
        rig.press(egui::Key::Enter, NONE);
        assert_together(&mut rig, &[3, 1, 2], &format!("sets={sets}"));
    }
}

#[test]
fn one_mark_pastes_that_clip_as_a_normal_paste() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.mark(&[3]);
        assert!(rig.requests().is_empty(), "sets={sets}");
        rig.press(egui::Key::ArrowUp, NONE);
        rig.press(egui::Key::Enter, NONE);
        assert_one(&mut rig, 3, &format!("sets={sets}"));
    }
}

#[test]
fn marking_clicks_never_paste_whatever_a_double_click_does() {
    for sets in BOTH {
        let mut rig = Rig::new(sets);
        rig.push(UiEvent::Config(
            json!({"config": {"popup": {"double_click": "pin"}}}),
        ));
        rig.show();
        rig.rows(&(1..=4).map(row).collect::<Vec<_>>());
        rig.click("clip 2", CTRL, PRIMARY);
        rig.click("clip 4", SHIFT, PRIMARY);
        rig.time += 2.0;
        rig.show();
        assert!(rig.requests().is_empty(), "sets={sets}");
        assert!(rig.painted("3 selected").is_some(), "sets={sets}");
    }
}

#[test]
fn shift_click_marks_the_range_from_the_last_row_in_list_order() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 5);
        rig.mark(&[2]);
        rig.click("clip 4", SHIFT, PRIMARY);
        rig.press(egui::Key::Enter, NONE);
        assert_together(&mut rig, &[2, 3, 4], &format!("sets={sets}"));

        let mut up = Rig::with_rows(sets, 5);
        up.mark(&[4]);
        up.click("clip 2", SHIFT, PRIMARY);
        up.press(egui::Key::Enter, NONE);
        assert_together(&mut up, &[4, 2, 3], &format!("sets={sets}"));
    }
}

#[test]
fn escape_drops_the_marks_first_and_closes_second() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.mark(&[1, 2]);
        rig.press(egui::Key::Escape, NONE);
        assert!(rig.open_popup(), "sets={sets}");
        assert!(rig.painted("2 selected").is_none(), "sets={sets}");
        assert_eq!(rig.number(1), None, "sets={sets}");
        rig.press(egui::Key::Escape, NONE);
        assert!(!rig.open_popup(), "sets={sets}");
    }
}

#[test]
fn a_plain_click_and_a_row_key_act_on_one_row_and_drop_the_marks() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.mark(&[1, 2]);
        rig.click("clip 3", NONE, PRIMARY);
        assert_one(&mut rig, 3, &format!("sets={sets}"));

        let mut key = Rig::with_rows(sets, 3);
        key.mark(&[1, 2]);
        key.press(egui::Key::Num3, CTRL);
        assert_one(&mut key, 3, &format!("sets={sets}"));

        // With the click only selecting, the marks still go.
        let mut held = Rig::new(sets);
        held.push(UiEvent::Config(
            json!({"config": {"popup": {"double_click": "pin"}}}),
        ));
        held.show();
        held.rows(&(1..=3).map(row).collect::<Vec<_>>());
        held.mark(&[1, 2]);
        held.click("clip 3", NONE, PRIMARY);
        assert!(held.painted("2 selected").is_none(), "sets={sets}");
    }
}

#[test]
fn a_marked_picture_sends_nothing_and_says_why() {
    for sets in BOTH {
        let mut rig = Rig::new(sets);
        let mut picture = row(2);
        picture["kind"] = json!("image");
        picture["preview"] = json!("");
        picture["title"] = Value::Null;
        rig.rows(&[row(1), picture, row(3)]);
        rig.mark(&[1]);
        rig.press(egui::Key::ArrowDown, NONE);
        rig.press(egui::Key::Space, CTRL);
        assert!(rig.painted("2 selected").is_some(), "sets={sets}");
        rig.press(egui::Key::Enter, NONE);
        assert!(rig.requests().is_empty(), "sets={sets}");
        assert!(rig.open_popup(), "sets={sets}");
        assert!(
            rig.painted("A picture has no text and cannot be pasted together.")
                .is_some(),
            "sets={sets}"
        );
    }
}

#[test]
fn a_reopened_popup_has_no_marks() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.mark(&[1, 2]);
        rig.push(UiEvent::ShowPopup(ShowPopupEvent {
            source: "hotkey".to_string(),
            target: Some(7),
            gesture: Some(9),
            ..ShowPopupEvent::default()
        }));
        rig.answer(&[1, 2, 3]);
        assert!(rig.painted("2 selected").is_none(), "raised, sets={sets}");

        rig.mark(&[1, 2]);
        rig.push(UiEvent::ShowPopup(ShowPopupEvent {
            source: "request".to_string(),
            toggle: true,
            ..ShowPopupEvent::default()
        }));
        rig.show();
        assert!(!rig.open_popup());
        rig.open();
        rig.rows(&[row(1), row(2), row(3)]);
        assert!(rig.painted("2 selected").is_none(), "reopened, sets={sets}");
        assert_eq!(rig.number(1), None, "sets={sets}");
    }
}

#[test]
fn delete_with_several_marks_asks_once_and_sends_one_call() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 4);
        rig.mark(&[3, 1, 2]);
        rig.press(egui::Key::Delete, NONE);
        let asked = "Delete 3 selected entries?";
        assert!(rig.painted(asked).is_some(), "sets={sets}");
        assert!(rig.requests().is_empty(), "sets={sets}");
        // Cancel has the focus, so Enter cancels.
        rig.press(egui::Key::Enter, NONE);
        assert!(rig.painted(asked).is_none(), "sets={sets}");
        assert!(rig.requests().is_empty(), "sets={sets}");

        rig.press(egui::Key::Delete, NONE);
        // The popup keys are off while the question is up.
        rig.press(egui::Key::Num1, CTRL);
        assert!(rig.requests().is_empty(), "sets={sets}");
        rig.press(egui::Key::Escape, NONE);
        assert!(rig.painted(asked).is_none(), "sets={sets}");
        assert!(rig.open_popup(), "sets={sets}");
        assert!(rig.painted("3 selected").is_some(), "sets={sets}");

        rig.press(egui::Key::Delete, NONE);
        rig.click("Delete", NONE, PRIMARY);
        let sent = rig.requests();
        assert_eq!(sent.len(), 1, "sets={sets}: {sent:?}");
        assert_eq!(sent[0].0, "history.delete", "sets={sets}");
        assert_eq!(sent[0].1["clips"], ids(&[3, 1, 2]), "sets={sets}");
        assert!(rig.painted(asked).is_none(), "sets={sets}");

        rig.push(UiEvent::Deleted(id(3)));
        assert!(rig.painted("2 selected").is_some(), "sets={sets}");
        assert_eq!(rig.number(1).as_deref(), Some("#1"), "sets={sets}");
    }
}

#[test]
fn delete_with_one_mark_removes_the_highlighted_clip() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.mark(&[3]);
        rig.press(egui::Key::ArrowUp, NONE);
        rig.press(egui::Key::Delete, NONE);
        let sent = rig.requests();
        assert_eq!(sent.len(), 1, "sets={sets}: {sent:?}");
        assert_eq!(sent[0].1["clip"], id(2).to_string(), "sets={sets}");
    }
}

#[test]
fn a_marked_rows_menu_offers_the_marked_clips() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.mark(&[2, 1]);
        rig.click("clip 3", NONE, SECONDARY);
        assert!(rig.painted("Delete entry").is_some(), "sets={sets}");
        assert!(rig.painted("Paste together").is_none(), "sets={sets}");
        // A click elsewhere closes the menu.
        rig.click("2 selected", NONE, PRIMARY);

        rig.click("clip 1", NONE, SECONDARY);
        assert!(rig.painted("Delete entry").is_none(), "sets={sets}");
        assert!(rig.painted("Delete selected").is_some(), "sets={sets}");
        rig.click("Paste together", NONE, PRIMARY);
        assert_together(&mut rig, &[2, 1], &format!("sets={sets}"));

        let mut delete = Rig::with_rows(sets, 3);
        delete.mark(&[2, 1]);
        delete.click("clip 2", NONE, SECONDARY);
        delete.click("Delete selected", NONE, PRIMARY);
        assert!(
            delete.painted("Delete 2 selected entries?").is_some(),
            "sets={sets}"
        );
    }
}

#[test]
fn ctrl_space_marks_the_highlighted_row_and_types_nothing() {
    assert!(CONFIG_ACTIONS.iter().any(|(name, _)| *name == "select"));
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.press(egui::Key::ArrowDown, NONE);
        rig.press(egui::Key::Space, CTRL);
        assert!(rig.painted("1 selected").is_some(), "sets={sets}");
        assert_eq!(rig.number(2).as_deref(), Some("#1"), "sets={sets}");
        assert_eq!(rig.app.vm().query, "", "sets={sets}");
        rig.press(egui::Key::Space, CTRL);
        assert!(rig.painted("1 selected").is_none(), "sets={sets}");
    }
}

#[test]
fn a_users_key_on_ctrl_space_wins() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        let keys = [("pin".to_string(), "ctrl+space".to_string())]
            .into_iter()
            .collect();
        rig.app.vm_mut().apply_keys(&keys).expect("valid keys");
        rig.press(egui::Key::Space, CTRL);
        let sent = rig.requests();
        assert_eq!(sent.len(), 1, "sets={sets}: {sent:?}");
        assert_eq!(sent[0].0, "history.pin", "sets={sets}");
        assert!(rig.painted("1 selected").is_none(), "sets={sets}");
    }
}

#[test]
fn a_permanent_clip_cannot_be_marked() {
    let mut rig = Rig::with_rows(false, 2);
    rig.permanents(2);
    rig.click("Work", NONE, PRIMARY);
    rig.click("Permanent 1", CTRL, PRIMARY);
    rig.press(egui::Key::Space, CTRL);
    assert!(rig.painted("1 selected").is_none());
    assert!(rig.requests().is_empty(), "nothing is sent");
    assert!(rig.open_popup());
}

#[test]
fn keys_on_a_permanent_tab_act_on_the_permanent_clip_not_on_the_marks() {
    let question = "Delete 2 selected entries?";
    let mut rig = Rig::with_rows(false, 2);
    rig.permanents(2);
    rig.mark(&[1, 2]);
    rig.click("Work", NONE, PRIMARY);
    rig.press(egui::Key::Delete, NONE);
    assert!(
        rig.painted(question).is_none(),
        "nothing marked is in sight"
    );
    rig.press(egui::Key::Enter, NONE);
    let sent = rig.requests();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "permanent.exec");
    assert_eq!(sent[0].1["id"], id(1001).to_string());
}

#[test]
fn a_confirmed_delete_of_several_clips_takes_them_off_the_list_and_the_marks() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.mark(&[1, 2]);
        rig.push(UiEvent::DeletedMany(vec![id(1), id(2)]));
        rig.show();
        assert!(rig.painted("clip 1").is_none(), "sets={sets}");
        assert!(rig.painted("clip 2").is_none(), "sets={sets}");
        assert!(rig.painted("clip 3").is_some(), "sets={sets}");
        assert!(rig.painted("2 selected").is_none(), "sets={sets}");
    }
}

#[test]
fn the_separator_is_a_popup_setting_with_every_choice() {
    use clipmonger_app_ui::config_model::{enum_choices, Kind, Tab, ROWS};
    let row = ROWS
        .iter()
        .find(|row| row.key == "popup.paste_separator")
        .expect("a settings row");
    assert_eq!((row.tab, row.kind), (Tab::Popup, Kind::Enum));
    for choice in enum_choices(row.key) {
        let value = json!(choice);
        serde_json::from_value::<clipmonger_core::config::PasteSeparator>(value)
            .expect("a value the service knows");
    }
    assert_eq!(enum_choices(row.key).len(), 6);
}

const QUEUE_ENTRY: &str = "Paste one by one";
const QUEUE_UNSET: &str = "Paste one by one (set its key in Settings)";

/// The saved configuration with the paste queue hotkey set to `chord`.
fn queue_hotkey(rig: &mut Rig, chord: &str) {
    rig.push(UiEvent::Config(
        json!({"config": {"popup": {"queue_hotkey": chord}}}),
    ));
    rig.show();
    let _ = rig.cmds();
}

fn queue_requests(rig: &mut Rig) -> Vec<(&'static str, Value)> {
    rig.show();
    rig.cmds()
        .iter()
        .map(|cmd| (method_for(cmd), params_for(cmd)))
        .filter(|(method, _)| method.starts_with("paste."))
        .collect()
}

#[test]
fn paste_one_by_one_waits_for_its_hotkey() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        queue_hotkey(&mut rig, "");
        rig.mark(&[2, 1]);
        rig.click("clip 1", NONE, SECONDARY);
        assert!(rig.painted(QUEUE_ENTRY).is_none(), "sets={sets}");
        rig.click(QUEUE_UNSET, NONE, PRIMARY);
        assert_eq!(queue_requests(&mut rig), [], "sets={sets}");
        assert!(rig.open_popup(), "sets={sets}");
    }
}

#[test]
fn paste_one_by_one_queues_in_marking_order_and_closes_the_popup() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        queue_hotkey(&mut rig, "ctrl+alt+q");
        rig.mark(&[3, 1]);
        rig.click("clip 1", NONE, SECONDARY);
        rig.click(QUEUE_ENTRY, NONE, PRIMARY);
        assert_eq!(
            queue_requests(&mut rig),
            [("paste.queue_start", json!({"clips": ids(&[3, 1])}))],
            "sets={sets}"
        );
        rig.push(UiEvent::QueueStarted);
        rig.show();
        assert!(!rig.open_popup(), "sets={sets}");
        rig.open();
        assert!(rig.painted("2 selected").is_none(), "sets={sets}");
    }
}

#[test]
fn a_refused_queue_leaves_the_popup_and_says_why() {
    let mut rig = Rig::with_rows(false, 2);
    rig.push(UiEvent::Error("unknown method: paste.queue_start".into()));
    rig.show();
    assert!(rig.open_popup());
    assert!(rig.painted("unknown method: paste.queue_start").is_some());
}

#[test]
fn the_status_line_counts_the_queue_and_cancels_it() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 2);
        rig.push(UiEvent::Status(json!({"paste_queue": 2})));
        assert!(
            rig.painted("2 left in the paste queue").is_some(),
            "sets={sets}"
        );
        rig.click("Cancel", NONE, PRIMARY);
        assert_eq!(
            queue_requests(&mut rig),
            [("paste.queue_cancel", json!({}))],
            "sets={sets}"
        );
        rig.push(UiEvent::QueueCancelled);
        assert!(
            rig.painted("2 left in the paste queue").is_none(),
            "sets={sets}"
        );
    }
}

#[test]
fn every_open_asks_for_the_status() {
    let mut rig = Rig::with_rows(false, 2);
    rig.push(UiEvent::Status(json!({})));
    rig.press(egui::Key::Escape, NONE);
    assert!(!rig.open_popup());
    let _ = rig.cmds();
    rig.push(UiEvent::ShowPopup(ShowPopupEvent {
        source: "hotkey".to_string(),
        ..ShowPopupEvent::default()
    }));
    rig.show();
    assert!(rig.cmds().contains(&UiCmd::Status));
}

const MIDDLE: egui::PointerButton = egui::PointerButton::Middle;

impl Rig {
    /// A click right after the one before it: no time for a double click to
    /// run out.
    fn click_at_once(&mut self, pos: egui::Pos2) {
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button: PRIMARY,
                pressed,
                modifiers: NONE,
            });
            self.show();
        }
    }

    fn menu_open(&mut self, entry: &str) -> bool {
        self.show();
        self.painted(entry).is_some()
    }

    /// Open the menu of the line `label`, known by its `entry`.
    fn open_menu_of(&mut self, label: &str, entry: &str) {
        self.click(label, NONE, SECONDARY);
        self.show();
        assert!(self.menu_open(entry), "the menu of {label} is open");
    }
}

const DELETE: &str = "Delete entry";
const EXPORT: &str = "Export this group…";

fn configured(sets: bool, popup: &Value) -> Rig {
    let mut rig = Rig::new(sets);
    rig.push(UiEvent::Config(json!({"config": {"popup": popup}})));
    rig.show();
    rig.rows(&(1..=3).map(row).collect::<Vec<_>>());
    rig
}

#[test]
fn a_click_on_another_row_with_a_menu_open_only_closes_the_menu() {
    for sets in BOTH {
        for (popup, button) in [
            (json!({}), PRIMARY),
            (json!({"middle_click": "paste"}), MIDDLE),
        ] {
            let context = format!("sets={sets} {button:?}");
            let mut rig = configured(sets, &popup);
            rig.open_menu_of("clip 3", DELETE);
            rig.click("clip 1", NONE, button);
            assert!(rig.requests().is_empty(), "{context}");
            assert!(!rig.menu_open(DELETE), "{context}");
            assert!(rig.open_popup(), "{context}");
            rig.click("clip 1", NONE, button);
            assert_one(&mut rig, 1, &context);
        }
    }
}

#[test]
fn a_click_outside_a_menu_with_an_open_submenu_only_closes_the_menu() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        let _ = rig.cmds();
        rig.open_menu_of("clip 3", DELETE);
        // "Paste as" needs the clip's text.
        for cmd in rig.cmds() {
            if let UiCmd::QrText(clip, tag) = cmd {
                rig.push(UiEvent::QrText(
                    clip,
                    tag,
                    Ok(json!({"plain_text": "text"})),
                ));
            }
        }
        rig.show();
        rig.click("Paste as", NONE, PRIMARY);
        rig.show();
        assert!(rig.menu_open("UPPERCASE"), "the submenu, sets={sets}");
        rig.click("clip 1", NONE, PRIMARY);
        assert!(rig.requests().is_empty(), "sets={sets}");
        assert!(!rig.menu_open(DELETE), "sets={sets}");
    }
}

#[test]
fn a_tab_click_with_a_menu_open_only_closes_the_menu() {
    let mut rig = Rig::with_rows(false, 3);
    rig.permanents(2);
    rig.open_menu_of("clip 3", DELETE);
    rig.click("Work", NONE, PRIMARY);
    assert!(!rig.menu_open(DELETE));
    assert!(rig.painted("Permanent 1").is_none());
    rig.click("Work", NONE, PRIMARY);
    assert!(rig.painted("Permanent 1").is_some());

    // Permanent rows, with the menu of a tab open.
    rig.open_menu_of("Work", EXPORT);
    rig.click("Permanent 2", NONE, PRIMARY);
    assert!(rig.requests().is_empty(), "the permanent clip did not run");
    assert!(!rig.menu_open(EXPORT));
    rig.click("Permanent 2", NONE, PRIMARY);
    let sent = rig.requests();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "permanent.exec");
}

#[test]
fn a_group_header_click_with_a_menu_open_only_closes_the_menu() {
    let mut rig = Rig::with_rows(true, 3);
    rig.permanents(2);
    rig.open_menu_of("Work (2)", EXPORT);
    // The header's own menu opens at its middle: its start stays uncovered.
    let header = rig.painted("Work (2)").expect("the header");
    let start = egui::pos2(header.left() + 2.0, header.center().y);
    rig.time += 1.0;
    rig.input.push(egui::Event::PointerMoved(start));
    rig.show();
    rig.click_at_once(start);
    assert!(!rig.menu_open(EXPORT));
    assert!(rig.painted("Permanent 1").is_none());
    rig.time += 1.0;
    rig.click_at_once(start);
    assert!(rig.painted("Permanent 1").is_some());
}

#[test]
fn a_footer_button_with_a_menu_open_only_closes_the_menu() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.open_menu_of("clip 3", DELETE);
        rig.click("Open settings window", NONE, PRIMARY);
        assert!(!rig.app.shell().desired().settings_open, "sets={sets}");
        assert!(!rig.menu_open(DELETE), "sets={sets}");
        rig.click("Open settings window", NONE, PRIMARY);
        assert!(rig.app.shell().desired().settings_open, "sets={sets}");
    }
}

#[test]
fn a_paging_button_with_a_menu_open_only_closes_the_menu() {
    let mut rig = Rig::new(false);
    let tag = rig.history.clone().expect("a history.compact request");
    rig.push(UiEvent::CompactHistory(
        tag.clone(),
        Ok(json!({
            "owner": tag.params.owner, "generation": tag.params.generation,
            "rows": [row(1), row(2), row(3)],
            "cursor": "next",
            "done": false, "bytes_read": 0, "candidates": 3, "unpinned_total": 9
        })),
    ));
    rig.show();
    rig.show();
    let pages = |rig: &mut Rig| {
        rig.show();
        rig.cmds()
            .iter()
            .filter(|cmd| matches!(cmd, UiCmd::CompactHistory(_)))
            .count()
    };
    let _ = rig.cmds();
    rig.open_menu_of("clip 3", DELETE);
    rig.click("Next page", NONE, PRIMARY);
    assert_eq!(pages(&mut rig), 0);
    assert!(!rig.menu_open(DELETE));
    rig.click("Next page", NONE, PRIMARY);
    assert_eq!(pages(&mut rig), 1);
}

#[test]
fn the_click_that_closed_a_menu_is_not_half_of_a_double_click() {
    for sets in BOTH {
        for popup in [
            json!({"double_click": "remove"}),
            json!({"double_click": "pin"}),
            json!({}),
        ] {
            let context = format!("sets={sets} {popup}");
            let mut rig = configured(sets, &popup);
            rig.open_menu_of("clip 3", DELETE);
            let pos = rig.painted("clip 1").expect("clip 1").center();
            rig.time += 1.0;
            rig.input.push(egui::Event::PointerMoved(pos));
            rig.show();
            rig.click_at_once(pos);
            rig.click_at_once(pos);
            // Past the double-click delay of a held single click.
            rig.time += 1.0;
            assert_one(&mut rig, 1, &context);
        }
    }
}

/// Pins behaviour that the change keeps.
#[test]
fn a_right_click_on_another_row_opens_its_menu() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.open_menu_of("clip 3", DELETE);
        rig.open_menu_of("clip 1", DELETE);
        rig.click(DELETE, NONE, PRIMARY);
        let sent = rig.requests();
        assert_eq!(sent.len(), 1, "sets={sets}: {sent:?}");
        assert_eq!(sent[0].0, "history.delete", "sets={sets}");
        assert_eq!(sent[0].1["clip"], id(1).to_string(), "sets={sets}");
    }
}

#[test]
fn disabled_paste_as_keeps_the_clip_menu_open() {
    for sets in BOTH {
        let mut rig = Rig::with_rows(sets, 3);
        rig.open_menu_of("clip 3", DELETE);
        rig.click("Paste as", NONE, PRIMARY);
        assert!(rig.menu_open(DELETE), "sets={sets}");
        assert!(rig.requests().is_empty(), "sets={sets}");
    }
}

#[test]
fn a_double_click_after_menu_dismissal_runs_its_configured_action() {
    for sets in BOTH {
        for action in ["remove", "pin"] {
            let context = format!("sets={sets} action={action}");
            let mut rig = configured(sets, &json!({"double_click": action}));
            rig.open_menu_of("clip 3", DELETE);
            let pos = rig.painted("clip 1").unwrap().center();
            rig.time += 1.0;
            rig.input.push(egui::Event::PointerMoved(pos));
            rig.show();
            rig.click_at_once(pos);
            assert!(rig.requests().is_empty(), "closing: {context}");
            rig.click_at_once(pos);
            rig.click_at_once(pos);
            rig.time += 1.0;
            let sent = rig.requests();
            let method = if action == "remove" {
                "history.delete"
            } else {
                "history.pin"
            };
            assert_eq!(sent.len(), 1, "{context}: {sent:?}");
            assert_eq!(sent[0].0, method, "{context}: {sent:?}");
            assert_eq!(sent[0].1["clip"], id(1).to_string(), "{context}");
            assert!(rig.open_popup(), "{context}");
        }
    }
}

#[test]
fn a_release_after_the_menu_row_disappears_does_nothing() {
    for sets in BOTH {
        for button in [PRIMARY, MIDDLE] {
            let mut rig = configured(sets, &json!({"middle_click": "paste"}));
            rig.open_menu_of("clip 3", DELETE);
            let pos = rig.painted("clip 1").unwrap().center();
            rig.time += 1.0;
            rig.input.push(egui::Event::PointerMoved(pos));
            rig.show();
            rig.input.push(egui::Event::PointerButton {
                pos,
                button,
                pressed: true,
                modifiers: NONE,
            });
            rig.show();
            rig.push(UiEvent::Deleted(id(3)));
            rig.show();
            rig.show();
            assert!(!rig.menu_open(DELETE));
            rig.input.push(egui::Event::PointerButton {
                pos,
                button,
                pressed: false,
                modifiers: NONE,
            });
            rig.show();
            assert!(rig.requests().is_empty(), "sets={sets} {button:?}");
            assert!(rig.open_popup());
            rig.click("clip 1", NONE, button);
            assert_one(&mut rig, 1, "the next click still works");
        }
    }
}

impl Rig {
    fn pointer_pass(&mut self, pos: egui::Pos2, events: &[(egui::PointerButton, bool)]) {
        self.input.extend(
            events
                .iter()
                .map(|&(button, pressed)| egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: NONE,
                }),
        );
        self.show();
    }

    fn vanished_menu_with_button_down(&mut self, button: egui::PointerButton) -> egui::Pos2 {
        self.open_menu_of("clip 3", DELETE);
        let pos = self.painted("clip 1").unwrap().center();
        self.time += 1.0;
        self.input.push(egui::Event::PointerMoved(pos));
        self.show();
        self.pointer_pass(pos, &[(button, true)]);
        self.push(UiEvent::Deleted(id(3)));
        self.show();
        self.show();
        assert!(!self.menu_open(DELETE));
        let sent = self.requests();
        assert!(sent.is_empty(), "{sent:?}");
        pos
    }
}

#[test]
fn menu_ownership_delivers_a_whole_click_after_a_lost_release() {
    for sets in BOTH {
        for button in [PRIMARY, MIDDLE] {
            let mut rig = configured(sets, &json!({"middle_click": "paste"}));
            let pos = rig.vanished_menu_with_button_down(button);
            rig.pointer_pass(pos, &[(button, true), (button, false)]);
            assert_one(&mut rig, 1, &format!("sets={sets}, {button:?}"));
        }
    }
}

#[test]
fn menu_ownership_delivers_other_button_clicks_while_the_owned_button_stays_down() {
    for sets in BOTH {
        for (button, other) in [(PRIMARY, MIDDLE), (MIDDLE, PRIMARY)] {
            for together in BOTH {
                let mut rig = configured(sets, &json!({"middle_click": "pin"}));
                let pos = rig.vanished_menu_with_button_down(button);
                for _ in 0..2 {
                    if together {
                        rig.pointer_pass(pos, &[(other, true), (other, false)]);
                    } else {
                        rig.pointer_pass(pos, &[(other, true)]);
                        rig.pointer_pass(pos, &[(other, false)]);
                    }
                    let requests = rig.requests();
                    assert_eq!(
                        requests.len(),
                        1,
                        "sets={sets}, owned={button:?}, together={together}"
                    );
                    assert_eq!(
                        requests[0].0,
                        if other == MIDDLE {
                            "history.pin"
                        } else {
                            "paste.execute"
                        }
                    );
                    if other == PRIMARY {
                        // Pasting closes the popup; pinning permits another click
                        // while the first button is still held.
                        break;
                    }
                }
            }
        }
    }
}

#[test]
fn menu_ownership_discards_only_the_owned_button_when_both_release_together() {
    for sets in BOTH {
        for (button, other) in [(PRIMARY, MIDDLE), (MIDDLE, PRIMARY)] {
            let mut rig = configured(sets, &json!({"middle_click": "paste"}));
            let pos = rig.vanished_menu_with_button_down(button);
            rig.pointer_pass(pos, &[(other, true)]);
            rig.pointer_pass(pos, &[(button, false), (other, false)]);
            assert_one(&mut rig, 1, &format!("sets={sets}, owned={button:?}"));
        }
    }
}
