//! The popup key editor in Settings: every action of `popup.keys` with its
//! key, captured by pressing it. Only overrides of the defaults are saved.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::chord::{
    display_chord, format_chord, parse_chord, parse_popup_chord, reserved_reason, Os,
};
use crate::config_model::ConfigDoc;
use crate::keymap::{yielding_chords, Action, KeyEvent, Keymap, CONFIG_ACTIONS};
use crate::macro_text::visible;
use crate::strings;

type Keys = BTreeMap<String, String>;
type Chord = (String, bool, bool, bool, bool);

/// The global shortcuts a popup key must not repeat.
#[derive(Default)]
pub(super) struct Hotkeys {
    popup: Option<Chord>,
    plain_paste: Option<Chord>,
    ignore_next: Option<Chord>,
    queue: Option<Chord>,
}

impl Hotkeys {
    pub(super) fn from_doc(doc: &ConfigDoc) -> Self {
        let chord = |key: &str| {
            let text = doc.staged(key).or_else(|| doc.get(key))?.as_str()?;
            parse_chord(text).ok().map(|event| event.chord())
        };
        Self {
            popup: chord("popup.hotkey"),
            plain_paste: chord("popup.plain_paste_hotkey"),
            ignore_next: chord("popup.ignore_next_hotkey"),
            queue: chord("popup.queue_hotkey"),
        }
    }
}

/// The `popup.keys` map as it would be applied: staged, else saved.
pub(super) fn saved_keys(doc: &ConfigDoc) -> Keys {
    doc.staged("popup.keys.*")
        .or_else(|| doc.get("popup.keys.*"))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default()
}

fn running_os() -> Os {
    if cfg!(target_os = "windows") {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::Macos
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Os::Wayland
    } else {
        Os::X11
    }
}

pub(super) fn is_modifier(key: egui::Key) -> bool {
    use egui::Key;
    matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::SuperLeft
            | Key::SuperRight
            // Remapped to Ctrl (XKB ctrl:nocaps), it can still arrive under
            // its own name. It cannot be bound either way.
            | Key::CapsLock
    )
}

/// The heading above `action`'s group of the list.
fn heading(action: Action) -> &'static str {
    match action {
        Action::NavigateUp
        | Action::NavigateDown
        | Action::PageUp
        | Action::PageDown
        | Action::Home
        | Action::End => "keys.moving",
        Action::Row(_) => "keys.rows",
        Action::GroupTab(_) => "keys.groups",
        _ => "keys.clip_actions",
    }
}

fn default_chord(action: Action) -> Option<KeyEvent> {
    Keymap::defaults().chord_for(action)
}

/// The key `keys` gives the action `name`: its override, else its default.
/// The default of a row key, of Select and of the menu gives way to an
/// override that took it. Worked out action by action, so that a map with a
/// conflict can still be shown and repaired.
fn key_of(keys: &Keys, name: &str, action: Action) -> Option<KeyEvent> {
    if let Some(text) = keys.get(name) {
        return parse_popup_chord(text).ok();
    }
    let yielding = yielding_chords(action);
    if yielding.is_empty() {
        return default_chord(action);
    }
    let taken = |chord: &Chord| {
        keys.iter().any(|(other, text)| {
            CONFIG_ACTIONS.iter().any(|(known, _)| known == other)
                && parse_popup_chord(text).is_ok_and(|event| event.chord() == *chord)
        })
    };
    let (key, ctrl, alt, shift, super_key) = yielding.into_iter().find(|chord| !taken(chord))?;
    let mut event = KeyEvent::new(key, ctrl, alt, shift);
    event.super_key = super_key;
    Some(event)
}

