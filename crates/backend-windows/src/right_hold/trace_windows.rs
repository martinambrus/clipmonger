//! Bounded Win32 metadata queries: no titles, process paths, or cross-process messages.
use std::fmt::{self, Write as _};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
    WindowFromPoint, GA_ROOT,
};

use super::machine::Point;
use super::trace;

struct Class([u16; 256], usize);

impl fmt::Debug for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for character in char::decode_utf16(self.0[..self.1].iter().copied()) {
            for escaped in character
                .unwrap_or(char::REPLACEMENT_CHARACTER)
                .escape_debug()
            {
                f.write_char(escaped)?;
            }
        }
        f.write_char('"')
    }
}

#[derive(Debug)]
struct Window {
    hwnd: usize,
    pid: u32,
    class: Class,
}

impl Window {
    fn get(hwnd: HWND) -> Self {
        let mut class = Class([0; 256], 0);
        let mut pid = 0;
        // SAFETY: HWND is a query-only handle; both output buffers are writable.
        unsafe {
            class.1 =
                usize::try_from(GetClassNameW(hwnd, class.0.as_mut_ptr(), 256)).unwrap_or_default();
            GetWindowThreadProcessId(hwnd, &raw mut pid);
        }
        Self {
            hwnd: hwnd as usize,
            pid,
            class,
        }
    }
}

pub(super) fn cursor() -> Option<Point> {
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: writable POINT, no cross-process message.
    (unsafe { GetCursorPos(&raw mut at) } != 0).then_some(Point { x: at.x, y: at.y })
}

pub(super) fn snapshot(reason: &'static str, at: Option<Point>) {
    if !trace::active() {
        return;
    }
    let cursor = cursor();
    let at = at.or(cursor);
    // SAFETY: query APIs only. Null/stale handles yield empty metadata.
    let (child, root, foreground) = unsafe {
        let child = at.map_or(null_mut(), |at| WindowFromPoint(POINT { x: at.x, y: at.y }));
        (child, GetAncestor(child, GA_ROOT), GetForegroundWindow())
    };
    let target = Window::get(root);
    let foreground = Window::get(foreground);
    // Explicit fields avoid hiding the identity in a derived Debug implementation.
    trace::record(format_args!(
        "event=windows reason={reason} point={at:?} cursor={cursor:?} child={:#x} root={:#x} target_class={:?} target_pid={} foreground={:#x} foreground_class={:?} foreground_pid={}",
        child as usize, target.hwnd, target.class, target.pid,
        foreground.hwnd, foreground.class, foreground.pid));
}

/// Record the control thread noticing a setting change or daemon shutdown.
pub fn stop_notice(reason: &'static str) {
    if trace::active() {
        trace::record(format_args!("event=stop_notice reason={reason}"));
        snapshot(reason, None);
    }
}
