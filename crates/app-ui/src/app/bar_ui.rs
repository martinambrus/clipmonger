//! The clipboard bar: what it does with the daemon's news, its clicks and
//! its drawing. The model is [`crate::bar::Bar`].

use std::time::Instant;

use uuid::Uuid;

use super::{now_ms, thumbnail_ui, PopupApp};
use crate::bar::{Bar, Settings, Window};
use crate::bar_layout::{Layout, Spot};
use crate::config_model::ConfigDoc;
use crate::ipc_bridge::{UiCmd, UiEvent};
use crate::macro_text::visible;
use crate::popup::CompactRow;
use crate::runner::App as _;
use crate::shell::Event;
use crate::strings;

/// Starts a thumbnail worker.
type StartWorker = Box<dyn FnOnce() -> Option<crate::thumbnail_worker::Worker>>;

/// The bar's part of the application.
pub(super) struct BarUi {
    pub(super) model: Bar,
    thumbs: Option<thumbnail_ui::Thumbnails>,
    /// Used the first time the bar is on: a bar that is off costs no thread.
    start_thumbs: Option<StartWorker>,
    /// Where the runner put it, which says how large the chips are.
    layout: Layout,
    /// The width the buttons' words need, as last drawn.
    button: f32,
}

impl BarUi {
    pub(super) fn new(available: bool) -> Self {
        Self {
            model: Bar::new(available),
            thumbs: None,
            start_thumbs: None,
            layout: Layout::default(),
            button: 0.0,
        }
    }
}

/// What a click in the bar asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Click {
    Clip(Uuid),
    Pause,
    Open,
}

impl BarUi {
    /// Drop the pictures of clips the bar holds.
    pub(super) fn reset_thumbs(&mut self) {
        if let Some(thumbs) = &mut self.thumbs {
            thumbs.reset();
        }
    }
}

impl PopupApp {
    /// Pictures in the bar come from a cache of its own: the popup's one
    /// belongs to the popup's window.
    pub fn attach_bar_thumbnails(
        &mut self,
        start: impl FnOnce() -> Option<crate::thumbnail_worker::Worker> + 'static,
    ) {
        self.bar.start_thumbs = Some(Box::new(start));
    }

    pub(super) fn bar_click(&mut self, click: Click) {
        match click {
            Click::Clip(id) => {
                let picked_ms = now_ms();
                // With the popup open the foreground window is the popup
                // itself, so the pick goes its way: hide, then paste.
                if self.shell.desired().popup_open {
                    self.feed(Event::Pick { id, picked_ms });
                } else {
                    self.send(UiCmd::BarPaste(id, picked_ms));
                }
            }
            Click::Pause => {
                // As the tray's item: a choice by hand ends the hour's pause.
                self.pause_deadline = None;
                self.send(UiCmd::MonitorSet(!self.paused));
            }
            Click::Open => {
                (self.allow_foreground)();
                self.send(UiCmd::BarOpen);
            }
        }
    }

    /// The bar's share of an event of the daemon, before the popup's own.
    /// True when the event is the bar's alone.
    pub(super) fn bar_bridge(&mut self, event: &UiEvent) -> bool {
        let bar = &mut self.bar.model;
        match event {
            UiEvent::BarRows(outcome) => bar.answered(outcome.clone()),
            UiEvent::BarPasted(notice) => {
                bar.refresh();
                if let Some(notice) = notice {
                    bar.fail(notice.clone(), Instant::now());
                    self.balloon(notice);
                }
            }
            UiEvent::BarFailed(message) => bar.fail(
                strings::paste_refusal(message).unwrap_or_else(|| message.clone()),
                Instant::now(),
            ),
            UiEvent::BarOpened => {}
            UiEvent::Disconnected => {
                // The status call finds out whether it is still there.
                if bar.on() {
                    self.send(UiCmd::Status);
                }
            }
            UiEvent::Config(body) | UiEvent::RestoredConfig(body) => {
                let doc = ConfigDoc::from_snapshot(body);
                bar.configure(Settings::from_doc(&doc));
                return false;
            }
            UiEvent::HistoryChanged | UiEvent::PasteDone(_) | UiEvent::PasteNotice(_) => {
                bar.refresh();
                return false;
            }
            UiEvent::Deleted(id) => {
                self.bar_forget(&[*id]);
                return false;
            }
            UiEvent::DeletedMany(ids) => {
                self.bar_forget(ids);
                return false;
            }
            UiEvent::Status(_) => {
                bar.online();
                return false;
            }
            UiEvent::Offline(_) => {
                bar.offline();
                return false;
            }
            _ => return false,
        }
        true
    }

