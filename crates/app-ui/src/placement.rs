//! Pure popup geometry over monitor rectangles.

// Monitor rectangle: origin plus size, all device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    /// Left edge in device pixels.
    pub x: i32,
    /// Top edge in device pixels.
    pub y: i32,
    /// Width in device pixels.
    pub w: i32,
    /// Height in device pixels.
    pub h: i32,
}

/// Popup anchor mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Open at the cursor, clamped inside the nearest monitor.
    Cursor,
    /// Open centered on the containing monitor.
    Center,
    /// Open centered over the window the popup was opened from; without one,
    /// as [`Placement::Center`].
    Program,
    /// Open where the user last dragged the popup; without a spot, as
    /// [`Placement::Center`].
    Last,
}

/// What the popup is placed against, other than the pointer and the monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// The window the popup was opened from and, from [`resolve_anchor`] on,
    /// the monitor it is mostly on.
    Window(Rect, Option<Rect>),
    /// The top-left the user dragged the popup to and, from [`resolve_anchor`]
    /// on, the monitor holding it, else the nearest one.
    Spot((i32, i32), Option<Rect>),
}

/// Area the two rectangles share.
fn overlap(a: Rect, b: Rect) -> i64 {
    let side = |a: i32, a_len: i32, b: i32, b_len: i32| {
        i64::from(a.saturating_add(a_len).min(b.saturating_add(b_len)))
            .saturating_sub(i64::from(a.max(b)))
            .max(0)
    };
    side(a.x, a.w, b.x, b.w).saturating_mul(side(a.y, a.h, b.y, b.h))
}

/// Squared distance from `point` to the pixels of `area`, 0 inside it.
fn distance(point: (i32, i32), area: Rect) -> i64 {
    let off = |at: i32, low: i32, len: i32| {
        let high = low.saturating_add(len.saturating_sub(1)).max(low);
        i64::from(clamp(at, low, high).saturating_sub(at))
    };
    let dx = off(point.0, area.x, area.w);
    let dy = off(point.1, area.y, area.h);
    dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy))
}

/// The anchor in the monitors' pixels, `None` for a window on none of them.
/// Each monitor comes with its scale. With `in_points` (macOS) the anchor is
/// in points, and a monitor covers its pixels divided by its scale. The monitor
/// is chosen here: in pixels, monitors of different scales cover each other.
#[expect(
    clippy::cast_possible_truncation,
    reason = "screen coordinates fit i32"
)]
#[must_use]
pub fn resolve_anchor(anchor: Anchor, monitors: &[(Rect, f64)], in_points: bool) -> Option<Anchor> {
    let unit = |scale: f64| {
        if in_points && scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        }
    };
    let scaled = |rect: Rect, factor: f64| {
        let by = |value: i32| (f64::from(value) * factor).round() as i32;
        Rect {
            x: by(rect.x),
            y: by(rect.y),
            w: by(rect.w),
            h: by(rect.h),
        }
    };
    let window = match anchor {
        Anchor::Window(window, _) => window,
        Anchor::Spot(spot, _) => {
            let (_, scale, monitor) = monitors
                .iter()
                .map(|&(monitor, scale)| {
                    let scale = unit(scale);
                    let area = scaled(monitor, scale.recip());
                    (distance(spot, area), scale, monitor)
                })
                .min_by_key(|&(away, ..)| away)?;
            let point = scaled(
                Rect {
                    x: spot.0,
                    y: spot.1,
                    w: 0,
                    h: 0,
                },
                scale,
            );
            return Some(Anchor::Spot((point.x, point.y), Some(monitor)));
        }
    };
    let (shared, scale, monitor) = monitors
        .iter()
        .map(|&(monitor, scale)| {
            let scale = unit(scale);
            (
                overlap(window, scaled(monitor, scale.recip())),
                scale,
                monitor,
            )
        })
        .max_by_key(|&(shared, ..)| shared)?;
    (shared > 0).then(|| Anchor::Window(scaled(window, scale), Some(monitor)))
}

