//! The rectangle of a paste target's window, for a popup that opens over it.
//! Only the rectangle is read, never the title.

use clipmonger_ipc::proto::methods::WindowRect;

/// A platform's query, by target id.
#[cfg(test)]
pub(crate) type Query = fn(u64) -> Option<WindowRect>;

#[cfg(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend))]
fn rect((x, y, w, h): (i32, i32, i32, i32)) -> WindowRect {
    WindowRect { x, y, w, h }
}

/// `target` is an `HWND`.
#[cfg(all(windows, feature = "backend-windows"))]
pub(crate) fn of_target(target: u64) -> Option<WindowRect> {
    clipmonger_backend_windows::window_rect::frame_rect(target.cast_signed()).map(rect)
}

/// `target` is an X11 window id.
#[cfg(linux_x11)]
pub(crate) fn of_target(target: u64) -> Option<WindowRect> {
    on_x11(crate::x11_session(), target, |window| {
        clipmonger_backend_x11::window_rect::window_rect(None, window).map(rect)
    })
}

/// Under Wayland `DISPLAY` names `XWayland`, whose active window need not be
/// the one in front.
#[cfg(any(test, linux_x11))]
fn on_x11(
    x11_session: bool,
    target: u64,
    query: impl FnOnce(u32) -> Option<WindowRect>,
) -> Option<WindowRect> {
    if !x11_session {
        return None;
    }
    u32::try_from(target).ok().and_then(query)
}

/// `target` is a process id: its focused window.
#[cfg(macos_backend)]
pub(crate) fn of_target(target: u64) -> Option<WindowRect> {
    i32::try_from(target)
        .ok()
        .and_then(clipmonger_backend_macos::MacForeground::window_rect)
        .map(rect)
}

/// No window positions on this platform.
#[cfg(not(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend)))]
pub(crate) fn of_target(_target: u64) -> Option<WindowRect> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wayland_session_has_no_window_rectangle() {
        let here = WindowRect {
            x: 1,
            y: 2,
            w: 3,
            h: 4,
        };
        assert_eq!(on_x11(true, 5, |_| Some(here)), Some(here));
        assert_eq!(on_x11(false, 5, |_| Some(here)), None);
        assert_eq!(on_x11(true, 1 << 32, |_| Some(here)), None);
    }
}
