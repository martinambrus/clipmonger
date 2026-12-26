//! The pointer, its monitor and a full-screen window, for the screen-edge
//! trigger. Nothing here sends a window a message, and nothing hooks input.

/// Left, top, right, bottom.
#[cfg_attr(not(windows), allow(dead_code))]
type Ltrb = (i32, i32, i32, i32);

/// What Windows says about the window in front.
#[cfg_attr(not(windows), allow(dead_code))]
struct Front<'a> {
    window: Ltrb,
    monitor: Ltrb,
    /// Maximised and with a title bar.
    maximised: bool,
    class: &'a str,
    ours: bool,
}

/// Whether the window in front takes the whole monitor. A maximised window
/// reaches past a monitor whose taskbar hides itself, and is not full screen.
#[cfg_attr(not(windows), allow(dead_code))]
fn covers_monitor(front: &Front<'_>) -> bool {
    let (window, monitor) = (front.window, front.monitor);
    !front.ours
        && !front.maximised
        && !crate::window_rect::SHELL_CLASSES.contains(&front.class)
        && window.0 <= monitor.0
        && window.1 <= monitor.1
        && window.2 >= monitor.2
        && window.3 >= monitor.3
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use clipmonger_platform::types::{PlatformHandle, PointerSample};
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
    };
    use windows_sys::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows_sys::Win32::UI::Shell::{
        SHQueryUserNotificationState, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
        QUNS_RUNNING_D3D_FULL_SCREEN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetShellWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, IsZoomed, GWL_STYLE, WS_CAPTION,
    };

    use super::{covers_monitor, Front};

    /// The calling thread then sees physical pixels on every monitor.
    pub fn init_thread() {
        // SAFETY: changes only the calling thread; fails harmlessly on an
        // older system.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }

    fn monitor_rect(monitor: HMONITOR) -> Option<RECT> {
        // SAFETY: the structure is plain data.
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = u32::try_from(std::mem::size_of::<MONITORINFO>()).ok()?;
        // SAFETY: a null or stale monitor gives 0; the structure is sized.
        (unsafe { GetMonitorInfoW(monitor, &raw mut info) } != 0).then_some(info.rcMonitor)
    }

    fn area(rect: RECT) -> (i32, i32, i32, i32) {
        (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        )
    }

    /// Whether the window belongs to a Clipmonger program.
    pub(crate) fn is_ours(window: HWND) -> bool {
        let mut pid = 0;
        // SAFETY: the value is valid for writing; a dead handle leaves it 0.
        unsafe { GetWindowThreadProcessId(window, &raw mut pid) };
        crate::sys::process_image_path(pid).is_some_and(|path| {
            std::path::Path::new(&path)
                .file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.to_ascii_lowercase().starts_with("clipmonger"))
        })
    }

    /// `None` when the pointer cannot be read (the secure desktop).
    #[must_use]
    pub fn sample() -> Option<PointerSample> {
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: the point is valid for writing.
        if unsafe { GetCursorPos(&raw mut point) } == 0 {
            return None;
        }
        // Left, right, middle and both side buttons.
        let button_down = [0x01, 0x02, 0x04, 0x05, 0x06]
            .iter()
            // SAFETY: each is a virtual-key code.
            .any(|key| unsafe { GetAsyncKeyState(*key) } < 0);
        // SAFETY: a plain query.
        let under = monitor_rect(unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) })?;
        let beyond = [
            POINT {
                x: under.left - 1,
                y: point.y,
            },
            POINT {
                x: under.right,
                y: point.y,
            },
            POINT {
                x: point.x,
                y: under.top - 1,
            },
            POINT {
                x: point.x,
                y: under.bottom,
            },
        ];
        let neighbours = beyond.into_iter().filter_map(|at| {
            // SAFETY: a plain query; null where there is no monitor.
            monitor_rect(unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONULL) })
        });
        Some(PointerSample {
            x: point.x,
            y: point.y,
            button_down,
            monitors: std::iter::once(under).chain(neighbours).map(area).collect(),
        })
    }

    /// Whether a full-screen program, game or presentation is in front.
    #[must_use]
    pub fn fullscreen_in_front() -> bool {
        let mut state = 0;
        // SAFETY: the value is valid for writing.
        if unsafe { SHQueryUserNotificationState(&raw mut state) } == 0
            && [
                QUNS_NOT_PRESENT,
                QUNS_BUSY,
                QUNS_RUNNING_D3D_FULL_SCREEN,
                QUNS_PRESENTATION_MODE,
            ]
            .contains(&state)
        {
            return true;
        }
        front_covers_monitor()
    }

    /// The geometry half of [`fullscreen_in_front`]. It waits on no other
    /// process, so a hook callback may call it.
    pub(crate) fn front_covers_monitor() -> bool {
        // SAFETY: plain queries; a window that is gone answers with 0.
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null() || window == GetShellWindow() {
                return false;
            }
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(window, &raw mut rect) == 0 {
                return false;
            }
            let Some(monitor) = monitor_rect(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST))
            else {
                return false;
            };
            let ours = is_ours(window);
            let class = crate::sys::window_class(&PlatformHandle::WinHwnd(window as i64));
            let style = GetWindowLongPtrW(window, GWL_STYLE);
            let caption = isize::try_from(WS_CAPTION).unwrap_or(0);
            covers_monitor(&Front {
                window: (rect.left, rect.top, rect.right, rect.bottom),
                monitor: (monitor.left, monitor.top, monitor.right, monitor.bottom),
                maximised: IsZoomed(window) != 0 && style & caption == caption,
                class: &class,
                ours,
            })
        }
    }
}

#[cfg(windows)]
pub(crate) use win::{front_covers_monitor, is_ours};
#[cfg(windows)]
pub use win::{fullscreen_in_front, init_thread, sample};

#[cfg(test)]
mod tests {
    use super::*;

    fn front() -> Front<'static> {
        Front {
            window: (0, 0, 1920, 1080),
            monitor: (0, 0, 1920, 1080),
            maximised: false,
            class: "Chrome_WidgetWin_1",
            ours: false,
        }
    }

    #[test]
    fn a_window_that_covers_its_monitor_is_full_screen() {
        assert!(covers_monitor(&front()));
        assert!(!covers_monitor(&Front {
            window: (0, 0, 1920, 1040),
            ..front()
        }));
    }

    #[test]
    fn maximised_shell_and_own_windows_are_not_full_screen() {
        assert!(!covers_monitor(&Front {
            window: (-8, -8, 1928, 1088),
            maximised: true,
            ..front()
        }));
        assert!(!covers_monitor(&Front {
            class: "WorkerW",
            ..front()
        }));
        assert!(!covers_monitor(&Front {
            ours: true,
            ..front()
        }));
    }
}
