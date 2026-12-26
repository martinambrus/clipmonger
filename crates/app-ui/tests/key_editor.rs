//! The popup key editor in Settings, driven through real egui passes.

use std::sync::{mpsc, Arc, Mutex};

use clipmonger_app_ui::app::{render_config_viewport, ConfigWindowState};
use clipmonger_app_ui::config_model::ConfigDoc;
use clipmonger_app_ui::ipc_bridge::UiCmd;
use serde_json::{json, Value};

const SECTION: &str = "Popup key bindings";
const CAPTURE: &str = "Press the new key (Esc cancels)";

const CTRL: egui::Modifiers = egui::Modifiers {
    alt: false,
    ctrl: true,
    shift: false,
    mac_cmd: false,
    command: true,
};

struct Editor {
    state: Arc<Mutex<ConfigWindowState>>,
    ctx: egui::Context,
    cmds: mpsc::Sender<UiCmd>,
    input: Vec<egui::Event>,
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

impl Editor {
    /// The Popup tab with the key section open.
    fn new(keys: &Value) -> Self {
        let mut editor = Self::closed(keys);
        let header = editor
            .show()
            .into_iter()
            .find(|p| p.text == SECTION)
            .expect("the key section");
        editor.click_at(header.rect.center());
        // Let the section finish opening.
        for _ in 0..20 {
            editor.show();
        }
        editor
    }

    /// The Popup tab as it first opens.
    fn closed(keys: &Value) -> Self {
        let mut state = ConfigWindowState::new("key-editor".into());
        state.tab = "Popup".to_string();
        state.doc = Some(ConfigDoc::from_snapshot(&json!({"config": {"popup": {
            "hotkey": "ctrl+alt+h", "plain_paste_hotkey": "ctrl+alt+v",
            "ignore_next_hotkey": "ctrl+alt+n", "keys": keys
        }}})));
        let (cmds, _) = mpsc::channel();
        let mut editor = Self {
            state: Arc::new(Mutex::new(state)),
            ctx: egui::Context::default(),
            cmds,
            input: Vec::new(),
        };
        editor.show();
        editor.show();
        editor
    }

    fn show(&mut self) -> Vec<Painted> {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 6000.0),
            )),
            events: std::mem::take(&mut self.input),
            ..egui::RawInput::default()
        };
        let (state, cmds) = (&self.state, &self.cmds);
        let mut output = self
            .ctx
            .run_ui(raw, |ui| render_config_viewport(ui, state, cmds));
        output.textures_delta.clear();
        let mut painted = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut painted);
        }
        painted
    }

    fn texts(&mut self) -> Vec<String> {
        self.show();
        self.show().into_iter().map(|p| p.text).collect()
    }

    fn says(&mut self, part: &str) -> bool {
        self.texts().iter().any(|t| t.contains(part))
    }

    fn click_at(&mut self, pos: egui::Pos2) {
        self.input.push(egui::Event::PointerMoved(pos));
        self.show();
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.show();
        }
    }

    /// The texts on the line of the action `name`, left to right.
    fn line(&mut self, name: &str) -> Vec<Painted> {
        self.show();
        let painted = self.show();
        let Some(label) = painted
            .iter()
            .filter(|p| p.text == name)
            .map(|p| p.rect)
            .min_by(|a, b| a.left().total_cmp(&b.left()))
        else {
            return Vec::new();
        };
        let mut line: Vec<Painted> = painted
            .into_iter()
            .filter(|p| p.rect.left() > label.left())
            .filter(|p| (p.rect.center().y - label.center().y).abs() < 8.0)
            .collect();
        line.sort_by(|a, b| a.rect.left().total_cmp(&b.rect.left()));
        line
    }

    /// Whether the line of `name` shows the key `key`.
    fn shows(&mut self, name: &str, key: &str) -> bool {
        self.line(name).first().is_some_and(|p| p.text == key)
    }

    /// Click `button` on the line of the action `name`.
    fn press(&mut self, name: &str, button: &str) {
        let target = self
            .line(name)
            .into_iter()
            .find(|p| p.text == button)
            .unwrap_or_else(|| panic!("{button} on the line of {name}"));
        let pos = target.rect.center();
        self.click_at(pos);
    }

    fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        for pressed in [true, false] {
            self.stroke(key, pressed, modifiers);
            self.show();
        }
    }

    /// One half of a key stroke, queued for the next pass.
    fn stroke(&mut self, key: egui::Key, pressed: bool, modifiers: egui::Modifiers) {
        self.input.push(egui::Event::ModifiersChanged(modifiers));
        self.input.push(egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        });
    }

    /// The events of a real keyboard: `held` is a key press of its own,
    /// before `key` is pressed with the modifiers set.
    fn chord(&mut self, held: egui::Key, key: egui::Key, modifiers: egui::Modifiers) {
        for (stroked, pressed) in [(held, true), (key, true), (key, false)] {
            self.stroke(stroked, pressed, modifiers);
            self.show();
        }
        self.stroke(held, false, egui::Modifiers::NONE);
        self.show();
    }

    fn capture(&mut self, name: &str, key: egui::Key, modifiers: egui::Modifiers) {
        self.press(name, "Change…");
        assert!(self.says(CAPTURE), "capturing for {name}");
        self.key(key, modifiers);
    }

    fn staged(&self) -> Option<Value> {
        let state = self.state.lock().expect("settings");
        state.doc.as_ref()?.staged("popup.keys.*").cloned()
    }
}