    fn bar_forget(&mut self, ids: &[Uuid]) {
        self.bar.model.forget(ids);
        if let Some(thumbs) = &mut self.bar.thumbs {
            thumbs.reset();
        }
    }

    /// Send the read the bar waits for.
    pub(super) fn bar_poll(&mut self) {
        if let Some(cmd) = self.bar.model.command() {
            self.send(cmd);
        }
    }

    /// A pass of the bar's window, shown or not.
    pub(super) fn bar_logic(&mut self, ctx: &egui::Context) {
        // Passes run only while the window exists, that is while the bar is on.
        if let Some(start) = self.bar.start_thumbs.take() {
            self.bar.thumbs = start().map(thumbnail_ui::Thumbnails::new);
        }
        if let Some(thumbs) = &mut self.bar.thumbs {
            thumbs.context(ctx);
            thumbs.drain();
        }
        self.bar.model.expire(Instant::now());
    }

    pub(super) fn bar_window(&self) -> Option<Window> {
        let model = &self.bar.model;
        if !model.shown() {
            return None;
        }
        let settings = model.settings();
        Some(Window {
            chips: model.rows().len().min(settings.items),
            edge: settings.edge,
            monitor: settings.monitor.clone(),
            opacity: settings.opacity,
            font_scale: self.config.lock().map_or(1.0, |config| config.font_scale),
            protect: self.hide_popup_from_capture(),
            paused: self.paused,
            button: self.bar.button,
            revision: model.revision(),
        })
    }

    pub(super) fn set_bar_layout(&mut self, layout: Layout) {
        self.bar.layout = layout;
    }

    /// The bar's contents, at the spots of its layout.
    pub(super) fn render_bar(&mut self, ui: &mut egui::Ui) {
        let words = button_width(ui);
        if (words - self.bar.button).abs() > 0.5 {
            // The runner makes room for them before the next pass.
            self.bar.button = words;
            ui.ctx().request_repaint();
        }
        let layout = self.bar.layout;
        let mut click = None;
        let mut demand = Vec::new();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ui.visuals().panel_fill))
            .show(ui, |ui| {
                let origin = ui.max_rect().min.to_vec2();
                let at = |[x, y, w, h]: Spot| {
                    egui::Rect::from_min_size(egui::pos2(x, y) + origin, egui::vec2(w, h))
                };
                if let Some(message) = self.bar.model.message() {
                    // Over the chips, or over the whole bar when it has none.
                    let rect = if layout.chips == 0 {
                        ui.max_rect()
                    } else {
                        at(layout.chip_spot(0)).union(at(layout.chip_spot(layout.chips - 1)))
                    };
                    let color = ui.visuals().error_fg_color;
                    ui.put(
                        rect,
                        egui::Label::new(egui::RichText::new(visible(message)).color(color))
                            .truncate()
                            .show_tooltip_when_elided(false),
                    );
                    if layout.chips == 0 {
                        return;
                    }
                } else {
                    let thumbs = &mut self.bar.thumbs;
                    for (index, row) in self.bar.model.rows().iter().take(layout.chips).enumerate()
                    {
                        let rect = at(layout.chip_spot(index));
                        if chip(ui, rect, row, thumbs.as_mut(), &mut demand) {
                            click = Some(Click::Clip(row.id));
                        }
                    }
                }
                let pause = strings::text(if self.paused {
                    "bar.resume"
                } else {
                    "bar.pause"
                });
                if ui
                    .put(at(layout.pause_spot()), egui::Button::new(pause).truncate())
                    .clicked()
                {
                    click = Some(Click::Pause);
                }
                let open = egui::Button::new(strings::text("bar.open")).truncate();
                if ui.put(at(layout.open_spot()), open).clicked() {
                    click = Some(Click::Open);
                }
            });
        if let Some(thumbs) = &mut self.bar.thumbs {
            thumbs.update(ui.ctx(), demand);
        }
        if let Some(click) = click {
            self.bar_click(click);
        }
    }
}

