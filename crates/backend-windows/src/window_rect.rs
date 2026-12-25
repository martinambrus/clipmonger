//! The rectangle a window takes on screen. Nothing here sends the window a
//! message, so a hung program cannot stall the caller.

/// The taskbar and the desktop: in front, but no program to open over.
pub(crate) const SHELL_CLASSES: [&str; 4] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

/// What Windows says about a window.
#[cfg_attr(not(windows), allow(dead_code))]
#[allow(clippy::struct_excessive_bools)] // four independent answers
struct Shown<'a> {
    exists: bool,
    visible: bool,
    minimised: bool,
    /// Hidden by the compositor: on another virtual desktop, or suspended.
    cloaked: bool,
    class: &'a str,
}

/// Whether the window is one the user sees.
#[cfg_attr(not(windows), allow(dead_code))]
fn usable(window: &Shown<'_>) -> bool {
    window.exists
        && window.visible
        && !window.minimised
        && !window.cloaked
        && !SHELL_CLASSES.contains(&window.class)
}

/// `(x, y, width, height)` of the window's visible frame in physical pixels,
/// also in a process that is not DPI aware. `None` for a window that is not
/// on screen, and for the desktop and the taskbar.
#[must_use]
#[cfg(windows)]
pub fn frame_rect(hwnd: i64) -> Option<(i32, i32, i32, i32)> {
    let handle = hwnd as windows_sys::Win32::Foundation::HWND;
    let class =
        crate::sys::window_class(&clipmonger_platform::types::PlatformHandle::WinHwnd(hwnd));
    let shown = Shown {
        exists: crate::sys::is_window(handle),
        visible: crate::sys::is_visible(hwnd),
        minimised: crate::sys::is_minimised(handle),
        cloaked: crate::sys::is_cloaked(handle),
        class: &class,
    };
    if !usable(&shown) {
        return None;
    }
    let (left, top, right, bottom) = crate::sys::extended_frame_bounds(handle)?;
    let (w, h) = (right.saturating_sub(left), bottom.saturating_sub(top));
    (w > 0 && h > 0).then_some((left, top, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Shown<'static> {
        Shown {
            exists: true,
            visible: true,
            minimised: false,
            cloaked: false,
            class: "Notepad",
        }
    }

    #[test]
    fn a_window_on_screen_is_usable() {
        assert!(usable(&window()));
    }

    #[test]
    fn a_window_that_is_gone_or_not_shown_is_not_usable() {
        assert!(!usable(&Shown {
            exists: false,
            ..window()
        }));
        assert!(!usable(&Shown {
            visible: false,
            ..window()
        }));
    }

    #[test]
    fn a_minimised_window_is_not_usable() {
        assert!(!usable(&Shown {
            minimised: true,
            ..window()
        }));
    }

    #[test]
    fn a_cloaked_window_is_not_usable() {
        assert!(!usable(&Shown {
            cloaked: true,
            ..window()
        }));
    }

    #[test]
    fn the_desktop_and_the_taskbar_are_not_usable() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
        ] {
            assert!(!usable(&Shown { class, ..window() }), "{class}");
        }
    }
}
