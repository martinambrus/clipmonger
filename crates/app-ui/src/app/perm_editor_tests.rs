//! The Permanent Clips tab, drawn headless.
use std::sync::{Arc, Mutex};

use egui::{Event, Key, Modifiers};
use serde_json::json;
use uuid::Uuid;

use super::rules_test_rig::Window;
use super::ConfigWindowState;
use crate::config_model::ConfigDoc;
use crate::ipc_bridge::UiCmd;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn window() -> Window {
    let mut state = ConfigWindowState::new("editor-rig".into());
    state.tab = "PermanentClips".into();
    state.doc = Some(ConfigDoc::from_snapshot(&json!({"config": {}})));
    state.perm_vm.apply_groups(&json!({"groups": [
        {"name": "Work", "system": false, "count": 2},
        {"name": "Keys", "system": true, "count": 0}
    ]}));
    let clip = |n: u128, name: &str, kind: &str| {
        json!({
            "id": id(n).to_string(), "group": "Work", "name": name, "hotkey": null,
            "kind": kind, "body": "x", "js": null,
            "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
        })
    };
    state.perm_vm.apply_list(&json!({"permanents": [
        clip(1, "First", "Paste"),
        clip(2, "Second", "Macro")
    ]}));
    Window::over(Arc::new(Mutex::new(state)))
}

fn sent(window: &Window) -> Vec<UiCmd> {
    window.sent.try_iter().collect()
}

fn alt(window: &Window, key: Key) {
    window.frame(vec![Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::ALT,
    }]);
}

#[test]
fn a_hidden_group_is_listed_and_marked_and_macros_are_named() {
    let window = window();
    assert!(window.shows("Keys (hotkey only)"));
    assert!(window.shows("Second · macro"));
    window.click("Keys (hotkey only)", 0);
    assert!(window.shows("No clips in this group yet"));
    let state = window.state.lock().unwrap();
    assert_eq!(state.perm_vm.active_group, 0);
    assert_eq!(state.perm_vm.group_names(), ["Work"]);
}

#[test]
fn buttons_and_alt_arrows_move_the_selection() {
    let window = window();
    window.click("Move clip down", 0);
    assert_eq!(sent(&window), [UiCmd::PermMove(id(1), false)]);
    window.click("Move group down", 0);
    assert_eq!(sent(&window), [UiCmd::PermGroupMove("Work".into(), false)]);

    // Without a focused list the keys do nothing.
    let fresh = self::window();
    alt(&fresh, Key::ArrowUp);
    assert_eq!(sent(&fresh), []);

    window.click("Second · macro", 0);
    sent(&window);
    alt(&window, Key::ArrowUp);
    assert_eq!(sent(&window), [UiCmd::PermMove(id(2), true)]);
    // The list keeps the keyboard for the next press.
    alt(&window, Key::ArrowDown);
    assert_eq!(sent(&window), [UiCmd::PermMove(id(2), false)]);

    window.click("Keys (hotkey only)", 0);
    alt(&window, Key::ArrowUp);
    assert_eq!(sent(&window), [UiCmd::PermGroupMove("Keys".into(), true)]);
}

#[test]
fn a_new_group_can_be_hotkey_only() {
    let window = window();
    window.state.lock().unwrap().perm_group_new = "Quiet".into();
    window.click("Hotkey only (never shown in the popup)", 0);
    window.click("New group", 0);
    assert_eq!(
        sent(&window),
        [UiCmd::PermGroupCreateHidden("Quiet".into())]
    );
}

#[test]
fn a_macro_is_built_from_the_menu_checked_and_tested() {
    let window = window();
    window.click("New permanent clip", 0);
    window.click("Macro", 0);
    window.click("Insert", 0);
    window.click("Keys and pauses", 0);
    window.click("Press Tab — [TAB]", 0);
    assert_eq!(
        window
            .state
            .lock()
            .unwrap()
            .perm_vm
            .draft
            .as_ref()
            .unwrap()
            .body,
        "[TAB]"
    );
    // Typing goes on after the inserted command.
    window.type_text("[NOPE]");
    assert!(window.shows("Line 1, column 6: “[NOPE” is not a command."));
    window.click("Test", 0);
    assert!(matches!(
        sent(&window).as_slice(),
        [UiCmd::MacroTest { body, run_in_shell: false, .. }] if body == "[TAB][NOPE]"
    ));
}

/// The tab with one macro that is a script alone, opened in the editor.
fn script_macro(on: bool) -> Window {
    let window = window();
    window
        .state
        .lock()
        .unwrap()
        .perm_vm
        .apply_list(&json!({"permanents": [{
            "id": id(3).to_string(), "group": "Work", "name": "Shout", "hotkey": null,
            "kind": "Macro", "body": "", "js": "paste('x')", "js_on": on,
            "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
        }]}));
    window.click("Shout \u{b7} macro", 0);
    sent(&window);
    window
}

fn saved(window: &Window) -> (Option<String>, bool) {
    window.click("Save clip", 0);
    match sent(window).as_slice() {
        [UiCmd::PermUpdate(clip)] => (clip.js.clone(), clip.js_on),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_macro_that_is_only_a_script_is_saved_with_it() {
    let window = script_macro(true);
    assert!(window.shows("Script (JavaScript)"));
    assert!(!window.shows("This script is off"));
    assert_eq!(saved(&window), (Some("paste('x')".into()), true));
}

#[test]
fn a_script_that_is_off_stays_off_until_it_is_ticked() {
    let window = script_macro(false);
    assert!(window.shows("This script is off"));
    assert_eq!(saved(&window), (Some("paste('x')".into()), false));

    let window = script_macro(false);
    window.click("Run this script", 0);
    assert!(!window.shows("This script is off"));
    assert_eq!(saved(&window), (Some("paste('x')".into()), true));
}
