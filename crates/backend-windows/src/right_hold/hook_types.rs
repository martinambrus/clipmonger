//! Windows uses the SDK's input records. Headless tests need only their data;
//! no Windows bindings or imports are required on other targets.

#[cfg(all(windows, test))]
pub(super) use windows_sys::Win32::Foundation::POINT;
#[cfg(windows)]
pub(super) use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
};
#[cfg(windows)]
pub(super) use windows_sys::Win32::UI::WindowsAndMessaging::{MSLLHOOKSTRUCT, XBUTTON1, XBUTTON2};

#[cfg(not(windows))]
pub(super) use headless::*;

// Stand-ins are data for safe decision tests, never an FFI layout.
#[cfg(not(windows))]
#[allow(non_camel_case_types, non_snake_case, clippy::upper_case_acronyms)]
mod headless {
    pub type MOUSE_EVENT_FLAGS = u32;
    pub type POINT = crate::right_hold::machine::Point;
    pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
    pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    pub const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    pub const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    pub const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
    pub const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
    pub const MOUSEEVENTF_XDOWN: u32 = 0x0080;
    pub const MOUSEEVENTF_XUP: u32 = 0x0100;
    pub const MOUSEEVENTF_WHEEL: u32 = 0x0800;
    pub const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
    pub const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
    pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
    pub const XBUTTON1: u16 = 1;
    pub const XBUTTON2: u16 = 2;

    #[derive(Clone, Copy)]
    pub struct MOUSEINPUT {
        pub dx: i32,
        pub dy: i32,
        pub mouseData: u32,
        pub dwFlags: MOUSE_EVENT_FLAGS,
        pub time: u32,
        pub dwExtraInfo: usize,
    }

    pub struct MSLLHOOKSTRUCT {
        pub pt: POINT,
        pub mouseData: u32,
        pub flags: u32,
        pub time: u32,
        pub dwExtraInfo: usize,
    }
}
