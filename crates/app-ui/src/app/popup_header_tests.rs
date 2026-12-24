//! A popup too low for what stands above its list grows until the footer is
//! below it, in all three list layouts.
use std::sync::mpsc;
use std::time::Duration;

use serde_json::json;

use super::{AppParts, PopupApp, UiCmd, UiEvent, WindowKind, STATUS_PERIOD};
use crate::config_model;
use crate::runner::App;
use crate::strings;

#[derive(Debug, Clone, Copy)]
enum Layout {
    Sets,
    History,
    Permanents,
}

/// An open popup with an empty list, the first-run update notice and the
/// warning for an unreadable config.toml.
fn popup(layout: Layout) -> PopupApp {
    let (cmds, sent) = mpsc::channel();
    let (_events_tx, events) = mpsc::channel();
    let mut app = PopupApp::new(AppParts {
        profile: "header-rig".into(),
        cmds,
        events,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: true,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    app = match layout {
        Layout::Sets => app.with_sets_layout(),
        Layout::History | Layout::Permanents => app.with_tabs_layout(),
    };
    let tag = std::iter::from_fn(|| sent.recv_timeout(Duration::from_millis(10)).ok())
        .filter_map(|cmd| match cmd {
            UiCmd::CompactHistory(tag) => Some(tag),
            _ => None,
        })
        .last()
        .expect("a history.compact request");
    let body = json!({
        "owner": tag.params.owner, "generation": tag.params.generation,
        "rows": [], "cursor": null, "done": true, "bytes_read": 0,
        "candidates": 0, "unpinned_total": 0
    });
    app.on_bridge(UiEvent::CompactHistory(tag, Ok(body)));
    // Nothing listens there: the check must never leave the machine.
    app.enable_update_check("http://127.0.0.1:1/".into());
    app.on_bridge(UiEvent::Config(json!({"config": {}})));
    app.vm.set_settings_file(Some((
        "/home/someone/.config/clipmonger/config.toml",
        "nothing",
    )));
    if matches!(layout, Layout::Permanents) {
        app.on_bridge(UiEvent::PermGroups(
            json!({"groups": [{"name": "Work", "system": false}]}),
        ));
        app.config().lock().unwrap().perm_source = Some(0);
    }
    app
}

/// Two passes at `height`; returns each drawn text with its top and bottom.
fn draw(app: &mut PopupApp, ctx: &egui::Context, height: f32) -> Vec<(String, f32, f32)> {
    fn walk(shape: &egui::Shape, out: &mut Vec<(String, f32, f32)>) {
        match shape {
            egui::Shape::Text(text) => out.push((
                text.galley.job.text.clone(),
                text.pos.y,
                text.pos.y + text.galley.size().y,
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut texts = Vec::new();
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(420.0, height),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.ui(ui, WindowKind::Popup));
        output.textures_delta.clear();
        texts.clear();
        output
            .shapes
            .iter()
            .for_each(|s| walk(&s.shape, &mut texts));
    }
    texts
}

#[test]
fn a_popup_too_low_for_its_header_asks_for_the_missing_height() {
    let mut failed = Vec::new();
    for layout in [Layout::Sets, Layout::History, Layout::Permanents] {
        let mut app = popup(layout);
        let ctx = egui::Context::default();
        let low = 100.0;
        draw(&mut app, &ctx, low);
        let wanted = app.popup_fit.expect("a measured size").1;
        let texts = draw(&mut app, &ctx, wanted.max(low));
        let find = |key: &str| {
            texts
                .iter()
                .find(|(text, ..)| text == strings::text(key))
                .unwrap_or_else(|| panic!("{layout:?}: no {key} in {texts:?}"))
        };
        let header_bottom = find("popup.search_hint").2.max(find("popup.empty").2);
        // Off the top of the window when the footer alone does not fit.
        let footer_top = texts
            .iter()
            .find(|(text, ..)| text == strings::text("update.notice"))
            .map_or(f32::MIN, |(_, top, _)| *top);
        if footer_top < header_bottom {
            failed.push((layout, wanted, header_bottom, footer_top));
        }
    }
    assert!(failed.is_empty(), "footer over the header: {failed:?}");
}

#[test]
fn a_popup_with_room_for_its_header_asks_for_no_more() {
    for layout in [Layout::Sets, Layout::History, Layout::Permanents] {
        let mut app = popup(layout);
        draw(&mut app, &egui::Context::default(), 600.0);
        let wanted = app.popup_fit.expect("a measured size").1;
        assert!(wanted <= 600.0, "{layout:?}: {wanted}");
    }
}

#[test]
fn settings_that_need_a_restart_are_named_until_none_do() {
    const LINE: &str =
        "Restart Clipmonger to apply: Monitor poll interval, Capture primary selection";
    let listed = json!(["monitor.poll_ms", "monitor.capture_primary"]);
    let reply = |needed: &serde_json::Value| {
        UiEvent::Config(json!({"config": {}, "restart_needed": needed}))
    };
    let mut app = popup(Layout::History);
    let ctx = egui::Context::default();
    let shown = |app: &mut PopupApp| {
        draw(app, &ctx, 600.0)
            .iter()
            .filter(|(text, ..)| text == LINE)
            .count()
    };
    let in_settings = |app: &mut PopupApp, tab: &str| {
        app.config().lock().unwrap().tab = tab.to_string();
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
            let mut output = ctx.run_ui(input, |ui| app.ui(ui, WindowKind::Settings));
            output.textures_delta.clear();
            found = output
                .shapes
                .iter()
                .filter(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == LINE))
                .count();
        }
        found
    };
    app.on_bridge(UiEvent::Status(json!({"restart_needed": listed})));
    assert_eq!(shown(&mut app), 1, "from status");
    app.on_bridge(reply(&json!([])));
    assert_eq!(shown(&mut app), 0, "changed back");
    app.on_bridge(reply(&listed));
    assert_eq!(shown(&mut app), 1, "from the settings reply");
    // macOS has no primary selection, so its row is not on the page there.
    let on_history = usize::from(config_model::applies_here("monitor.capture_primary"));
    assert_eq!(in_settings(&mut app, "History"), on_history);
    assert_eq!(in_settings(&mut app, "Advanced"), 1);
    assert_eq!(in_settings(&mut app, "Popup"), 0, "no such setting there");
    app.on_bridge(reply(&json!([])));
    assert_eq!(in_settings(&mut app, "History"), 0);
}
