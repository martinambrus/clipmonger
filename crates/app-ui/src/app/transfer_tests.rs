//! Export, import and reset as the user reaches them: the group menus, the
//! Settings buttons and what a reply does to the window.
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::rules_test_rig::Window;
use super::{ConfigWindowState, UiCmd};
use crate::config_model::ConfigDoc;
use crate::transfer_panel::Request;

fn groups() -> Value {
    json!({"groups": [{"name": "Work", "system": false, "count": 1}]})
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
