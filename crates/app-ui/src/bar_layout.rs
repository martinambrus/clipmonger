//! Geometry of the clipboard bar. Sizes inside the bar are in points; the
//! window's rectangle on the desktop is in physical pixels.

use crate::placement::Rect;

/// Most clips the bar shows.
pub const MAX_ITEMS: u32 = 20;
/// Least opacity, so that the bar cannot be made invisible.
pub const MIN_OPACITY: u32 = 30;

const PAD: f32 = 4.0;
const GAP: f32 = 4.0;
const CHIP_W: f32 = 180.0;
const CHIP_H: f32 = 40.0;
/// The narrowest a chip of a horizontal bar gets.
const MIN_CHIP_W: f32 = 40.0;
/// The least width of a horizontal bar's buttons; longer words widen them.
const BUTTON_W: f32 = 72.0;
const BUTTON_H: f32 = 32.0;
const HORIZONTAL_H: f32 = 48.0;
const VERTICAL_W: f32 = 188.0;

/// The screen edge the bar is docked to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    Top,
    #[default]
    Bottom,
    Left,
    Right,
}

impl Edge {
    /// An unknown name is the bottom edge.
    #[must_use]
    pub fn parse(name: &str) -> Self {
        match name {
            "top" => Self::Top,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Bottom,
        }
    }

    #[must_use]
    pub fn horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// `bar.items` within its range.
#[must_use]
pub fn clamp_items(items: u64) -> usize {
    usize::try_from(items.clamp(1, u64::from(MAX_ITEMS))).unwrap_or(1)
}

/// `bar.opacity` within its range.
#[must_use]
pub fn clamp_opacity(percent: u64) -> u8 {
    u8::try_from(percent.clamp(u64::from(MIN_OPACITY), 100)).unwrap_or(100)
}

/// A rectangle inside the bar, in points: x, y, width, height.
pub type Spot = [f32; 4];

/// Where the bar goes and what is inside it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub edge: Edge,
    /// The window on the desktop, physical pixels.
    pub rect: Rect,
    /// The window in points.
    pub size: [f32; 2],
    /// Chips that fit; the oldest are left out of a full edge.
    pub chips: usize,
    /// One chip in points.
    pub chip: [f32; 2],
    /// The width of a horizontal bar's buttons, in points.
    pub button: f32,
}

impl Layout {
    /// Chip `index`, the newest first (leftmost or topmost).
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // at most MAX_ITEMS
    pub fn chip_spot(&self, index: usize) -> Spot {
        let [w, h] = self.chip;
        let step = index as f32;
        if self.edge.horizontal() {
            [PAD + step * (w + GAP), PAD, w, h]
        } else {
            [PAD, PAD + step * (h + GAP), w, h]
        }
    }

    /// The Pause button, after the chips.
    #[must_use]
    pub fn pause_spot(&self) -> Spot {
        let [x, y, ..] = self.chip_spot(self.chips);
        if self.edge.horizontal() {
            [x, y, self.button, CHIP_H]
        } else {
            [x, y, CHIP_W, BUTTON_H]
        }
    }

    /// The Open button, after Pause.
    #[must_use]
    pub fn open_spot(&self) -> Spot {
        let [x, y, w, h] = self.pause_spot();
        if self.edge.horizontal() {
            [x + w + GAP, y, w, h]
        } else {
            [x, y + h + GAP, w, h]
        }
    }

    /// `area` without the strip along its edge that the bar lies in; `area`
    /// itself where that would leave less than half of it.
    #[must_use]
    pub fn beside(&self, area: Rect) -> Rect {
        let bar = self.rect;
        let mut rest = area;
        match self.edge {
            Edge::Top => {
                rest.y = bar.y.saturating_add(bar.h);
                rest.h = area.y.saturating_add(area.h).saturating_sub(rest.y);
            }
            Edge::Bottom => rest.h = bar.y.saturating_sub(area.y),
            Edge::Left => {
                rest.x = bar.x.saturating_add(bar.w);
                rest.w = area.x.saturating_add(area.w).saturating_sub(rest.x);
            }
            Edge::Right => rest.w = bar.x.saturating_sub(area.x),
        }
        if rest.w >= area.w / 2 && rest.h >= area.h / 2 {
            rest
        } else {
            area
        }
    }
}