#[test]
fn every_action_is_listed_under_a_heading_with_its_key() {
    let mut editor = Editor::new(&json!({"pin": "ctrl+k"}));
    let texts = editor.texts();
    for wanted in [
        "Moving",
        "Actions on a clip",
        "Row keys",
        "Groups",
        "Reset all keys",
    ] {
        assert!(texts.iter().any(|t| t == wanted), "{wanted}: {texts:?}");
    }
    for (name, key) in [
        ("Move up", "ArrowUp"),
        ("Paste", "Enter"),
        ("Paste as plain text", "Ctrl+Enter"),
        ("Close the popup", "Escape"),
        ("Pin or unpin", "Ctrl+K"),
        ("Paste row 10", "Ctrl+0"),
        ("Open the entry menu", "Shift+F10"),
        ("Open group 9", "Alt+9"),
    ] {
        assert!(editor.shows(name, key), "{name}: {key}");
    }
    assert_eq!(texts.iter().filter(|t| *t == "Change…").count(), 34);
}

#[test]
fn a_captured_key_is_staged_and_the_default_key_removes_the_override() {
    let mut editor = Editor::new(&json!({}));
    editor.capture("Pin or unpin", egui::Key::J, CTRL);
    assert_eq!(editor.staged(), Some(json!({"pin": "ctrl+j"})));
    assert!(editor.shows("Pin or unpin", "Ctrl+J"));
    assert!(!editor.says(CAPTURE));
    editor.capture("Pin or unpin", egui::Key::P, CTRL);
    assert_eq!(editor.staged(), None, "back to the saved, empty map");
}

#[test]
fn a_key_of_another_action_is_refused_with_its_name() {
    let mut editor = Editor::new(&json!({}));
    // A default that no system's search field also acts on: Ctrl+P, say,
    // moves the caret on macOS and is refused for that first.
    editor.capture("Edit", egui::Key::Enter, CTRL);
    assert!(
        editor.says("Ctrl+Enter is already used by Paste as plain text. Change that key first.")
    );
    assert_eq!(editor.staged(), None);
    assert!(editor.shows("Edit", "Ctrl+E"));
    // A row key counts as used too.
    editor.capture("Edit", egui::Key::Num1, CTRL);
    assert!(editor.says("Ctrl+1 is already used by Paste row 1."));
    assert_eq!(editor.staged(), None);
}

#[test]
fn keys_of_the_search_field_and_the_hotkeys_are_refused() {
    let alt_ctrl = egui::Modifiers { alt: true, ..CTRL };
    for (key, modifiers, sentence) in [
        (
            egui::Key::K,
            egui::Modifiers::NONE,
            "K types or edits in the search field",
        ),
        (
            egui::Key::K,
            egui::Modifiers::SHIFT,
            "Shift+K types or edits",
        ),
        (egui::Key::Tab, egui::Modifiers::NONE, "Tab types or edits"),
        (
            egui::Key::A,
            CTRL,
            "Ctrl+A selects, copies or pastes in the search field",
        ),
        (egui::Key::H, alt_ctrl, "Ctrl+Alt+H is the popup hotkey."),
        (
            egui::Key::V,
            alt_ctrl,
            "Ctrl+Alt+V is the plain-paste hotkey.",
        ),
        (
            egui::Key::N,
            alt_ctrl,
            "Ctrl+Alt+N is the ignore-next-copy hotkey.",
        ),
        (egui::Key::F25, CTRL, "That key cannot be used."),
    ] {
        let mut editor = Editor::new(&json!({}));
        editor.capture("Pin or unpin", key, modifiers);
        assert!(editor.says(sentence), "{sentence}: {:?}", editor.texts());
        assert_eq!(editor.staged(), None, "{sentence}");
        assert!(editor.shows("Pin or unpin", "Ctrl+P"));
    }
}