/// The width the longest of the buttons' words needs. Pause and Resume both
/// count, so that the bar keeps its size when recording stops and starts.
fn button_width(ui: &mut egui::Ui) -> f32 {
    let mut unseen = ui.new_child(egui::UiBuilder::new().sizing_pass().invisible());
    ["bar.pause", "bar.resume", "bar.open"]
        .into_iter()
        .map(|word| {
            let button =
                egui::Button::new(strings::text(word)).wrap_mode(egui::TextWrapMode::Extend);
            unseen.add(button).rect.width()
        })
        .fold(0.0, f32::max)
        .ceil()
}

/// One clip: its picture if it has one, and its label on one line.
fn chip(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    row: &CompactRow,
    thumbs: Option<&mut thumbnail_ui::Thumbnails>,
    demand: &mut Vec<crate::thumbnail_worker::Key>,
) -> bool {
    let label = row.display_label(80, 1).0;
    let response = ui.push_id(row.id, |ui| ui.put(rect, egui::Button::new("")));
    let response = response.inner;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &label));
    let inside = egui::UiBuilder::new()
        .id_salt(("bar_chip", row.id))
        .max_rect(rect.shrink2(egui::vec2(4.0, 0.0)))
        .layout(egui::Layout::left_to_right(egui::Align::Center));
    ui.scope_builder(inside, |ui| {
        ui.shrink_clip_rect(rect);
        if row.thumbnail_hash.is_some() || row.kind == clipmonger_core::store::CompactKind::Image {
            if let Some(thumbs) = thumbs {
                thumbs.slot(ui, row.id, row.thumbnail_hash.as_deref(), demand);
            }
        }
        ui.add(
            // The button's text colour: a plain label is dimmer than its
            // neighbours.
            egui::Label::new(
                egui::RichText::new(label.as_str())
                    .color(ui.visuals().widgets.inactive.text_color()),
            )
            .truncate()
            .selectable(false)
            .show_tooltip_when_elided(false),
        );
    });
    response.clicked()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;

    use clipmonger_ipc::proto::methods::ShowPopupEvent;
    use clipmonger_ipc::proto::IpcError;
    use serde_json::json;

    use super::*;
    use crate::app::{AppParts, STATUS_PERIOD};
    use crate::runner::WindowKind;
    use crate::tray_logic::TrayAction;

    struct Rig {
        app: PopupApp,
        cmds: mpsc::Receiver<UiCmd>,
        events: mpsc::Sender<UiEvent>,
        ctx: egui::Context,
    }

    impl Rig {
        fn new() -> Self {
            let (cmds_tx, cmds) = mpsc::channel();
            let (events, events_rx) = mpsc::channel();
            let mut app = PopupApp::new(AppParts {
                profile: PathBuf::from("bar-rig"),
                cmds: cmds_tx,
                events: events_rx,
                tray: Box::new(|_, _| Vec::new()),
                hold: None,
                open: false,
                status_period: STATUS_PERIOD,
                trace: None,
                allow_foreground: Box::new(|| {}),
            });
            app.bar = BarUi::new(true);
            Self {
                app,
                cmds,
                events,
                ctx: egui::Context::default(),
            }
        }

        /// Deliver `event` through a popup pass and return what was sent.
        fn deliver(&mut self, event: UiEvent) -> Vec<UiCmd> {
            self.events.send(event).unwrap();
            let Self { app, ctx, .. } = self;
            let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| {
                app.logic(ctx, WindowKind::Popup);
            });
            self.sent()
        }

        fn sent(&mut self) -> Vec<UiCmd> {
            self.cmds.try_iter().collect()
        }

        /// A bar turned on and holding clips 1 and 2.
        fn loaded() -> Self {
            let mut rig = Self::new();
            rig.sent();
            let sent = rig.deliver(config(true));
            assert!(
                sent.iter().any(is_read),
                "config turns the bar on: {sent:?}"
            );
            rig.deliver(rows(&[1, 2]));
            rig
        }
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn a_bar_turned_off_and_on_keeps_theme_and_font_scale() {
        let mut rig = Rig::loaded();
        {
            let mut config = rig.app.config.lock().unwrap();
            config.theme = crate::theme::ThemeMode::Light;
            config.font_scale = 1.5;
        }
        // The window of a bar turned on again has a new context.
        for shown in ["first", "again"] {
            let ctx = egui::Context::default();
            let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| {
                rig.app.logic(ctx, WindowKind::Bar);
            });
            // The font scale counts from the next drawing on.
            let mut drawn = ctx.run_ui(egui::RawInput::default(), |_| {});
            drawn.textures_delta.clear();
            assert_eq!(ctx.theme(), egui::Theme::Light, "{shown}");
            assert!((ctx.zoom_factor() - 1.5).abs() < 0.01, "{shown}");
        }
    }

    fn config(enabled: bool) -> UiEvent {
        UiEvent::Config(json!({"config": {"bar": {"enabled": enabled, "items": 3,
            "edge": "bottom", "monitor": "", "opacity": 100}}}))
    }

    fn rows(ids: &[u128]) -> UiEvent {
        let rows: Vec<_> = ids
            .iter()
            .map(|n| {
                json!({"id": id(*n).to_string(), "pinned": false, "last_used_ms": 1,
                    "preview": "x", "preview_truncated": false, "kind": "text",
                    "thumbnail_hash": null})
            })
            .collect();
        UiEvent::BarRows(Ok(json!({ "rows": rows })))
    }

    fn is_read(cmd: &UiCmd) -> bool {
        matches!(cmd, UiCmd::BarRows { .. })
    }

    fn shown(rig: &Rig) -> Vec<Uuid> {
        rig.app.bar.model.rows().iter().map(|row| row.id).collect()
    }

    #[test]
    fn a_bar_that_is_off_is_neither_read_nor_shown() {
        let mut rig = Rig::new();
        rig.sent();
        for event in [
            config(false),
            UiEvent::HistoryChanged,
            UiEvent::Disconnected,
        ] {
            let sent = rig.deliver(event);
            assert!(!sent.iter().any(is_read), "{sent:?}");
        }
        assert!(rig.app.bar().is_none());
    }

    #[test]
    fn a_bar_that_is_on_is_wanted_once_it_has_read() {
        let mut rig = Rig::loaded();
        let window = rig.app.bar().expect("shown");
        assert_eq!(window.chips, 2);
        rig.deliver(config(false));
        assert!(rig.app.bar().is_none());
    }

    #[test]
    fn a_change_of_the_history_is_read_with_the_popup_closed() {
        let mut rig = Rig::loaded();
        let sent = rig.deliver(UiEvent::HistoryChanged);
        assert!(sent.iter().any(is_read), "{sent:?}");
        rig.deliver(rows(&[1, 2]));
        for event in [
            UiEvent::PasteDone(id(1)),
            UiEvent::PasteNotice("by hand".into()),
            UiEvent::BarPasted(None),
        ] {
            let sent = rig.deliver(event.clone());
            assert!(sent.iter().any(is_read), "{event:?}: {sent:?}");
            rig.deliver(rows(&[1, 2]));
        }
        rig.deliver(UiEvent::DeletedMany(vec![id(1)]));
        assert_eq!(shown(&rig), [id(2)]);
    }

    #[test]
    fn a_lost_service_hides_the_bar() {
        let mut rig = Rig::loaded();
        let sent = rig.deliver(UiEvent::Disconnected);
        assert!(sent.contains(&UiCmd::Status), "{sent:?}");
        rig.deliver(UiEvent::Offline("gone".into()));
        assert!(rig.app.bar().is_none());
        assert_eq!(shown(&rig), Vec::<Uuid>::new());
        let sent = rig.deliver(UiEvent::Status(json!({})));
        assert!(sent.iter().any(is_read), "{sent:?}");
    }

    #[test]
    fn a_click_with_the_popup_closed_pastes_with_no_target() {
        let mut rig = Rig::loaded();
        rig.app.bar_click(Click::Clip(id(2)));
        let sent = rig.sent();
        assert!(
            matches!(sent[..], [UiCmd::BarPaste(clip, _)] if clip == id(2)),
            "{sent:?}"
        );
        // A failure is said in the bar; no popup opens to take the focus.
        rig.deliver(UiEvent::BarFailed("refused".into()));
        assert!(!rig.app.shell.desired().popup_open);
        assert_eq!(rig.app.bar.model.message(), Some("refused"));
    }

    #[test]
    fn bar_paste_refusals_use_the_catalog_without_opening_the_popup() {
        let mut rig = Rig::loaded();
        for id in [
            "paste.macos_secure_input",
            "paste.macos_secure_clipboard",
            "paste.macos_accessibility_clipboard",
            "paste.macos_accessibility",
        ] {
            for message in [
                strings::english(id).to_string(),
                format!("paste.execute: denied: {}", strings::english(id)),
            ] {
                rig.deliver(UiEvent::BarFailed(message));
                assert_eq!(rig.app.bar.model.message(), Some(strings::text(id)));
                assert!(!rig.app.shell.desired().popup_open);
            }
        }
        rig.deliver(UiEvent::BarFailed("unknown diagnostic".into()));
        assert_eq!(rig.app.bar.model.message(), Some("unknown diagnostic"));
    }

    #[test]
    fn a_click_with_the_popup_open_is_the_popups_own_pick() {
        let mut rig = Rig::loaded();
        rig.deliver(UiEvent::ShowPopup(ShowPopupEvent {
            source: "request".to_string(),
            target: Some(77),
            ..ShowPopupEvent::default()
        }));
        assert!(rig.app.shell.desired().popup_open);
        rig.app.bar_click(Click::Clip(id(2)));
        assert!(!rig.app.shell.desired().popup_open);
        let sent = rig.sent();
        assert!(
            sent.iter().any(|cmd| matches!(cmd,
                UiCmd::PasteClipTo(clip, Some(77), ..) if *clip == id(2))),
            "{sent:?}"
        );
        assert!(!sent.iter().any(|cmd| matches!(cmd, UiCmd::BarPaste(..))));
    }

    #[test]
    fn pause_sends_the_state_its_label_names_and_drops_the_hours_end() {
        let mut rig = Rig::loaded();
        rig.app.bar_click(Click::Pause);
        assert_eq!(rig.sent(), [UiCmd::MonitorSet(true)]);
        rig.app.on_tray(&TrayAction::PauseFor1h);
        rig.sent();
        rig.deliver(UiEvent::MonitorPaused(true));
        assert!(rig.app.pause_deadline.is_some());
        rig.app.bar_click(Click::Pause);
        assert_eq!(rig.sent(), [UiCmd::MonitorSet(false)]);
        assert!(rig.app.pause_deadline.is_none());
    }

    /// The texts that had to be cut, after placing and drawing the bar as the
    /// runner does: placed, drawn, then placed again for what drawing found.
    fn cut_off(rig: &mut Rig, ctx: &egui::Context) -> Vec<String> {
        fn elided(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) if text.galley.elided => {
                    out.push(text.galley.job.text.clone());
                }
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| elided(shape, out)),
                _ => {}
            }
        }
        let area = crate::placement::Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let mut cut = Vec::new();
        for _ in 0..3 {
            let window = rig.app.bar().expect("shown");
            let layout =
                crate::bar_layout::layout(window.edge, window.chips, window.button, area, 1.0);
            rig.app.place_bar(layout);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| rig.app.render_bar(ui));
            output.textures_delta.clear();
            cut.clear();
            for clipped in &output.shapes {
                elided(&clipped.shape, &mut cut);
            }
        }
        cut
    }

    #[test]
    fn a_buttons_word_is_never_cut_off() {
        let mut rig = Rig::loaded();
        let ctx = egui::Context::default();
        // Words wider than the usual button, as a translation can have them.
        ctx.all_styles_mut(|style| {
            for font in style.text_styles.values_mut() {
                font.size = 36.0;
            }
        });
        assert_eq!(cut_off(&mut rig, &ctx), Vec::<String>::new());
    }

    #[test]
    fn the_bar_stays_out_of_screen_captures_when_the_popup_does() {
        let mut rig = Rig::loaded();
        assert!(!rig.app.bar().expect("shown").protect);
        rig.deliver(UiEvent::Config(json!({"config": {
            "bar": {"enabled": true, "items": 3, "edge": "bottom", "monitor": "",
                "opacity": 100},
            "popup": {"hide_from_capture": true}}})));
        assert!(rig.app.bar().expect("shown").protect);
    }

    #[test]
    fn open_asks_for_the_popup_over_the_window_in_front() {
        let mut rig = Rig::loaded();
        rig.app.bar_click(Click::Open);
        assert_eq!(rig.sent(), [UiCmd::BarOpen]);
        rig.deliver(UiEvent::BarFailed(IpcError::new("x", "no".into()).message));
        assert_eq!(rig.app.bar.model.message(), Some("no"));
    }
}
