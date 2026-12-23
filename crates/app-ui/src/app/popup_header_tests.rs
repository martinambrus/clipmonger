//! A popup too low for what stands above its list grows until the footer is
//! below it, in all three list layouts.
use std::sync::mpsc;
use std::time::Duration;

use serde_json::json;

use super::{AppParts, PopupApp, UiCmd, UiEvent, WindowKind, STATUS_PERIOD};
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
