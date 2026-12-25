//! Changed capabilities, and how About and help shows them.
use std::sync::{mpsc, Arc, Mutex};

use serde_json::json;

use super::{AppParts, PopupApp, UiCmd, UiEvent, WindowKind, STATUS_PERIOD};
use crate::runner::App;
use crate::tray_logic::TrayInputs;

fn app(cmds: mpsc::Sender<UiCmd>, seen: &Arc<Mutex<Option<TrayInputs>>>) -> PopupApp {
    let (_, events) = mpsc::channel();
    let seen = Arc::clone(seen);
    PopupApp::new(AppParts {
        profile: "caps-rig".into(),
        cmds,
        events,
        tray: Box::new(move |inputs, _| {
            *seen.lock().unwrap() = Some(inputs);
            Vec::new()
        }),
        hold: None,
        open: false,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    })
}

/// A pause made elsewhere arrives as a push that only says something changed.
#[test]
fn a_pause_made_by_another_program_reaches_the_tray() {
    let (cmds, sent) = mpsc::channel();
    let seen = Arc::default();
    let mut app = app(cmds, &seen);
    let ctx = egui::Context::default();
    app.logic(&ctx, WindowKind::Popup);
    while sent.try_recv().is_ok() {}

    app.on_bridge(UiEvent::CapsChanged);
    assert!(
        sent.try_iter().any(|cmd| matches!(cmd, UiCmd::Status)),
        "the status is asked for"
    );
    app.on_bridge(UiEvent::Status(json!({"monitoring_paused": true})));
    app.logic(&ctx, WindowKind::Popup);
    let inputs = seen.lock().unwrap().expect("the tray was polled");
    assert!(inputs.paused);
}