/// The sentence naming the other action that has `event`'s key, if any.
fn used_by(keys: &Keys, name: &str, event: &KeyEvent) -> Option<String> {
    CONFIG_ACTIONS
        .iter()
        .filter(|(other, _)| *other != name)
        .find(|(other, action)| {
            key_of(keys, other, *action).is_some_and(|key| key.chord() == event.chord())
        })
        .map(|(other, _)| {
            strings::text("keys.used")
                .replace("{key}", &display_chord(event))
                .replace("{action}", &strings::popup_action(other))
        })
}

/// Whether the search field also deletes or undoes text on `event`, which has
/// a modifier: a popup key there would act and change the query at once.
fn edits_search_field(event: &KeyEvent, os: Os) -> bool {
    let command = if os == Os::Macos {
        event.super_key
    } else {
        event.ctrl
    };
    match event.key.to_ascii_lowercase().as_str() {
        "backspace" | "delete" => event.ctrl || event.alt || event.super_key,
        // The Emacs keys, which are Ctrl on macOS too.
        "h" | "k" | "u" | "w" => event.ctrl,
        "y" | "z" => command,
        _ => false,
    }
}

/// Whether the search field moves its caret or selects text on `event`: a
/// popup key there would do that as well as act.
fn moves_search_caret(event: &KeyEvent, os: Os) -> bool {
    let command = if os == Os::Macos {
        event.super_key
    } else {
        event.ctrl
    };
    let emacs = os == Os::Macos && event.ctrl;
    match event.key.to_ascii_lowercase().as_str() {
        "arrowleft" | "arrowright" | "arrowup" | "arrowdown" | "home" | "end" => {
            event.ctrl || event.alt || event.shift || event.super_key
        }
        // Select all, whatever else is held.
        "a" => command || emacs,
        "b" | "e" | "f" | "n" | "p" => emacs,
        _ => false,
    }
}

/// Why `event` cannot become the key of the action `name`.
fn refusal(keys: &Keys, name: &str, event: &KeyEvent, hotkeys: &Hotkeys, os: Os) -> Option<String> {
    let say = |id: &str| strings::text(id).replace("{key}", &display_chord(event));
    if let Some(reason) = reserved_reason(event, os) {
        return Some(say("keys.reserved").replace("{reason}", strings::text(reason)));
    }
    let key = event.key.as_str();
    let command = event.ctrl || event.super_key;
    if !command && !event.alt {
        let function_key = key.len() > 1 && key.starts_with('F');
        let allowed = function_key
            || matches!(
                key,
                "Enter"
                    | "Escape"
                    | "Delete"
                    | "Insert"
                    | "ArrowUp"
                    | "ArrowDown"
                    | "Home"
                    | "End"
                    | "PageUp"
                    | "PageDown"
                    | "Menu"
            );
        if !allowed {
            return Some(say("keys.typing"));
        }
    }
    // Shift+Insert, Ctrl+Insert and Shift+Delete are the older paste, copy
    // and cut keys.
    let older = !event.alt
        && !event.super_key
        && ((key == "Insert" && event.ctrl != event.shift)
            || (key == "Delete" && event.shift && !event.ctrl));
    if older || command && !event.alt && !event.shift && matches!(key, "a" | "c" | "x" | "v") {
        return Some(say("keys.clipboard"));
    }
    if hotkeys.popup == Some(event.chord()) {
        return Some(say("keys.popup_hotkey"));
    }
    if hotkeys.plain_paste == Some(event.chord()) {
        return Some(say("keys.plain_hotkey"));
    }
    if hotkeys.ignore_next == Some(event.chord()) {
        return Some(say("keys.ignore_next_hotkey"));
    }
    if hotkeys.queue == Some(event.chord()) {
        return Some(say("keys.queue_hotkey"));
    }
    if edits_search_field(event, os) {
        return Some(say("keys.editing"));
    }
    // Some defaults are among these, and an action may have its own back.
    let own = CONFIG_ACTIONS
        .iter()
        .find(|(other, _)| *other == name)
        .and_then(|(_, action)| default_chord(*action))
        .is_some_and(|key| key.chord() == event.chord());
    if !own && moves_search_caret(event, os) {
        return Some(say("keys.caret"));
    }
    used_by(keys, name, event)
}

