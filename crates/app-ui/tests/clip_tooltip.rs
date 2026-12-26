//! Hovering a history row tells what the clip is, and file rows carry an icon,
//! driven through egui passes against a fake service behind the real bridge.

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::ipc_bridge::{Bridge, Transport, UiEvent};
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_ipc::proto::methods::ShowPopupEvent;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};
use uuid::Uuid;

struct Fake(Vec<Value>);

impl Transport for Fake {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
        match method {
            "history.compact" => Ok(json!({
                "owner": params["owner"], "generation": params["generation"],
                "rows": self.0, "cursor": null, "done": true, "bytes_read": 0,
                "candidates": self.0.len(), "unpinned_total": self.0.len()
            })),
            "history.list" => Ok(json!({"clips": []})),
            "permanent.list" => Ok(json!({"permanents": []})),
            "permanent.groups" => Ok(json!({"groups": []})),
            _ => Ok(json!({})),
        }
    }
}

fn row(n: u128, kind: &str, preview: &str, facts: &Value) -> Value {
    let ago = |minutes: u128| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        u64::try_from(now.as_millis() - minutes * 60_000).unwrap()
    };
    let mut facts = facts.clone();
    facts["created_ms"] = json!(ago(3 * 60));
    json!({
        "id": Uuid::from_u128(n).to_string(), "pinned": false, "last_used_ms": ago(5),
        "preview": preview, "preview_truncated": false, "kind": kind,
        "thumbnail_hash": null, "facts": facts
    })
}

/// The outlines painted left of `label`, on its line.
fn icon_of(shapes: &[egui::Shape], label: egui::Rect) -> Vec<(usize, egui::Color32)> {
    let mut found = Vec::new();
    for shape in shapes {
        match shape {
            egui::Shape::Path(path) => {
                let bounds = shape.visual_bounding_rect();
                if bounds.max.x < label.min.x && label.y_range().contains(bounds.center().y) {
                    let egui::epaint::ColorMode::Solid(colour) = path.stroke.color else {
                        panic!("a plain colour")
                    };
                    found.push((path.points.len(), colour));
                }
            }
            egui::Shape::Vec(inner) => found.extend(icon_of(inner, label)),
            _ => {}
        }
    }
    found
}

fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
    match shape {
        egui::Shape::Text(text) => out.push((
            text.galley.text().to_string(),
            text.galley.rect.translate(text.pos.to_vec2()),
        )),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}

struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    input: Vec<egui::Event>,
    time: f64,
    shapes: Vec<egui::Shape>,
}

impl Rig {
    fn new(sets: bool, rows: Vec<Value>) -> Self {
        let (cmds, events, replies) = Bridge::spawn_shared(Box::new(Fake(rows)));
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("clip-tooltip-rig"),
            cmds,
            events: replies,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: false,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        let app = if sets {
            app.with_sets_layout()
        } else {
            app.with_tabs_layout()
        };
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });
        let mut rig = Self {
            app,
            ctx,
            input: Vec::new(),
            time: 0.0,
            shapes: Vec::new(),
        };
        events
            .send(UiEvent::ShowPopup(ShowPopupEvent {
                source: "request".to_string(),
                target: Some(7),
                gesture: Some(9),
                ..ShowPopupEvent::default()
            }))
            .expect("app");
        rig.settle();
        rig
    }

    fn show(&mut self) -> Vec<(String, egui::Rect)> {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, 600.0),
            )),
            events: std::mem::take(&mut self.input),
            time: Some(self.time),
            ..egui::RawInput::default()
        };
        self.time += 0.5;
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx(), WindowKind::Popup);
            app.ui(ui, WindowKind::Popup);
        });
        output.textures_delta.clear();
        let mut painted = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut painted);
        }
        self.shapes = output.shapes.into_iter().map(|c| c.shape).collect();
        painted
    }

    fn settle(&mut self) -> Vec<(String, egui::Rect)> {
        for _ in 0..8 {
            self.show();
            thread::sleep(Duration::from_millis(5));
        }
        self.show()
    }

    /// Everything painted while the pointer rests on the row showing `label`.
    fn hover(&mut self, label: &str) -> String {
        let painted = self.settle();
        let rect = painted
            .iter()
            .find(|(text, _)| text == label)
            .unwrap_or_else(|| panic!("{label:?} is painted: {painted:?}"))
            .1;
        self.input.push(egui::Event::PointerMoved(rect.center()));
        let texts: Vec<String> = self.settle().into_iter().map(|(text, _)| text).collect();
        texts.join("\n")
    }
}

