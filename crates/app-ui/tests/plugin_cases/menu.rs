//! Plugin entries through the whole app: the clip menu of both layouts, the
//! tray and a refused pick.

use super::*;
use clipmonger_app_ui::plugin_panel::Request as PluginRequest;
use clipmonger_ipc::proto::IpcError;

const ENTRY: &str = "Word count: Count words";

fn listed(items: bool) -> UiEvent {
    let items = if items {
        json!([{"id": "count", "place": "clip", "label": "Count words"},
               {"id": "total", "place": "tray", "label": "Total"}])
    } else {
        json!([])
    };
    UiEvent::Plugin(
        PluginRequest::List { locale: None },
        Ok(json!({"enabled": true, "plugins": [{
            "id": "wc", "name": "Word count", "version": "1", "state": "running",
            "permissions": [], "items": items
        }]})),
    )
}

fn invokes(rig: &mut Rig) -> Vec<UiCmd> {
    rig.cmds()
        .into_iter()
        .filter(|cmd| matches!(cmd, UiCmd::Plugin(PluginRequest::Invoke { .. })))
        .collect()
}

fn secondary_click(rig: &mut Rig, label: &str) -> Pass {
    let position = popup_widget(rig, label).rect.center();
    rig.input(egui::Event::PointerMoved(position));
    rig.show();
    for pressed in [true, false] {
        rig.input(egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        rig.show();
    }
    rig.show()
}

/// An open popup of one history clip and one permanent clip.
fn popup(sets: bool, permanent: bool) -> Rig {
    if !sets {
        return active_list_rig(permanent, 1);
    }
    let mut rig = Rig::with(Setup {
        sets,
        ..Setup::new(true)
    });
    rig.key(egui::Key::F5);
    rig.show();
    let commands = rig.cmds();
    rig.answer_compact(&commands, &[clip(1, "History row 1")]);
    rig.show();
    rig.show();
    let _ = rig.cmds();
    rig
}

#[test]
fn the_clip_menu_ends_with_the_plugin_entries_in_both_layouts() {
    for sets in [false, true] {
        let mut rig = popup(sets, false);
        rig.push(listed(true));
        rig.tick();
        let menu = secondary_click(&mut rig, "History row 1");
        let top = |text: &str| {
            menu.bounds
                .iter()
                .find(|(painted, ..)| painted == text)
                .unwrap_or_else(|| panic!("sets {sets}: no {text:?} in {:?}", menu.texts))
                .1
                .top()
        };
        assert!(top(ENTRY) > top(strings::text("popup.delete")));
        assert!(!menu.painted("Word count: Total"), "that one is the tray's");
        let _ = rig.cmds();

        click_popup_widget(&mut rig, ENTRY);
        assert!(!rig.is_open());
        assert_eq!(invokes(&mut rig), [], "the popup is not hidden yet");
        rig.tick();
        assert_eq!(invokes(&mut rig), [], "150 ms have not passed");
        thread::sleep(Duration::from_millis(170));
        rig.tick();
        assert_eq!(
            invokes(&mut rig),
            [UiCmd::Plugin(PluginRequest::Invoke {
                plugin: "wc".to_string(),
                item: "count".to_string(),
                clip: Some(id(1)),
                target: None,
            })],
            "sets {sets}"
        );
    }
}

#[test]
fn without_entries_and_on_a_permanent_clip_nothing_is_added() {
    for sets in [false, true] {
        let mut rig = popup(sets, false);
        rig.push(listed(false));
        rig.tick();
        let menu = secondary_click(&mut rig, "History row 1");
        assert!(menu.painted(strings::text("popup.delete")));
        assert!(!menu.painted(ENTRY));
    }
    let mut rig = popup(false, true);
    rig.push(listed(true));
    rig.tick();
    let menu = secondary_click(&mut rig, "Permanent row 1");
    assert!(!menu.painted(ENTRY), "{:?}", menu.texts);
}

#[test]
fn the_tray_gets_the_entries_and_keeps_them_over_new_permanents() {
    let mut rig = Rig::closed();
    rig.push(listed(true));
    rig.push(UiEvent::Permanents(json!({"permanents": []})));
    rig.tick();
    rig.tick();
    let menu = rig.tray_menu.lock().expect("tray menu").clone();
    let labels: Vec<&str> = menu.plugins.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(labels, ["Word count: Total"]);
    let _ = rig.cmds();

    rig.tray(&[TrayAction::PluginInvoke {
        plugin: "wc".to_string(),
        item: "total".to_string(),
    }]);
    rig.tick();
    assert_eq!(
        invokes(&mut rig),
        [UiCmd::Plugin(PluginRequest::Invoke {
            plugin: "wc".to_string(),
            item: "total".to_string(),
            clip: None,
            target: None,
        })]
    );

    rig.push(listed(false));
    rig.tick();
    rig.tick();
    assert_eq!(rig.tray_menu.lock().expect("tray menu").plugins.len(), 0);
}

#[test]
fn a_refused_pick_opens_the_popup_and_says_why() {
    let mut rig = Rig::closed();
    rig.push(listed(true));
    rig.tick();
    let request = PluginRequest::Invoke {
        plugin: "wc".to_string(),
        item: "count".to_string(),
        clip: None,
        target: None,
    };
    rig.push(UiEvent::Plugin(request.clone(), Ok(json!({"ok": true}))));
    rig.tick();
    assert!(!rig.is_open());
    rig.push(UiEvent::Plugin(
        request,
        Err(IpcError::new("busy", "daemon words".to_string())),
    ));
    rig.tick();
    assert!(rig.is_open());
    assert_eq!(
        rig.error(),
        Some(strings::text("plugin.invoke_busy").replace("{name}", "Word count"))
    );
}

// The popup is only as tall as its clips and a menu cannot leave the window.
#[test]
fn a_short_popup_grows_until_the_plugin_entries_are_inside_it() {
    for entries in [false, true] {
        let mut rig = Rig::opened();
        rig.push(history(&[clip(1, "History row 1")]));
        rig.tick();
        rig.show();
        deliver(&mut rig, desktop(Some((-1700, 100))));
        let first = rig.show().sizes()[0];
        rig.show();
        rig.push(listed(entries));
        rig.tick();

        let position = popup_widget(&mut rig, "History row 1").rect.center();
        rig.input(egui::Event::PointerMoved(position));
        let mut sizes = rig.show().sizes();
        for pressed in [true, false] {
            rig.input(egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            sizes.extend(rig.show().sizes());
        }
        let menu = rig.show();
        sizes.extend(menu.sizes());
        sizes.extend(rig.show().sizes());

        if !entries {
            assert_eq!(sizes, [], "without entries the popup keeps its size");
            continue;
        }
        let rect = |label: &str| {
            menu.bounds
                .iter()
                .find(|(painted, ..)| painted == label)
                .unwrap_or_else(|| panic!("{label}: {:?}", menu.texts))
                .1
        };
        let height = rect(ENTRY).bottom() - rect(strings::text("popup.pin")).top();
        let grown = sizes.last().expect("the popup grew");
        assert!(grown.y > first.y && grown.y >= height, "{grown:?} {height}");
        assert_eq!(sizes.len(), 1, "once: {sizes:?}");
    }
}