// Ctrl+C reaches egui as a copy event, not as a key.
#[test]
fn a_copy_during_capture_is_refused() {
    let mut editor = Editor::new(&json!({}));
    editor.press("Pin or unpin", "Change…");
    editor.input.push(egui::Event::Copy);
    editor.show();
    assert!(editor.says("Ctrl+C selects, copies or pastes in the search field"));
    assert_eq!(editor.staged(), None);
}

#[test]
fn a_function_key_needs_no_modifier() {
    let mut editor = Editor::new(&json!({}));
    editor.capture("Pin or unpin", egui::Key::F2, egui::Modifiers::NONE);
    assert_eq!(editor.staged(), Some(json!({"pin": "F2"})));
}

#[test]
fn a_modifier_pressed_before_the_key_is_part_of_the_chord() {
    let alt = egui::Modifiers::ALT;
    let shift = egui::Modifiers::SHIFT;
    for (held, key, modifiers, chord) in [
        (egui::Key::ControlLeft, egui::Key::J, CTRL, "ctrl+j"),
        (egui::Key::AltLeft, egui::Key::K, alt, "alt+k"),
        (egui::Key::ShiftLeft, egui::Key::F6, shift, "shift+F6"),
        (egui::Key::ControlRight, egui::Key::J, CTRL, "ctrl+j"),
    ] {
        let mut editor = Editor::new(&json!({}));
        editor.press("Pin or unpin", "Change…");
        editor.chord(held, key, modifiers);
        assert_eq!(
            editor.staged(),
            Some(json!({ "pin": chord })),
            "{held:?}: {:?}",
            editor.texts()
        );
        assert!(!editor.says(CAPTURE));
    }
}

// A fast chord can put both presses into one pass.
#[test]
fn a_modifier_and_its_key_in_one_pass_are_captured() {
    let mut editor = Editor::new(&json!({}));
    editor.press("Pin or unpin", "Change…");
    editor.stroke(egui::Key::ControlLeft, true, CTRL);
    editor.stroke(egui::Key::J, true, CTRL);
    editor.show();
    assert_eq!(editor.staged(), Some(json!({"pin": "ctrl+j"})));
}

#[test]
fn a_modifier_alone_leaves_the_capture_waiting() {
    for held in [
        egui::Key::ShiftLeft,
        egui::Key::ShiftRight,
        egui::Key::ControlLeft,
        egui::Key::ControlRight,
        egui::Key::AltLeft,
        egui::Key::AltRight,
        egui::Key::SuperLeft,
        egui::Key::SuperRight,
    ] {
        let mut editor = Editor::new(&json!({}));
        editor.press("Pin or unpin", "Change…");
        editor.key(held, egui::Modifiers::NONE);
        assert!(editor.says(CAPTURE), "{held:?}: {:?}", editor.texts());
        assert!(!editor.says("That key cannot be used."), "{held:?}");
        assert_eq!(editor.staged(), None, "{held:?}");
    }
}

// XKB ctrl:nocaps: CapsLock acts as Ctrl, but can arrive under its own name.
#[test]
fn a_capslock_that_is_ctrl_is_part_of_the_chord() {
    let mut editor = Editor::new(&json!({}));
    editor.press("Pin or unpin", "Change…");
    editor.chord(egui::Key::CapsLock, egui::Key::J, CTRL);
    assert_eq!(
        editor.staged(),
        Some(json!({"pin": "ctrl+j"})),
        "{:?}",
        editor.texts()
    );
    assert!(!editor.says(CAPTURE));
}

#[test]
fn capslock_alone_leaves_the_capture_waiting() {
    let mut editor = Editor::new(&json!({}));
    editor.press("Pin or unpin", "Change…");
    editor.key(egui::Key::CapsLock, egui::Modifiers::NONE);
    assert!(editor.says(CAPTURE), "{:?}", editor.texts());
    assert!(!editor.says("That key cannot be used."));
    assert_eq!(editor.staged(), None);
}

#[test]
fn escape_cancels_the_capture() {
    let mut editor = Editor::new(&json!({}));
    editor.capture("Pin or unpin", egui::Key::Escape, egui::Modifiers::NONE);
    assert!(!editor.says(CAPTURE));
    assert_eq!(editor.staged(), None);
    editor.key(egui::Key::K, CTRL);
    assert_eq!(editor.staged(), None, "nothing is captured any more");
}

