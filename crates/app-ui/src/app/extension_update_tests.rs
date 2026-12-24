//! An old GNOME extension is pointed out in the popup, in Settings and to
//! the tray.
use std::sync::{mpsc, Arc, Mutex};

use serde_json::{json, Value};

use super::{AppParts, PopupApp, UiEvent, WindowKind, STATUS_PERIOD};
use crate::config_model::ExtensionUpdate;
use crate::runner::App;
use crate::tray_logic::TrayInputs;

const LOGIN: &str = "Log out and in again to finish the update of Clipmonger's GNOME extension.";
const INSTALL: &str =
    "Clipmonger's GNOME extension is out of date. Update it, then log out and in again.";

fn app(seen: &Arc<Mutex<Option<TrayInputs>>>) -> PopupApp {
    let (cmds, _) = mpsc::channel();
    let (_, events) = mpsc::channel();
    let seen = Arc::clone(seen);
    PopupApp::new(AppParts {
        profile: "extension-rig".into(),
        cmds,
        events,
        tray: Box::new(move |inputs, _| {
            *seen.lock().unwrap() = Some(inputs);
            Vec::new()
        }),
        hold: None,
        open: true,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    })
}

fn status(action: &str) -> UiEvent {
    // The words come from this program's catalog, not from the reply.
    UiEvent::Status(json!({"extension_update": {"action": action, "text": "from the service"}}))
}

/// How often `line` is drawn in the window of `kind`.
fn shown(app: &mut PopupApp, kind: WindowKind, line: &str) -> usize {
    let ctx = egui::Context::default();
    let mut found = 0;
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 800.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.ui(ui, kind));
        output.textures_delta.clear();
        found = output
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == line))
            .count();
    }
    found
}

#[test]
fn the_popup_says_how_to_finish_the_extension_update() {
    let mut app = app(&Arc::default());
    app.on_bridge(status("login"));
    assert_eq!(shown(&mut app, WindowKind::Popup, LOGIN), 1);
    app.on_bridge(status("install"));
    assert_eq!(shown(&mut app, WindowKind::Popup, LOGIN), 0);
    assert_eq!(shown(&mut app, WindowKind::Popup, INSTALL), 1);
    app.on_bridge(UiEvent::Status(json!({ "extension_update": Value::Null })));
    assert_eq!(shown(&mut app, WindowKind::Popup, INSTALL), 0);
}

#[test]
fn every_settings_tab_starts_with_the_extension_line() {
    let mut app = app(&Arc::default());
    app.on_bridge(UiEvent::Config(json!({"config": {}})));
    app.on_bridge(status("install"));
    for tab in [
        "History",
        "Popup",
        "Tray",
        "Startup",
        "Privacy",
        "Advanced",
        "PermanentClips",
        "General",
        "databases",
        "about",
    ] {
        app.config().lock().unwrap().tab = tab.to_string();
        assert_eq!(shown(&mut app, WindowKind::Settings, INSTALL), 1, "{tab}");
    }
    app.on_bridge(UiEvent::Status(json!({})));
    assert_eq!(shown(&mut app, WindowKind::Settings, INSTALL), 0);
}

#[test]
fn the_tray_is_told_about_an_old_extension() {
    let seen = Arc::default();
    let mut app = app(&seen);
    let ctx = egui::Context::default();
    app.on_bridge(status("login"));
    app.logic(&ctx, WindowKind::Popup);
    let inputs = seen.lock().unwrap().expect("the tray was polled");
    assert_eq!(inputs.extension_update, Some(ExtensionUpdate::Login));
}