/// The bar with `chips` clips, centred on `edge` of `area` (physical pixels)
/// on a screen of `scale` physical pixels per point. `words` is the width in
/// points the buttons' words need.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // screen sizes
#[allow(clippy::cast_precision_loss)]
#[allow(clippy::many_single_char_names)] // x, y, w, h
pub fn layout(edge: Edge, chips: usize, words: f32, area: Rect, scale: f64) -> Layout {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let button = words.max(BUTTON_W);
    let along = if edge.horizontal() { area.w } else { area.h };
    let room = (f64::from(along) / scale) as f32;
    // Padding and the two buttons: what a bar without clips takes.
    let fixed = if edge.horizontal() {
        2.0 * PAD + 2.0 * button + GAP
    } else {
        2.0 * PAD + 2.0 * BUTTON_H + GAP
    };
    let least = if edge.horizontal() {
        MIN_CHIP_W
    } else {
        CHIP_H
    };
    let fit = ((room - fixed) / (least + GAP)).floor().max(0.0) as usize;
    let chips = chips.min(fit);
    let chip = if edge.horizontal() && chips > 0 {
        let share = ((room - fixed) / chips as f32 - GAP).floor();
        [share.clamp(MIN_CHIP_W, CHIP_W), CHIP_H]
    } else {
        [CHIP_W, CHIP_H]
    };
    let size = if edge.horizontal() {
        [fixed + chips as f32 * (chip[0] + GAP), HORIZONTAL_H]
    } else {
        [VERTICAL_W, fixed + chips as f32 * (chip[1] + GAP)]
    };
    let pixels = |points: f32| (f64::from(points) * scale).round() as i32;
    let (w, h) = (pixels(size[0]), pixels(size[1]));
    let centred = |start: i32, room: i32, len: i32| start + (room - len) / 2;
    let x = match edge {
        Edge::Left => area.x,
        Edge::Right => area.x + area.w - w,
        Edge::Top | Edge::Bottom => centred(area.x, area.w, w),
    };
    let y = match edge {
        Edge::Top => area.y,
        Edge::Bottom => area.y + area.h - h,
        Edge::Left | Edge::Right => centred(area.y, area.h, h),
    };
    Layout {
        edge,
        rect: Rect { x, y, w, h },
        size,
        chips,
        chip,
        button,
    }
}

/// The part of `a` inside `b`; `a` when they do not overlap.
#[must_use]
#[allow(clippy::many_single_char_names)] // x, y, w, h
pub fn within(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let w = (a.x.saturating_add(a.w)).min(b.x.saturating_add(b.w)) - x;
    let h = (a.y.saturating_add(a.h)).min(b.y.saturating_add(b.h)) - y;
    if w > 0 && h > 0 {
        Rect { x, y, w, h }
    } else {
        a
    }
}

/// Monitor names as they are stored and offered: two identical monitors may
/// report one name, so later ones are numbered.
#[must_use]
pub fn unique_names(names: Vec<String>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        let mut candidate = name.clone();
        let mut number = 1;
        while unique.contains(&candidate) {
            number += 1;
            candidate = format!("{name} ({number})");
        }
        unique.push(candidate);
    }
    unique
}