#[test]
fn the_keyboard_press_that_starts_a_capture_is_not_the_new_key() {
    let mut editor = Editor::new(&json!({}));
    editor.press("Pin or unpin", "Change…");
    assert!(editor.says(CAPTURE));
    editor.key(egui::Key::Escape, egui::Modifiers::NONE);
    assert!(!editor.says(CAPTURE));
    // The focus stayed on the button: Enter starts capturing again.
    editor.key(egui::Key::Enter, egui::Modifiers::NONE);
    assert!(editor.says(CAPTURE));
    assert_eq!(editor.staged(), None);
    // While capturing, Enter is the new key and presses nothing else.
    editor.key(egui::Key::Enter, CTRL);
    assert!(editor.says("Ctrl+Enter is already used by Paste as plain text."));
    assert!(!editor.says(CAPTURE));
}

#[test]
fn reset_restores_one_key_and_reset_all_empties_the_map() {
    let saved = json!({"pin": "ctrl+k", "edit": "ctrl+g", "from_a_later_version": "ctrl+y"});
    let mut editor = Editor::new(&saved);
    editor.press("Pin or unpin", "Reset");
    assert_eq!(
        editor.staged(),
        Some(json!({"edit": "ctrl+g", "from_a_later_version": "ctrl+y"}))
    );
    let texts = editor.texts();
    let all = texts.iter().position(|t| t == "Reset all keys");
    assert!(all.is_some());
    let painted = editor.show();
    let pos = painted
        .iter()
        .find(|p| p.text == "Reset all keys")
        .expect("button")
        .rect
        .center();
    editor.click_at(pos);
    assert_eq!(editor.staged(), Some(json!({})));
}

#[test]
fn a_reset_to_a_key_in_use_is_refused() {
    let mut editor = Editor::new(&json!({"pin": "ctrl+k", "edit": "ctrl+p"}));
    editor.press("Pin or unpin", "Reset");
    assert!(editor.says("Ctrl+P is already used by Edit. Change that key first."));
    assert_eq!(editor.staged(), None);
}

#[test]
fn a_saved_map_that_does_not_load_says_so() {
    let mut editor = Editor::new(&json!({"pin": "ctrl+k", "edit": "ctrl+k"}));
    assert!(editor.says("The saved keys do not load"));
    assert!(editor.says("the default key for each entry that does not load"));
    // Resetting one of the two repairs the map.
    editor.press("Edit", "Reset");
    assert_eq!(editor.staged(), Some(json!({"pin": "ctrl+k"})));
    assert!(!editor.says("The saved keys do not load"));
}

#[test]
fn leaving_the_editor_ends_the_capture() {
    let mut editor = Editor::new(&json!({}));
    editor.press("Pin or unpin", "Change…");
    editor.state.lock().expect("settings").tab = "History".to_string();
    editor.show();
    editor.show();
    editor.state.lock().expect("settings").tab = "Popup".to_string();
    assert!(!editor.says(CAPTURE));
}

#[test]
fn the_mouse_rows_offer_readable_choices() {
    let mut editor = Editor::new(&json!({}));
    let texts = editor.texts();
    assert!(
        texts.iter().any(|t| t == "Middle click on a clip"),
        "{texts:?}"
    );
    assert!(texts.iter().any(|t| t == "Double click on a clip"));
}

#[test]
fn punctuation_and_insert_keys_are_captured() {
    let alt = egui::Modifiers::ALT;
    for (key, modifiers, chord, shown) in [
        (egui::Key::Comma, CTRL, "ctrl+,", "Ctrl+,"),
        (egui::Key::Plus, CTRL, "ctrl+Plus", "Ctrl+Plus"),
        (egui::Key::Minus, alt, "alt+-", "Alt+-"),
        (egui::Key::Backslash, CTRL, "ctrl+\\", "Ctrl+\\"),
        (egui::Key::Insert, egui::Modifiers::NONE, "Insert", "Insert"),
        (egui::Key::Insert, alt, "alt+Insert", "Alt+Insert"),
    ] {
        let mut editor = Editor::new(&json!({}));
        editor.capture("Pin or unpin", key, modifiers);
        assert_eq!(
            editor.staged(),
            Some(json!({ "pin": chord })),
            "{key:?}: {:?}",
            editor.texts()
        );
        assert!(editor.shows("Pin or unpin", shown), "{shown}");
        assert!(!editor.says("The saved keys do not load"), "{chord}");
    }
}

