//! "Rules for <program>…" in the popup's context menu, both layouts.
use std::sync::{mpsc, Arc};
use std::time::Duration;

use clipmonger_ipc::proto::methods::ShowPopupEvent;
use serde_json::{json, Value};

use super::rules_test_rig::Window;
use super::{AppParts, PopupApp, UiCmd, UiEvent, WindowKind, STATUS_PERIOD};
use crate::runner::App;

const ITEM: &str = "Rules for Firefox…";

struct Popup {
    app: PopupApp,
    ctx: egui::Context,
}

impl Popup {
    /// An open popup with one history clip, copied from `source`.
    fn with_clip(tabs: bool, source: Option<&str>) -> Self {
        let (cmds, sent) = mpsc::channel();
        let (_events_tx, events) = mpsc::channel();
        let mut app = PopupApp::new(AppParts {
            profile: "menu-rig".into(),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: true,
            status_period: STATUS_PERIOD,
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        app = if tabs {
            app.with_tabs_layout()
        } else {
            app.with_sets_layout()
        };
        let tag = std::iter::from_fn(|| sent.recv_timeout(Duration::from_millis(10)).ok())
            .filter_map(|cmd| match cmd {
                UiCmd::CompactHistory(tag) => Some(tag),
                _ => None,
            })
            .last()
            .expect("a history.compact request");
        let row = json!({
            "id": uuid::Uuid::from_u128(1).to_string(), "pinned": false,
            "last_used_ms": 1, "preview": "clip one", "preview_truncated": false,
            "kind": "text", "thumbnail_hash": null, "facts": {"source_app": source}
        });
        let body = json!({
            "owner": tag.params.owner, "generation": tag.params.generation,
            "rows": [row], "cursor": null, "done": true, "bytes_read": 0,
            "candidates": 1, "unpinned_total": 1
        });
        app.on_bridge(UiEvent::CompactHistory(tag, Ok(body)));
        Self {
            app,
            ctx: egui::Context::default(),
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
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
                egui::vec2(800.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(input, |ui| app.ui(ui, WindowKind::Popup));
        output.textures_delta.clear();
        let mut texts = Vec::new();
        output
            .shapes
            .iter()
            .for_each(|s| walk(&s.shape, &mut texts));
        texts
    }

    fn click(&mut self, at: egui::Pos2, button: egui::PointerButton) {
        for pressed in [true, false] {
            self.frame(vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
    }

    /// Open the clip's context menu and return what it then shows.
    fn menu(&mut self) -> Vec<(String, egui::Pos2)> {
        self.frame(Vec::new());
        let row = self
            .frame(Vec::new())
            .into_iter()
            .find(|(text, _)| text.ends_with("clip one"))
            .expect("the clip is drawn")
            .1;
        self.click(row, egui::PointerButton::Secondary);
        self.frame(Vec::new());
        let menu = self.frame(Vec::new());
        let delete = crate::strings::text("popup.delete");
        assert!(menu.iter().any(|(text, _)| text == delete), "{menu:?}");
        menu
    }

    fn pick_rules(&mut self) {
        let at = self
            .menu()
            .into_iter()
            .find(|(text, _)| text == ITEM)
            .expect("the menu offers the rules")
            .1;
        self.click(at, egui::PointerButton::Primary);
    }

    fn reply_config(&mut self, privacy: &Value) {
        self.app
            .on_bridge(UiEvent::Config(json!({"config": {"privacy": privacy}})));
    }

    fn settings(&self) -> Window {
        Window::over(Arc::clone(self.app.config()))
    }
}

#[test]
fn the_menu_opens_privacy_with_a_new_rule_above_the_catch_all() {
    for tabs in [false, true] {
        let mut popup = Popup::with_clip(tabs, Some("Firefox"));
        popup.app.config().lock().unwrap().filter = "hotkey".into();
        popup.pick_rules();
        assert!(popup.app.desired().settings_open, "tabs={tabs}");
        assert!(!popup.app.desired().popup_open, "tabs={tabs}");
        assert!(popup.app.take_settings_raise(), "tabs={tabs}");
        assert!(!popup.app.take_settings_raise(), "one request");
        {
            let config = popup.app.config().lock().unwrap();
            assert_eq!(config.tab, "Privacy");
            assert_eq!(config.filter, "");
        }
        // The first reply: the window had no settings yet.
        popup.reply_config(&json!({"rules": [{"app": "other"}, {"app": "*", "skip": ["rtf"]}]}));
        let settings = popup.settings();
        settings.texts();
        assert_eq!(
            settings.staged_rules(),
            Some(json!([
                {"app": "other"}, {"app": "Firefox"}, {"app": "*", "skip": ["rtf"]},
            ])),
            "tabs={tabs}"
        );
        // Its program field has the keyboard.
        settings.type_text("!");
        assert_eq!(
            settings.staged_rules().unwrap()[1],
            json!({"app": "Firefox!"}),
            "tabs={tabs}"
        );
    }
}

#[test]
fn the_menu_focuses_the_programs_own_rule_and_keeps_unsaved_edits() {
    for tabs in [false, true] {
        let mut popup = Popup::with_clip(tabs, Some("Firefox"));
        popup.reply_config(&json!({
            "strict": false,
            "rules": [{"app": "*", "store": false}, {"app": " firefox", "skip": ["html"]}],
        }));
        popup
            .app
            .config()
            .lock()
            .unwrap()
            .doc
            .as_mut()
            .unwrap()
            .stage("privacy.strict", json!(true))
            .unwrap();
        popup.pick_rules();
        let settings = popup.settings();
        settings.texts();
        assert_eq!(settings.dirty(), vec!["privacy.strict"], "tabs={tabs}");
        settings.type_text("!");
        assert_eq!(
            settings.staged_rules(),
            Some(json!([
                {"app": "*", "store": false}, {"app": " firefox!", "skip": ["html"]},
            ])),
            "tabs={tabs}"
        );
        assert_eq!(settings.dirty(), vec!["privacy.strict", "privacy.rules"]);
    }
}

#[test]
fn a_clip_without_a_source_or_a_permanent_clip_offers_no_rules() {
    for tabs in [false, true] {
        for source in [None, Some("")] {
            let mut popup = Popup::with_clip(tabs, source);
            assert!(
                !popup.menu().iter().any(|(t, _)| t.starts_with("Rules for")),
                "tabs={tabs}, source={source:?}"
            );
        }
        // A permanent clip among the search results has no menu at all.
        let mut popup = Popup::with_clip(tabs, Some("Firefox"));
        let mut rows = popup.app.vm.compact_rows().unwrap().to_vec();
        rows[0].group = Some("Design".into());
        popup.app.vm.set_compact_rows(rows.clone());
        popup.app.sets.reset(true);
        popup.app.sets.extend(rows, false);
        popup.frame(Vec::new());
        let row = popup
            .frame(Vec::new())
            .into_iter()
            .find(|(text, _)| text.ends_with("clip one"))
            .expect("the clip is drawn")
            .1;
        popup.click(row, egui::PointerButton::Secondary);
        popup.frame(Vec::new());
        assert!(
            !popup
                .frame(Vec::new())
                .iter()
                .any(|(t, _)| t.starts_with("Rules for")),
            "tabs={tabs}"
        );
    }
}

/// Open the popup as a hotkey press over program 7 would.
fn press(popup: &mut Popup) {
    popup.app.on_bridge(UiEvent::ShowPopup(ShowPopupEvent {
        source: "hotkey".into(),
        target: Some(7),
        ..ShowPopupEvent::default()
    }));
}

#[test]
fn moving_to_settings_does_not_return_to_the_old_program() {
    let mut popup = Popup::with_clip(true, Some("Firefox"));
    press(&mut popup);
    popup.app.open_program_rules("Firefox".into());
    assert!(!popup.app.desired().popup_open);
    assert_eq!(popup.app.returned_to, None, "program rules");

    let mut popup = Popup::with_clip(true, None);
    press(&mut popup);
    popup.app.open_group_export("Work");
    assert!(!popup.app.desired().popup_open);
    assert_eq!(popup.app.returned_to, None, "group export");

    // A started paste queue closes the popup to paste into that program.
    let mut popup = Popup::with_clip(true, None);
    press(&mut popup);
    popup.app.on_bridge(UiEvent::QueueStarted);
    assert_eq!(popup.app.returned_to, Some(7), "queue started");
}