/// The monitor called `wanted`, else the primary one. The stored name is kept
/// by the caller, so the bar goes back when that monitor returns.
#[must_use]
pub fn pick_monitor(names: &[String], wanted: &str, primary: usize) -> usize {
    names
        .iter()
        .position(|name| !wanted.is_empty() && name == wanted)
        .unwrap_or(primary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    const WORK: Rect = Rect {
        x: 0,
        y: 30,
        w: 1920,
        h: 1010,
    };

    #[test]
    fn each_edge_docks_centred_on_the_work_area() {
        let at = |edge| layout(edge, 5, 0.0, WORK, 1.0).rect;
        assert_eq!(at(Edge::Bottom), area(422, 992, 1076, 48));
        assert_eq!(at(Edge::Top), area(422, 30, 1076, 48));
        assert_eq!(at(Edge::Left), area(0, 387, 188, 296));
        assert_eq!(at(Edge::Right), area(1732, 387, 188, 296));
    }

    #[test]
    fn a_monitor_left_of_and_above_the_origin_keeps_its_own_coordinates() {
        let got = layout(Edge::Bottom, 1, 0.0, area(-1280, -1024, 1280, 1024), 1.0);
        assert_eq!(got.rect, area(-810, -48, 340, 48));
    }

    #[test]
    fn a_scaled_screen_takes_twice_the_pixels() {
        let got = layout(Edge::Top, 0, 0.0, area(0, 0, 3840, 2160), 2.0);
        assert_eq!(got.rect, area(1764, 0, 312, 96));
        assert_eq!(got.size, [156.0, 48.0]);
    }

    #[test]
    fn the_strip_a_bar_lies_in_is_left_out_of_the_area() {
        let beside = |edge, area| layout(edge, 5, 0.0, WORK, 1.0).beside(area);
        assert_eq!(beside(Edge::Bottom, WORK), area(0, 30, 1920, 962));
        assert_eq!(beside(Edge::Top, WORK), area(0, 78, 1920, 962));
        assert_eq!(beside(Edge::Left, WORK), area(188, 30, 1732, 1010));
        assert_eq!(beside(Edge::Right, WORK), area(0, 30, 1732, 1010));
        // X11: the whole monitor, with a panel under the bar.
        let monitor = area(0, 0, 1920, 1080);
        assert_eq!(beside(Edge::Bottom, monitor), area(0, 0, 1920, 992));
        // A sliver is worse than a popup over the bar.
        let small = area(0, 0, 300, 400);
        let bar = layout(Edge::Left, 5, 0.0, small, 1.0);
        assert_eq!(bar.beside(small), small);
    }

    #[test]
    fn chips_shrink_to_fit_and_then_the_oldest_are_left_out() {
        let shrunk = layout(Edge::Bottom, 10, 0.0, area(0, 0, 1000, 700), 1.0);
        assert_eq!((shrunk.chips, shrunk.chip), (10, [80.0, 40.0]));
        assert!(shrunk.rect.w <= 1000);
        let full = layout(Edge::Bottom, 20, 0.0, area(0, 0, 640, 480), 1.0);
        assert_eq!((full.chips, full.chip), (11, [40.0, 40.0]));
        assert!(full.rect.w <= 640);
        let tall = layout(Edge::Left, 20, 0.0, area(0, 0, 640, 480), 1.0);
        assert_eq!((tall.chips, tall.rect.h), (9, 472));
    }

    #[test]
    fn spots_follow_the_newest_first_contract() {
        let row = layout(Edge::Bottom, 2, 0.0, WORK, 1.0);
        assert_eq!(row.chip_spot(0), [4.0, 4.0, 180.0, 40.0]);
        assert_eq!(row.chip_spot(1), [188.0, 4.0, 180.0, 40.0]);
        assert_eq!(row.pause_spot(), [372.0, 4.0, 72.0, 40.0]);
        assert_eq!(row.open_spot(), [448.0, 4.0, 72.0, 40.0]);
        let column = layout(Edge::Left, 2, 0.0, WORK, 1.0);
        assert_eq!(column.chip_spot(1), [4.0, 48.0, 180.0, 40.0]);
        assert_eq!(column.pause_spot(), [4.0, 92.0, 180.0, 32.0]);
        assert_eq!(column.open_spot(), [4.0, 128.0, 180.0, 32.0]);
    }

    #[test]
    fn long_words_widen_the_buttons_of_a_horizontal_bar() {
        let row = layout(Edge::Bottom, 2, 96.0, WORK, 1.0);
        assert_eq!(row.rect, area(674, 992, 572, 48));
        assert_eq!(row.pause_spot(), [372.0, 4.0, 96.0, 40.0]);
        assert_eq!(row.open_spot(), [472.0, 4.0, 96.0, 40.0]);
        // A column's buttons already take its whole width.
        let column = layout(Edge::Left, 2, 96.0, WORK, 1.0);
        assert_eq!(column.pause_spot(), [4.0, 92.0, 180.0, 32.0]);
    }

    #[test]
    fn settings_out_of_range_are_clamped() {
        assert_eq!(
            (clamp_items(0), clamp_items(7), clamp_items(99)),
            (1, 7, 20)
        );
        assert_eq!(
            (clamp_opacity(0), clamp_opacity(55), clamp_opacity(400)),
            (30, 55, 100)
        );
        assert_eq!(Edge::parse("diagonal"), Edge::Bottom);
        assert_eq!(Edge::parse("left"), Edge::Left);
    }

    #[test]
    fn an_unknown_monitor_name_is_the_primary_one() {
        let names = vec!["left".to_string(), "right".to_string()];
        assert_eq!(pick_monitor(&names, "gone", 1), 1);
        assert_eq!(pick_monitor(&names, "", 1), 1);
        assert_eq!(pick_monitor(&names, "left", 1), 0);
    }

    #[test]
    fn identical_monitor_names_are_numbered() {
        let names = ["A", "B", "A", "A"].map(String::from).to_vec();
        assert_eq!(unique_names(names), ["A", "B", "A (2)", "A (3)"]);
    }

    #[test]
    fn the_work_area_is_the_part_of_the_monitor_inside_the_desktop_one() {
        let monitor = area(960, 0, 960, 1080);
        assert_eq!(within(monitor, WORK), area(960, 30, 960, 1010));
        assert_eq!(within(monitor, area(0, 0, 100, 100)), monitor);
    }
}
