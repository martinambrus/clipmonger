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

/// One pass of About and help with `events`: every text drawn with its middle,
/// and what was copied.
fn about(
    app: &mut PopupApp,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> (Vec<(String, egui::Pos2)>, Vec<String>) {
    fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(text) => out.push((
                text.galley.job.text.clone(),
                text.pos + text.galley.size() / 2.0,
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800.0, 2000.0),
        )),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.ui(ui, WindowKind::Settings));
    output.textures_delta.clear();
    let mut texts = Vec::new();
    output
        .shapes
        .iter()
        .for_each(|s| walk(&s.shape, &mut texts));
    let copied = output
        .platform_output
        .commands
        .iter()
        .filter_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    (texts, copied)
}

fn about_app(caps: &serde_json::Value) -> (PopupApp, egui::Context) {
    let (cmds, _) = mpsc::channel();
    let mut app = app(cmds, &Arc::default());
    app.on_bridge(UiEvent::Config(json!({"config": {}})));
    app.on_bridge(UiEvent::Caps(caps.clone()));
    app.config().lock().unwrap().tab = "about".to_string();
    let ctx = egui::Context::default();
    about(&mut app, &ctx, Vec::new());
    (app, ctx)
}

fn caps(extension: bool) -> serde_json::Value {
    json!({
        "monitor": {"level": "full", "reason": ""},
        "transfer": {"level": "full", "reason": ""},
        "hotkey": {"level": "unavailable", "reason": "no portal"},
        "paste": {"level": "degraded", "strategy": "clipboard_only", "reason": "paste yourself"},
        "tray": {"level": "full", "reason": ""},
        "autostart": true,
        "primary_selection": false,
        "extension_connected": extension,
        "notes": ["[x11] a note"],
    })
}

#[test]
fn about_shows_the_capabilities_in_words() {
    let (mut app, ctx) = about_app(&caps(true));
    let (texts, _) = about(&mut app, &ctx, Vec::new());
    for line in [
        "Clipboard watching: full",
        "Copying to the clipboard: full",
        "Popup hotkey: unavailable (no portal)",
        "Pasting: limited (paste yourself)",
        "Tray icon: full",
        "Start at login: yes",
        "Selected text (primary selection): no",
        "GNOME extension: connected",
        "Note: [x11] a note",
    ] {
        assert!(texts.iter().any(|(text, _)| text == line), "{line}");
    }
    assert!(
        !texts.iter().any(|(text, _)| text.contains('{')),
        "raw JSON"
    );

    // False is also what a system without GNOME reports.
    let (mut app, ctx) = about_app(&caps(false));
    let (texts, _) = about(&mut app, &ctx, Vec::new());
    assert!(!texts.iter().any(|(text, _)| text.contains("GNOME")));
}

#[test]
fn about_copies_the_full_capabilities() {
    let body = caps(true);
    let (mut app, ctx) = about_app(&body);
    let (texts, _) = about(&mut app, &ctx, Vec::new());
    let at = texts
        .iter()
        .find(|(text, _)| text == "Copy technical details")
        .expect("the copy button")
        .1;
    let mut copied = Vec::new();
    for pressed in [true, false] {
        let events = vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        copied.extend(about(&mut app, &ctx, events).1);
    }
    assert_eq!(copied, [serde_json::to_string_pretty(&body).unwrap()]);
}
