//! The QR menu's asynchronous lookup and the popup's QR panel.

use clipmonger_core::store::CompactKind;
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;
use uuid::Uuid;

use super::{HotkeyCycle, PopupApp};
use crate::{ipc_bridge::UiCmd, placement, popup, qr, strings};

#[derive(Default)]
pub(super) struct QrState {
    generation: u64,
    lookup: Option<Lookup>,
    menu_seen: bool,
    escape_closed: bool,
    view: Option<View>,
}

struct Lookup {
    id: Uuid,
    tag: u64,
    text: Option<Result<Text, IpcError>>,
}

enum Text {
    Missing,
    /// The running service predates plain-text lookups.
    DaemonOld,
    TooLong,
    Ready(String),
}

impl Text {
    fn from_reply(body: &Value) -> Self {
        if body
            .get("plain_text_len")
            .and_then(Value::as_u64)
            .is_some_and(|len| len > qr::MAX_BYTES as u64)
        {
            return Self::TooLong;
        }
        match body.get("plain_text") {
            Some(text) => text
                .as_str()
                .map_or(Self::Missing, |text| Self::Ready(text.to_string())),
            // A current service always answers for a clip it still has.
            None if body.get("clip").is_some_and(|clip| !clip.is_null()) => Self::DaemonOld,
            None => Self::Missing,
        }
    }
}

struct View {
    caption: String,
    grid: qr::Grid,
}

impl QrState {
    /// The menu lookup also identifies mixed clips and file lists for paste actions.
    pub(super) fn text_available(&self, id: Uuid) -> bool {
        self.lookup.as_ref().is_some_and(|lookup| {
            lookup.id == id
                && match &lookup.text {
                    Some(Ok(Text::Ready(text))) => !text.is_empty(),
                    Some(Ok(Text::TooLong)) => true,
                    _ => false,
                }
        })
    }

    /// Why Paste as is unavailable for `id`, from the same lookup.
    pub(super) fn paste_refusal(&self, id: Uuid) -> Option<&'static str> {
        (!self.text_available(id)).then(|| self.refusal()).flatten()
    }

    pub(super) fn visible(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn clear(&mut self) {
        self.lookup = None;
        self.view = None;
        self.menu_seen = false;
        self.escape_closed = false;
    }

    /// One held Escape closes the QR view once; a fresh press may dismiss the list.
    pub(super) fn ignore_escape_repeat(&mut self, event: &egui::Event) -> bool {
        if let egui::Event::Key {
            key: egui::Key::Escape,
            pressed,
            repeat,
            ..
        } = event
        {
            if !pressed || !repeat {
                self.escape_closed = false;
            } else {
                return self.escape_closed;
            }
        }
        false
    }

    /// Another view closed on Escape: ignore its repeats too.
    pub(super) fn hold_escape(&mut self) {
        self.escape_closed = true;
    }

    pub(super) fn begin_frame(&mut self) {
        if !self.menu_seen && !self.visible() {
            self.lookup = None;
        }
        self.menu_seen = false;
    }

    pub(super) fn reply(&mut self, id: Uuid, tag: u64, outcome: Result<Value, IpcError>) {
        if let Some(lookup) = &mut self.lookup {
            if lookup.id == id && lookup.tag == tag {
                lookup.text = Some(match outcome {
                    // Only text too large to send overflows a reply frame.
                    Err(error) if error.code == "oversize" => Ok(Text::TooLong),
                    outcome => outcome.map(|body| Text::from_reply(&body)),
                });
            }
        }
    }

    /// Why the lookup for the open menu offers no QR code.
    fn refusal(&self) -> Option<&'static str> {
        match self.lookup.as_ref().and_then(|lookup| lookup.text.as_ref()) {
            None => Some("popup.qr_loading"),
            Some(Err(_)) => Some("popup.qr_error"),
            Some(Ok(Text::Missing)) => Some("popup.qr_no_text"),
            Some(Ok(Text::DaemonOld)) => Some("popup.qr_daemon_old"),
            Some(Ok(Text::TooLong)) => Some("popup.qr_too_long"),
            Some(Ok(Text::Ready(text))) if text.is_empty() => Some("popup.qr_no_text"),
            Some(Ok(Text::Ready(text))) if text.len() > qr::MAX_BYTES => Some("popup.qr_too_long"),
            Some(Ok(Text::Ready(_))) => None,
        }
    }

    /// Keep a three-pixel module readable even when the list started small.
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn fit(&self, ppp: f32) -> Option<(f32, f32)> {
        self.view.as_ref().map(|view| {
            let side = ((view.grid.width + 2 * qr::QUIET_ZONE) * 3) as f32 / ppp;
            (side + 20.0, side + 100.0)
        })
    }
}