/// Top-left of a `size` popup centered over `window`, kept inside `work`; a
/// popup larger than `work` starts at its origin.
#[must_use]
pub fn over_window(window: Rect, work: Rect, size: (i32, i32)) -> (i32, i32) {
    let along = |from: i32, len: i32, popup: i32, low: i32, room: i32| {
        let centred = from.saturating_add(len.saturating_sub(popup).div_euclid(2));
        clamp(
            centred,
            low,
            low.saturating_add(room.saturating_sub(popup).max(0)),
        )
    };
    (
        along(window.x, window.w, size.0, work.x, work.w),
        along(window.y, window.h, size.1, work.y, work.h),
    )
}

/// Clamp a value into a closed range.
fn clamp(value: i32, low: i32, high: i32) -> i32 {
    value.max(low).min(high)
}

/// Pick the monitor containing the cursor, else the nearest one.
fn pick(cursor: (i32, i32), monitors: &[Rect]) -> Rect {
    let mut best = monitors[0];
    let mut best_dist = i64::MAX;
    for monitor in monitors {
        let inside = cursor.0 >= monitor.x
            && cursor.0 < monitor.x.saturating_add(monitor.w)
            && cursor.1 >= monitor.y
            && cursor.1 < monitor.y.saturating_add(monitor.h);
        if inside {
            return *monitor;
        }
        let dx = i64::from(
            clamp(cursor.0, monitor.x, monitor.x.saturating_add(monitor.w))
                .saturating_sub(cursor.0),
        );
        let dy = i64::from(
            clamp(cursor.1, monitor.y, monitor.y.saturating_add(monitor.h))
                .saturating_sub(cursor.1),
        );
        let dist = dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy));
        if dist < best_dist {
            best_dist = dist;
            best = *monitor;
        }
    }
    best
}

/// Monitor that `place_with_context` would use for either placement mode.
#[must_use]
pub(crate) fn destination_monitor(
    cursor: Option<(i32, i32)>,
    monitors: &[Rect],
    current_monitor: Option<Rect>,
    primary_monitor: Option<Rect>,
) -> Option<Rect> {
    if monitors.is_empty() {
        return None;
    }
    if let Some(pos) = cursor {
        Some(pick(pos, monitors))
    } else {
        current_monitor
            .or(primary_monitor)
            .or_else(|| monitors.first().copied())
    }
}

/// Scale-aware physical size prediction for mixed-DPI moves.
///
/// `current_physical` is the host window's present physical size on its
/// current monitor at `current_scale`. The logical size is
/// `current_physical / current_scale` and the predicted destination size is
/// `logical * dest_scale` rounded to nearest physical pixel. Falls back to
/// `current_physical` when scales are non-finite or non-positive.
#[expect(
    clippy::cast_possible_truncation,
    reason = "rounded physical dimensions intentionally saturate to i32"
)]
#[must_use]
pub(crate) fn predicted_physical_size(
    current_physical: (u32, u32),
    current_scale: f64,
    dest_scale: f64,
) -> (i32, i32) {
    let unchanged = (
        i32::try_from(current_physical.0).unwrap_or(i32::MAX),
        i32::try_from(current_physical.1).unwrap_or(i32::MAX),
    );
    if !current_scale.is_finite()
        || current_scale <= 0.0
        || !dest_scale.is_finite()
        || dest_scale <= 0.0
        || (current_scale - dest_scale).abs() <= f64::EPSILON
    {
        return unchanged;
    }
    let logical_w = f64::from(current_physical.0) / current_scale;
    let logical_h = f64::from(current_physical.1) / current_scale;
    let pred_w = (logical_w * dest_scale).round() as i32;
    let pred_h = (logical_h * dest_scale).round() as i32;
    if pred_w > 0 && pred_h > 0 {
        (pred_w, pred_h)
    } else {
        unchanged
    }
}

/// Shell window size in the popup state.
pub const POPUP_DEFAULT: (i32, i32) = (480, 360);

/// Shell window size while the config window is open (seg-09 section 4:
/// the maximalist config needs tabs, rows and Apply/Revert co-visible).
pub const CONFIG_DEFAULT: (i32, i32) = (960, 680);

/// Window size for the shell state: config open grows the one window.
#[must_use]
pub fn window_size_for(config_open: bool) -> (i32, i32) {
    if config_open {
        CONFIG_DEFAULT
    } else {
        POPUP_DEFAULT
    }
}

