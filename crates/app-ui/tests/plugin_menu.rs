//! Plugin entries of the clip menu and the tray menu: their labels, what
//! choosing one sends and when, and what a refusal says.

use clipmonger_app_ui::ipc_bridge::{method_for, params_for, UiCmd};
use clipmonger_app_ui::linux_tray::{linux_menu, linux_menu_with, LinuxMenuRow};
use clipmonger_app_ui::plugin_menu::{self, Entry, MENU_ITEMS};
use clipmonger_app_ui::plugin_panel::{Panel, Request};
use clipmonger_app_ui::shell::{Effect, Event, Shell, PASTE_DELAY_MS};
use clipmonger_app_ui::strings;
use clipmonger_app_ui::tray_logic::{menu_id_action, PermanentsMenu, TrayAction, TrayInputs};
use clipmonger_ipc::proto::methods::ShowPopupEvent;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};
use uuid::Uuid;

fn panel(name: &str, items: &Value) -> Panel {
    let mut panel = Panel::default();
    let request = panel.refresh(None).unwrap();
    panel.reply(
        &request,
        Ok(json!({"enabled": true, "plugins": [{
            "id": "wc", "name": name, "version": "1", "state": "running",
            "permissions": [], "items": items
        }]})),
    );
    panel
}

fn item(id: &str, place: &str, label: &str) -> Value {
    json!({"id": id, "place": place, "label": label})
}

#[test]
fn a_label_is_one_bounded_line_that_keeps_the_plugins_name() {
    let long = "x".repeat(10_000);
    for text in [
        "a\nb\r\u{2028}c",
        "evil\u{202e}txt.exe",
        long.as_str(),
        "a_b & c",
        "{plugin} {label}",
    ] {
        for (name, label) in [("Word count", text), (text, "Count words")] {
            let shown = plugin_menu::label(name, label);
            assert!(shown.chars().count() <= 90, "{}", shown.len());
            assert!(
                !shown.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{202e}')),
                "{shown:?}"
            );
            if name == "Word count" {
                assert!(shown.starts_with("Word count: "), "{shown}");
            } else {
                assert!(shown.ends_with(": Count words"), "{shown}");
            }
        }
    }
    assert_eq!(plugin_menu::label("W", "{plugin}"), "W: {plugin}");
    assert_eq!(plugin_menu::label("{label}", "L"), "{label}: L");
}

#[test]
fn each_menu_gets_its_own_place_and_at_most_eight() {
    let mut items = vec![item("t", "tray", "In the tray")];
    items.extend((0..12).map(|n| item(&format!("c{n}"), "clip", "Do")));
    let panel = panel("W", &json!(items));
    let clip = plugin_menu::entries(&panel, "clip");
    assert_eq!(clip.len(), MENU_ITEMS);
    assert_eq!(MENU_ITEMS, 8);
    assert!(clip.iter().all(|entry| entry.item.starts_with('c')));
    assert_eq!(
        plugin_menu::entries(&panel, "tray"),
        [Entry {
            plugin: "wc".to_string(),
            item: "t".to_string(),
            label: "W: In the tray".to_string(),
        }]
    );
}

fn tray_entry(label: &str) -> PermanentsMenu {
    PermanentsMenu {
        plugins: vec![Entry {
            plugin: "wc".to_string(),
            item: "count.all".to_string(),
            label: label.to_string(),
        }],
        ..PermanentsMenu::default()
    }
}

fn invoke_action() -> TrayAction {
    TrayAction::PluginInvoke {
        plugin: "wc".to_string(),
        item: "count.all".to_string(),
    }
}

#[test]
fn linux_shows_a_plugins_submenu_also_without_permanent_groups() {
    let inputs = TrayInputs::default();
    let rows = linux_menu_with(&inputs, &tray_entry("W_c: a_b"));
    let submenu = LinuxMenuRow::Submenu {
        label: strings::text("tray.plugins").to_string(),
        rows: vec![LinuxMenuRow::Clip {
            label: "W__c: a__b".to_string(),
            action: invoke_action(),
        }],
    };
    assert_eq!(rows.get(1), Some(&submenu));
    let mut without = rows.clone();
    without.remove(1);
    assert_eq!(without, linux_menu(&inputs));
    assert_eq!(
        linux_menu_with(&inputs, &PermanentsMenu::default()),
        linux_menu(&inputs)
    );
}

#[test]
fn a_tray_menu_id_names_its_entry_and_ampersands_are_doubled() {
    let entries = tray_entry("R&D: a&b_c").plugins;
    let native = plugin_menu::native_entries(&entries, '&');
    assert_eq!(
        native,
        [(
            "plugin:wc:count.all".to_string(),
            "R&&D: a&&b_c".to_string()
        )]
    );
    assert_eq!(menu_id_action(&native[0].0), Some(invoke_action()));
    for id in ["plugin:", "plugin:wc", "plugin::x", "plugin:wc:"] {
        assert_eq!(menu_id_action(id), None, "{id}");
    }
}

