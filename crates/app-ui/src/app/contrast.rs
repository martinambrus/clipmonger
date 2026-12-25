//! The high-contrast look: white on black, every text at least 7:1 against
//! what is behind it, also when disabled.

use egui::{Color32, Stroke, Visuals};

pub(super) fn visuals() -> Visuals {
    let mut visuals = Visuals::dark();
    let black = Color32::BLACK;
    let white = Color32::WHITE;
    let outline = Color32::from_gray(160);
    visuals.panel_fill = black;
    visuals.window_fill = black;
    visuals.extreme_bg_color = black;
    visuals.faint_bg_color = Color32::from_gray(20);
    visuals.code_bg_color = Color32::from_gray(20);
    visuals.window_stroke = Stroke::new(1.0, white);
    visuals.weak_text_color = Some(Color32::from_gray(220));
    visuals.hyperlink_color = white;
    visuals.warn_fg_color = Color32::from_rgb(255, 220, 0);
    visuals.error_fg_color = Color32::from_rgb(255, 190, 190);
    // Selection is the inverse of everything else.
    visuals.selection.bg_fill = white;
    visuals.selection.stroke = Stroke::new(2.0, black);
    visuals.text_cursor.stroke.color = white;
    visuals.slider_trailing_fill = true;
    // Higher than egui's, or disabled text would fall under 7:1.
    visuals.disabled_alpha = 0.85;
    let widgets = &mut visuals.widgets;
    // `active` is also how the keyboard focus looks.
    for (widget, fill, button, border) in [
        (&mut widgets.noninteractive, 0, 0, Stroke::new(1.0, outline)),
        (&mut widgets.inactive, 40, 0, Stroke::new(1.0, outline)),
        (&mut widgets.hovered, 40, 40, Stroke::new(1.5, white)),
        (&mut widgets.active, 40, 40, Stroke::new(3.0, white)),
        (&mut widgets.open, 40, 40, Stroke::new(1.5, white)),
    ] {
        widget.bg_fill = Color32::from_gray(fill);
        widget.weak_bg_fill = Color32::from_gray(button);
        widget.bg_stroke = border;
        widget.fg_stroke.color = white;
    }
    visuals
}