/// Fallback monitor size used only when the runtime reports no monitor size.
pub const FALLBACK_MONITOR_SIZE: (u32, u32) = (1920, 1080);

/// Map the runtime monitor size to the placement monitor rectangle.
///
/// Falls back to 1920x1080 at the origin only when the size is unknown
/// (`None`); a reported size is used as-is.
#[must_use]
pub fn monitor_rect_from_size(monitor_size: Option<(u32, u32)>) -> Rect {
    let (w, h) = monitor_size.unwrap_or(FALLBACK_MONITOR_SIZE);
    Rect {
        x: 0,
        y: 0,
        w: i32::try_from(w).unwrap_or(i32::MAX),
        h: i32::try_from(h).unwrap_or(i32::MAX),
    }
}

/// Compute the popup top-left so it fits fully inside the monitor.
#[must_use]
pub fn place(
    mode: Placement,
    cursor: (i32, i32),
    monitors: &[Rect],
    size: (i32, i32),
) -> (i32, i32) {
    if monitors.is_empty() {
        return (0, 0);
    }
    let monitor = pick(cursor, monitors);
    let (w, h) = size;
    match mode {
        Placement::Cursor => {
            let max_x = monitor.x.saturating_add(monitor.w.saturating_sub(w));
            let max_y = monitor.y.saturating_add(monitor.h.saturating_sub(h));
            (
                clamp(cursor.0, monitor.x.min(max_x), max_x.max(monitor.x)),
                clamp(cursor.1, monitor.y.min(max_y), max_y.max(monitor.y)),
            )
        }
        Placement::Center | Placement::Program | Placement::Last => {
            let x = if w >= monitor.w {
                monitor.x
            } else {
                monitor.x.saturating_add(monitor.w.saturating_sub(w) / 2)
            };
            let y = if h >= monitor.h {
                monitor.y
            } else {
                monitor.y.saturating_add(monitor.h.saturating_sub(h) / 2)
            };
            (x, y)
        }
    }
}

/// Snapshot of physical desktop for placement. On Windows the monitor
/// rectangles are the work areas (without the taskbar).
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopContext {
    pub monitors: Vec<Rect>,
    pub cursor: Option<(i32, i32)>,
    pub current_monitor: Option<Rect>,
    pub primary_monitor: Option<Rect>,
    pub popup_physical_size: (i32, i32),
    pub supports_global_position: bool,
    /// Native scale factor of the destination monitor.
    pub destination_scale: f64,
    /// What the popup is placed against, in the monitors' pixels.
    pub anchor: Option<Anchor>,
}

impl DesktopContext {
    /// The window to open over and the monitor it is mostly on.
    fn window(&self, mode: Placement) -> Option<(Rect, Rect)> {
        match self.anchor {
            Some(Anchor::Window(window, Some(monitor))) if mode == Placement::Program => {
                Some((window, monitor))
            }
            _ => None,
        }
    }

    /// The dragged spot to open at and its monitor.
    fn spot(&self, mode: Placement) -> Option<((i32, i32), Rect)> {
        match self.anchor {
            Some(Anchor::Spot(spot, Some(monitor))) if mode == Placement::Last => {
                Some((spot, monitor))
            }
            _ => None,
        }
    }

    /// The monitor the popup opens on.
    pub(crate) fn destination(&self, mode: Placement) -> Option<Rect> {
        self.window(mode)
            .map(|(_, monitor)| monitor)
            .or_else(|| self.spot(mode).map(|(_, monitor)| monitor))
            .or_else(|| {
                destination_monitor(
                    self.cursor,
                    &self.monitors,
                    self.current_monitor,
                    self.primary_monitor,
                )
            })
    }
}

