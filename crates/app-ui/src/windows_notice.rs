//! Clipboard-only feedback through the UI's existing tray icon.
use std::sync::atomic::{AtomicPtr, Ordering};
use windows::core::GUID;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_GUID, NIF_INFO, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW,
};

/// Upper half of every tray identity: the ASCII bytes of "clipmong".
const TRAY_GUID_PREFIX: u128 = 0x636c_6970_6d6f_6e67 << 64;

/// Tray identity shared by the native tray builder and the balloon.
/// Windows ties a tray GUID to the executable path that first registered
/// it and refuses it from any other path (the icon then never appears),
/// so each copy of Clipmonger (installed, portable, moved) derives its own
/// from its path.
pub fn tray_guid() -> u128 {
    static GUID: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    *GUID.get_or_init(|| {
        let path = std::env::current_exe().map_or_else(
            |_| {
                // Every copy that gets here shares one identity.
                let _ = clipmonger_core::runtime_log::global_emit(
                    clipmonger_core::runtime_log::Role::Ui,
                    clipmonger_core::runtime_log::Severity::Warn,
                    "tray.identity_unavailable",
                    &[("class", "io")],
                );
                String::new()
            },
            |path| {
                // 8.3 names, junctions and subst drives all name one file.
                std::fs::canonicalize(&path)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .to_lowercase()
            },
        );
        guid_for_path(&path)
    })
}

/// FNV-1a: stable across builds and Rust versions, unlike `DefaultHasher`.
fn guid_for_path(path: &str) -> u128 {
    let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    TRAY_GUID_PREFIX | u128::from(hash)
}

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
        guidItem: GUID::from_u128(tray_guid()),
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
        assert_eq!(data.guidItem, GUID::from_u128(tray_guid()));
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

    #[test]
    fn each_executable_path_gets_its_own_stable_tray_guid() {
        let installed = guid_for_path(r"c:\program files\clipmonger\clipmonger.exe");
        let portable = guid_for_path(r"c:\users\me\clipmonger-0.6.0\clipmonger.exe");
        assert_ne!(installed, portable);
        assert_eq!(
            installed,
            guid_for_path(r"c:\program files\clipmonger\clipmonger.exe")
        );
        assert_eq!(installed >> 64, TRAY_GUID_PREFIX >> 64);
    }
}