/// Whether a history row's formats rule out any text to fetch.
pub(super) fn formats_lack_text(formats: &[String]) -> bool {
    !formats.is_empty()
        && !formats
            .iter()
            .any(|mime| mime.trim().to_ascii_lowercase().starts_with("text/"))
}

/// A compact row carries no formats: a picture with no preview holds neither
/// text nor file names.
pub(super) fn picture_only(row: &popup::CompactRow) -> bool {
    row.kind == CompactKind::Image && row.preview.is_empty()
}

/// The QR panel may need more width than the list's monitor-share cap.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(super) fn popup_size(work: placement::Rect, scale: f32, fit: (f32, f32)) -> (i32, i32) {
    (
        (fit.0 * scale).ceil().min(work.w as f32) as i32,
        (fit.1 * scale).ceil().min(work.h as f32) as i32,
    )
}

impl PopupApp {
    /// A menu fetches once and keeps the button disabled until its answer.
    pub(super) fn qr_menu_item(&mut self, ui: &mut egui::Ui, id: Uuid, no_text: bool) -> bool {
        self.qr.menu_seen = true;
        if self.qr.lookup.as_ref().is_none_or(|lookup| lookup.id != id) {
            self.qr.generation = self.qr.generation.wrapping_add(1);
            let tag = self.qr.generation;
            self.qr.lookup = Some(Lookup {
                id,
                tag,
                text: None,
            });
            if no_text {
                if let Some(lookup) = &mut self.qr.lookup {
                    lookup.text = Some(Ok(Text::Missing));
                }
            } else {
                self.send(UiCmd::QrText(id, tag));
            }
        }
        let reason = self.qr.refusal();
        let button = ui.add_enabled(
            reason.is_none(),
            egui::Button::new(strings::text("popup.show_qr")),
        );
        let clicked = self.menu.entry("popup.show_qr", &button);
        if let Some(reason) = reason {
            button.on_disabled_hover_text(strings::text(reason));
        }
        if clicked {
            ui.close();
        }
        clicked
    }

    pub(super) fn open_qr(&mut self) {
        let Some(Ok(Text::Ready(text))) = self
            .qr
            .lookup
            .as_ref()
            .and_then(|lookup| lookup.text.as_ref())
        else {
            return;
        };
        if let Ok(grid) = qr::encode(text) {
            self.qr.view = Some(View {
                caption: text.lines().next().unwrap_or_default().to_string(),
                grid,
            });
            self.cycle = HotkeyCycle::Off;
            self.focus_search = false;
            if let Some(thumbs) = &mut self.thumbnails {
                thumbs.revoke_visibility();
            }
        }
    }

    pub(super) fn render_qr(&mut self, ui: &mut egui::Ui) {
        self.grow_popup(ui.ctx());
        let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
        let mut close = escape;
        ui.horizontal(|ui| {
            ui.strong(strings::text("popup.qr_title"));
            close |= ui.button(strings::text("popup.qr_close")).clicked();
        });
        if let Some(view) = &self.qr.view {
            ui.add(egui::Label::new(&view.caption).truncate());
            paint_grid(ui, &view.grid);
        }
        if close {
            self.qr.clear();
            self.restore_popup(ui.ctx());
            self.qr.escape_closed = escape;
            self.focus_search = true;
        }
    }
}