impl DesktopContext {
    /// The same desktop without the strip `bar` lies in on the monitor with
    /// the index `on`, so that the popup opens beside the bar. Every monitor
    /// chosen so far stays chosen: from the strip, the pointer may be nearer
    /// to the monitor next door.
    #[must_use]
    pub fn beside_bar(mut self, bar: &crate::bar_layout::Layout, on: usize) -> Self {
        // The monitors may have changed since the bar was placed.
        let Some(area) = self
            .monitors
            .get(on)
            .copied()
            .filter(|monitor| overlap(*monitor, bar.rect) > 0)
        else {
            return self;
        };
        let rest = bar.beside(area);
        if let Some(cursor) = self.cursor {
            if pick(cursor, &self.monitors) == area {
                let into = |at: i32, low: i32, len: i32| {
                    clamp(at, low, low.saturating_add(len.saturating_sub(1)))
                };
                self.cursor = Some((
                    into(cursor.0, rest.x, rest.w),
                    into(cursor.1, rest.y, rest.h),
                ));
            }
        }
        let leave_out = |monitor: &mut Rect| {
            if *monitor == area {
                *monitor = rest;
            }
        };
        self.monitors.iter_mut().for_each(leave_out);
        self.current_monitor.iter_mut().for_each(leave_out);
        self.primary_monitor.iter_mut().for_each(leave_out);
        if let Some(Anchor::Window(_, monitor) | Anchor::Spot(_, monitor)) = &mut self.anchor {
            monitor.iter_mut().for_each(leave_out);
        }
        self
    }
}

/// Smallest popup size in points.
pub const POPUP_MIN: (f32, f32) = (320.0, 160.0);

/// Popup size in physical pixels for a wanted size in points at `scale`
/// physical pixels per point: at most 30% of the work area's width and 90% of
/// its height, at least [`POPUP_MIN`] (the minimum wins on a tiny work area).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "physical popup dimensions are small and rounded to whole pixels"
)]
#[must_use]
pub fn popup_size(wanted: (f32, f32), scale: f32, work: Rect) -> (i32, i32) {
    let w = (wanted.0 * scale)
        .min(work.w as f32 * 0.3)
        .max(POPUP_MIN.0 * scale);
    let h = (wanted.1 * scale)
        .min(work.h as f32 * 0.9)
        .max(POPUP_MIN.1 * scale);
    (w.round() as i32, h.round() as i32)
}

/// Height share of the work area a popup opened near the bottom edge keeps;
/// it moves up to fit instead of shrinking to a sliver.
const CURSOR_MIN_HEIGHT_SHARE: f32 = 0.4;

/// [`popup_size`] for a popup whose top edge sits at `top`: it may reach the
/// work area's bottom edge, and no further unless that leaves less than
/// [`CURSOR_MIN_HEIGHT_SHARE`] of the work area.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "physical popup dimensions are small and rounded to whole pixels"
)]
#[must_use]
pub fn popup_size_from_top(wanted: (f32, f32), scale: f32, work: Rect, top: i32) -> (i32, i32) {
    let (width, _) = popup_size(wanted, scale, work);
    let room = work.y.saturating_add(work.h).saturating_sub(top) as f32;
    let height = (wanted.1 * scale)
        .min(room.max(work.h as f32 * CURSOR_MIN_HEIGHT_SHARE))
        .min(work.h as f32)
        .max(POPUP_MIN.1 * scale);
    (width, height.round() as i32)
}

