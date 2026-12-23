//! Export, import and reset as the user reaches them: the group menus, the
//! Settings buttons and what a reply does to the window.
use std::sync::{mpsc, Arc, Mutex};

use serde_json::{json, Value};

use super::rules_test_rig::Window;
use super::{AppParts, ConfigWindowState, PopupApp, UiCmd, UiEvent, STATUS_PERIOD};
use crate::config_model::ConfigDoc;
use crate::reset_panel::{Request as Reset, Scope};
use crate::transfer_panel::Request;

fn groups() -> Value {
    json!({"groups": [{"name": "Work", "system": false, "count": 1}]})
}

fn popup() -> (PopupApp, mpsc::Receiver<UiCmd>) {
    let (cmds, sent) = mpsc::channel();
    let (_events_tx, events) = mpsc::channel();
    let app = PopupApp::new(AppParts {
        profile: "transfer-rig".into(),
        cmds,
        events,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: true,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    (app, sent)
}

fn window(tab: &str) -> Window {
    let mut state = ConfigWindowState::new("transfer-rig".into());
    state.tab = tab.into();
    state.doc = Some(ConfigDoc::from_snapshot(&json!({"config": {}})));
    state.perm_vm.apply_groups(&groups());
    Window::over(Arc::new(Mutex::new(state)))
}

#[test]
fn the_databases_tab_starts_a_job_and_asks_about_it_on_any_tab() {
    let window = window("databases");
    window.click("Export", 1);
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    let [UiCmd::Transfer(export @ Request::Export { .. })] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    window.state.lock().unwrap().transfer.reply(
        export,
        Ok(json!({"job": 5})),
        std::time::Instant::now(),
    );
    window.state.lock().unwrap().tab = "History".into();
    window.frame(Vec::new());
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    assert_eq!(sent, [UiCmd::Transfer(Request::Status(5))]);
}

#[test]
fn a_reset_sends_nothing_that_writes_until_its_list_is_confirmed() {
    let window = window("Advanced");
    window.click("Reset everything…", 0);
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    let [UiCmd::ConfigReset(preview)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert!(preview.dry_run && preview.keys.is_none());
    window.state.lock().unwrap().reset.reply(
        preview,
        Ok(json!({"changes": [{"key": "popup.layout", "old": "tabs", "new": "sets"}]})),
    );
    assert!(window.shows("tabs → sets"));
    window.click("Cancel", 0);
    assert_eq!(window.sent.try_iter().count(), 0);
    assert_eq!(window.state.lock().unwrap().reset.scope, None);
}

#[test]
fn a_reset_reads_the_form_again_and_drops_what_was_typed_over_it() {
    let (mut app, sent) = popup();
    let preview = {
        let mut config = app.config.lock().unwrap();
        config.doc = Some(ConfigDoc::from_snapshot(&json!({"config": {}})));
        config.edits.insert("history.max_items".into(), "7".into());
        config
            .edits
            .insert("popup.preview_lines".into(), "3".into());
        config.dark = false;
        config.reset.open(Scope::All).unwrap()
    };
    let listed = json!({"changes": [{"key": "history.max_items"}, {"key": "ui.theme"}]});
    app.on_bridge(UiEvent::ConfigReset(preview, Ok(listed.clone())));
    let confirm: Reset = app.config.lock().unwrap().reset.confirm().unwrap();
    sent.try_iter().for_each(drop);
    app.on_bridge(UiEvent::ConfigReset(confirm, Ok(listed)));
    assert!(sent.try_iter().any(|cmd| cmd == UiCmd::ConfigGet));
    let config = app.config.lock().unwrap();
    assert!(config.dark);
    assert!(!config.edits.contains_key("history.max_items"));
    assert!(config.edits.contains_key("popup.preview_lines"));
}

#[test]
fn every_hotkey_an_import_would_bind_is_listed_before_the_yes() {
    let window = window("databases");
    let added: Vec<Value> = (1..=25)
        .map(|n| json!({"group": "Work", "name": format!("clip {n}"), "hotkey": format!("ctrl+alt+{n}")}))
        .collect();
    let reply = json!({
        "history": {"new": 0}, "permanents": {"new": 26}, "digest": "d",
        "hotkeys_added": {"items": added, "count": 25},
        "hotkeys_dropped": {"items": [{"group": "Work", "name": "Paste", "hotkey": "ctrl+v",
            "why": "unsafe"}], "count": 1},
    });
    {
        let mut config = window.state.lock().unwrap();
        let panel = &mut config.transfer;
        panel.import_path = "/f.zip".into();
        let now = std::time::Instant::now();
        let request = panel.check_request().unwrap();
        let sent = panel.start(request, now).unwrap();
        panel.reply(&sent, Ok(json!({"job": 1})), now);
        let ask = panel.poll(now).unwrap();
        panel.reply(&ask, Ok(json!({"state": "done", "result": reply})), now);
    }
    let texts = window.texts();
    assert!(
        texts
            .iter()
            .any(|t| t == "Hotkeys that will work everywhere: 25"),
        "{texts:#?}"
    );
    assert!(
        texts.iter().any(|t| t == "Work / clip 25: ctrl+alt+25"),
        "all of them"
    );
    assert!(window.shows("would take a typing or clipboard key"));
}
