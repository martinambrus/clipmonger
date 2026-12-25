//! Clipboard-only feedback through the UI's existing tray icon.
use crate::tray_identity::{self, Address, Claim, Identity};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::Mutex;
use windows::core::{w, GUID, HSTRING};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    DefSubclassProc, SetWindowSubclass, Shell_NotifyIconW, NIF_GUID, NIF_INFO, NIF_TIP, NIIF_INFO,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;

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

/// Claim the tray GUID for the life of this process. Windows drops the mutex
/// with the last handle, so a killed process leaves no claim behind.
#[must_use]
pub fn claim_tray_identity() -> Claim {
    let name = HSTRING::from(format!("Local\\ClipmongerTray-{:032x}", tray_guid()));
    // SAFETY: the name is terminated and outlives the call; GetLastError is
    // read before any other call, and only a handle just opened is closed.
    #[allow(unsafe_code)]
    unsafe {
        match CreateMutexW(None, false, &name) {
            // A handle kept here would outlive the owner and block the next.
            Ok(handle) if GetLastError() == ERROR_ALREADY_EXISTS => {
                let _ = CloseHandle(handle);
                Claim::Theirs
            }
            // Never closed: the open handle is the claim.
            Ok(_) => Claim::Ours,
            Err(_) => Claim::Unknown,
        }
    }
}

/// Remove the icon a dead process left under the tray GUID. Failing is normal:
/// there is usually none.
pub fn delete_stale_icon() {
    let data = NOTIFYICONDATAW {
        cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or_default(),
        uFlags: NIF_GUID,
        guidItem: GUID::from_u128(tray_guid()),
        ..Default::default()
    };
    // SAFETY: data is initialized and valid for this synchronous call.
    #[allow(unsafe_code)]
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &raw const data);
    }
}

static TRAY_WINDOW: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static TRAY_HAS_GUID: AtomicBool = AtomicBool::new(false);
/// The tooltip last asked for, and the message Explorer sends as it restarts.
static TIP: Mutex<String> = Mutex::new(String::new());
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Retain the handle while the launcher retains the tray icon. Call on the
/// thread that owns the window.
pub fn set_tray_window(hwnd: *mut std::ffi::c_void, identity: Identity) {
    TRAY_HAS_GUID.store(identity == Identity::Guid, Ordering::Relaxed);
    TRAY_WINDOW.store(hwnd, Ordering::Relaxed);
    // SAFETY: the name is a literal; the window is the live tray window of
    // this thread and the procedure lives as long as the program.
    #[allow(unsafe_code)]
    unsafe {
        let message = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR_CREATED.store(message, Ordering::Relaxed);
        let _ = SetWindowSubclass(HWND(hwnd), Some(keep_tip), 1, 0);
    }
}

/// tray-icon adds its icon again after an Explorer restart with the tooltip it
/// was built with, knowing nothing of [`set_tip`]: give it the last one.
#[allow(unsafe_code)]
unsafe extern "system" fn keep_tip(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: the arguments are those the window was just called with.
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message != 0 && message == TASKBAR_CREATED.load(Ordering::Relaxed) {
        // After the call above, which is where the icon is added.
        let tip = TIP.lock().map(|tip| tip.clone()).unwrap_or_default();
        if !tip.is_empty() {
            change_icon(|hwnd, address| tip_data(hwnd, address, &tip));
        }
    }
    result
}

/// A change to the icon at `address`, still without anything to change.
fn icon_change(hwnd: HWND, address: Address) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or_default(),
        hWnd: hwnd,
        ..Default::default()
    };
    match address {
        Address::Guid => {
            data.uFlags |= NIF_GUID;
            data.guidItem = GUID::from_u128(tray_guid());
        }
        Address::Id(id) => data.uID = id,
    }
    data
}

fn tip_data(hwnd: HWND, address: Address, tip: &str) -> NOTIFYICONDATAW {
    let mut data = icon_change(hwnd, address);
    data.uFlags |= NIF_TIP;
    for (out, ch) in data.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
        *out = ch;
    }
    data
}

fn balloon_data(hwnd: HWND, address: Address, message: &str) -> NOTIFYICONDATAW {
    let mut data = icon_change(hwnd, address);
    data.uFlags |= NIF_INFO;
    data.dwInfoFlags = NIIF_INFO;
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

/// Send a best-effort change to the tray icon.
fn change_icon(data: impl Fn(HWND, Address) -> NOTIFYICONDATAW) {
    let hwnd = TRAY_WINDOW.load(Ordering::Relaxed);
    if hwnd.is_null() {
        return;
    }
    let identity = if TRAY_HAS_GUID.load(Ordering::Relaxed) {
        Identity::Guid
    } else {
        Identity::WindowAndId
    };
    for address in tray_identity::addresses(identity) {
        let data = data(HWND(hwnd), address);
        // SAFETY: data is initialized, terminated and valid for this synchronous call.
        #[allow(unsafe_code)]
        let changed = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) };
        if changed.as_bool() {
            break;
        }
    }
}

/// Show a best-effort balloon without opening or focusing the popup.
pub fn show(message: &str) {
    change_icon(|hwnd, address| balloon_data(hwnd, address, message));
}

/// Set the icon's tooltip. tray-icon's own `set_tooltip` leaves the GUID out,
/// so the shell refuses it for an icon that was added with one.
pub fn set_tip(tip: &str) {
    if let Ok(mut last) = TIP.lock() {
        tip.clone_into(&mut last);
    }
    change_icon(|hwnd, address| tip_data(hwnd, address, tip));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notice_modifies_the_existing_guid_icon_with_terminated_text() {
        let data = balloon_data(
            HWND::default(),
            Address::Guid,
            crate::strings::text("paste.manual"),
        );
        assert_eq!(data.uFlags, NIF_GUID | NIF_INFO);
        assert_eq!(data.guidItem, GUID::from_u128(tray_guid()));
        let end = data.szInfo.iter().position(|ch| *ch == 0).unwrap();
        assert_eq!(
            String::from_utf16(&data.szInfo[..end]).unwrap(),
            "Copied — paste it yourself"
        );
        assert_eq!(
            balloon_data(HWND::default(), Address::Guid, &"é".repeat(500)).szInfo[255],
            0
        );
    }

    #[test]
    fn a_tooltip_names_the_guid_icon_and_stays_terminated() {
        let data = tip_data(HWND::default(), Address::Guid, "Clipmonger\nPaused");
        assert_eq!(data.uFlags, NIF_GUID | NIF_TIP);
        assert_eq!(data.guidItem, GUID::from_u128(tray_guid()));
        let tip = data.szTip;
        let end = tip.iter().position(|ch| *ch == 0).unwrap();
        assert_eq!(
            String::from_utf16(&tip[..end]).unwrap(),
            "Clipmonger\nPaused"
        );
        let long = tip_data(HWND::default(), Address::Id(2), &"é".repeat(500));
        assert_eq!((long.uFlags, long.uID), (NIF_TIP, 2));
        assert_eq!(long.szTip[127], 0);
    }

    #[test]
    fn notice_for_an_icon_without_the_guid_uses_its_number() {
        let data = balloon_data(HWND::default(), Address::Id(2), "text");
        assert_eq!(data.uFlags, NIF_INFO);
        assert_eq!(data.uID, 2);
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