fn open(shell: &mut Shell) {
    let push = ShowPopupEvent {
        source: "hotkey".to_string(),
        target: Some(42),
        gesture: Some(7),
        ..ShowPopupEvent::default()
    };
    let _ = shell.handle(
        Event::Bridge(clipmonger_app_ui::ipc_bridge::UiEvent::ShowPopup(push)),
        0,
    );
}

fn pick(shell: &mut Shell, at: u64) -> Vec<Effect> {
    shell.handle(
        Event::PickPlugin {
            plugin: "wc".to_string(),
            item: "count".to_string(),
            clip: Uuid::from_u128(5),
        },
        at,
    )
}

#[test]
fn a_popup_pick_is_sent_after_the_popup_is_gone_with_the_target_and_no_gesture() {
    let mut shell = Shell::new(false);
    open(&mut shell);
    assert_eq!(
        pick(&mut shell, 10),
        [Effect::AllowForeground, Effect::ReturnTo(42), Effect::Hide]
    );
    assert_eq!(shell.tick(10_000), [], "not before the popup is hidden");
    let _ = shell.handle(Event::Hidden, 20_000);
    assert_eq!(shell.next_deadline(), Some(20_000 + PASTE_DELAY_MS));
    assert_eq!(shell.tick(20_000 + PASTE_DELAY_MS - 1), []);
    let sent = shell.tick(20_000 + PASTE_DELAY_MS);
    let [Effect::Send(cmd @ UiCmd::Plugin(Request::Invoke { .. }))] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(method_for(cmd), "plugin.invoke");
    assert_eq!(
        params_for(cmd),
        json!({"plugin": "wc", "item": "count",
               "clip": Uuid::from_u128(5).to_string(), "target_hwnd": 42})
    );
    assert_eq!(shell.tick(30_000), [], "sent once");
}

#[test]
fn a_second_open_drops_a_pending_pick() {
    let mut shell = Shell::new(false);
    open(&mut shell);
    assert_eq!(pick(&mut shell, 10).len(), 3);
    let _ = shell.handle(Event::Hidden, 20);
    open(&mut shell);
    let _ = shell.handle(Event::Dismiss, 30);
    let _ = shell.handle(Event::Hidden, 40);
    assert_eq!(shell.tick(10_000), []);
    assert_eq!(shell.next_deadline(), None);
}

#[test]
fn a_closed_popup_takes_no_pick() {
    let mut shell = Shell::new(false);
    assert_eq!(pick(&mut shell, 10), []);
    let _ = shell.handle(Event::Hidden, 20);
    assert_eq!(shell.tick(10_000), []);
}

#[test]
fn a_tray_pick_names_only_the_plugin_and_the_entry() {
    let request = Request::Invoke {
        plugin: "wc".to_string(),
        item: "count".to_string(),
        clip: None,
        target: None,
    };
    assert_eq!(request.params(), json!({"plugin": "wc", "item": "count"}));
}

#[test]
fn each_refusal_of_a_pick_has_its_own_sentence_with_the_name() {
    let panel = panel("Word\ncount", &json!([]));
    for (code, id) in [
        ("unavailable", "plugin.invoke_unavailable"),
        ("changed", "plugin.invoke_changed"),
        ("busy", "plugin.invoke_busy"),
        ("not_found", "plugin.invoke_not_found"),
        ("invalid_params", "plugin.invoke_failed"),
    ] {
        let said = plugin_menu::failure(
            &panel,
            "wc",
            &IpcError::new(code, "daemon words".to_string()),
        );
        assert_ne!(strings::text(id), id);
        assert_eq!(
            said,
            strings::text(id).replace("{name}", "Word<U+000A>count"),
            "{code}"
        );
    }
}

#[test]
fn a_relative_install_path_is_asked_to_be_full() {
    let mut panel = Panel::default();
    panel.path = "plugins/wordcount".to_string();
    let install = panel.install().unwrap();
    panel.reply(
        &install,
        Err(IpcError::new(
            "invalid_params",
            "path must be absolute".to_string(),
        )),
    );
    assert_eq!(
        panel.install_error.as_deref(),
        Some("Type the full path of the folder.")
    );
}

#[test]
fn every_new_string_has_a_slovak_entry() {
    let slovak = include_str!("../../../locales/sk.toml");
    for id in [
        "plugin.path_relative",
        "plugin.menu_entry",
        "plugin.invoke_unavailable",
        "plugin.invoke_changed",
        "plugin.invoke_busy",
        "plugin.invoke_not_found",
        "plugin.invoke_failed",
        "tray.plugins",
    ] {
        assert!(strings::IDS.contains(&id), "{id}");
        assert!(slovak.contains(&format!("\n\"{id}\" = ")), "{id}");
    }
    assert!(slovak.contains("\"Zadajte úplnú cestu k priečinku.\""));
}
