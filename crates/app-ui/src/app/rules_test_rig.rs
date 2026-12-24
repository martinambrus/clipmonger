//! A headless Settings window: what it draws, and pointer and key input.
use std::sync::{mpsc, Arc, Mutex};

use serde_json::{json, Value};

use super::{render_config_viewport, ConfigWindowState};
use crate::config_model::ConfigDoc;
use crate::ipc_bridge::UiCmd;

pub(super) struct Window {
    pub ctx: egui::Context,
    pub state: Arc<Mutex<ConfigWindowState>>,
    pub cmds: mpsc::Sender<UiCmd>,
    pub sent: mpsc::Receiver<UiCmd>,
}

impl Window {
    /// The Privacy tab over a `config.get` reply.
    #[allow(clippy::needless_pass_by_value)] // Callers pass `json!` literals.
    pub fn privacy(privacy: Value) -> Self {
        let mut state = ConfigWindowState::new("rules-rig".into());
        state.tab = "Privacy".into();
        state.doc = Some(ConfigDoc::from_snapshot(
            &json!({"config": {"privacy": privacy}}),
        ));
        Self::over(Arc::new(Mutex::new(state)))
    }

    pub fn over(state: Arc<Mutex<ConfigWindowState>>) -> Self {
        let (cmds, sent) = mpsc::channel();
        Self {
            ctx: egui::Context::default(),
            state,
            cmds,
            sent,
        }
    }

    /// One pass; returns every text drawn with its centre, top to bottom.
    pub fn frame(&self, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
        // Tall enough that nothing is scrolled out of sight.
        self.frame_in(6000.0, events)
    }

    /// One pass of a window `height` points high.
    pub fn frame_in(&self, height: f32, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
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
                egui::vec2(900.0, height),
            )),
            events,
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, |ui| {
            render_config_viewport(ui, &self.state, &self.cmds);
        });
        output.textures_delta.clear();
        let mut texts = Vec::new();
        output
            .shapes
            .iter()
            .for_each(|s| walk(&s.shape, &mut texts));
        texts
    }

    pub fn texts(&self) -> Vec<String> {
        self.frame(Vec::new());
        self.frame(Vec::new())
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    pub fn shows(&self, part: &str) -> bool {
        self.texts().iter().any(|text| text.contains(part))
    }

    /// Where the `nth` text equal to `label` is drawn.
    pub fn find(&self, label: &str, nth: usize) -> egui::Pos2 {
        self.frame(Vec::new());
        let texts = self.frame(Vec::new());
        texts
            .iter()
            .filter(|(text, _)| text == label)
            .nth(nth)
            .unwrap_or_else(|| panic!("no {label:?} #{nth} in {texts:#?}"))
            .1
    }

    pub fn click(&self, label: &str, nth: usize) {
        let at = self.find(label, nth);
        for pressed in [true, false] {
            self.frame(vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        self.frame(Vec::new());
    }

    pub fn type_text(&self, text: &str) {
        self.frame(vec![egui::Event::Text(text.into())]);
        self.frame(Vec::new());
    }

    pub fn dirty(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        state.doc.as_ref().unwrap().dirty_keys()
    }

    pub fn staged_rules(&self) -> Option<Value> {
        let state = self.state.lock().unwrap();
        state.doc.as_ref().unwrap().staged("privacy.rules").cloned()
    }

    /// Press Apply and return what `config.set` would carry.
    pub fn apply(&self) -> Vec<(String, Value)> {
        self.click("Apply", 0);
        self.sent
            .try_iter()
            .filter_map(|cmd| match cmd {
                UiCmd::ConfigSet(key, value) => Some((key, value)),
                _ => None,
            })
            .collect()
    }
}
