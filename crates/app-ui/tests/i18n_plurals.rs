//! Counted texts and sizes follow the language's rules where they are shown.
//! One test in its own binary, because the language is shared by the whole
//! process.

use std::fs;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::ipc_bridge::{UiCmd, UiEvent};
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_app_ui::tray_logic::{self, TrayAction, TrayInputs};
use clipmonger_app_ui::{opener, transfer_panel};
use clipmonger_core::i18n;
use clipmonger_platform::fakes::FakeTray;
use clipmonger_platform::types::TrayEvent;
use serde_json::json;
use uuid::Uuid;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const CATALOG: &str = r#"[messages]
"format.decimal_point" = ","
"popup.selected" = { one = "{count} vybraný", few = "{count} vybrané", other = "{count} vybraných" }
"popup.delete_selected_title" = { one = "Zmazať {count} záznam?", few = "Zmazať {count} záznamy?", other = "Zmazať {count} záznamov?" }
"tray.more" = { one = "ešte {count} skupina", few = "ešte {count} skupiny", other = "ešte {count} skupín" }
"tray.cancel_queue" = { one = "Zrušiť {count} položku", few = "Zrušiť {count} položky", other = "Zrušiť {count} položiek" }
"transfer.skipped_deleted" = { one = "{count} zmazaný", few = "{count} zmazané", other = "{count} zmazaných" }
"#;

fn collect(shape: &egui::Shape, out: &mut Vec<String>) {
    match shape {
        egui::Shape::Text(text) => out.push(text.galley.text().to_string()),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, out)),
        _ => {}
    }
}

struct Rig {
    app: PopupApp,
    popup: egui::Context,
    settings: egui::Context,
    input: Vec<egui::Event>,
    cmds: mpsc::Receiver<UiCmd>,
    events: mpsc::Sender<UiEvent>,
    tray: Arc<Mutex<Vec<TrayAction>>>,
}

impl Rig {
    fn paint(&mut self, kind: WindowKind) -> Vec<String> {
        let ctx = match kind {
            WindowKind::Popup => &self.popup,
            WindowKind::Settings => &self.settings,
            WindowKind::Bar => unreachable!("this rig has no bar"),
        }
        .clone();
        let mut texts = Vec::new();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 3000.0),
                )),
                events: std::mem::take(&mut self.input),
                ..egui::RawInput::default()
            };
            let app = &mut self.app;
            let mut output = ctx.run_ui(raw, |ui| {
                app.logic(ui.ctx(), kind);
                app.ui(ui, kind);
            });
            output.textures_delta.clear();
            texts.clear();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut texts);
            }
        }
        texts
    }

    fn press(&mut self, key: egui::Key, modifiers: egui::Modifiers) -> Vec<String> {
        for pressed in [true, false] {
            self.input.push(egui::Event::ModifiersChanged(if pressed {
                modifiers
            } else {
                egui::Modifiers::NONE
            }));
            self.input.push(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers,
            });
        }
        self.paint(WindowKind::Popup)
    }
}

/// A popup with three history rows, and Settings open behind it.
fn rig() -> Rig {
    let (cmds, commands) = mpsc::channel();
    let (events, event_rx) = mpsc::channel();
    let actions = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::clone(&actions);
    let app = PopupApp::new(AppParts {
        profile: PathBuf::from("i18n-plurals-rig"),
        cmds,
        events: event_rx,
        tray: Box::new(move |_, _| std::mem::take(&mut *asked.lock().unwrap())),
        hold: None,
        open: true,
        status_period: Duration::from_secs(3600),
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    let mut rig = Rig {
        tray: actions,
        app: app.with_tabs_layout(),
        popup: egui::Context::default(),
        settings: egui::Context::default(),
        input: Vec::new(),
        cmds: commands,
        events,
    };
    rig.paint(WindowKind::Popup);
    let tag = rig
        .cmds
        .try_iter()
        .filter_map(|cmd| match cmd {
            UiCmd::CompactHistory(tag) => Some(tag),
            _ => None,
        })
        .last()
        .expect("a history.compact request");
    let rows: Vec<_> = (1..=3)
        .map(|n| {
            json!({
                "id": Uuid::from_u128(n).to_string(), "pinned": false, "last_used_ms": 1,
                "preview": format!("clip {n}"), "preview_truncated": false,
                "kind": "text", "thumbnail_hash": null
            })
        })
        .collect();
    rig.events
        .send(UiEvent::CompactHistory(
            tag.clone(),
            Ok(json!({
                "owner": tag.params.owner, "generation": tag.params.generation,
                "rows": rows, "cursor": null, "done": true, "bytes_read": 0,
                "candidates": 3, "unpinned_total": 3
            })),
        ))
        .unwrap();
    rig.paint(WindowKind::Popup);
    rig
}

#[test]
fn counted_texts_use_the_languages_plural_forms() {
    let dir =
        TestDir(std::env::temp_dir().join(format!("clipmonger-i18n-plurals-{}", Uuid::now_v7())));
    let locales = dir.0.join("locales");
    fs::create_dir_all(&locales).unwrap();
    fs::write(locales.join("sk-XX.toml"), CATALOG).unwrap();
    i18n::init(Some(&dir.0), Vec::new());
    i18n::apply(Some("sk-XX"), None);

    assert_eq!(tray_logic::more_label(2), "ešte 2 skupiny");
    assert_eq!(tray_logic::more_label(5), "ešte 5 skupín");
    assert_eq!(opener::human_bytes(1536), "1,5 KB");

    // The queue's entry is found again in whichever form it was made.
    for queued in [1, 2, 5] {
        let inputs = TrayInputs {
            queued,
            attached: true,
            ..TrayInputs::default()
        };
        let label = tray_logic::entry_label("tray.cancel_queue", &inputs);
        assert!(
            label.starts_with(&format!("Zrušiť {queued} polož")),
            "{label}"
        );
        let mut logic = tray_logic::TrayLogic::new();
        let mut tray = FakeTray::new(vec![TrayEvent::MenuItem(label)]);
        assert_eq!(logic.on_events(&mut tray), [TrayAction::CancelQueue]);
    }

    let mut rig = rig();
    let ctrl = egui::Modifiers {
        ctrl: true,
        command: true,
        ..egui::Modifiers::NONE
    };
    rig.press(egui::Key::Space, ctrl);
    rig.press(egui::Key::ArrowDown, egui::Modifiers::NONE);
    let texts = rig.press(egui::Key::Space, ctrl);
    assert!(texts.iter().any(|t| t == "2 vybrané"), "{texts:?}");
    let texts = rig.press(egui::Key::Delete, egui::Modifiers::NONE);
    assert!(texts.iter().any(|t| t == "Zmazať 2 záznamy?"), "{texts:?}");

    let request = transfer_panel::Request::Export {
        path: "history.zip".to_string(),
        history: true,
        permanents: transfer_panel::Permanents::All,
        settings: false,
        sources: false,
        overwrite: false,
    };
    {
        let mut config = rig.app.config().lock().unwrap();
        config.tab = "databases".to_string();
        config.transfer.start(request.clone(), Instant::now());
    }
    rig.events
        .send(UiEvent::Transfer(
            request,
            Ok(json!({
                "history": 1, "permanents": 0, "groups": {"count": 0},
                "skipped": {"deleted": 2}
            })),
        ))
        .unwrap();
    rig.tray.lock().unwrap().push(TrayAction::OpenConfig);
    rig.paint(WindowKind::Popup);
    let texts = rig.paint(WindowKind::Settings);
    assert!(texts.iter().any(|t| t.ends_with("2 zmazané")), "{texts:?}");
}