/// Align both the white border and every module edge to physical pixels.
#[allow(clippy::cast_precision_loss)]
fn paint_grid(ui: &mut egui::Ui, grid: &qr::Grid) {
    let ppp = ui.ctx().pixels_per_point();
    let available = ui.available_size();
    // Leave room to round the origin up to the next physical pixel.
    let room = available.x.min(available.y) - 2.0 / ppp;
    let Some(pixels) = qr::module_pixels(grid.width, room, ppp) else {
        ui.label(strings::text("popup.qr_small"));
        return;
    };
    let module = pixels as f32 / ppp;
    let side = (grid.width + 2 * qr::QUIET_ZONE) as f32 * module;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let origin = egui::pos2(
        (rect.left() * ppp).ceil() / ppp,
        (rect.top() * ppp).ceil() / ppp,
    );
    ui.painter().rect_filled(
        egui::Rect::from_min_size(origin, egui::vec2(side, side)),
        0.0,
        egui::Color32::WHITE,
    );
    for (index, dark) in grid.modules.iter().enumerate() {
        if *dark {
            let x = (index % grid.width + qr::QUIET_ZONE) as f32 * module;
            let y = (index / grid.width + qr::QUIET_ZONE) as f32 * module;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(origin + egui::vec2(x, y), egui::vec2(module, module)),
                0.0,
                egui::Color32::BLACK,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_open_disarms_a_held_cycle_and_release_cannot_paste() {
        use super::super::tests::{cycle_rig, pass};
        let mut app = cycle_rig();
        let ctx = egui::Context::default();
        app.cycle_down();
        pass(&mut app, &ctx, true);
        assert_eq!(app.cycle, HotkeyCycle::Armed { seen_held: true });
        app.qr.lookup = Some(Lookup {
            id: Uuid::from_u128(1),
            tag: 1,
            text: Some(Ok(Text::Ready("hello".to_string()))),
        });
        app.open_qr();
        assert!(app.qr.visible());
        assert_eq!(app.cycle, HotkeyCycle::Off);
        pass(&mut app, &ctx, false);
        assert!(app.shell.desired().popup_open);
        // A stale armed state must also be disarmed by the release watcher.
        app.cycle = HotkeyCycle::Armed { seen_held: true };
        pass(&mut app, &ctx, false);
        assert_eq!(app.cycle, HotkeyCycle::Off);
        assert!(app.shell.desired().popup_open);
    }

    #[test]
    fn qr_painter_keeps_four_white_modules_and_integral_physical_edges() {
        let grid = qr::encode("https://example.com/qr").unwrap();
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(scale);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.3, 0.2),
                    egui::vec2(400.0, 400.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| paint_grid(ui, &grid));
            });
            output.textures_delta.clear();
            let rectangles: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if rect.fill == egui::Color32::WHITE
                            || rect.fill == egui::Color32::BLACK =>
                    {
                        Some(rect)
                    }
                    _ => None,
                })
                .collect();
            let white = rectangles
                .iter()
                .find(|rect| rect.fill == egui::Color32::WHITE)
                .unwrap()
                .rect;
            let dark: Vec<_> = rectangles
                .iter()
                .filter(|rect| rect.fill == egui::Color32::BLACK)
                .collect();
            assert_ne!(dark.len(), 0);
            let module = dark[0].rect.width();
            assert!(module * scale >= 3.0);
            for rect in &rectangles {
                for edge in [
                    rect.rect.left(),
                    rect.rect.right(),
                    rect.rect.top(),
                    rect.rect.bottom(),
                ] {
                    let physical = edge * scale;
                    assert!(
                        (physical - physical.round()).abs() < 0.001,
                        "{scale}: {physical}"
                    );
                }
                assert!(white.contains_rect(rect.rect));
            }
            for rect in dark {
                assert!(white.shrink(4.0 * module - 0.001).contains_rect(rect.rect));
            }
        }
    }
}