#[test]
fn punctuation_and_insert_keys_of_the_search_field_are_refused() {
    let none = egui::Modifiers::NONE;
    let shift = egui::Modifiers::SHIFT;
    let typing = "types or edits in the search field";
    let clipboard = "selects, copies or pastes in the search field";
    for (key, modifiers, shown, sentence) in [
        (egui::Key::Comma, none, ",", typing),
        (egui::Key::Questionmark, shift, "Shift+?", typing),
        (egui::Key::Insert, shift, "Shift+Insert", clipboard),
        (egui::Key::Insert, CTRL, "Ctrl+Insert", clipboard),
        (egui::Key::Delete, shift, "Shift+Delete", clipboard),
    ] {
        let mut editor = Editor::new(&json!({}));
        editor.capture("Pin or unpin", key, modifiers);
        let wanted = format!("{shown} {sentence}");
        assert!(editor.says(&wanted), "{wanted}: {:?}", editor.texts());
        assert_eq!(editor.staged(), None, "{wanted}");
    }
}

#[test]
fn the_key_list_starts_closed_and_leaves_the_settings_below_in_reach() {
    let mut editor = Editor::closed(&json!({}));
    let texts = editor.texts();
    assert!(texts.iter().any(|t| t == SECTION), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "Change…"), "{texts:?}");
    let painted = editor.show();
    let top = |text: &str| {
        painted
            .iter()
            .find(|p| p.text == text)
            .unwrap_or_else(|| panic!("{text}"))
            .rect
            .top()
    };
    // From the list itself: how many settings stand above it differs by system.
    let below = top("Popup paste delivery") - top(SECTION);
    assert!((0.0..500.0).contains(&below), "{below}");
}

#[test]
fn the_keys_and_buttons_stand_in_columns() {
    let mut editor = Editor::new(&json!({"pin": "ctrl+alt+shift+k"}));
    let columns = |editor: &mut Editor, name: &str| -> Vec<f32> {
        editor.line(name).iter().map(|p| p.rect.left()).collect()
    };
    let first = columns(&mut editor, "Paste");
    assert_eq!(first.len(), 3, "key, Change and Reset");
    for name in ["Paste as plain text", "Pin or unpin", "Open group 9"] {
        let other = columns(&mut editor, name);
        assert_eq!(other.len(), 3, "{name}");
        for (a, b) in first.iter().zip(&other) {
            assert!((a - b).abs() < 1.0, "{name}: {first:?} {other:?}");
        }
    }
    // Waiting for a key moves no button.
    editor.press("Paste", "Change…");
    let waiting = columns(&mut editor, "Paste");
    assert!(editor.shows("Paste", CAPTURE));
    for (a, b) in first.iter().zip(&waiting) {
        assert!((a - b).abs() < 1.0, "{first:?} {waiting:?}");
    }
}

#[test]
fn filtering_for_a_key_action_shows_the_key_list() {
    for filter in ["pin", "Paste row 7", "navigate_up", "key bindings"] {
        let mut editor = Editor::closed(&json!({}));
        editor.state.lock().expect("settings").filter = filter.to_string();
        for _ in 0..20 {
            editor.show();
        }
        assert!(editor.shows("Pin or unpin", "Ctrl+P"), "{filter}");
        editor.state.lock().expect("settings").filter.clear();
        assert!(!editor.says("Change…"), "closed again after {filter}");
    }
}

#[test]
fn the_menu_key_shows_its_other_default_when_shift_f10_is_taken() {
    let mut editor = Editor::new(&json!({"pin": "shift+f10"}));
    assert!(editor.shows("Open the entry menu", "Menu"));
}

// The menu key types nothing, so it needs no modifier.
#[test]
fn the_menu_key_can_be_bound_again() {
    let mut editor = Editor::new(&json!({"menu": "ctrl+m"}));
    editor.capture(
        "Open the entry menu",
        egui::Key::Menu,
        egui::Modifiers::NONE,
    );
    assert_eq!(editor.staged(), Some(json!({"menu": "Menu"})));
    assert!(editor.shows("Open the entry menu", "Menu"));

    let mut editor = Editor::new(&json!({"menu": "ctrl+m"}));
    editor.capture("Pin or unpin", egui::Key::Menu, egui::Modifiers::NONE);
    assert_eq!(
        editor.staged(),
        Some(json!({"menu": "ctrl+m", "pin": "Menu"}))
    );
}