/// Say which saved keys do not load. Shown with the key list closed too.
pub(super) fn broken_notice(ui: &mut egui::Ui, keys: &Keys) {
    if let Err(reason) = Keymap::from_config_keys(keys) {
        ui.colored_label(
            ui.visuals().error_fg_color,
            strings::text("keys.broken").replace("{reason}", &visible(&reason)),
        );
    }
}

/// The width `text` takes on one line.
fn text_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let color = ui.visuals().text_color();
    ui.painter()
        .layout_no_wrap(text.to_string(), font, color)
        .size()
        .x
}

/// One column of a line of the key list, `width` wide.
fn cell(ui: &mut egui::Ui, width: f32, text: &str) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend));
        },
    );
}

fn key_text(keys: &Keys, name: &str, action: Action) -> String {
    key_of(keys, name, action).map_or_else(
        || strings::text("keys.none").to_string(),
        |event| display_chord(&event),
    )
}

/// The editor's state between passes.
#[derive(Default)]
pub(crate) struct KeyEditor {
    /// The action waiting for its new key.
    capturing: Option<&'static str>,
    /// Why the last change of an action was refused.
    error: Option<(&'static str, String)>,
    /// The editor was painted on the last pass.
    shown: bool,
    /// Stands in for the running system.
    os: Option<Os>,
}

impl KeyEditor {
    /// Before any widget: while capturing, take this pass's key presses, so
    /// that none of them reaches a widget. Returns the map to stage.
    pub(super) fn capture(
        &mut self,
        ui: &mut egui::Ui,
        keys: &Keys,
        hotkeys: &Hotkeys,
    ) -> Option<Value> {
        if !std::mem::take(&mut self.shown) || ui.input(|input| input.pointer.any_pressed()) {
            self.capturing = None;
        }
        let name = self.capturing?;
        let events = ui.input_mut(|input| {
            let mut taken = Vec::new();
            input.events.retain(|event| {
                let keyboard = matches!(
                    event,
                    egui::Event::Key { .. }
                        | egui::Event::Text(_)
                        | egui::Event::Copy
                        | egui::Event::Cut
                        | egui::Event::Paste(_)
                        | egui::Event::Ime(_)
                );
                if keyboard {
                    taken.push(event.clone());
                }
                !keyboard
            });
            taken
        });
        // These three arrive instead of the Ctrl+C, X and V key presses.
        let clipboard = |key: &str| Some(KeyEvent::new(key.to_string(), true, false, false));
        let pressed = events.iter().find_map(|event| match event {
            // A real keyboard sends the modifiers as key presses of their
            // own, ahead of the key they modify.
            egui::Event::Key { key, .. } if is_modifier(*key) => None,
            egui::Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat: false,
                modifiers,
            } => Some(super::popup_ui::key_event(*key, *physical_key, *modifiers)),
            egui::Event::Copy => Some(clipboard("c")),
            egui::Event::Cut => Some(clipboard("x")),
            egui::Event::Paste(_) => Some(clipboard("v")),
            _ => None,
        })?;
        self.capturing = None;
        let Some(event) = pressed else {
            self.error = Some((name, strings::text("keys.unusable").to_string()));
            return None;
        };
        let plain = !event.ctrl && !event.alt && !event.shift && !event.super_key;
        if plain && event.key == "Escape" {
            return None;
        }
        let os = self.os.unwrap_or_else(running_os);
        if let Some(sentence) = refusal(keys, name, &event, hotkeys, os) {
            self.error = Some((name, sentence));
            return None;
        }
        let (_, action) = CONFIG_ACTIONS.iter().find(|(known, _)| *known == name)?;
        let mut changed = keys.clone();
        if default_chord(*action).is_some_and(|default| default.chord() == event.chord()) {
            changed.remove(name);
        } else {
            changed.insert(name.to_string(), format_chord(&event));
        }
        serde_json::to_value(changed).ok()
    }

