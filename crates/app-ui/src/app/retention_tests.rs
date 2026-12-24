//! The popup says when the history limits could not be applied.
use std::sync::mpsc;

use serde_json::json;

use super::{AppParts, PopupApp, UiEvent, WindowKind, STATUS_PERIOD};
use crate::runner::App;

const LINE: &str = "History limits could not be applied, so old clips may remain.";

/// How often the line is drawn in the popup.
fn shown(app: &mut PopupApp) -> usize {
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
        let mut output = ctx.run_ui(input, |ui| app.ui(ui, WindowKind::Popup));
        output.textures_delta.clear();
        found = output
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == LINE))
            .count();
    }
    found
}

#[test]
fn the_popup_says_when_history_limits_could_not_be_applied() {
    let (cmds, _) = mpsc::channel();
    let (_, events) = mpsc::channel();
    let mut app = PopupApp::new(AppParts {
        profile: "retention-rig".into(),
        cmds,
        events,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: true,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    app.on_bridge(UiEvent::Status(json!({"retention_failed": true})));
    assert_eq!(shown(&mut app), 1);
    app.on_bridge(UiEvent::Status(json!({"retention_failed": false})));
    assert_eq!(shown(&mut app), 0);
}