/// Compute placement from full desktop context, honoring cursor/center rules and fallbacks.
#[must_use]
pub fn place_with_context(mode: Placement, ctx: &DesktopContext) -> Option<(i32, i32)> {
    if !ctx.supports_global_position {
        return None;
    }
    if ctx.monitors.is_empty() {
        return None;
    }
    if let Some((window, monitor)) = ctx.window(mode) {
        return Some(over_window(window, monitor, ctx.popup_physical_size));
    }
    if let Some((spot, monitor)) = ctx.spot(mode) {
        let size = ctx.popup_physical_size;
        return Some(place(Placement::Cursor, spot, &[monitor], size));
    }
    match mode {
        Placement::Cursor => {
            if let Some(cursor) = ctx.cursor {
                Some(place(
                    Placement::Cursor,
                    cursor,
                    &ctx.monitors,
                    ctx.popup_physical_size,
                ))
            } else {
                // without cursor, center on known current/primary
                let fallback = ctx
                    .current_monitor
                    .or(ctx.primary_monitor)
                    .or_else(|| ctx.monitors.first().copied())?;
                let size = ctx.popup_physical_size;
                let x = if size.0 >= fallback.w {
                    fallback.x
                } else {
                    fallback.x + (fallback.w - size.0) / 2
                };
                let y = if size.1 >= fallback.h {
                    fallback.y
                } else {
                    fallback.y + (fallback.h - size.1) / 2
                };
                Some((x, y))
            }
        }
        Placement::Center | Placement::Program | Placement::Last => {
            if let Some(cursor) = ctx.cursor {
                // center on cursor's containing/nearest monitor
                let monitor = pick(cursor, &ctx.monitors);
                let size = ctx.popup_physical_size;
                let x = if size.0 >= monitor.w {
                    monitor.x
                } else {
                    monitor.x + (monitor.w - size.0) / 2
                };
                let y = if size.1 >= monitor.h {
                    monitor.y
                } else {
                    monitor.y + (monitor.h - size.1) / 2
                };
                Some((x, y))
            } else {
                let fallback = ctx
                    .current_monitor
                    .or(ctx.primary_monitor)
                    .or_else(|| ctx.monitors.first().copied())?;
                let size = ctx.popup_physical_size;
                let x = if size.0 >= fallback.w {
                    fallback.x
                } else {
                    fallback.x + (fallback.w - size.0) / 2
                };
                let y = if size.1 >= fallback.h {
                    fallback.y
                } else {
                    fallback.y + (fallback.h - size.1) / 2
                };
                Some((x, y))
            }
        }
    }
}

#[cfg(test)]
mod placement_context_tests {
    use super::*;
    #[test]
    fn cursor_uses_containing_monitor_with_negative_origin() {
        let monitors = vec![
            Rect {
                x: -1920,
                y: 0,
                w: 1920,
                h: 1080,
            },
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            },
        ];
        let ctx = DesktopContext {
            monitors,
            cursor: Some((-1000, 500)),
            current_monitor: None,
            primary_monitor: None,
            popup_physical_size: (480, 360),
            supports_global_position: true,
            destination_scale: 1.0,
            anchor: None,
        };
        let pos = place_with_context(Placement::Cursor, &ctx).unwrap();
        assert!(pos.0 < 0, "should be on negative monitor: {pos:?}");
    }
    #[test]
    fn unknown_cursor_falls_back_to_primary() {
        let monitors = vec![Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        }];
        let ctx = DesktopContext {
            monitors: monitors.clone(),
            cursor: None,
            current_monitor: None,
            primary_monitor: Some(monitors[0]),
            popup_physical_size: (480, 360),
            supports_global_position: true,
            destination_scale: 1.0,
            anchor: None,
        };
        let pos = place_with_context(Placement::Center, &ctx).unwrap();
        assert_eq!(pos, (720, 360));
    }
    #[test]
    fn wayland_no_position() {
        let ctx = DesktopContext {
            monitors: vec![Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
            }],
            cursor: Some((100, 100)),
            current_monitor: None,
            primary_monitor: None,
            popup_physical_size: (480, 360),
            supports_global_position: false,
            destination_scale: 1.0,
            anchor: None,
        };
        assert!(place_with_context(Placement::Cursor, &ctx).is_none());
    }
    #[test]
    fn empty_monitors_no_position() {
        let ctx = DesktopContext {
            monitors: vec![],
            cursor: Some((0, 0)),
            current_monitor: None,
            primary_monitor: None,
            popup_physical_size: (480, 360),
            supports_global_position: true,
            destination_scale: 1.0,
            anchor: None,
        };
        assert!(place_with_context(Placement::Center, &ctx).is_none());
    }
    #[test]
    fn popup_size_caps_at_work_area_share() {
        let work = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        assert_eq!(popup_size((500.0, 300.0), 1.0, work), (500, 300));
        assert_eq!(popup_size((900.0, 2000.0), 1.0, work), (576, 936));
        assert_eq!(popup_size((500.0, 300.0), 1.5, work), (576, 450));
    }
    #[test]
    fn popup_size_from_top_reaches_the_bottom_edge() {
        let work = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let wanted = (500.0, 2000.0);
        assert_eq!(popup_size_from_top(wanted, 1.0, work, 0).1, 1040);
        assert_eq!(popup_size_from_top(wanted, 1.0, work, 300).1, 740);
        // Short content keeps its own height.
        assert_eq!(popup_size_from_top((500.0, 200.0), 1.0, work, 300).1, 200);
        // Near the bottom edge the popup keeps a usable height.
        assert_eq!(popup_size_from_top(wanted, 1.0, work, 1000).1, 416);
    }
    #[test]
    fn popup_size_keeps_minimum_on_small_work_area() {
        let work = Rect {
            x: 0,
            y: 0,
            w: 800,
            h: 150,
        };
        assert_eq!(popup_size((10.0, 10.0), 1.0, work), (320, 160));
        assert_eq!(popup_size((10.0, 10.0), 2.0, work), (640, 320));
    }
}