    /// Paint the list and return the map to stage after a reset.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, keys: &Keys) -> Option<Value> {
        self.shown = true;
        let mut changed = None;
        // Columns wide enough for every line, so that the buttons line up and
        // stay put while a key is awaited.
        let (mut names, mut shortcuts) = (0.0_f32, text_width(ui, strings::text("keys.capture")));
        for &(name, action) in CONFIG_ACTIONS {
            names = names.max(text_width(ui, &strings::popup_action(name)));
            shortcuts = shortcuts.max(text_width(ui, &key_text(keys, name, action)));
        }
        let mut above = "";
        // Moving comes first; the list itself starts with the clip actions.
        let (moving, others): (Vec<_>, Vec<_>) = CONFIG_ACTIONS
            .iter()
            .partition(|(_, action)| heading(*action) == "keys.moving");
        for &(name, action) in moving.into_iter().chain(others) {
            let group = heading(action);
            if group != above {
                above = group;
                ui.strong(strings::text(group));
            }
            let capturing = self.capturing == Some(name);
            ui.push_id(("popup_key", name), |ui| {
                ui.horizontal(|ui| {
                    cell(ui, names, &strings::popup_action(name));
                    let line = if capturing {
                        strings::text("keys.capture").to_string()
                    } else {
                        key_text(keys, name, action)
                    };
                    cell(ui, shortcuts, &line);
                    let button = ui.button(strings::text("keys.change"));
                    if button.clicked() {
                        self.capturing = Some(name);
                        self.error = None;
                        button.request_focus();
                        ui.ctx().request_repaint();
                    }
                    if self.capturing == Some(name) {
                        // Tab, arrows and Escape are keys to capture, not
                        // focus moves.
                        ui.memory_mut(|memory| {
                            memory.set_focus_lock_filter(
                                button.id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                },
                            );
                        });
                    }
                    let reset = egui::Button::new(strings::text("keys.reset"));
                    if ui.add_enabled(keys.contains_key(name), reset).clicked() {
                        let mut without = keys.clone();
                        without.remove(name);
                        let conflict =
                            default_chord(action).and_then(|event| used_by(&without, name, &event));
                        self.capturing = None;
                        self.error = conflict.map(|sentence| (name, sentence));
                        if self.error.is_none() {
                            changed = serde_json::to_value(without).ok();
                        }
                    }
                });
                if let Some((_, sentence)) = self.error.as_ref().filter(|(of, _)| *of == name) {
                    ui.colored_label(ui.visuals().error_fg_color, visible(sentence));
                }
            });
        }
        if ui.button(strings::text("keys.reset_all")).clicked() {
            self.capturing = None;
            self.error = None;
            changed = serde_json::to_value(Keys::new()).ok();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Linux and macOS deliver no reserved key to a window, so the Windows
    // rules stand in here.
    #[test]
    fn a_key_the_system_reserves_is_refused() {
        let ctx = egui::Context::default();
        let mut editor = KeyEditor {
            capturing: Some("pin"),
            shown: true,
            os: Some(Os::Windows),
            ..KeyEditor::default()
        };
        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::ALT,
            }],
            ..egui::RawInput::default()
        };
        let mut staged = None;
        let mut output = ctx.run_ui(raw, |ui| {
            staged = editor.capture(ui, &Keys::new(), &Hotkeys::default());
        });
        output.textures_delta.clear();
        assert_eq!(staged, None);
        let (name, sentence) = editor.error.expect("a refusal");
        assert_eq!(name, "pin");
        assert!(
            sentence.starts_with("Alt+Tab: Reserved by Windows"),
            "{sentence}"
        );
    }

    /// Whether a focused single-line field changes its text on `chord`, typed
    /// into, just after an undo, or with the caret moved into the text.
    fn edits_a_field(
        os: egui::os::OperatingSystem,
        chord: &egui::Event,
        undo: egui::Modifiers,
    ) -> bool {
        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        [(false, 0), (true, 0), (false, 8)]
            .into_iter()
            .any(|(undone, left)| {
                let ctx = egui::Context::default();
                ctx.set_os(os);
                let mut text = String::new();
                let mut time = 0.0;
                let mut frame = |text: &mut String, events: Vec<egui::Event>| {
                    // Far enough apart for the field to keep undo points.
                    time += 2.0;
                    let raw = egui::RawInput {
                        events,
                        time: Some(time),
                        ..egui::RawInput::default()
                    };
                    let mut output = ctx.run_ui(raw, |ui| {
                        ui.add(egui::TextEdit::singleline(text)).request_focus();
                    });
                    output.textures_delta.clear();
                };
                frame(&mut text, Vec::new());
                for word in ["alpha ", "beta ", "gamma"] {
                    frame(&mut text, vec![egui::Event::Text(word.into())]);
                    frame(&mut text, Vec::new());
                }
                if undone {
                    frame(&mut text, vec![press(egui::Key::Z, undo)]);
                    frame(&mut text, Vec::new());
                }
                for _ in 0..left {
                    let arrow = press(egui::Key::ArrowLeft, egui::Modifiers::NONE);
                    frame(&mut text, vec![arrow]);
                }
                let before = text.clone();
                frame(&mut text, vec![chord.clone()]);
                text != before
            })
    }

    #[test]
    fn a_chord_that_edits_the_search_field_is_refused() {
        use egui::{Key, Modifiers};
        let mac_command = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        let pc_command = Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::NONE
        };
        let keys: Vec<Key> = Key::ALL
            .iter()
            .copied()
            .filter(|key| key.name().len() == 1 || matches!(key, Key::Backspace | Key::Delete))
            .collect();
        let mut accepted = Vec::new();
        for (system, os, command) in [
            (egui::os::OperatingSystem::Nix, Os::X11, pc_command),
            (egui::os::OperatingSystem::Mac, Os::Macos, mac_command),
        ] {
            let mut held = vec![
                command,
                command | Modifiers::SHIFT,
                command | Modifiers::ALT,
                Modifiers::ALT,
                Modifiers::ALT | Modifiers::SHIFT,
            ];
            if os == Os::Macos {
                held.extend([
                    Modifiers::CTRL,
                    Modifiers::CTRL | Modifiers::SHIFT,
                    Modifiers::CTRL | Modifiers::ALT,
                ]);
            }
            for modifiers in held {
                for &key in &keys {
                    let chord = egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    };
                    let Some(event) = super::super::popup_ui::key_event(key, None, modifiers)
                    else {
                        continue;
                    };
                    if edits_a_field(system, &chord, command)
                        && refusal(&Keys::new(), "pin", &event, &Hotkeys::default(), os).is_none()
                    {
                        accepted.push(format!("{os:?} {}", display_chord(&event)));
                    }
                }
            }
        }
        assert!(
            accepted.is_empty(),
            "edit the field, yet bindable: {accepted:?}"
        );
    }

    /// Whether a focused single-line field moves its caret or selection on
    /// `chord`, typed into and with the caret in the middle of a word.
    fn moves_the_caret(os: egui::os::OperatingSystem, chord: &egui::Event) -> bool {
        let ctx = egui::Context::default();
        ctx.set_os(os);
        let id = egui::Id::unique("search");
        let mut text = String::from("alpha beta gamma");
        let mut frame = |events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                events,
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                ui.add(egui::TextEdit::singleline(&mut text).id(id))
                    .request_focus();
            });
            output.textures_delta.clear();
        };
        let caret = || {
            egui::TextEdit::load_state(&ctx, id)
                .and_then(|state| state.cursor.char_range())
                .map(|range| (range.primary.index, range.secondary.index))
        };
        frame(Vec::new());
        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        for _ in 0..8 {
            frame(vec![press(egui::Key::ArrowLeft, egui::Modifiers::NONE)]);
        }
        let before = caret();
        assert!(before.is_some(), "the field has no caret");
        frame(vec![chord.clone()]);
        caret() != before
    }

    #[test]
    fn a_chord_that_moves_the_caret_is_refused() {
        use egui::{Key, Modifiers};
        let mac_command = Modifiers {
            mac_cmd: true,
            command: true,
            ..Modifiers::NONE
        };
        let pc_command = Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::NONE
        };
        let mut accepted = Vec::new();
        for (system, os, command) in [
            (egui::os::OperatingSystem::Nix, Os::X11, pc_command),
            (egui::os::OperatingSystem::Mac, Os::Macos, mac_command),
        ] {
            let mut held = vec![
                command,
                command | Modifiers::SHIFT,
                command | Modifiers::ALT,
                Modifiers::ALT,
                Modifiers::ALT | Modifiers::SHIFT,
                Modifiers::SHIFT,
            ];
            if os == Os::Macos {
                held.extend([
                    Modifiers::CTRL,
                    Modifiers::CTRL | Modifiers::SHIFT,
                    Modifiers::CTRL | Modifiers::ALT,
                ]);
            }
            for modifiers in held {
                for &key in Key::ALL {
                    let chord = egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    };
                    let Some(event) = super::super::popup_ui::key_event(key, None, modifiers)
                    else {
                        continue;
                    };
                    if moves_the_caret(system, &chord)
                        && refusal(&Keys::new(), "refresh", &event, &Hotkeys::default(), os)
                            .is_none()
                    {
                        accepted.push(format!("{os:?} {}", display_chord(&event)));
                    }
                }
            }
        }
        assert!(
            accepted.is_empty(),
            "move the caret, yet bindable: {accepted:?}"
        );
    }

    /// Ctrl+P and Ctrl+E move the caret on macOS and are also what Pin and
    /// Edit start with.
    #[test]
    fn an_action_can_have_its_own_default_back() {
        let refused = |name, text: &str| {
            let event = parse_popup_chord(text).expect("chord");
            refusal(&Keys::new(), name, &event, &Hotkeys::default(), Os::Macos)
        };
        assert_eq!(refused("pin", "Ctrl+P"), None);
        assert_eq!(refused("edit", "Ctrl+E"), None);
        let sentence = refused("refresh", "Ctrl+P").expect("refused");
        assert!(sentence.contains("moves the cursor"), "{sentence}");
    }

    #[test]
    fn an_editing_chord_is_refused_with_its_reason() {
        let refused = |text: &str, os| {
            let event = parse_popup_chord(text).expect("chord");
            refusal(&Keys::new(), "pin", &event, &Hotkeys::default(), os)
        };
        for (text, os) in [
            ("Ctrl+Backspace", Os::X11),
            ("Ctrl+H", Os::Windows),
            ("Ctrl+K", Os::Wayland),
            ("Ctrl+U", Os::Macos),
            ("Ctrl+W", Os::X11),
            ("Ctrl+Z", Os::X11),
            ("Cmd+Z", Os::Macos),
            ("Cmd+Backspace", Os::Macos),
        ] {
            let sentence = refused(text, os).unwrap_or_else(|| panic!("{text} accepted"));
            assert!(sentence.contains("deletes or undoes text"), "{sentence}");
        }
        // Cmd+K edits nothing on macOS, nor does Ctrl+Z there.
        for (text, os) in [
            ("Cmd+K", Os::Macos),
            ("Ctrl+Z", Os::Macos),
            ("Ctrl+J", Os::X11),
        ] {
            assert_eq!(refused(text, os), None, "{text}");
        }
    }
}
