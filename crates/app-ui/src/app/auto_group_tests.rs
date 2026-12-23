//! The popup opening on the permanent group the service names (`AutoSwitch`),
//! in both layouts.

use std::path::PathBuf;
use std::sync::mpsc;

use clipmonger_ipc::proto::methods::ShowPopupEvent;
use serde_json::{json, Value};
use uuid::Uuid;

use super::rules_test_rig::Window as SettingsWindow;
use super::{AppParts, PopupApp, STATUS_PERIOD};
use crate::clip_sets::Item;
use crate::ipc_bridge::UiEvent;
use crate::shell::Event;

fn rig(tabs: bool) -> PopupApp {
    let (cmds, cmd_rx) = mpsc::channel();
    // Keep the commands' receiver: a send to a closed channel is an error.
    std::mem::forget(cmd_rx);
    let (_events_tx, events) = mpsc::channel();
    let app = PopupApp::new(AppParts {
        profile: PathBuf::from("auto-group-rig"),
        cmds,
        events,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: false,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    if tabs {
        let mut app = app;
        app.layout_pin = Some(false);
        app.sets_layout = false;
        app
    } else {
        app.with_sets_layout()
    }
}

const GROUPS: [&str; 3] = ["Home", "Work", "Mail"];

fn clip_id(group: usize, clip: usize) -> Uuid {
    Uuid::from_u128((group * 10 + clip + 1) as u128)
}

/// Two clips in each group, as the service replies.
fn load(app: &mut PopupApp) {
    let permanents: Vec<Value> = GROUPS
        .iter()
        .enumerate()
        .flat_map(|(g, group)| {
            (0..2).map(move |c| {
                json!({
                    "id": clip_id(g, c), "group": group, "name": format!("{group} {c}"),
                    "kind": "Paste", "body": "text", "rev": {"wall_ms": 1, "dev": "d"}
                })
            })
        })
        .collect();
    let groups: Vec<Value> = GROUPS
        .iter()
        .map(|name| json!({"name": name, "system": false, "count": 2}))
        .collect();
    app.on_bridge(UiEvent::Permanents(json!({"permanents": permanents})));
    app.on_bridge(UiEvent::PermGroups(json!({"groups": groups})));
    app.sync_sets();
}

/// A press of the popup hotkey, the service naming `group` or nothing.
fn press(app: &mut PopupApp, group: Option<&str>) {
    let mut push = json!({"source": "hotkey"});
    if let Some(group) = group {
        push["group"] = group.into();
    }
    let push: ShowPopupEvent = serde_json::from_value(push).expect("show event");
    app.on_bridge(UiEvent::ShowPopup(push));
    app.sync_sets();
}

fn dismiss(app: &mut PopupApp) {
    app.on_bridge(UiEvent::ShowPopup(ShowPopupEvent {
        source: "hotkey".into(),
        toggle: true,
        ..ShowPopupEvent::default()
    }));
    assert!(!app.shell.desired().popup_open);
}

/// The open group and the permanent clip that Enter would paste.
fn shown(app: &PopupApp) -> (Option<String>, Option<Uuid>) {
    if app.sets_layout {
        let group = app
            .sets
            .open_group()
            .map(|g| app.sets.groups()[g].name.clone());
        let selected = match app.sets.selected() {
            Some(Item::Permanent { group, clip }) => Some(app.sets.groups()[group].clips[clip].0),
            _ => None,
        };
        (group, selected)
    } else {
        let config = app.config.lock().unwrap();
        if config.perm_source.is_none() {
            return (None, None);
        }
        let index = config.perm_source.unwrap();
        (
            config.perm_vm.group_names().get(index).cloned(),
            config.perm_vm.selected_id(""),
        )
    }
}

fn open_by_hand(app: &mut PopupApp, group: usize) {
    if app.sets_layout {
        app.sets.toggle_group(group);
    } else {
        let mut config = app.config.lock().unwrap();
        config.perm_vm.select_group(group);
        config.perm_source = Some(group);
    }
}

fn work() -> (Option<String>, Option<Uuid>) {
    (Some("Work".to_string()), Some(clip_id(1, 0)))
}

#[test]
fn the_named_group_opens_with_its_first_clip_selected() {
    for tabs in [false, true] {
        let mut app = rig(tabs);
        load(&mut app);
        press(&mut app, Some("Work"));
        assert_eq!(shown(&app), work(), "tabs={tabs}");
    }
}

#[test]
fn a_group_named_before_the_groups_are_loaded_opens_when_they_arrive() {
    for tabs in [false, true] {
        let mut app = rig(tabs);
        press(&mut app, Some("Work"));
        load(&mut app);
        assert_eq!(shown(&app), work(), "tabs={tabs}");
    }
}

#[test]
fn a_program_with_nothing_remembered_gets_what_was_open_before() {
    for tabs in [false, true] {
        let mut app = rig(tabs);
        load(&mut app);
        press(&mut app, None);
        dismiss(&mut app);
        // Nothing was open.
        press(&mut app, Some("Work"));
        dismiss(&mut app);
        press(&mut app, None);
        assert_eq!(shown(&app).0, None, "tabs={tabs}");
        dismiss(&mut app);
        // The user's own group, across two programs with their groups.
        open_by_hand(&mut app, 0);
        for group in ["Work", "Mail"] {
            press(&mut app, Some(group));
            assert_eq!(shown(&app).0.as_deref(), Some(group), "tabs={tabs}");
            dismiss(&mut app);
        }
        press(&mut app, None);
        assert_eq!(shown(&app).0.as_deref(), Some("Home"), "tabs={tabs}");
    }
}

#[test]
fn opening_from_the_tray_restores_too() {
    for tabs in [false, true] {
        let mut app = rig(tabs);
        load(&mut app);
        press(&mut app, Some("Work"));
        dismiss(&mut app);
        app.feed(Event::TrayToggle);
        app.sync_sets();
        assert!(app.shell.desired().popup_open);
        assert_eq!(shown(&app).0, None, "tabs={tabs}");
    }
}

#[test]
fn a_group_the_user_opened_stays() {
    for tabs in [false, true] {
        let mut app = rig(tabs);
        load(&mut app);
        press(&mut app, Some("Work"));
        open_by_hand(&mut app, 2);
        dismiss(&mut app);
        press(&mut app, None);
        assert_eq!(shown(&app).0.as_deref(), Some("Mail"), "tabs={tabs}");
    }
}

#[test]
fn the_setting_says_when_the_program_in_front_is_unknown() {
    let mut app = rig(false);
    for (status, unknown) in [
        (json!({}), false),
        (json!({"target_program": true}), false),
        (json!({"target_program": false}), true),
    ] {
        app.on_bridge(UiEvent::Status(status));
        app.on_bridge(UiEvent::Config(json!({"popup": {"auto_switch": false}})));
        {
            let mut config = app.config.lock().unwrap();
            config.tab = "Popup".into();
            // Only this setting, so that it is on screen.
            config.filter = "permanent group".into();
        }
        let texts = SettingsWindow::over(app.config.clone()).texts();
        assert!(
            texts
                .iter()
                .any(|t| t == "Open on the permanent group last used with the program in front"),
            "{texts:?}"
        );
        assert_eq!(
            texts
                .iter()
                .any(|t| t.contains("cannot tell which program is in front")),
            unknown,
            "{texts:?}"
        );
    }
}
