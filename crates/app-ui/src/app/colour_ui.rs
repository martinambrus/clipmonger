//! Colour previews share the text row's height and never alter its contents.

use clipmonger_core::{model::Clip, store::CompactKind};

use crate::{colour, popup};

pub(super) fn compact_colour(row: &popup::CompactRow) -> Option<[u8; 4]> {
    // Permanent search previews are names. A capped history preview may hide junk.
    if row.group.is_some()
        || row.preview_truncated
        || row.preview.chars().count() >= 200
        || !matches!(row.kind, CompactKind::Text | CompactKind::Html)
    {
        return None;
    }
    colour::parse(&row.preview)
}

pub(super) fn legacy_colour(clip: &Clip) -> Option<[u8; 4]> {
    let complete = if clip.search_text.is_empty() {
        clip.preview.chars().count() < 200
    } else {
        clip.preview == clip.search_text
    };
    if !complete
        || !matches!(
            popup::preview_kind(clip),
            "popup.kind_text" | "popup.kind_html"
        )
    {
        return None;
    }
    colour::parse(&clip.preview)
}

pub(super) fn swatch(ui: &mut egui::Ui, rgba: [u8; 4], text_colour: egui::Color32) {
    let side = ui
        .text_style_height(&egui::TextStyle::Body)
        .min(ui.spacing().interact_size.y);
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    if rgba[3] < 255 {
        for y in 0..4_u8 {
            for x in 0..4_u8 {
                let min = rect.min + egui::vec2(f32::from(x), f32::from(y)) * (side / 4.0);
                let cell = egui::Rect::from_min_size(min, egui::Vec2::splat(side / 4.0));
                let grey = if (x + y) % 2 == 0 { 200 } else { 120 };
                ui.painter()
                    .rect_filled(cell, 0.0, egui::Color32::from_gray(grey));
            }
        }
    }
    ui.painter().rect_filled(
        rect,
        0.0,
        egui::Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]),
    );
    ui.painter().rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(
            1.0 / ui.ctx().pixels_per_point(),
            text_colour.gamma_multiply(0.35),
        ),
        egui::StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_swatch_keeps_row_height_and_draws_alpha_over_checkerboard() {
        for dark in [false, true] {
            let ctx = egui::Context::default();
            ctx.set_visuals(if dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            });
            for alpha in [0, 128, 255] {
                let mut heights = Vec::new();
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    for show in [false, true] {
                        let response = super::super::popup_ui::list_row(ui, false, |ui, colour| {
                            if show {
                                swatch(ui, [255, 0, 0, alpha], colour);
                            }
                            super::super::popup_ui::row_text(ui, "#ff0000", colour);
                        });
                        heights.push(response.rect.height());
                    }
                });
                output.textures_delta.clear();
                assert_eq!(heights[0], heights[1], "dark={dark}, alpha={alpha}");
                let rectangles: Vec<_> = output
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Rect(rect) => Some(rect),
                        _ => None,
                    })
                    .collect();
                for grey in [120, 200] {
                    assert_eq!(
                        rectangles
                            .iter()
                            .filter(|r| r.fill == egui::Color32::from_gray(grey))
                            .count(),
                        if alpha < 255 { 8 } else { 0 },
                        "checkerboard dark={dark}, alpha={alpha}",
                    );
                }
                let border = rectangles
                    .iter()
                    .find(|r| (r.stroke.width - 1.0).abs() < f32::EPSILON)
                    .unwrap();
                assert_eq!(border.rect.width(), border.rect.height());
                assert!(border.stroke.color.a() > 0 && border.stroke.color.a() < 255);
                assert!(rectangles.iter().any(|r| r.rect == border.rect
                    && r.fill == egui::Color32::from_rgba_unmultiplied(255, 0, 0, alpha)));
            }
        }
    }

    #[test]
    fn colour_permanent_names_do_not_stand_in_for_clip_text() {
        let row = popup::CompactRow {
            match_tier: 0,
            id: uuid::Uuid::from_u128(1),
            pinned: false,
            preview: "#ff0000".into(),
            preview_truncated: false,
            kind: CompactKind::Text,
            thumbnail_hash: None,
            title: None,
            last_used_ms: 0,
            facts: clipmonger_core::store::ClipFacts::default(),
            group: Some("Design".into()),
        };
        assert_eq!(compact_colour(&row), None);
    }

    #[test]
    fn colour_tooltips_normalise_opaque_and_alpha_values() {
        assert_eq!(
            crate::strings::colour_value([30, 144, 255, 255]),
            "#1E90FF · rgb(30, 144, 255)"
        );
        assert_eq!(
            crate::strings::colour_value([255, 0, 0, 128]),
            "#FF000080 · rgba(255, 0, 0, 0.5)"
        );
        for (alpha, value) in [(0, "0"), (1, "0"), (64, "0.25"), (254, "1")] {
            assert_eq!(
                crate::strings::colour_value([255, 0, 0, alpha]),
                format!("#FF0000{alpha:02X} · rgba(255, 0, 0, {value})")
            );
        }
    }
}