#[cfg(test)]
mod program_tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    const MAIN: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    const LEFT: Rect = Rect {
        x: -2560,
        y: -360,
        w: 2560,
        h: 1440,
    };

    /// What the runner makes of a window on monitors of one scale.
    fn resolved(window: Rect, monitors: &[Rect]) -> Option<Anchor> {
        let monitors: Vec<_> = monitors.iter().map(|&monitor| (monitor, 1.0)).collect();
        resolve_anchor(Anchor::Window(window, None), &monitors, false)
    }

    fn program(window: Option<Rect>, size: (i32, i32)) -> (i32, i32) {
        let ctx = DesktopContext {
            monitors: vec![LEFT, MAIN],
            cursor: Some((100, 100)),
            current_monitor: None,
            primary_monitor: Some(MAIN),
            popup_physical_size: size,
            supports_global_position: true,
            destination_scale: 1.0,
            anchor: window.and_then(|window| resolved(window, &[LEFT, MAIN])),
        };
        place_with_context(Placement::Program, &ctx).unwrap()
    }

    #[test]
    fn popup_is_centred_over_the_window_inside_its_monitor() {
        for (window, expected) in [
            (rect(900, 150, 600, 400), (960, 170)),
            // Negative origin, the pointer on the other monitor.
            (rect(-2000, -100, 800, 600), (-1840, 20)),
            // Half off each edge.
            (rect(1700, 900, 600, 400), (1440, 720)),
            (rect(-200, -300, 600, 400), (-480, -280)),
            (rect(1600, -300, 600, 400), (1440, 0)),
            // Larger than its monitor.
            (rect(-100, -100, 2200, 1300), (760, 370)),
        ] {
            assert_eq!(program(Some(window), (480, 360)), expected, "{window:?}");
        }
    }

    #[test]
    fn other_modes_ignore_the_window() {
        let ctx = DesktopContext {
            monitors: vec![MAIN],
            cursor: Some((100, 100)),
            current_monitor: None,
            primary_monitor: None,
            popup_physical_size: (480, 360),
            supports_global_position: true,
            destination_scale: 1.0,
            anchor: resolved(rect(900, 150, 600, 400), &[MAIN]),
        };
        assert_eq!(
            place_with_context(Placement::Center, &ctx),
            Some((720, 360))
        );
    }

    #[test]
    fn a_popup_larger_than_the_work_area_starts_at_its_origin() {
        assert_eq!(
            program(Some(rect(900, 150, 600, 400)), (2000, 1200)),
            (0, 0)
        );
    }

    #[test]
    fn without_a_window_on_a_screen_it_is_the_centre() {
        for window in [
            None,
            Some(rect(3000, 2000, 600, 400)),
            Some(rect(100, 100, 0, 0)),
        ] {
            assert_eq!(program(window, (480, 360)), (720, 360), "{window:?}");
        }
    }

    #[test]
    fn the_window_monitor_is_the_one_it_overlaps_most() {
        for (window, expected) in [
            (rect(-400, 0, 600, 400), Some(LEFT)),
            (rect(-200, 0, 600, 400), Some(MAIN)),
            (rect(1920, 0, 600, 400), None),
        ] {
            let monitor = resolved(window, &[LEFT, MAIN]).map(|anchor| match anchor {
                Anchor::Window(_, monitor) | Anchor::Spot(_, monitor) => monitor,
            });
            assert_eq!(monitor.flatten(), expected, "{window:?}");
        }
    }

    #[test]
    fn a_window_off_every_screen_is_no_anchor() {
        let monitors = [(MAIN, 1.0)];
        let off = Anchor::Window(rect(3000, 2000, 600, 400), None);
        assert_eq!(resolve_anchor(off, &monitors, false), None);
        assert_eq!(resolve_anchor(off, &monitors, true), None);
    }

    #[test]
    fn points_take_the_scale_of_the_monitor_the_window_is_on() {
        // A 2x laptop screen of 1440x900 points, a 1x screen to its right: in
        // pixels the two cover each other.
        let retina = rect(0, 0, 2880, 1800);
        let right = rect(1440, 0, 1920, 1080);
        let monitors = [(retina, 2.0), (right, 1.0)];
        for (points, physical, monitor) in [
            (rect(100, 50, 600, 400), rect(200, 100, 1200, 800), retina),
            (rect(1600, 100, 600, 400), rect(1600, 100, 600, 400), right),
            // Across both, mostly on one of them.
            (rect(1300, 0, 600, 400), rect(1300, 0, 600, 400), right),
            (rect(1000, 0, 600, 400), rect(2000, 0, 1200, 800), retina),
            // Hanging below the right screen.
            (rect(1600, 580, 800, 600), rect(1600, 580, 800, 600), right),
        ] {
            assert_eq!(
                resolve_anchor(Anchor::Window(points, None), &monitors, true),
                Some(Anchor::Window(physical, Some(monitor))),
                "{points:?}"
            );
        }
        // Pixels stay as they are.
        let pixels = rect(100, 50, 600, 400);
        assert_eq!(
            resolve_anchor(Anchor::Window(pixels, None), &monitors, false),
            Some(Anchor::Window(pixels, Some(retina)))
        );
    }
}

