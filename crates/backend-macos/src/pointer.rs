//! The pointer, the displays and a full-screen window, for the screen-edge
//! trigger, in points with the origin at the top left of the main display.
//! Reading them needs no permission, and nothing taps input.

/// `(x, y, width, height)`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
type Area = (f64, f64, f64, f64);

/// The window layer of the menu bar.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MENU_BAR_LAYER: i64 = 24;
/// How far below the top a full-screen window starts on a notched screen.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const NOTCH: f64 = 40.0;

/// A title bar slid out of a full-screen window is lower than this.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const TITLE_STRIP: f64 = 100.0;

/// Whether the front ordinary window covers a display. `windows` is front to
/// back, with each window's layer and bounds.
///
/// The title bar of a full-screen window is a window of its own in front of
/// it, as wide as the display: above its top, or below the menu bar while the
/// pointer is up there. On a notched screen a full-screen window starts below
/// the camera; the title bar, or the menu bar not being on screen, tells it
/// from a zoomed window.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn front_covers(windows: &[(i64, Area)], displays: &[Area]) -> bool {
    let is_title = |&(x, y, w, h): &Area| {
        displays.iter().any(|&(dx, dy, dw, _)| {
            (x - dx).abs() < 1.0
                && (w - dw).abs() < 1.0
                && h < TITLE_STRIP
                && (-TITLE_STRIP..=NOTCH).contains(&(y - dy))
        })
    };
    let mut ordinary = windows
        .iter()
        .filter(|(layer, _)| *layer == 0)
        .map(|(_, area)| area)
        .peekable();
    let titled = ordinary.peek().is_some_and(|area| is_title(area));
    let Some(&(x, y, w, h)) = ordinary.find(|area| !is_title(area)) else {
        return false;
    };
    displays.iter().any(|&(dx, dy, dw, dh)| {
        let menu_bar = windows.iter().any(|&(layer, (mx, my, mw, _))| {
            layer == MENU_BAR_LAYER
                && (mx - dx).abs() < 1.0
                && (my - dy).abs() < 1.0
                && (mw - dw).abs() < 1.0
        });
        let top = y - dy;
        x <= dx
            && x + w >= dx + dw
            && y + h >= dy + dh
            && (top <= 0.0 || (top <= NOTCH && (titled || !menu_bar)))
    })
}

#[cfg(target_os = "macos")]
mod mac {
    use clipmonger_platform::types::PointerSample;

    use super::front_covers;
    use crate::{sys, ui};

    /// Nothing to prepare for the calling thread.
    pub fn init_thread() {}

    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // screen coordinates fit i32
    pub fn sample() -> Option<PointerSample> {
        let (x, y) = ui::pointer_points()?;
        Some(PointerSample {
            x: x.floor() as i32,
            y: y.floor() as i32,
            button_down: ui::any_button_down(),
            monitors: sys::display_bounds()
                .into_iter()
                .map(|(x, y, w, h)| (x as i32, y as i32, w as i32, h as i32))
                .collect(),
        })
    }

    #[must_use]
    pub fn fullscreen_in_front() -> bool {
        front_covers(&sys::windows_on_screen(), &sys::display_bounds())
    }
}

#[cfg(target_os = "macos")]
pub use mac::{fullscreen_in_front, init_thread, sample};

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Area = (0.0, 0.0, 1512.0, 982.0);
    const MENU: (i64, Area) = (MENU_BAR_LAYER, (0.0, 0.0, 1512.0, 37.0));

    #[test]
    fn the_front_ordinary_window_decides() {
        let full = (0, DISPLAY);
        let small = (0, (100.0, 100.0, 600.0, 400.0));
        assert!(front_covers(&[(25, DISPLAY), full], &[DISPLAY]));
        assert!(!front_covers(&[small, full], &[DISPLAY]));
        assert!(!front_covers(&[(25, DISPLAY)], &[DISPLAY]));
    }

    #[test]
    fn below_the_notch_is_full_screen_only_without_a_menu_bar() {
        let below = (0, (0.0, 37.0, 1512.0, 945.0));
        assert!(front_covers(&[below], &[DISPLAY]));
        assert!(!front_covers(&[MENU, below], &[DISPLAY]));
    }

    #[test]
    fn the_title_bar_in_front_of_a_full_screen_window_is_passed_over() {
        let away = (0, (0.0, -44.0, 1512.0, 44.0));
        let shown = (0, (0.0, 24.0, 1512.0, 44.0));
        let full = (0, DISPLAY);
        assert!(front_covers(&[away, full], &[DISPLAY]));
        assert!(front_covers(&[MENU, shown, full], &[DISPLAY]));
        let below_notch = (0, (0.0, 37.0, 1512.0, 945.0));
        assert!(front_covers(&[MENU, shown, below_notch], &[DISPLAY]));
        let small = (0, (100.0, 100.0, 600.0, 400.0));
        assert!(!front_covers(&[shown, small, full], &[DISPLAY]));
        assert!(!front_covers(&[away], &[DISPLAY]));
    }

    #[test]
    fn a_window_over_a_second_display_counts() {
        let second = (1512.0, -200.0, 1920.0, 1080.0);
        assert!(front_covers(&[(0, second)], &[DISPLAY, second]));
    }
}