#[test]
fn a_text_rows_tooltip_lists_its_facts() {
    let facts = json!({
        "bytes": 1536, "source_app": "Editor", "formats": ["text/plain", "text/html"],
        "chars": 12, "lines": 1
    });
    for sets in [true, false] {
        let mut rig = Rig::new(sets, vec![row(1, "text", "hello", &facts)]);
        let shown = rig.hover("hello");
        for expected in [
            "Size: 1.5 KB",
            "Formats: Text, Formatted text (HTML)",
            "Copied 3 h ago",
            "Last used 5 min ago",
            "From Editor",
            "12 characters, 1 line",
        ] {
            assert!(shown.contains(expected), "sets={sets}: {expected}: {shown}");
        }
    }
}

#[test]
fn a_titled_rows_tooltip_keeps_the_content_first_and_omits_the_unknown() {
    let mut titled = row(1, "text", "the content", &json!({"bytes": 1}));
    titled["title"] = json!("Named clip");
    for sets in [true, false] {
        let mut rig = Rig::new(sets, vec![titled.clone()]);
        let shown = rig.hover("Named clip");
        let content = shown.find("the content").expect("content");
        let size = shown.find("Size: 1 B").expect("size");
        assert!(content < size, "sets={sets}: {shown}");
        for absent in ["From ", "character", "Formats"] {
            assert!(!shown.contains(absent), "sets={sets}: {shown}");
        }
    }
}

#[test]
fn file_rows_lead_with_an_icon_for_what_they_hold() {
    let rows = vec![
        row(1, "file", "one.txt", &json!({"files": 1})),
        row(2, "file", "photos", &json!({"files": 1, "folder": true})),
        row(3, "file", "a.txt b.txt", &json!({"files": 2})),
        row(4, "text", "words", &json!({})),
    ];
    for sets in [true, false] {
        let mut rig = Rig::new(sets, rows.clone());
        let painted = rig.settle();
        let icons: Vec<Vec<usize>> = ["one.txt", "photos", "a.txt b.txt", "words"]
            .iter()
            .map(|label| {
                let rect = painted
                    .iter()
                    .find(|(text, _)| text == label)
                    .unwrap_or_else(|| panic!("sets={sets}: {label:?}: {painted:?}"))
                    .1;
                let icon = icon_of(&rig.shapes, rect);
                // Drawn in the colour of the row's text.
                for (_, colour) in &icon {
                    let visuals = rig.ctx.global_style().visuals.clone();
                    let widgets = &visuals.widgets;
                    assert!(
                        [
                            widgets.inactive.text_color(),
                            widgets.hovered.text_color(),
                            visuals.selection.stroke.color,
                        ]
                        .contains(colour),
                        "sets={sets}: {colour:?}"
                    );
                }
                icon.into_iter().map(|(points, _)| points).collect()
            })
            .collect();
        // A page, a folder, a stack of pages, and nothing for plain text.
        assert_eq!(
            icons,
            [vec![5, 3], vec![6], vec![5, 3, 3], vec![]],
            "sets={sets}"
        );
    }
}

#[test]
fn source_program_hidden_marks_are_written_out_in_the_tooltip() {
    for sets in [false, true] {
        let facts = json!({"source_app": "Ed\u{202e}itor\n✔\u{fe0f}"});
        let mut rig = Rig::new(sets, vec![row(1, "text", "source clip", &facts)]);
        let shown = rig.hover("source clip");
        assert!(
            shown.contains("Ed<U+202E>itor<U+000A>✔<U+FE0F>"),
            "{shown:?}"
        );
        assert!(!shown.contains(['\u{202e}', '\u{fe0f}']), "{shown:?}");
    }
}

#[test]
fn unknown_format_hidden_marks_are_written_out_in_the_tooltip() {
    for sets in [false, true] {
        let facts = json!({"formats": [
            "text/plain;charset=utf-8", "UTF8_STRING",
            "application/x-custom\u{202e}name\n✔\u{fe0f}\u{200d}",
            "application/x-custom\u{202e}name\n✔\u{fe0f}\u{200d}",
            "application/x-ordinary"
        ]});
        let mut rig = Rig::new(sets, vec![row(1, "text", "format clip", &facts)]);
        let shown = rig.hover("format clip");
        assert!(
            shown.contains(
                "Formats: Text, application/x-custom<U+202E>name<U+000A>✔<U+FE0F><U+200D>, \
                 application/x-ordinary"
            ),
            "sets={sets}: {shown:?}"
        );
        assert!(!shown.contains(['\u{202e}', '\u{fe0f}', '\u{200d}']));
        assert_eq!(shown.matches("application/x-custom").count(), 1);
    }
}