#[cfg(test)]
mod last_tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn resolved(spot: (i32, i32), monitors: &[(Rect, f64)], in_points: bool) -> Option<Anchor> {
        resolve_anchor(Anchor::Spot(spot, None), monitors, in_points)
    }

    #[test]
    fn a_spot_takes_the_monitor_holding_it_else_the_nearest() {
        let left = rect(-2560, -360, 2560, 1440);
        let main = rect(0, 0, 1920, 1080);
        let monitors = [(left, 1.0), (main, 1.0)];
        for (spot, monitor) in [
            ((-1, 0), left),
            ((0, 0), main),
            ((-2000, -300), left),
            ((5000, 4000), main),
            ((-9000, 0), left),
            ((100, -100), main),
        ] {
            assert_eq!(
                resolved(spot, &monitors, false),
                Some(Anchor::Spot(spot, Some(monitor))),
                "{spot:?}"
            );
        }
        assert_eq!(resolved((0, 0), &[], false), None);
    }

    #[test]
    fn on_macos_a_spot_is_in_points() {
        // A 1440x900 point screen at scale 2 and one right of it at scale 1,
        // whose pixels the first one covers.
        let retina = rect(0, 0, 2880, 1800);
        let external = rect(1440, 0, 1920, 1080);
        let monitors = [(retina, 2.0), (external, 1.0)];
        assert_eq!(
            resolved((2000, 100), &monitors, true),
            Some(Anchor::Spot((2000, 100), Some(external)))
        );
        assert_eq!(
            resolved((1000, 50), &monitors, true),
            Some(Anchor::Spot((2000, 100), Some(retina)))
        );
    }

    #[test]
    fn only_the_last_mode_uses_the_spot() {
        let main = rect(0, 0, 1920, 1080);
        let ctx = DesktopContext {
            monitors: vec![main],
            cursor: Some((100, 100)),
            current_monitor: None,
            primary_monitor: None,
            popup_physical_size: (480, 360),
            supports_global_position: true,
            destination_scale: 1.0,
            anchor: resolved((1800, 900), &[(main, 1.0)], false),
        };
        assert_eq!(place_with_context(Placement::Last, &ctx), Some((1440, 720)));
        assert_eq!(
            place_with_context(Placement::Center, &ctx),
            Some((720, 360))
        );
    }
}

#[cfg(test)]
mod beside_bar_tests {
    use super::*;
    use crate::bar_layout::{layout, Edge};

    const LEFT: Rect = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    const RIGHT: Rect = Rect {
        x: 1920,
        y: 0,
        w: 1920,
        h: 1080,
    };

