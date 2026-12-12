//! Clipboard-only feedback through the UI's existing tray icon.
use std::sync::atomic::{AtomicPtr, Ordering};
use windows::core::GUID;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_GUID, NIF_INFO, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW,
};

/// Stable tray identity also used by the native tray builder.
pub const TRAY_GUID: u128 = 0x636c6970_6d6f_6e67_6572_747261790001;
static TRAY_WINDOW: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Retain the handle while the launcher retains the tray icon.
pub fn set_tray_window(hwnd: *mut std::ffi::c_void) {
    TRAY_WINDOW.store(hwnd, Ordering::Relaxed);
}

fn balloon_data(hwnd: HWND, message: &str) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or_default(),
        hWnd: hwnd,
        uFlags: NIF_GUID | NIF_INFO,
        guidItem: GUID::from_u128(TRAY_GUID),
        dwInfoFlags: NIIF_INFO,
        ..Default::default()
    };
    for (out, ch) in data.szInfo.iter_mut().take(255).zip(message.encode_utf16()) {
        *out = ch;
    }
    for (out, ch) in data
        .szInfoTitle
        .iter_mut()
        .take(63)
        .zip("Clipmonger".encode_utf16())
    {
        *out = ch;
    }
    data
}

/// Show a best-effort balloon without opening or focusing the popup.
pub fn show(message: &str) {
    let hwnd = TRAY_WINDOW.load(Ordering::Relaxed);
    if hwnd.is_null() {
        return;
    }
    let data = balloon_data(HWND(hwnd), message);
    // SAFETY: data is initialized, terminated and valid for this synchronous call.
    #[allow(unsafe_code)]
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &raw const data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notice_modifies_the_existing_guid_icon_with_terminated_text() {
        let data = balloon_data(HWND::default(), crate::strings::text("paste.manual"));
        assert_eq!(data.uFlags, NIF_GUID | NIF_INFO);
        assert_eq!(data.guidItem, GUID::from_u128(TRAY_GUID));
        let end = data.szInfo.iter().position(|ch| *ch == 0).unwrap();
        assert_eq!(
            String::from_utf16(&data.szInfo[..end]).unwrap(),
            "Copied — paste it yourself"
        );
        assert_eq!(
            balloon_data(HWND::default(), &"é".repeat(500)).szInfo[255],
            0
        );
    }
}