    fn desktop(cursor: (i32, i32), anchor: Option<Anchor>) -> DesktopContext {
        DesktopContext {
            monitors: vec![LEFT, RIGHT],
            cursor: Some(cursor),
            current_monitor: Some(LEFT),
            primary_monitor: Some(LEFT),
            popup_physical_size: (400, 300),
            supports_global_position: true,
            destination_scale: 1.0,
            anchor,
        }
    }

    /// Where the popup goes with a bar on `edge` of the left monitor.
    fn placed(edge: Edge, mode: Placement, ctx: DesktopContext) -> (Rect, i64) {
        let bar = layout(edge, 5, 0.0, LEFT, 1.0);
        let (x, y) = place_with_context(mode, &ctx.beside_bar(&bar, 0)).expect("placed");
        let popup = Rect {
            x,
            y,
            w: 400,
            h: 300,
        };
        (popup, overlap(popup, bar.rect))
    }

    #[test]
    fn a_popup_opened_from_the_bar_lies_beside_it_on_the_same_monitor() {
        for (edge, cursor) in [
            (Edge::Bottom, (1400, 1060)),
            (Edge::Top, (1400, 20)),
            (Edge::Left, (90, 600)),
            // Nearer to the monitor on the right than to the rest of its own.
            (Edge::Right, (1900, 600)),
        ] {
            for mode in [Placement::Cursor, Placement::Center] {
                let (popup, covered) = placed(edge, mode, desktop(cursor, None));
                assert_eq!(covered, 0, "{edge:?} {mode:?} {popup:?}");
                assert_eq!(overlap(popup, LEFT), 400 * 300, "{edge:?} {popup:?}");
            }
        }
    }

    #[test]
    fn a_popup_over_a_window_or_at_its_dragged_spot_keeps_off_the_bar() {
        // Both are where the bar is, on each edge.
        for (edge, (x, y)) in [(Edge::Bottom, (900, 1040)), (Edge::Right, (1740, 540))] {
            let window = Rect {
                x,
                y,
                w: 180,
                h: 40,
            };
            for (mode, anchor) in [
                (Placement::Program, Anchor::Window(window, Some(LEFT))),
                (Placement::Last, Anchor::Spot((x, y), Some(LEFT))),
            ] {
                let (popup, covered) = placed(edge, mode, desktop((2500, 500), Some(anchor)));
                assert_eq!(covered, 0, "{edge:?} {mode:?} {popup:?}");
                assert_eq!(overlap(popup, LEFT), 400 * 300, "{edge:?} {popup:?}");
            }
        }
    }

    #[test]
    fn the_monitor_without_the_bar_is_left_as_it_is() {
        let bar = layout(Edge::Right, 5, 0.0, LEFT, 1.0);
        let ctx = desktop((3800, 1070), None).beside_bar(&bar, 0);
        assert_eq!((ctx.cursor, ctx.monitors[1]), (Some((3800, 1070)), RIGHT));
        assert_eq!(ctx.current_monitor, Some(ctx.monitors[0]));
    }

    #[test]
    fn a_bar_inside_two_monitors_is_left_out_of_its_own() {
        // macOS: in pixels, a 2x screen covers part of the 1x one beside it.
        let retina = Rect {
            x: 0,
            y: 0,
            w: 2880,
            h: 1800,
        };
        let plain = Rect {
            x: 1440,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let bar = layout(Edge::Right, 1, 0.0, retina, 2.0);
        assert_eq!(overlap(bar.rect, retina), overlap(bar.rect, plain));
        for (monitors, on) in [([retina, plain], 0), ([plain, retina], 1)] {
            let ctx = DesktopContext {
                monitors: monitors.to_vec(),
                ..desktop((100, 100), None)
            }
            .beside_bar(&bar, on);
            assert_eq!(ctx.monitors[on], bar.beside(retina));
            assert_eq!(ctx.monitors[1 - on], plain);
        }
        // A monitor that is gone, or no longer where the bar was put.
        for on in [1, 2] {
            let bar = layout(Edge::Bottom, 1, 0.0, LEFT, 1.0);
            let before = desktop((100, 100), None);
            assert_eq!(before.clone().beside_bar(&bar, on), before);
        }
    }
}
