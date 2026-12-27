//! Raw Win32 helpers: the primary unsafe FFI boundary. Additional direct
//! calls in `helper` and `hotkeys` have function-scoped allowances. Task
//! registration and consent FFI are contained in this module.
//! Every unsafe operation requires its caller to uphold the documented contract.
#![allow(unsafe_code)]

#[cfg(windows)]
use std::ffi::{c_void, OsString};
#[cfg(windows)]
use std::os::windows::ffi::OsStringExt;
#[cfg(windows)]
use std::sync::mpsc::Sender;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HWND};
#[cfg(windows)]
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_QUERY};
#[cfg(windows)]
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    GetWindowThreadProcessId, PostMessageW, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW,
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
    WM_CLOSE, WM_CREATE, WM_DESTROY, WNDCLASSEXW,
};

/// Wait for modifier keys to be released without injecting key-up events.
///
/// # Errors
/// Returns an error if the modifiers remain held until the deadline.
#[cfg(windows)]
pub fn wait_modifiers_released(
    timeout: std::time::Duration,
) -> clipmonger_platform::types::Result<()> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let deadline = std::time::Instant::now() + timeout;
    // Shift, Control, Alt, left/right Windows keys.
    let keys = [0x10, 0x11, 0x12, 0x5b, 0x5c];
    loop {
        // Safety: GetAsyncKeyState accepts each of these virtual-key codes.
        if keys
            .iter()
            .all(|key| unsafe { GetAsyncKeyState(*key) } >= 0)
        {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(clipmonger_platform::types::Error::Denied(
                "modifiers remained held".into(),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, SetForegroundWindow,
};

/// Last Win32 error as a short string.
#[cfg(windows)]
pub(crate) fn last_error() -> String {
    // Safety: GetLastError only reads the calling thread's error slot.
    let code = unsafe { GetLastError() };
    format!("win32 error {code}")
}

/// Security attributes that let only SYSTEM and this process's user open a
/// named pipe (protected DACL, no inherited or default entries). The elevated
/// helper runs as the same user, so it still connects; another account, even
/// an administrator, does not.
#[cfg(windows)]
pub struct OwnerOnlySecurity {
    descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
    attributes: windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
}

#[cfg(windows)]
impl OwnerOnlySecurity {
    /// Build the descriptor for the current process token's user.
    ///
    /// # Errors
    /// Returns the Win32 error of the token query or SDDL conversion.
    pub fn new() -> Result<Self, String> {
        let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{})", current_user_sid()?);
        let wide = to_wide(&sddl);
        let mut descriptor = std::ptr::null_mut();
        // Safety: NUL-terminated SDDL; the returned descriptor is LocalFree'd on drop.
        let ok = unsafe {
            windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                1, // SDDL_REVISION_1
                &raw mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || descriptor.is_null() {
            return Err(last_error());
        }
        Ok(Self {
            descriptor,
            attributes: windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
                nLength: u32::try_from(std::mem::size_of::<
                    windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
                >())
                .unwrap_or(0),
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            },
        })
    }

    /// Pointer for `CreateNamedPipeW` (tokio's
    /// `create_with_security_attributes_raw`); valid while `self` lives.
    #[must_use]
    pub fn as_ptr(&mut self) -> *mut c_void {
        (&raw mut self.attributes).cast()
    }
}

#[cfg(windows)]
impl Drop for OwnerOnlySecurity {
    fn drop(&mut self) {
        // Safety: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            windows_sys::Win32::Foundation::LocalFree(self.descriptor.cast());
        }
    }
}

/// The current process token's user SID as `S-1-5-...`.
#[cfg(windows)]
fn current_user_sid() -> Result<String, String> {
    use windows_sys::Win32::Security::{TokenUser, SID_AND_ATTRIBUTES};
    let mut token: HANDLE = std::ptr::null_mut();
    // Safety: pseudo-handle of this process; the token is closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(last_error());
    }
    let result = (|| {
        let mut length = 0;
        // Safety: size query with a null buffer.
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &raw mut length);
        }
        if length == 0 {
            return Err(last_error());
        }
        let mut buffer = vec![0usize; (length as usize).div_ceil(std::mem::size_of::<usize>())];
        // Safety: aligned buffer of at least `length` bytes.
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                length,
                &raw mut length,
            )
        } == 0
        {
            return Err(last_error());
        }
        // Safety: TOKEN_USER starts with SID_AND_ATTRIBUTES; the SID lives in `buffer`.
        let sid = unsafe { (*(buffer.as_ptr().cast::<SID_AND_ATTRIBUTES>())).Sid };
        let mut text = std::ptr::null_mut();
        // Safety: valid SID; the string is LocalFree'd below.
        if unsafe {
            windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW(sid, &raw mut text)
        } == 0
        {
            return Err(last_error());
        }
        let mut len = 0;
        // Safety: NUL-terminated UTF-16 from the conversion.
        unsafe {
            while *text.add(len) != 0 {
                len += 1;
            }
        }
        // Safety: `len` bounded by the terminator found above.
        let sid = String::from_utf16(unsafe { std::slice::from_raw_parts(text, len) })
            .map_err(|_| "non-Unicode SID".to_string());
        // Safety: allocated by ConvertSidToStringSidW.
        unsafe {
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        sid
    })();
    // Safety: token from OpenProcessToken above.
    unsafe {
        CloseHandle(token);
    }
    result
}

/// Encode as nul-terminated UTF-16 for Win32 `*W` calls.
#[cfg(windows)]
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

// The clipboard handles use kernel32 global-memory APIs. Declare this tiny
// boundary locally instead of enabling a new windows-sys feature/dependency.
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "GlobalSize"]
    fn clipboard_global_size(handle: HANDLE) -> usize;
    #[link_name = "GlobalLock"]
    fn clipboard_global_lock(handle: HANDLE) -> *mut c_void;
    #[link_name = "GlobalUnlock"]
    fn clipboard_global_unlock(handle: HANDLE) -> i32;
}

#[cfg(windows)]
struct ClipboardDataLock(HANDLE);

#[cfg(windows)]
impl Drop for ClipboardDataLock {
    fn drop(&mut self) {
        // Safety: the guard owns exactly one successful GlobalLock and the
        // clipboard remains exclusively open until this guard is dropped.
        unsafe {
            clipboard_global_unlock(self.0);
        }
    }
}

/// Inspect native bytes without first copying the entire clipboard handle.
/// The caller must hold an exclusive clipboard session for the whole call. The callback cannot retain the borrowed memory. No handle
/// is freed: the clipboard owns it, and the lock guard only unlocks it.
#[cfg(windows)]
pub(crate) fn with_clipboard_bytes<T>(
    id: u32,
    inspect: impl FnOnce(&[u8]) -> clipmonger_platform::types::Result<T>,
) -> clipmonger_platform::types::Result<T> {
    use clipmonger_platform::types::Error;
    // Safety: all callers hold an exclusive clipboard session while this
    // handle is inspected.
    let handle = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardData(id) };
    if handle.is_null() {
        return Err(Error::Unavailable(
            "clipboard format has no data".to_string(),
        ));
    }
    // Safety: handle was returned by GetClipboardData for a byte-backed format.
    let len = unsafe { clipboard_global_size(handle) };
    if len == 0 {
        return inspect(&[]);
    }
    if isize::try_from(len).is_err() {
        return Err(Error::TooLarge(
            "native clipboard handle over addressable limit".to_string(),
        ));
    }
    // Safety: the byte-backed clipboard handle is valid and remains owned by
    // the clipboard. The matching unlock is owned by the RAII guard below.
    let ptr = unsafe { clipboard_global_lock(handle) };
    if ptr.is_null() {
        return Err(Error::Io(format!(
            "clipboard data lock failed: {}",
            last_error()
        )));
    }
    let _lock = ClipboardDataLock(handle);
    // Safety: GlobalLock exposes len initialized native bytes, len fits
    // isize, and the lock/session outlive this non-escaping borrowed slice.
    inspect(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) })
}

// ---------------------------------------------------------------------------
// Clipboard session owner
// ---------------------------------------------------------------------------

/// Message-only window that owns one clipboard session. Opening with a real
/// window makes the open exclusive: two `OpenClipboard(NULL)` callers do not
/// exclude each other, and the other side's `CloseClipboard` ends ours
/// mid-operation. Created, used and destroyed on the calling thread.
#[cfg(windows)]
pub(crate) struct ClipboardWindow(HWND);

#[cfg(windows)]
impl ClipboardWindow {
    /// Create the window, or `None` when the session refuses one.
    #[cfg(windows)]
    pub(crate) fn new() -> Option<Self> {
        let class = to_wide("STATIC");
        // Safety: "STATIC" is a predefined class; message-only parent, no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        (!hwnd.is_null()).then_some(Self(hwnd))
    }

    /// The window handle, for `OpenClipboard`.
    #[cfg(windows)]
    pub(crate) fn hwnd(&self) -> HWND {
        self.0
    }
}

#[cfg(windows)]
impl Drop for ClipboardWindow {
    #[cfg(windows)]
    fn drop(&mut self) {
        // Safety: the window was created on this thread and is destroyed exactly once.
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Message-only monitor pump
// ---------------------------------------------------------------------------

/// The global-hotkey manager owns a raw HWND, so it is not auto-`Send`.
// Safety: every `WinHotkeys` is created and used from its owning pump
// thread only (the daemon keeps one manager on the backend thread); the
// handle is never touched concurrently.
#[cfg(windows)]
unsafe impl Send for crate::hotkeys::WinHotkeys {}

#[cfg(windows)]
static PENDING_STARTUP: crate::pump_startup::Registry = crate::pump_startup::Registry::new();

/// RAII handle for the hidden-window clipboard listener thread.
///
/// The HWND is stored as `usize` (handle values round-trip losslessly) so
/// this handle stays `Send`; the pump thread reconstitutes it locally.
#[cfg(windows)]
pub(crate) struct PumpHandle {
    hwnd: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl PumpHandle {
    /// Ask the pump to exit; retain its join owner until it finishes.
    #[cfg(windows)]
    pub(crate) fn stop(&mut self) {
        // Safety: hwnd names a live message-only window owned by the pump thread.
        #[cfg(windows)]
        unsafe {
            PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0);
        }
        if let Some(thread) = self.thread.take() {
            PENDING_STARTUP.retain(thread);
        }
    }
}

/// Window procedure: forwards `WM_CLIPBOARDUPDATE` wakes to the channel.
#[cfg(windows)]
unsafe extern "system" fn monitor_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    match msg {
        WM_CREATE => {
            // Safety: lParam is the CREATESTRUCT passed by CreateWindowExW below.
            let create = unsafe {
                &*(lparam as *const windows_sys::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
            };
            // Safety: lpCreateParams is the Box<Sender> pointer handed to CreateWindowExW.
            #[cfg(windows)]
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            }
            0
        }
        WM_CLIPBOARDUPDATE => {
            // Before the wake: the worker may look after the owner is gone.
            #[cfg(windows)]
            note_clipboard_owner();
            // Safety: USERDATA holds the Sender installed at WM_CREATE for this window.
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Sender<()>;
            if !ptr.is_null() {
                // Safety: pointer is valid until WM_DESTROY reclaims the Box.
                let _ = unsafe { &*ptr }.send(());
            }
            0
        }
        WM_DESTROY => {
            // Safety: reclaim the Box<Sender> installed at WM_CREATE; no further messages use it.
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Sender<()>;
            if !ptr.is_null() {
                drop(unsafe { Box::from_raw(ptr) });
                // Safety: clearing USERDATA after reclaiming; window is being destroyed.
                #[cfg(windows)]
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
            }
            // Safety: no preconditions beyond calling on the window's thread.
            #[cfg(windows)]
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => {
            // Safety: default handler for unhandled messages; hwnd is valid during dispatch.
            #[cfg(windows)]
            unsafe {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
    }
}

/// Tells the refused-copy memory who owns the clipboard at its present
/// number. Needs no open clipboard and never waits for another program.
#[cfg(windows)]
fn note_clipboard_owner() {
    let number = clipboard_win::raw::seq_num();
    let Some(pid) = clipboard_owner_pid() else {
        return;
    };
    // A change between the two reads would pair the owner with the wrong one.
    if let Some(number) = number.filter(|_| clipboard_win::raw::seq_num() == number) {
        crate::capture_policy::RefusedCopy::shared().note_owner(number.get(), pid);
    }
}

/// Spawn the pump thread: hidden `HWND_MESSAGE` window plus
/// `AddClipboardFormatListener`; `WM_CLIPBOARDUPDATE` posts `()` to `wakes`.
///
/// The window is created on the pump thread itself: Win32 delivers a
/// window's messages to the thread that created it, so creating it on the
/// caller and pumping elsewhere would starve the pump (no wakes) and wedge
/// `stop` (the `WM_CLOSE` wake would sit in the caller's queue while the
/// pump's `join` waits forever).
#[cfg(windows)]
pub(crate) fn start_pump(wakes: Sender<()>) -> Result<PumpHandle, String> {
    let started = PENDING_STARTUP.start(
        std::time::Duration::from_secs(5),
        move |cancel| {
            let class: Vec<u16> = to_wide("ClipmongerMonitor");
            // Safety: GetModuleHandleW(null) returns the current module handle or fails.
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                return Err("monitor startup cancelled".to_string());
            }
            let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
            if instance.is_null() {
                return Err(format!("GetModuleHandleW failed: {}", last_error()));
            }
            let mut class_info = WNDCLASSEXW {
                cbSize: u32::try_from(std::mem::size_of::<WNDCLASSEXW>()).unwrap_or(u32::MAX),
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(monitor_wndproc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                return Err("monitor startup cancelled".to_string());
            }
            // Safety: class struct is fully initialised; Atom 0 means failure or already-registered.
            let atom = unsafe { RegisterClassExW(&raw mut class_info) };
            if atom == 0 {
                // Safety: reading the thread error slot after a failed call.
                let code = unsafe { GetLastError() };
                if code != ERROR_CLASS_ALREADY_EXISTS {
                    return Err(format!("RegisterClassExW failed: win32 error {code}"));
                }
            }
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                return Err("monitor startup cancelled".to_string());
            }
            let boxed: Box<Sender<()>> = Box::new(wakes);
            let param = Box::into_raw(boxed).cast::<c_void>();
            // Safety: class is registered, strings are nul-terminated, param is reclaimed at WM_DESTROY.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    class.as_ptr(),
                    0,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    HWND_MESSAGE,
                    std::ptr::null_mut(),
                    instance,
                    param,
                )
            };
            if hwnd.is_null() {
                drop(unsafe { Box::from_raw(param.cast::<Sender<()>>()) });
                return Err(format!("CreateWindowExW failed: {}", last_error()));
            }
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                // Safety: this thread owns the just-created window and its sender.
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                }
                return Err("monitor startup cancelled".to_string());
            }
            // Safety: hwnd names a live window created above on this thread.
            let added = unsafe { AddClipboardFormatListener(hwnd) };
            if added == 0 {
                let err = format!("AddClipboardFormatListener refused: {}", last_error());
                // Safety: listener never attached; tearing down the window created above.
                // (DestroyWindow runs WM_DESTROY synchronously, which reclaims
                // the boxed sender, so it must not be reclaimed again here.)
                #[cfg(windows)]
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                }
                return Err(err);
            }
            Ok(hwnd as usize)
        },
        |_| {
            // Safety: standard pump; GetMessageW returns 0 only on WM_QUIT.
            // WM_CLOSE (posted by `stop`) falls through to DefWindowProc, which
            // destroys the window; WM_DESTROY posts the quit that ends this loop.
            // A stalled stop remains owned and blocks replacement.
            #[cfg(windows)]
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&raw const msg);
                }
            }
        },
        |hwnd| {
            // Safety: cleanup runs on the creating thread, including abandoned readiness.
            unsafe {
                let hwnd = hwnd as HWND;
                RemoveClipboardFormatListener(hwnd);
                if windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd) != 0 {
                    windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                }
            }
        },
    )?;
    Ok(PumpHandle {
        hwnd: started.value,
        thread: Some(started.thread),
    })
}

// ---------------------------------------------------------------------------
// Foreground window + integrity
// ---------------------------------------------------------------------------

/// Foreground window handle, or `None` when there is none.
#[must_use]
#[cfg(windows)]
pub fn foreground_hwnd() -> Option<HWND> {
    // Safety: GetForegroundWindow takes no arguments and has no preconditions.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        None
    } else {
        Some(hwnd)
    }
}

/// Whether `hwnd` still names an existing window.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[must_use]
#[cfg(windows)]
pub fn is_window(hwnd: HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
    // Safety: IsWindow only validates the handle value.
    #[cfg(windows)]
    unsafe {
        IsWindow(hwnd) != 0
    }
}

/// Whether `hwnd` names a window that is shown; a dead handle is not.
#[must_use]
#[cfg(windows)]
pub fn is_visible(hwnd: i64) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    // Safety: IsWindowVisible only queries the handle value.
    unsafe { IsWindowVisible(hwnd as HWND) != 0 }
}

/// Request foreground without joining another thread's input queue. Windows
/// may complete a cross-thread request asynchronously, so confirm it with a
/// bounded message before checking the foreground.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[cfg(windows)]
pub fn activate_window(hwnd: HWND) -> bool {
    activate_with(
        || foreground_hwnd() == Some(hwnd),
        // Safety: the handle is passed to the window manager without attaching queues.
        || unsafe { SetForegroundWindow(hwnd) != 0 },
        || confirm_foreground_message(hwnd),
    )
}

#[cfg(windows)]
fn request_foreground(hwnd: HWND) -> bool {
    // Safety: a handle value is passed to the window manager without
    // attaching input queues.
    foreground_hwnd() == Some(hwnd) || unsafe { SetForegroundWindow(hwnd) != 0 }
}

#[cfg(windows)]
fn confirm_foreground_message(hwnd: HWND) -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL,
    };
    // Safety: the result slot is valid; the message carries no pointers.
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        if thread == 0 {
            return false;
        }
        if thread != GetCurrentThreadId() {
            let mut result = 0;
            if SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                100,
                &raw mut result,
            ) == 0
            {
                return false;
            }
        }
        true
    }
}

#[cfg(windows)]
fn confirm_foreground(hwnd: HWND) -> bool {
    confirm_foreground_message(hwnd) && foreground_hwnd() == Some(hwnd)
}

/// Server process id of a connected named-pipe client handle, or `None`
/// when it cannot be determined (the helper's check that it talks to our
/// own daemon binary).
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[must_use]
#[cfg(windows)]
pub fn pipe_server_pid(pipe_handle: *mut std::ffi::c_void) -> Option<u32> {
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    let mut pid: u32 = 0;
    // Safety: handle is the caller's live pipe client handle; pid slot is
    // valid for the call.
    let ok = unsafe { GetNamedPipeServerProcessId(pipe_handle, &raw mut pid) };
    if ok == 0 {
        None
    } else {
        Some(pid)
    }
}

/// Foreground window as a handle value (daemon seam, no Win32 types).
#[must_use]
#[cfg(windows)]
pub fn foreground_window_id() -> Option<i64> {
    foreground_hwnd().map(|hwnd| hwnd as i64)
}

/// Whether `hwnd` is minimised.
#[must_use]
#[cfg(windows)]
pub(crate) fn is_minimised(hwnd: HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;
    // Safety: IsIconic only queries the handle value.
    unsafe { IsIconic(hwnd) != 0 }
}

/// Whether the compositor hides `hwnd` although it counts as visible.
#[must_use]
#[cfg(windows)]
pub(crate) fn is_cloaked(hwnd: HWND) -> bool {
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    let mut cloaked = 0u32;
    // Safety: the buffer is a writable u32 of the size passed.
    let status =
        unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), 4) };
    status == 0 && cloaked != 0
}

/// Left, top, right and bottom of the frame the compositor draws, in physical
/// pixels whatever the caller's DPI awareness.
#[must_use]
#[cfg(windows)]
pub(crate) fn extended_frame_bounds(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // Safety: the buffer is a writable RECT of the size passed.
    let status = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut rect).cast(),
            16,
        )
    };
    (status == 0).then_some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Window class of a paste target, empty when it cannot be read.
#[must_use]
#[cfg(windows)]
pub fn window_class(handle: &clipmonger_platform::types::PlatformHandle) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let clipmonger_platform::types::PlatformHandle::WinHwnd(hwnd) = handle else {
        return String::new();
    };
    let mut name = [0u16; 256];
    // SAFETY: the buffer is valid for the length passed; a dead handle gives 0.
    let length = unsafe { GetClassNameW(*hwnd as _, name.as_mut_ptr(), 256) };
    String::from_utf16_lossy(&name[..usize::try_from(length).unwrap_or_default()])
}

/// Request that the verified UI popup be shown and made foreground. Returns
/// true only when foreground is observed, not merely when a request is queued.
#[must_use]
#[cfg(windows)]
pub fn show_owned_window(hwnd: i64, owner_pid: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, ShowWindowAsync, SW_RESTORE, SW_SHOW,
    };
    let window = hwnd as HWND;
    show_owned_with(
        || window_pid(window) == Some(owner_pid),
        || {
            // Safety: the window manager accepts a handle and show command;
            // the asynchronous request does not wait for the UI's thread.
            unsafe {
                let command = if IsIconic(window) == 0 {
                    SW_SHOW
                } else {
                    SW_RESTORE
                };
                ShowWindowAsync(window, command) != 0
            }
        },
        || request_foreground(window),
        || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
            loop {
                if window_pid(window) != Some(owner_pid) {
                    return false;
                }
                // Safety: both calls inspect the window manager's state only.
                if unsafe { IsWindowVisible(window) != 0 && IsIconic(window) == 0 } {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        },
        || confirm_foreground(window),
    )
}

/// Pass this process's right to set the foreground window on to `pid`.
#[must_use]
#[cfg(windows)]
pub fn allow_set_foreground(pid: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    // Safety: no pointers; without the right the call just fails.
    #[cfg(windows)]
    unsafe {
        AllowSetForegroundWindow(pid) != 0
    }
}

/// Owning process id of a `WinHwnd` handle value (daemon supervisor seam).
#[must_use]
#[cfg(windows)]
pub fn hwnd_owner_pid(hwnd: i64) -> Option<u32> {
    // Safety: i64 handle round-trips through HWND on 64-bit Windows (the
    // only target this backend supports); the query never frees it.
    window_pid(hwnd as HWND)
}

/// Owning process id of `hwnd`, or `None` when it cannot be determined.
#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "HWND is an opaque handle validated by Windows, not a pointer to dereference"
)]
#[cfg(windows)]
pub fn window_pid(hwnd: HWND) -> Option<u32> {
    let mut pid: u32 = 0;
    // Safety: pid pointer is valid for the call; return value is the thread id.
    #[cfg(windows)]
    unsafe {
        GetWindowThreadProcessId(hwnd, &raw mut pid);
    }
    if pid == 0 {
        None
    } else {
        Some(pid)
    }
}

/// Lowercased exe basename for `pid`, or `None` when it cannot be determined.
#[cfg(windows)]
pub(crate) fn process_basename(pid: u32) -> Option<String> {
    // Safety: OpenProcess with a query flag; handle closed below on all paths.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut len: u32 = 1024;
    let mut buf = vec![0u16; len as usize];
    // Safety: buffer and length pointer are valid; handle has query rights.
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &raw mut len) };
    // Safety: handle came from OpenProcess and is still open here.
    #[cfg(windows)]
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return None;
    }
    buf.truncate(len as usize);
    let path = OsString::from_wide(&buf).to_string_lossy().into_owned();
    let base = path.rsplit(['\\', '/']).next().unwrap_or(&path);
    Some(base.to_ascii_lowercase())
}

#[allow(dead_code)]
fn window_title_hash_units(units: &[u16]) -> u64 {
    let mut hash = clipmonger_core::hash::FNV_OFFSET_BASIS;
    for unit in units {
        hash ^= u64::from(*unit);
        hash = hash.wrapping_mul(clipmonger_core::hash::FNV_PRIME);
    }
    hash
}

// Reject unusually large titles rather than fingerprinting a truncated prefix.
// The extra unit detects growth beyond the queried length during the read.
#[cfg(any(windows, test))]
const MAX_WINDOW_TITLE_UNITS: usize = 32_768;

#[cfg(any(windows, test))]
fn window_title_hash_with(
    length: impl FnOnce() -> i32,
    read: impl FnOnce(&mut [u16], i32) -> i32,
) -> u64 {
    let Ok(len) = usize::try_from(length()) else {
        return 0;
    };
    if len == 0 || len > MAX_WINDOW_TITLE_UNITS {
        return 0;
    }
    let Some(capacity) = len.checked_add(2) else {
        return 0;
    };
    let Ok(native_capacity) = i32::try_from(capacity) else {
        return 0;
    };
    let mut buf = vec![0u16; capacity];
    let Ok(got) = usize::try_from(read(&mut buf, native_capacity)) else {
        return 0;
    };
    if got == 0 || got > len {
        return 0;
    }
    window_title_hash_units(&buf[..got])
}

/// FNV-1a hash of the window title; 0 when the title is unavailable.
#[cfg(windows)]
pub(crate) fn window_title_hash(hwnd: HWND) -> u64 {
    window_title_hash_with(
        // Safety: the API accepts any HWND; a stale or inaccessible one may fail.
        || unsafe { GetWindowTextLengthW(hwnd) },
        // Safety: the slice is initialized and its length equals the supplied capacity.
        |buf, capacity| unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), capacity) },
    )
}

/// The mandatory integrity RID, or `None` for an inaccessible process/token.
/// These queries never send messages to the process being inspected.
#[cfg(windows)]
pub(crate) fn process_integrity_level(pid: u32) -> Option<u32> {
    // Safety: query-only process access; the owned handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let level = token_integrity_level(process);
    // Safety: the handle came from OpenProcess and is still owned.
    unsafe { CloseHandle(process) };
    level
}

#[cfg(windows)]
pub(crate) fn current_process_integrity_level() -> Option<u32> {
    // Safety: the pseudo-handle is always valid and needs no close.
    token_integrity_level(unsafe { GetCurrentProcess() })
}

#[cfg(windows)]
fn token_integrity_level(process: HANDLE) -> Option<u32> {
    use windows_sys::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, IsValidSid, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL,
    };
    let mut token = std::ptr::null_mut();
    // Safety: query-only access to the supplied process and a valid out-pointer.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return None;
    }
    let level = (|| {
        let mut size = 0;
        // Safety: the first call only asks how much space the token label needs.
        unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                std::ptr::null_mut(),
                0,
                &raw mut size,
            );
        }
        if (size as usize) < std::mem::size_of::<TOKEN_MANDATORY_LABEL>() {
            return None;
        }
        let mut buffer = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        // Safety: aligned storage has at least `size` writable bytes.
        if unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                buffer.as_mut_ptr().cast(),
                size,
                &raw mut size,
            )
        } == 0
        {
            return None;
        }
        // Safety: a successful query initialized the label and its in-buffer SID.
        let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
        // Safety: the SID belongs to the still-live token information buffer.
        if unsafe { IsValidSid(sid) } == 0 {
            return None;
        }
        // Safety: a valid SID has a subauthority count; check before indexing it.
        let count = unsafe { *GetSidSubAuthorityCount(sid) };
        if count == 0 {
            return None;
        }
        // Safety: count is nonzero and the SID and its subauthorities remain live.
        Some(unsafe { *GetSidSubAuthority(sid, u32::from(count) - 1) })
    })();
    // Safety: token was opened above and is closed once, including all failures.
    unsafe { CloseHandle(token) };
    level
}

/// Whether `pid` runs elevated, or `None` when it cannot be determined.
#[must_use]
#[cfg(windows)]
pub fn process_elevated(pid: u32) -> Option<bool> {
    // Safety: OpenProcess with a query flag; handle closed below on all paths.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let elevated = token_elevated(handle);
    // Safety: handle came from OpenProcess and is still open here.
    #[cfg(windows)]
    unsafe {
        CloseHandle(handle);
    }
    elevated
}

/// Whether the current process runs elevated.
#[cfg(windows)]
pub(crate) fn current_process_elevated() -> Option<bool> {
    // Safety: GetCurrentProcess returns a pseudo-handle needing no close.
    let pseudo: HANDLE = unsafe { GetCurrentProcess() };
    token_elevated(pseudo)
}

/// Read `TokenElevation` for a process or pseudo-handle; never closes it.
#[cfg(windows)]
fn token_elevated(process: HANDLE) -> Option<bool> {
    let mut token: HANDLE = std::ptr::null_mut();
    // Safety: token pointer is valid; handle has query rights (or is the pseudo-handle).
    let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) };
    if ok == 0 || token.is_null() {
        return None;
    }
    let mut elevated: u32 = 0;
    let mut returned: u32 = 0;
    // Safety: output slot sized for a u32 elevation flag; token closed below.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevated).cast::<c_void>(),
            u32::try_from(std::mem::size_of::<u32>()).unwrap_or(u32::MAX),
            &raw mut returned,
        )
    };
    // Safety: token came from OpenProcessToken and is still open here.
    #[cfg(windows)]
    unsafe {
        CloseHandle(token);
    }
    if ok == 0 {
        None
    } else {
        Some(elevated != 0)
    }
}

// ---------------------------------------------------------------------------
// Autostart registry
// ---------------------------------------------------------------------------

/// HKCU subkey holding per-user Run values.
#[cfg(windows)]
const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// HKCU subkey holding `StartupApproved` overrides.
#[cfg(windows)]
const APPROVED_SUBKEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
/// This daemon's Run value name.
#[cfg(windows)]
pub(crate) const RUN_VALUE_NAME: &str = "clipmonger";
/// `RegCreateKeyExW` conflict: the window class is already registered.
#[cfg(windows)]
const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
/// `RegDeleteValueW`/`RegQueryValueExW` missing value.
#[cfg(windows)]
const ERROR_FILE_NOT_FOUND: u32 = 2;

/// Open (creating if needed) a HKCU subkey; caller must `RegCloseKey`.
#[cfg(windows)]
fn open_key(
    subkey: &str,
    write: bool,
) -> Result<windows_sys::Win32::System::Registry::HKEY, String> {
    let wide = to_wide(subkey);
    let mut key: windows_sys::Win32::System::Registry::HKEY = std::ptr::null_mut();
    let access = if write {
        KEY_SET_VALUE
    } else {
        KEY_QUERY_VALUE
    };
    // Safety: subkey string is nul-terminated; key slot receives the opened handle.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            access,
            std::ptr::null(),
            &raw mut key,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(format!("RegCreateKeyExW({subkey}) failed: status {status}"));
    }
    Ok(key)
}

/// Read this daemon's Run command line, or `None` when absent.
#[cfg(windows)]
pub(crate) fn run_value_get() -> Result<Option<String>, String> {
    let key = open_key(RUN_SUBKEY, false)?;
    let name = to_wide(RUN_VALUE_NAME);
    let mut kind: u32 = 0;
    let mut len: u32 = 0;
    // Safety: length query with null data; key was just opened for query.
    let status = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut kind,
            std::ptr::null_mut(),
            &raw mut len,
        )
    };
    if status != 0 {
        // Safety: key came from open_key and is still open here.
        #[cfg(windows)]
        unsafe {
            RegCloseKey(key);
        }
        return Ok(None);
    }
    let mut buf = vec![0u16; len as usize / 2 + 1];
    let mut actual: u32 = u32::try_from(buf.len())
        .unwrap_or(u32::MAX)
        .saturating_mul(2);
    // Safety: buffer sized from the length query on the same value.
    let status = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut kind,
            buf.as_mut_ptr().cast::<u8>(),
            &raw mut actual,
        )
    };
    // Safety: key came from open_key and is still open here.
    #[cfg(windows)]
    unsafe {
        RegCloseKey(key);
    }
    if status != 0 || kind != REG_SZ {
        return Ok(None);
    }
    let units = (actual as usize / 2).min(buf.len());
    let mut wide = buf[..units].to_vec();
    while wide.last() == Some(&0) {
        wide.pop();
    }
    Ok(Some(
        OsString::from_wide(&wide).to_string_lossy().into_owned(),
    ))
}

/// Write this daemon's Run command line (`REG_SZ`).
#[cfg(windows)]
pub(crate) fn run_value_set(command: &str) -> Result<(), String> {
    let key = open_key(RUN_SUBKEY, true)?;
    let name = to_wide(RUN_VALUE_NAME);
    let value = to_wide(command);
    let bytes = u32::try_from(value.len())
        .unwrap_or(u32::MAX)
        .saturating_mul(2);
    // Safety: name and value buffers are nul-terminated; key opened for set.
    let status = unsafe {
        RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_SZ,
            value.as_ptr().cast::<u8>(),
            bytes,
        )
    };
    // Safety: key came from open_key and is still open here.
    #[cfg(windows)]
    unsafe {
        RegCloseKey(key);
    }
    if status != 0 {
        return Err(format!("RegSetValueExW failed: status {status}"));
    }
    Ok(())
}

/// Delete this daemon's Run value; missing values are success.
#[cfg(windows)]
pub(crate) fn run_value_delete() -> Result<(), String> {
    let key = open_key(RUN_SUBKEY, true)?;
    let name = to_wide(RUN_VALUE_NAME);
    // Safety: name is nul-terminated; key opened for set; missing value (2) is success.
    let status = unsafe { RegDeleteValueW(key, name.as_ptr()) };
    // Safety: key came from open_key and is still open here.
    #[cfg(windows)]
    unsafe {
        RegCloseKey(key);
    }
    if status != 0 && status as u32 != ERROR_FILE_NOT_FOUND {
        return Err(format!("RegDeleteValueW failed: status {status}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Elevated-helper spawn + peer authentication (seg-04 S5)
//
// The runas/UAC served leg is manual QA only: nothing here is ever called
// from automated tests. The helper pipe name derives from the profile path
// (a rendezvous, never a credential; both sides verify the peer binary);
// NO secret travels in argv.
// ---------------------------------------------------------------------------

/// Spawn the elevated helper worker via `ShellExecuteEx` with the `runas`
/// verb (UAC consent prompt; the call returns once the prompt is answered).
/// `args` carries only `__elevated-worker --profile-dir <profile>`: the
/// worker derives the daemon pipe from the profile and both sides verify
/// the peer binary, so no secret travels in argv.
///
/// # Errors
///
/// Returns a message when the `runas` launch is refused (UAC cancel, missing
/// binary, policy block).
#[cfg(windows)]
pub fn spawn_elevated_worker(exe: &str, profile: &std::path::Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let verb = to_wide("runas");
    let file = to_wide(exe);
    let params = to_wide(&format!(
        "__elevated-worker --profile-dir {}",
        crate::helper::quote_arg(&profile.to_string_lossy())
    ));
    // Safety: zeroed struct with only documented input fields set; string
    // pointers stay alive for the call; hProcess (when returned) closed below.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>()).unwrap_or(u32::MAX);
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_HIDE;
    // Safety: info only borrows live nul-terminated buffers above.
    let ok = unsafe { ShellExecuteExW(&raw mut info) };
    if ok == 0 {
        return Err(format!("ShellExecuteEx(runas) refused: {}", last_error()));
    }
    if !info.hProcess.is_null() {
        // Safety: handle came from ShellExecuteEx with NOCLOSEPROCESS.
        #[cfg(windows)]
        unsafe {
            CloseHandle(info.hProcess);
        }
    }
    Ok(())
}

/// Full image path for `pid` (peer authentication: must equal our own exe).
#[must_use]
#[cfg(windows)]
pub fn process_image_path(pid: u32) -> Option<String> {
    // Safety: OpenProcess with a query flag; handle closed below on all paths.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut len: u32 = 32768;
    let mut buf = vec![0u16; len as usize];
    // Safety: buffer and length pointer are valid; handle has query rights.
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &raw mut len) };
    // Safety: handle came from OpenProcess and is still open here.
    #[cfg(windows)]
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return None;
    }
    buf.truncate(len as usize);
    Some(OsString::from_wide(&buf).to_string_lossy().into_owned())
}

/// Whether `pid` runs with an elevated token (daemon-side check that the
/// helper peer is high-integrity).
#[must_use]
#[cfg(windows)]
pub fn process_token_high(pid: u32) -> Option<bool> {
    // Safety: OpenProcess with a query flag; handle closed below on all paths.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let elevated = token_elevated(handle);
    // Safety: handle came from OpenProcess and is still open here.
    #[cfg(windows)]
    unsafe {
        CloseHandle(handle);
    }
    elevated
}

/// Client process id of a connected named-pipe server instance, or `None`
/// when it cannot be determined (peer-authentication seam for the daemon's
/// reverse-connect helper pipe; keeps `unsafe` inside this module).
///
/// Safe wrapper by design: the handle is only passed through to the OS
/// query, never dereferenced as Rust data.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[must_use]
#[cfg(windows)]
pub fn pipe_client_pid(pipe_handle: *mut std::ffi::c_void) -> Option<u32> {
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    let mut pid: u32 = 0;
    // Safety: handle is the live connected pipe instance owned by the
    // caller; pid slot is valid for the call.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe_handle, &raw mut pid) };
    if ok == 0 {
        None
    } else {
        Some(pid)
    }
}

/// Install `Program Files` directory for the protected-path rule, from the
/// shell known-folder store (not `%ProgramFiles%`, which any process can
/// set for the processes it starts). Empty when it cannot be resolved; an
/// empty path matches nothing, so the caller falls back to portable mode.
#[must_use]
#[cfg(windows)]
pub fn program_files_dir() -> std::path::PathBuf {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};
    let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
    // Safety: valid GUID and out-pointer; the buffer is freed below.
    let hr = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_ProgramFiles,
            0,
            std::ptr::null_mut(),
            &raw mut raw,
        )
    };
    let mut path = std::path::PathBuf::new();
    if hr >= 0 && !raw.is_null() {
        let mut len = 0;
        // Safety: on success `raw` is a nul-terminated wide string.
        #[cfg(windows)]
        unsafe {
            while *raw.add(len) != 0 {
                len += 1;
            }
            path = OsString::from_wide(std::slice::from_raw_parts(raw, len)).into();
        }
    }
    if !raw.is_null() {
        // Safety: allocated by SHGetKnownFolderPath; freed exactly once.
        #[cfg(windows)]
        unsafe {
            CoTaskMemFree(raw.cast());
        };
    }
    path
}

/// 32 hex chars of OS randomness for the helper pipe rendezvous name.
#[must_use]
#[cfg(windows)]
pub fn random_pipe_segment() -> String {
    use std::fmt::Write as _;
    use windows_sys::Win32::Security::Cryptography::{
        BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    };
    let mut bytes = [0u8; 16];
    // Safety: output buffer is a live 16-byte array; null algorithm handle
    // selects the system-preferred RNG per BCRYPT_USE_SYSTEM_PREFERRED_RNG.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            u32::try_from(bytes.len()).unwrap_or(u32::MAX),
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return fallback_pipe_segment();
    }
    let mut out = String::with_capacity(32);
    for byte in &bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Non-OS fallback when the system RNG is unavailable (never preferred).
#[cfg(windows)]
fn fallback_pipe_segment() -> String {
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(windows)]
    static CTR: AtomicU64 = AtomicU64::new(0);
    let n = CTR.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    let mut x = nanos
        .wrapping_add(n.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add(u64::from(std::process::id()) << 32);
    let mut out = String::with_capacity(32);
    for _ in 0..2 {
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        let _ = write!(out, "{x:016x}");
    }
    out
}

/// Raw `StartupApproved` override blob for this daemon's value, if present.
#[cfg(windows)]
pub(crate) fn startup_approved_blob() -> Option<Vec<u8>> {
    let key = open_key(APPROVED_SUBKEY, false).ok()?;
    let name = to_wide(RUN_VALUE_NAME);
    let mut kind: u32 = 0;
    let mut len: u32 = 0;
    // Safety: length query with null data; key was just opened for query.
    let status = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut kind,
            std::ptr::null_mut(),
            &raw mut len,
        )
    };
    if status != 0 || len == 0 || len > 1 << 20 {
        // Safety: key came from open_key and is still open here.
        #[cfg(windows)]
        unsafe {
            RegCloseKey(key);
        }
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // Safety: buffer sized from the length query on the same value.
    let status = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut kind,
            buf.as_mut_ptr(),
            &raw mut len,
        )
    };
    // Safety: key came from open_key and is still open here.
    #[cfg(windows)]
    unsafe {
        RegCloseKey(key);
    }
    if status != 0 {
        return None;
    }
    buf.truncate(len as usize);
    Some(buf)
}

/// Clipboard owner's executable path, queried while the clipboard is open.
#[cfg(windows)]
pub(crate) fn clipboard_owner_executable() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::GetClipboardOwner;
    // Safety: GetClipboardOwner has no preconditions; the returned window is only queried.
    let hwnd = unsafe { GetClipboardOwner() };
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0;
    // Safety: pid is a valid out pointer; a disappearing window yields zero.
    unsafe {
        GetWindowThreadProcessId(hwnd, &raw mut pid);
    }
    if pid == 0 {
        None
    } else {
        process_image_path(pid)
    }
}

/// Process id behind the clipboard owner window.
#[cfg(windows)]
pub(crate) fn clipboard_owner_pid() -> Option<u32> {
    use windows_sys::Win32::System::DataExchange::GetClipboardOwner;
    // Safety: GetClipboardOwner has no preconditions; the returned window is only queried.
    let hwnd = unsafe { GetClipboardOwner() };
    if hwnd.is_null() {
        return None;
    }
    window_pid(hwnd)
}

/// Current physical Scroll Lock key state.
#[must_use]
#[cfg(windows)]
pub fn scroll_lock_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SCROLL};
    // Safety: GetAsyncKeyState accepts this virtual-key code.
    unsafe { GetAsyncKeyState(i32::from(VK_SCROLL)) < 0 }
}

/// Enumerate under the caller's open session, distinguishing completion from
/// failure. The legacy monitor/read iterators keep their existing behavior.
#[cfg(windows)]
pub(crate) fn clipboard_formats_checked() -> clipmonger_platform::types::Result<Vec<u32>> {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError, ERROR_SUCCESS};
    use windows_sys::Win32::System::DataExchange::EnumClipboardFormats;
    let mut ids = Vec::new();
    let mut previous = 0;
    loop {
        // Safety: caller holds an open clipboard; these calls use only a
        // format id and the calling thread's last-error slot.
        let (id, error) = unsafe {
            SetLastError(ERROR_SUCCESS);
            let id = EnumClipboardFormats(previous);
            (id, GetLastError())
        };
        if id == 0 {
            return if error == ERROR_SUCCESS {
                Ok(ids)
            } else {
                Err(clipmonger_platform::types::Error::Io(format!(
                    "clipboard enumeration failed: {error}"
                )))
            };
        }
        if ids.contains(&id) {
            return Err(clipmonger_platform::types::Error::Io(
                "clipboard enumeration repeated a format".into(),
            ));
        }
        ids.push(id);
        previous = id;
    }
}

#[cfg(test)]
mod tests {
    use super::{window_title_hash_units, window_title_hash_with, MAX_WINDOW_TITLE_UNITS};

    #[test]
    fn window_title_read_hashes_returned_utf16_units() {
        for title in ["abc", "café", "😀"] {
            let units: Vec<u16> = title.encode_utf16().collect();
            let calls = std::cell::Cell::new(0);
            let hash = window_title_hash_with(
                || {
                    calls.set(calls.get() + 1);
                    i32::try_from(units.len()).expect("fixture length fits i32")
                },
                |buf, capacity| {
                    calls.set(calls.get() + 1);
                    assert_eq!(
                        usize::try_from(capacity).expect("positive fixture capacity"),
                        units.len() + 2
                    );
                    assert_eq!(
                        buf.len(),
                        usize::try_from(capacity).expect("positive fixture capacity")
                    );
                    buf[..units.len()].copy_from_slice(&units);
                    i32::try_from(units.len()).expect("fixture length fits i32")
                },
            );
            assert_eq!(hash, window_title_hash_units(&units));
            assert_eq!(calls.get(), 2);
        }
    }

    #[test]
    fn window_title_read_rejects_unavailable_and_invalid_counts() {
        for len in [
            -1,
            0,
            i32::try_from(MAX_WINDOW_TITLE_UNITS).expect("title limit fits i32") + 1,
            i32::MAX,
        ] {
            assert_eq!(
                window_title_hash_with(|| len, |_, _| panic!("unexpected read")),
                0
            );
        }
        for got in [-1, 0, 4, i32::MAX] {
            assert_eq!(window_title_hash_with(|| 3, |_, _| got), 0);
        }
        // A shorter result is valid when the title changes between calls.
        assert_eq!(
            window_title_hash_with(
                || 3,
                |buf, _| {
                    buf[0] = u16::from(b'a');
                    1
                }
            ),
            window_title_hash_units(&[u16::from(b'a')])
        );
        // The maximum accepted query remains bounded, including terminator and growth probe.
        assert_eq!(
            window_title_hash_with(
                || i32::try_from(MAX_WINDOW_TITLE_UNITS).expect("title limit fits i32"),
                |buf, capacity| {
                    assert_eq!(buf.len(), MAX_WINDOW_TITLE_UNITS + 2);
                    assert_eq!(
                        usize::try_from(capacity).expect("positive fixture capacity"),
                        buf.len()
                    );
                    0
                }
            ),
            0
        );
    }

    #[cfg(windows)]
    #[test]
    fn window_title_hash_reads_owned_hidden_window() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};
        struct OwnedWindow(windows_sys::Win32::Foundation::HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                // Safety: this test owns the window and runs on its creating thread.
                unsafe {
                    DestroyWindow(self.0);
                }
            }
        }
        let class = super::to_wide("STATIC");
        let title = "Caption café 😀";
        let wide_title = super::to_wide(title);
        // Safety: the built-in class and title are terminated; null handles are valid
        // for an unowned top-level window, with no WS_VISIBLE style.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                wide_title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed");
        let window = OwnedWindow(hwnd);
        assert_eq!(
            super::window_title_hash(window.0),
            window_title_hash_units(&title.encode_utf16().collect::<Vec<_>>())
        );
    }

    #[test]
    fn window_title_hash_units_ascii_matches_byte_hash_for_ascii() {
        assert_eq!(
            window_title_hash_units(&"abc".encode_utf16().collect::<Vec<_>>()),
            0xe71f_a219_0541_574b
        );
        assert_eq!(
            window_title_hash_units(&"Hello".encode_utf16().collect::<Vec<_>>()),
            0x63f0_bfac_f2c0_0f6b
        );
        assert_eq!(window_title_hash_units(&[]), 0xcbf2_9ce4_8422_2325);
        assert_eq!(
            window_title_hash_units(&"abc".encode_utf16().collect::<Vec<_>>()),
            clipmonger_core::hash::fnv1a64(b"abc"),
            "ASCII units and bytes coincide but must be verified"
        );
    }

    #[test]
    fn window_title_hash_units_non_ascii_preserves_legacy_encoding() {
        let cafe_units: Vec<u16> = "café".encode_utf16().collect();
        assert_eq!(window_title_hash_units(&cafe_units), 0xb538_f990_e859_62dc);
        assert_eq!(
            window_title_hash_units(&"é".encode_utf16().collect::<Vec<_>>()),
            0xaf64_644c_8602_d3a4
        );
        let emoji_units: Vec<u16> = "😀".encode_utf16().collect();
        assert_eq!(emoji_units, vec![0xd83d, 0xde00]);
        assert_eq!(window_title_hash_units(&emoji_units), 0xe5e4_5a0a_241b_88d8);
        assert_ne!(
            window_title_hash_units(&"café".encode_utf16().collect::<Vec<_>>()),
            clipmonger_core::hash::fnv1a64("café".as_bytes()),
            "non-ASCII must differ from UTF-8 byte hash"
        );
        assert_ne!(
            window_title_hash_units(&emoji_units),
            clipmonger_core::hash::fnv1a64("😀".as_bytes())
        );
    }
}

#[cfg(any(windows, test))]
fn activate_with(
    mut is_foreground: impl FnMut() -> bool,
    mut request: impl FnMut() -> bool,
    mut confirm: impl FnMut() -> bool,
) -> bool {
    (is_foreground() || request()) && confirm() && is_foreground()
}

#[cfg(any(windows, test))]
fn show_owned_with(
    mut owned: impl FnMut() -> bool,
    mut show: impl FnMut() -> bool,
    mut request: impl FnMut() -> bool,
    mut shown: impl FnMut() -> bool,
    mut confirm: impl FnMut() -> bool,
) -> bool {
    owned() && show() && owned() && request() && shown() && owned() && confirm() && owned()
}

#[cfg(test)]
mod popup_activation_controls {
    use super::{activate_with, show_owned_with};
    use std::cell::RefCell;

    #[test]
    fn activation_confirms_accepted_request_before_reporting_success() {
        for (request, confirm, foreground_after, expected, calls) in [
            (false, true, true, false, "foreground request"),
            (true, false, true, false, "foreground request confirm"),
            (
                true,
                true,
                false,
                false,
                "foreground request confirm foreground",
            ),
            (
                true,
                true,
                true,
                true,
                "foreground request confirm foreground",
            ),
        ] {
            let trace = RefCell::new(Vec::new());
            let count = std::cell::Cell::new(0);
            let result = activate_with(
                || {
                    trace.borrow_mut().push("foreground");
                    count.set(count.get() + 1);
                    count.get() > 1 && foreground_after
                },
                || {
                    trace.borrow_mut().push("request");
                    request
                },
                || {
                    trace.borrow_mut().push("confirm");
                    confirm
                },
            );
            assert_eq!(
                (result, trace.into_inner().join(" ")),
                (expected, calls.to_string())
            );
        }
    }

    #[test]
    fn popup_requests_foreground_before_visibility_loses_permission() {
        use std::cell::Cell;
        let permission = Cell::new(true);
        let requested = Cell::new(false);
        let visible = Cell::new(false);
        let ok = show_owned_with(
            || true,
            || true,
            || {
                requested.set(permission.get());
                requested.get()
            },
            || {
                permission.set(false);
                visible.set(true);
                true
            },
            || visible.get() && requested.get(),
        );
        assert!(
            ok,
            "foreground must be requested before visibility wait loses permission"
        );
        assert!(requested.get() && visible.get());
    }

    #[test]
    fn ownership_and_failures_stop_before_later_operations() {
        for (owners, show, request, shown, confirm, expected, calls) in [
            (vec![false], true, true, true, true, false, "owner"),
            (
                vec![true, false],
                true,
                true,
                true,
                true,
                false,
                "owner show owner",
            ),
            (vec![true], false, true, true, true, false, "owner show"),
            (
                vec![true, true],
                true,
                false,
                true,
                true,
                false,
                "owner show owner request",
            ),
            (
                vec![true, true],
                true,
                true,
                false,
                true,
                false,
                "owner show owner request shown",
            ),
            (
                vec![true, true, false],
                true,
                true,
                true,
                true,
                false,
                "owner show owner request shown owner",
            ),
            (
                vec![true, true, true],
                true,
                true,
                true,
                false,
                false,
                "owner show owner request shown owner confirm",
            ),
            (
                vec![true, true, true, false],
                true,
                true,
                true,
                true,
                false,
                "owner show owner request shown owner confirm owner",
            ),
            (
                vec![true, true, true, true],
                true,
                true,
                true,
                true,
                true,
                "owner show owner request shown owner confirm owner",
            ),
        ] {
            let trace = RefCell::new(Vec::new());
            let mut owners = owners.into_iter();
            let result = show_owned_with(
                || {
                    trace.borrow_mut().push("owner");
                    owners.next().unwrap()
                },
                || {
                    trace.borrow_mut().push("show");
                    show
                },
                || {
                    trace.borrow_mut().push("request");
                    request
                },
                || {
                    trace.borrow_mut().push("shown");
                    shown
                },
                || {
                    trace.borrow_mut().push("confirm");
                    confirm
                },
            );
            assert_eq!(
                (result, trace.into_inner().join(" ")),
                (expected, calls.to_string())
            );
        }
    }
}

// Keep the actual native open specification available to host regression controls.
#[cfg(any(windows, test))]
mod installed_pin {
    pub(super) struct OpenSpec {
        pub access: u32,
        pub share: u32,
        pub disposition: u32,
        pub flags: u32,
    }

    pub(super) const OPEN: OpenSpec = OpenSpec {
        // FILE_READ_DATA / FILE_LIST_DIRECTORY (both 1) makes sharing checks
        // participate; FILE_READ_ATTRIBUTES | READ_CONTROL alone does not.
        access: 0x0001 | 0x0080 | 0x0002_0000,
        share: 0x0001,                    // FILE_SHARE_READ only
        disposition: 3,                   // OPEN_EXISTING
        flags: 0x0200_0000 | 0x0020_0000, // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
    };

    #[cfg(test)]
    mod tests {
        #[test]
        fn pin_open_requires_data_access_and_denies_write_delete_sharing() {
            let spec = &super::OPEN;
            assert_ne!(spec.access & 1, 0, "pin must request data/list access");
            assert_eq!(spec.access, 0x0002_0081);
            assert_eq!(spec.share, 1, "only read sharing is permitted");
            assert_eq!(spec.share & (2 | 4), 0);
            assert_eq!(spec.disposition, 3);
            assert_eq!(spec.flags, 0x0220_0000);
        }
    }
}

/// Native boundary for persistent helper registration. No caller supplies task XML or commands.
#[cfg(windows)]
pub(crate) mod task {
    use super::{last_error, to_wide};
    use crate::elevated_task::{self, InstallTaskArgs, RegistrarExit, TaskSnapshot};
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use windows::core::{Interface, BSTR};
    use windows::Win32::Foundation::VARIANT_BOOL;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::TaskScheduler::{
        IExecAction, ILogonTrigger, IRegisteredTask, ITaskDefinition, ITaskFolder, ITaskService,
        TaskScheduler, TASK_ACTION_EXEC, TASK_ACTION_TYPE, TASK_CREATE_OR_UPDATE,
        TASK_DONT_ADD_PRINCIPAL_ACE, TASK_INSTANCES_POLICY, TASK_LOGON_INTERACTIVE_TOKEN,
        TASK_LOGON_TYPE, TASK_RUNLEVEL_HIGHEST, TASK_RUNLEVEL_TYPE, TASK_TRIGGER_LOGON,
        TASK_TRIGGER_TYPE2,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_CANCELLED, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        AccessCheck, DuplicateToken, GetAce, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation,
        IsTokenRestricted, LookupAccountNameW, MapGenericMask, SecurityImpersonation,
        TokenElevation, TokenIntegrityLevel, TokenIsAppContainer, TokenLinkedToken, TokenUser,
        ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, GENERIC_MAPPING,
        GROUP_SECURITY_INFORMATION, INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SID_AND_ATTRIBUTES, TOKEN_DUPLICATE,
        TOKEN_ELEVATION, TOKEN_INFORMATION_CLASS, TOKEN_LINKED_TOKEN, TOKEN_QUERY,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ALL_ACCESS, FILE_APPEND_DATA,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, SYNCHRONIZE,
        VOLUME_NAME_DOS, WRITE_DAC, WRITE_OWNER,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken,
        QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const NAME: &str = "ClipmongerHelper";
    const MUTATE: u32 = DELETE | WRITE_DAC | WRITE_OWNER;
    const SECURITY_PARTS: u32 =
        OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

    struct Handle(HANDLE);
    impl Handle {
        fn new(raw: HANDLE) -> Result<Self, String> {
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                Err(last_error())
            } else {
                Ok(Self(raw))
            }
        }
    }
    impl Drop for Handle {
        fn drop(&mut self) {
            // Safety: this wrapper owns exactly one real, valid handle.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn pin_component(path: &Path) -> Result<Handle, std::io::Error> {
        let wide = wide_path(path).map_err(std::io::Error::other)?;
        let spec = &super::installed_pin::OPEN;
        // Safety: data/list and metadata/security access, no write/delete sharing;
        // the returned owned handle keeps this reservation until Drop.
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                spec.access,
                spec.share,
                std::ptr::null(),
                spec.disposition,
                spec.flags,
                std::ptr::null_mut(),
            )
        };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(Handle(raw))
        }
    }

    struct LocalMemory(*mut c_void);
    impl Drop for LocalMemory {
        fn drop(&mut self) {
            // Safety: allocated by the Win32 local allocator, owned exactly once.
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    fn win_ok(ok: i32) -> Result<(), String> {
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }
    fn native<T>(result: windows::core::Result<T>) -> Result<T, String> {
        result.map_err(|e| e.to_string())
    }
    fn wide_path(path: &Path) -> Result<Vec<u16>, String> {
        Ok(to_wide(elevated_task::path_text(path)?))
    }
    fn bstr(value: &BSTR) -> Result<String, String> {
        let text = String::from_utf16(value).map_err(|_| "non-Unicode scheduler property")?;
        if text.contains('\0') {
            return Err("NUL in scheduler property".into());
        }
        Ok(text)
    }
    fn sid_text(sid: PSID) -> Result<String, String> {
        let mut pointer = std::ptr::null_mut();
        // Safety: caller provides a SID from a validated OS security descriptor/token.
        win_ok(unsafe { ConvertSidToStringSidW(sid, &raw mut pointer) })?;
        let _memory = LocalMemory(pointer.cast());
        let mut length = 0;
        // Safety: successful conversion returns an allocated, NUL-terminated UTF-16 buffer.
        unsafe {
            while *pointer.add(length) != 0 {
                length += 1;
            }
        }
        // Safety: length was bounded by the returned SID string terminator.
        String::from_utf16(unsafe { std::slice::from_raw_parts(pointer, length) })
            .map_err(|_| "non-Unicode SID".into())
    }
    fn process_token(process: HANDLE) -> Result<Handle, String> {
        let mut token = std::ptr::null_mut();
        // Safety: valid process handle and initialized out-pointer; the returned token is owned.
        win_ok(unsafe {
            OpenProcessToken(process, TOKEN_QUERY | TOKEN_DUPLICATE, &raw mut token)
        })?;
        Handle::new(token)
    }
    fn token_value<T: Default>(
        token: &Handle,
        class: TOKEN_INFORMATION_CLASS,
    ) -> Result<T, String> {
        let mut value = T::default();
        let mut size = 0;
        // Safety: class-specific callers select T to match the documented output structure.
        win_ok(unsafe {
            GetTokenInformation(
                token.0,
                class,
                (&raw mut value).cast(),
                u32::try_from(std::mem::size_of::<T>()).map_err(|_| "token size")?,
                &raw mut size,
            )
        })?;
        Ok(value)
    }
    fn token_sid(token: &Handle) -> Result<String, String> {
        token_sid_class(token, TokenUser)
    }
    fn token_sid_class(token: &Handle, class: TOKEN_INFORMATION_CLASS) -> Result<String, String> {
        let mut length = 0;
        // Safety: zero-sized first call obtains the required buffer size.
        unsafe {
            GetTokenInformation(token.0, class, std::ptr::null_mut(), 0, &raw mut length);
        }
        if length == 0 {
            return Err(last_error());
        }
        let mut buffer = vec![0usize; (length as usize).div_ceil(std::mem::size_of::<usize>())];
        // Safety: aligned buffer has at least the requested size; its SID lives through conversion.
        win_ok(unsafe {
            GetTokenInformation(
                token.0,
                class,
                buffer.as_mut_ptr().cast(),
                length,
                &raw mut length,
            )
        })?;
        // Safety: TokenUser and TokenIntegrityLevel both start with SID_AND_ATTRIBUTES in the aligned buffer.
        sid_text(unsafe { (*(buffer.as_ptr().cast::<SID_AND_ATTRIBUTES>())).Sid })
    }
    fn medium_token(token: &Handle) -> Result<(), String> {
        let integrity = token_sid_class(token, TokenIntegrityLevel)?;
        let level = integrity
            .strip_prefix("S-1-16-")
            .and_then(|level| level.parse::<u32>().ok());
        if !level.is_some_and(|level| (0x2000..0x3000).contains(&level))
            || token_value::<TOKEN_ELEVATION>(token, TokenElevation)?.TokenIsElevated != 0
            || token_value::<u32>(token, TokenIsAppContainer)? != 0
            // Safety: query the still-owned token; no impersonation or mutation.
            || unsafe { IsTokenRestricted(token.0) } != 0
        {
            return Err(
                "requester must be the original unrestricted medium-integrity daemon".into(),
            );
        }
        Ok(())
    }
    fn impersonation_token(token: &Handle) -> Result<Handle, String> {
        let mut raw = std::ptr::null_mut();
        // Safety: duplicate the pinned requester token solely for AccessCheck, never impersonate it.
        win_ok(unsafe { DuplicateToken(token.0, SecurityImpersonation, &raw mut raw) })?;
        Handle::new(raw)
    }
    fn owner(sd: PSECURITY_DESCRIPTOR) -> Result<String, String> {
        let mut sid = std::ptr::null_mut();
        let mut defaulted = 0;
        // Safety: sd is a valid descriptor returned by GetSecurityInfo or SDDL conversion.
        win_ok(unsafe { GetSecurityDescriptorOwner(sd, &raw mut sid, &raw mut defaulted) })?;
        sid_text(sid)
    }
    fn granted_access(sd: PSECURITY_DESCRIPTOR, token: &Handle) -> Result<u32, String> {
        let mapping = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ,
            GenericWrite: FILE_GENERIC_WRITE,
            GenericExecute: FILE_GENERIC_EXECUTE,
            GenericAll: FILE_ALL_ACCESS,
        };
        let mut privileges = [0u64; 128];
        let mut length = u32::try_from(std::mem::size_of_val(&privileges))
            .map_err(|_| "privilege buffer size")?;
        let mut granted = 0;
        let mut status = 0;
        // Safety: valid descriptor, impersonation token, generic mapping, aligned writable privilege buffer and outputs.
        win_ok(unsafe {
            AccessCheck(
                sd,
                token.0,
                0x0200_0000,
                &raw const mapping,
                privileges.as_mut_ptr().cast(),
                &raw mut length,
                &raw mut granted,
                &raw mut status,
            )
        })?;
        if status == 0 {
            return Err("effective access query denied".into());
        }
        Ok(granted)
    }
    fn allowed_writes(sd: PSECURITY_DESCRIPTOR) -> Result<Vec<(String, u32)>, String> {
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl = std::ptr::null_mut();
        // Safety: valid pinned object's descriptor and initialized DACL outputs.
        win_ok(unsafe {
            GetSecurityDescriptorDacl(sd, &raw mut present, &raw mut acl, &raw mut defaulted)
        })?;
        if present == 0 || acl.is_null() {
            return Err("installed object has no DACL".into());
        }
        let mut grants = Vec::new();
        // Safety: ACL belongs to the still-owned valid descriptor.
        for index in 0..u32::from(unsafe { (*acl).AceCount }) {
            let mut pointer = std::ptr::null_mut();
            // Safety: index is in the valid ACL's advertised range.
            win_ok(unsafe { GetAce(acl, index, &raw mut pointer) })?;
            // Safety: GetAce returns a valid ACE header.
            let header = unsafe { &*pointer.cast::<ACE_HEADER>() };
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 || header.AceType == 1 {
                continue;
            }
            if header.AceType != 0
                || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
            {
                return Err("unsupported installed permission entry".into());
            }
            // Safety: the checked ACE is a plain allow entry containing a mask and valid SID.
            let ace = unsafe { &*pointer.cast::<ACCESS_ALLOWED_ACE>() };
            let mut mask = ace.Mask;
            let mapping = GENERIC_MAPPING {
                GenericRead: FILE_GENERIC_READ,
                GenericWrite: FILE_GENERIC_WRITE,
                GenericExecute: FILE_GENERIC_EXECUTE,
                GenericAll: FILE_ALL_ACCESS,
            };
            // Safety: initialized access mask and immutable file-rights mapping.
            unsafe {
                MapGenericMask(&raw mut mask, &raw const mapping);
            }
            grants.push((sid_text((&raw const ace.SidStart).cast_mut().cast())?, mask));
        }
        Ok(grants)
    }
    fn descriptor(handle: &Handle) -> Result<LocalMemory, String> {
        let mut sd = std::ptr::null_mut();
        // Safety: query the descriptor of the pinned object, not a separately reopened path.
        let status = unsafe {
            GetSecurityInfo(
                handle.0,
                SE_FILE_OBJECT,
                SECURITY_PARTS,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut sd,
            )
        };
        if status != 0 || sd.is_null() {
            return Err(format!("file security query failed: {status}"));
        }
        Ok(LocalMemory(sd))
    }
    fn final_path(handle: &Handle) -> Result<PathBuf, String> {
        let mut buffer = vec![0u16; 32768];
        // Safety: valid pinned file/directory and a sized writable UTF-16 buffer.
        let length = unsafe {
            GetFinalPathNameByHandleW(handle.0, buffer.as_mut_ptr(), 32768, VOLUME_NAME_DOS)
        };
        if length == 0 || length >= 32768 {
            return Err(last_error());
        }
        let path = String::from_utf16(&buffer[..length as usize])
            .map_err(|_| "non-Unicode installed path")?;
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        Ok(PathBuf::from(path))
    }

    pub(crate) struct TrustedInstall {
        pub path: PathBuf,
        pub sid: String,
        _pins: Vec<Handle>,
    }
    enum ProtectionError {
        Unsafe(String),
        Unknown(String),
    }
    impl From<String> for ProtectionError {
        fn from(error: String) -> Self {
            Self::Unknown(error)
        }
    }
    impl From<ProtectionError> for String {
        fn from(error: ProtectionError) -> Self {
            match error {
                ProtectionError::Unsafe(message) | ProtectionError::Unknown(message) => message,
            }
        }
    }
    fn protected_install(path: &Path, token: &Handle) -> Result<TrustedInstall, ProtectionError> {
        let sid = token_sid(token)?;
        let access_token = impersonation_token(token)?;
        let input = elevated_task::path_text(path)?;
        let input = input.strip_prefix(r"\\?\").unwrap_or(input);
        if !elevated_task::valid_profile(input) {
            return Err(ProtectionError::Unsafe("unsupported installed path".into()));
        }
        let path = PathBuf::from(input);
        let program_files = super::program_files_dir();
        elevated_task::path_text(&program_files)?;
        if !crate::helper::protected_path_ok(&path, &program_files) {
            return Err(ProtectionError::Unsafe(
                "persistent helper requires a protected Program Files installation".into(),
            ));
        }
        let ancestors: Vec<_> = path.ancestors().collect();
        let mut pins = Vec::new();
        for candidate in ancestors.iter().rev() {
            // Ancestors remain pinned before descendants are opened. A conflicting
            // writer/deleter, including a pre-existing handle, must fail closed.
            let pin = pin_component(candidate).map_err(|error| error.to_string())?;
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // Safety: valid file/directory handle and sized output.
            win_ok(unsafe { GetFileInformationByHandle(pin.0, &raw mut info) })?;
            elevated_task::verify_component_path(
                candidate,
                &final_path(&pin)?,
                info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
            )
            .map_err(ProtectionError::Unsafe)?;
            let sd = descriptor(&pin)?;
            if owner(sd.0)? == sid {
                return Err(ProtectionError::Unsafe(
                    "requester owns installed path and can reset its permissions".into(),
                ));
            }
            let dangerous = if **candidate == path || Some(*candidate) == path.parent() {
                MUTATE
                    | FILE_WRITE_DATA
                    | FILE_APPEND_DATA
                    | FILE_WRITE_EA
                    | FILE_WRITE_ATTRIBUTES
                    | FILE_DELETE_CHILD
            } else {
                MUTATE | FILE_DELETE_CHILD
            };
            let grants = allowed_writes(sd.0)?;
            if !elevated_task::installed_acl_writers_trusted(&owner(sd.0)?, &grants, dangerous)
                || granted_access(sd.0, &access_token)? & dangerous != 0
            {
                return Err(ProtectionError::Unsafe(
                    "requester can modify or replace installed path".into(),
                ));
            }
            pins.push(pin);
        }
        Ok(TrustedInstall {
            path,
            sid,
            _pins: pins,
        })
    }
    pub(crate) fn trust_current() -> Result<TrustedInstall, String> {
        // Safety: pseudo-handle is borrowed, never placed in an owning Handle.
        let token = process_token(unsafe { GetCurrentProcess() })?;
        medium_token(&token)?;
        protected_install(&std::env::current_exe().map_err(|e| e.to_string())?, &token)
            .map_err(String::from)
    }
    struct Requester {
        process: Handle,
        token: Handle,
    }
    impl Requester {
        fn open(pid: u32) -> Result<Self, String> {
            // Safety: request only query/synchronize access and keep this same process handle until registration completes.
            let process = Handle::new(unsafe {
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid)
            })?;
            let token = process_token(process.0)?;
            medium_token(&token)?;
            let requester = Self { process, token };
            requester.alive()?;
            Ok(requester)
        }
        fn alive(&self) -> Result<(), String> {
            // Safety: pinned process handle; zero timeout never blocks.
            if unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_TIMEOUT {
                Ok(())
            } else {
                Err("original requester has exited or cannot be queried".into())
            }
        }
        fn image(&self) -> Result<PathBuf, String> {
            let mut buffer = vec![0u16; 32768];
            let mut size = 32768;
            // Safety: same pinned process handle, sized output; no PID reopen/reuse race.
            win_ok(unsafe {
                QueryFullProcessImageNameW(self.process.0, 0, buffer.as_mut_ptr(), &raw mut size)
            })?;
            Ok(PathBuf::from(
                String::from_utf16(&buffer[..size as usize])
                    .map_err(|_| "non-Unicode requester image")?,
            ))
        }
    }

    struct ComApartment;
    impl ComApartment {
        fn new() -> Result<Self, String> {
            // Safety: initialize this thread; S_OK/S_FALSE both require one balanced uninitialize, errors require none.
            native(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() })?;
            Ok(Self)
        }
    }
    impl Drop for ComApartment {
        fn drop(&mut self) {
            // Safety: exactly one successful initialization, after every local interface has dropped.
            unsafe {
                CoUninitialize();
            }
        }
    }
    fn with_folder<T>(
        operation: impl FnOnce(&ITaskFolder) -> Result<T, String>,
    ) -> Result<T, String> {
        let _apartment = ComApartment::new()?;
        // Safety: initialized COM thread, fixed local scheduler class, no aggregation.
        let service: ITaskService =
            native(unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) })?;
        let empty = VARIANT::default();
        // Safety: empty variants select the local service and current security context.
        native(unsafe { service.Connect(&empty, &empty, &empty, &empty) })?;
        // Safety: fixed root scheduler folder.
        let folder = native(unsafe { service.GetFolder(&BSTR::from("\\")) })?;
        operation(&folder)
    }
    fn task_descriptor(sddl: &str, sid: Option<&str>) -> Result<bool, String> {
        let wide = to_wide(sddl);
        let mut raw = std::ptr::null_mut();
        // Safety: validated Unicode input and descriptor out-pointer; LocalFree owns returned memory.
        win_ok(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                1,
                &raw mut raw,
                std::ptr::null_mut(),
            )
        })?;
        let sd = LocalMemory(raw);
        let mut control = 0;
        let mut revision = 0;
        // Safety: converted valid descriptor and initialized control/revision outputs.
        win_ok(unsafe { GetSecurityDescriptorControl(sd.0, &raw mut control, &raw mut revision) })?;
        if control & SE_DACL_PROTECTED == 0 {
            return Ok(false);
        }
        if !matches!(owner(sd.0)?.as_str(), "S-1-5-18" | "S-1-5-32-544") {
            return Ok(false);
        }
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl = std::ptr::null_mut();
        // Safety: converted valid descriptor and initialized outputs.
        win_ok(unsafe {
            GetSecurityDescriptorDacl(sd.0, &raw mut present, &raw mut acl, &raw mut defaulted)
        })?;
        if present == 0 || acl.is_null() {
            return Ok(false);
        }
        // Safety: DACL is part of the still-owned valid descriptor.
        if unsafe { (*acl).AceCount } != 3 {
            return Ok(false);
        }
        let mut trustees = Vec::new();
        for index in 0..3 {
            let mut pointer = std::ptr::null_mut();
            // Safety: index is within the validated ACL count.
            win_ok(unsafe { GetAce(acl, index, &raw mut pointer) })?;
            // Safety: pointer references an ACE header; reject every shape except a plain allow ACE.
            let header = unsafe { &*pointer.cast::<ACE_HEADER>() };
            if header.AceType != 0
                || header.AceFlags != 0
                || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
            {
                return Ok(false);
            }
            // Safety: a plain allow ACE with sufficient size contains the documented mask and SID.
            let ace = unsafe { &*pointer.cast::<ACCESS_ALLOWED_ACE>() };
            let trustee = sid_text((&raw const ace.SidStart).cast_mut().cast())?;
            let valid = if trustee == "S-1-5-18" || trustee == "S-1-5-32-544" {
                ace.Mask == FILE_ALL_ACCESS || ace.Mask == 0x1000_0000
            } else {
                sid.is_none_or(|sid| trustee == sid)
                    && (ace.Mask == 0xa000_0000
                        || ace.Mask == (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE))
            };
            if !valid || trustees.contains(&trustee) {
                return Ok(false);
            }
            trustees.push(trustee);
        }
        Ok(sid.is_none_or(|sid| trustees.iter().any(|s| s == sid))
            && trustees.iter().any(|s| s == "S-1-5-18")
            && trustees.iter().any(|s| s == "S-1-5-32-544"))
    }
    fn scheduler_descriptor(task: &IRegisteredTask) -> Result<String, String> {
        // Safety: valid local scheduler interface; read owner/group/DACL as Unicode SDDL.
        bstr(&native(unsafe {
            task.GetSecurityDescriptor(i32::try_from(SECURITY_PARTS).map_err(|_| "security flags")?)
        })?)
    }
    /// The scheduler reads registered SIDs back as account names (`user`,
    /// `DOMAIN\user`); resolve them so readback compares against the
    /// registered SID. SID text and an empty value pass through unchanged, so
    /// any other value still fails the comparison.
    fn account_sid(account: &str) -> Result<String, String> {
        if account.is_empty() || elevated_task::valid_sid(account) {
            return Ok(account.into());
        }
        let name = to_wide(account);
        // SECURITY_MAX_SID_SIZE (68 bytes), DWORD-aligned for the SID layout.
        let mut sid = [0u32; 17];
        let mut sid_size = u32::try_from(std::mem::size_of_val(&sid)).map_err(|_| "sid size")?;
        let mut domain = [0u16; 256];
        let mut domain_len = u32::try_from(domain.len()).map_err(|_| "domain size")?;
        let mut kind = 0;
        // Safety: NUL-terminated name, writable SID and domain buffers with their sizes.
        win_ok(unsafe {
            LookupAccountNameW(
                std::ptr::null(),
                name.as_ptr(),
                sid.as_mut_ptr().cast(),
                &raw mut sid_size,
                domain.as_mut_ptr(),
                &raw mut domain_len,
                &raw mut kind,
            )
        })?;
        sid_text(sid.as_mut_ptr().cast())
    }
    fn principal_snapshot(
        definition: &ITaskDefinition,
    ) -> Result<elevated_task::TaskPrincipal, String> {
        // Safety: valid scheduler definition; every getter result is checked.
        unsafe {
            let principal = native(definition.Principal())?;
            let mut user = BSTR::new();
            let mut logon = TASK_LOGON_TYPE::default();
            let mut level = TASK_RUNLEVEL_TYPE::default();
            native(principal.UserId(&raw mut user))?;
            native(principal.LogonType(&raw mut logon))?;
            native(principal.RunLevel(&raw mut level))?;
            Ok(elevated_task::TaskPrincipal {
                sid: account_sid(&bstr(&user)?)?,
                interactive: logon == TASK_LOGON_INTERACTIVE_TOKEN,
                highest: level == TASK_RUNLEVEL_HIGHEST,
            })
        }
    }
    fn snapshot(task: &IRegisteredTask, _sid: &str) -> Result<TaskSnapshot, String> {
        // Safety: live scheduler interface; every getter HRESULT is checked before inspecting its output.
        unsafe {
            let initial_descriptor = scheduler_descriptor(task)?;
            // Establish a read/run-only administrative descriptor before trusting
            // a definition from a task that may previously have been writable.
            let initially_protected = task_descriptor(&initial_descriptor, None)?;
            let definition = native(task.Definition())?;
            let actions = native(definition.Actions())?;
            let mut action_count = 0;
            native(actions.Count(&raw mut action_count))?;
            let mut command = BSTR::new();
            let mut arguments = BSTR::new();
            let mut directory = BSTR::new();
            let mut exec_type = false;
            if action_count == 1 {
                let action = native(actions.get_Item(1))?;
                let mut action_type = TASK_ACTION_TYPE::default();
                native(action.Type(&raw mut action_type))?;
                exec_type = action_type == TASK_ACTION_EXEC;
                if exec_type {
                    let exec: IExecAction = native(action.cast())?;
                    native(exec.Path(&raw mut command))?;
                    native(exec.Arguments(&raw mut arguments))?;
                    native(exec.WorkingDirectory(&raw mut directory))?;
                }
            }
            let principal = principal_snapshot(&definition)?;
            let triggers = native(definition.Triggers())?;
            let mut trigger_count = 0;
            native(triggers.Count(&raw mut trigger_count))?;
            let mut trigger_user = BSTR::new();
            let mut trigger_logon = false;
            let mut trigger_enabled = VARIANT_BOOL::default();
            if trigger_count == 1 {
                let trigger = native(triggers.get_Item(1))?;
                let mut kind = TASK_TRIGGER_TYPE2::default();
                native(trigger.Type(&raw mut kind))?;
                trigger_logon = kind == TASK_TRIGGER_LOGON;
                native(trigger.Enabled(&raw mut trigger_enabled))?;
                if trigger_logon {
                    let logon: ILogonTrigger = native(trigger.cast())?;
                    native(logon.UserId(&raw mut trigger_user))?;
                }
            }
            let settings = native(definition.Settings())?;
            let mut disallow = VARIANT_BOOL::default();
            let mut stop = VARIANT_BOOL::default();
            let mut enabled = VARIANT_BOOL::default();
            let mut limit = BSTR::new();
            let mut policy = TASK_INSTANCES_POLICY::default();
            let mut priority = 0;
            native(settings.DisallowStartIfOnBatteries(&raw mut disallow))?;
            native(settings.StopIfGoingOnBatteries(&raw mut stop))?;
            native(settings.Enabled(&raw mut enabled))?;
            native(settings.ExecutionTimeLimit(&raw mut limit))?;
            native(settings.MultipleInstances(&raw mut policy))?;
            native(settings.Priority(&raw mut priority))?;
            let info = native(definition.RegistrationInfo())?;
            let mut description = BSTR::new();
            native(info.Description(&raw mut description))?;
            let sddl = scheduler_descriptor(task)?;
            if sddl != initial_descriptor {
                return Err(
                    "task descriptor changed during readback; definition is unknown".into(),
                );
            }
            let descriptor_protected =
                initially_protected && task_descriptor(&sddl, Some(&principal.sid))?;
            Ok(TaskSnapshot {
                action: elevated_task::TaskAction {
                    command: bstr(&command)?,
                    arguments: bstr(&arguments)?,
                    working_directory: bstr(&directory)?,
                    count: action_count,
                    is_exec: exec_type,
                },
                principal,
                trigger: elevated_task::TaskTrigger {
                    count: trigger_count,
                    sid: account_sid(&bstr(&trigger_user)?)?,
                    is_logon: trigger_logon,
                    enabled: trigger_enabled.as_bool(),
                },
                settings: elevated_task::TaskSettings {
                    enabled: enabled.as_bool(),
                    disallow_battery: disallow.as_bool(),
                    stop_battery: stop.as_bool(),
                    execution_time_limit: bstr(&limit)?,
                    multiple_instances: policy.0,
                    priority,
                },
                descriptor_protected,
                description: bstr(&description)?,
            })
        }
    }
    pub(crate) fn read_snapshot(sid: &str) -> Result<TaskSnapshot, String> {
        with_folder(|folder| {
            // Safety: fixed task name on a connected local service.
            let task = native(unsafe { folder.GetTask(&BSTR::from(NAME)) })?;
            snapshot(&task, sid)
        })
    }
    pub(crate) fn register(args: &InstallTaskArgs) -> Result<(), elevated_task::RegistrarError> {
        // Safety: borrowed current-process pseudo-handle; only the separately opened token is owned.
        let own_token = process_token(unsafe { GetCurrentProcess() })?;
        if token_value::<TOKEN_ELEVATION>(&own_token, TokenElevation)?.TokenIsElevated == 0 {
            return Err(elevated_task::RegistrarError::Other(
                "helper registrar requires elevation".into(),
            ));
        }
        let requester = Requester::open(args.requester_pid)?;
        let requester_sid = token_sid(&requester.token)?;
        elevated_task::verify_registrar_identity(
            &args.requester_sid,
            &requester_sid,
            &token_sid(&own_token)?,
        )?;
        let trusted = protected_install(
            &std::env::current_exe().map_err(|e| e.to_string())?,
            &requester.token,
        )
        .map_err(String::from)?;
        let peer_install =
            protected_install(&requester.image()?, &requester.token).map_err(String::from)?;
        if !elevated_task::path_text(&trusted.path)?
            .eq_ignore_ascii_case(elevated_task::path_text(&peer_install.path)?)
        {
            return Err(elevated_task::RegistrarError::Other(
                "requester executable differs from registrar".into(),
            ));
        }
        let xml = elevated_task::task_definition(&trusted.path, &args.profile_dir, &requester_sid)?;
        let sddl = format!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;GRGX;;;{requester_sid})");
        with_folder(|folder| {
            requester.alive()?;
            // Replace, never update: an update keeps the old task's security
            // descriptor (an inherited or forged one fails the readback
            // below and leaves consent failing at every start).
            // Safety: fixed local task name; a missing task is not an error here.
            let _ = unsafe { folder.DeleteTask(&BSTR::from(NAME), 0) };
            let empty = VARIANT::default();
            // Safety: fixed XML built after elevation, verified token SID, empty password and SDDL in the actual final SDDL parameter.
            let task = native(unsafe {
                folder.RegisterTask(
                    &BSTR::from(NAME),
                    &BSTR::from(xml.as_str()),
                    TASK_CREATE_OR_UPDATE.0 | TASK_DONT_ADD_PRINCIPAL_ACE.0,
                    &VARIANT::from(BSTR::from(requester_sid.as_str())),
                    &empty,
                    TASK_LOGON_INTERACTIVE_TOKEN,
                    &VARIANT::from(BSTR::from(sddl.as_str())),
                )
            })?;
            let expected =
                elevated_task::expected_snapshot(&trusted.path, &args.profile_dir, &requester_sid)?;
            if !elevated_task::snapshot_matches(&expected, &snapshot(&task, &requester_sid)?) {
                return Err("registered task security/action readback mismatch".into());
            }
            requester.alive()?;
            Ok(())
        })
        .map_err(Into::into)
    }
    pub(crate) fn launch(exe: &Path, arguments: &str) -> RegistrarExit {
        use windows_sys::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let Ok(file) = wide_path(exe) else {
            return RegistrarExit::LaunchFailed;
        };
        let verb = to_wide("runas");
        let arguments = to_wide(arguments);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>()).unwrap_or(u32::MAX),
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpParameters: arguments.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        // Safety: stable NUL-terminated inputs, initialized structure and requested owned process handle.
        let launched = unsafe { ShellExecuteExW(&raw mut info) };
        // Safety: capture the launch error before owning/closing any returned handle.
        let launch_error = if launched == 0 {
            unsafe { GetLastError() }
        } else {
            0
        };
        let handle = Handle::new(info.hProcess);
        if launched == 0 {
            return if launch_error == ERROR_CANCELLED {
                RegistrarExit::Cancelled
            } else {
                RegistrarExit::LaunchFailed
            };
        }
        let Ok(handle) = handle else {
            return RegistrarExit::MissingHandle;
        };
        // Safety: owned process handle, bounded wait. The handle closes on every outcome.
        match unsafe { WaitForSingleObject(handle.0, 30_000) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return RegistrarExit::Timeout,
            _ => return RegistrarExit::WaitFailed,
        }
        let mut exit = 0;
        // Safety: live process handle with query rights and initialized output.
        if unsafe { GetExitCodeProcess(handle.0, &raw mut exit) } == 0 {
            return RegistrarExit::ExitQueryFailed;
        }
        RegistrarExit::Exited(exit)
    }
    pub(crate) fn cleanup(is_safe: fn(&TaskSnapshot, bool) -> bool) -> Result<(), String> {
        // Safety: borrowed current-process pseudo-handle; owned token below.
        let token = process_token(unsafe { GetCurrentProcess() })?;
        if token_value::<TOKEN_ELEVATION>(&token, TokenElevation)?.TokenIsElevated == 0 {
            return Err("cleanup requires elevation".into());
        }
        // Effective protection is evaluated against the linked original medium token.
        let linked =
            Handle::new(token_value::<TOKEN_LINKED_TOKEN>(&token, TokenLinkedToken)?.LinkedToken)?;
        medium_token(&linked)?;
        let sid = token_sid(&linked)?;
        with_folder(|folder| {
            // Safety: fixed local task name. Missing tasks are normal; every other query failure is reported.
            let task = match unsafe { folder.GetTask(&BSTR::from(NAME)) } {
                Ok(task) => task,
                Err(e) if e.code().0 == -2_147_024_894 => return Ok(()),
                Err(e) => return Err(e.to_string()),
            };
            let actual = snapshot(&task, &sid)?;
            let program_files = super::program_files_dir();
            if program_files.as_os_str().is_empty() {
                return Err("legacy protection unknown: Program Files unavailable".into());
            }
            elevated_task::path_text(&program_files)?;
            let structurally_valid = is_safe(&actual, true);
            let installed =
                crate::helper::protected_path_ok(Path::new(&actual.action.command), &program_files);
            if structurally_valid && installed && actual.principal.sid != sid {
                return Err(
                    "cannot evaluate legacy protection for another account; task preserved".into(),
                );
            }
            let protection = if structurally_valid && installed {
                protected_install(Path::new(&actual.action.command), &linked)
            } else {
                Err(ProtectionError::Unsafe(
                    "invalid legacy action, settings or descriptor".into(),
                ))
            };
            let protected = match &protection {
                Ok(_) => true,
                Err(ProtectionError::Unsafe(_)) => false,
                Err(ProtectionError::Unknown(message)) => {
                    return Err(format!(
                        "legacy protection unknown; task preserved: {message}"
                    ));
                }
            };
            if !is_safe(&actual, protected) {
                // Safety: explicitly classified unsafe task, fixed name; no path/PATH executable resolution.
                native(unsafe { folder.DeleteTask(&BSTR::from(NAME), 0) })?;
            }
            Ok(())
        })
    }
    pub(crate) fn run() -> Result<(), String> {
        with_folder(|folder| {
            // Safety: fixed local task and empty optional runtime parameters.
            let task = native(unsafe { folder.GetTask(&BSTR::from(NAME)) })?;
            native(unsafe { task.Run(&VARIANT::default()) })?;
            Ok(())
        })
    }
    pub(crate) fn delete() -> Result<(), String> {
        with_folder(|folder| {
            // Safety: fixed local task name, no shell or executable lookup.
            native(unsafe { folder.DeleteTask(&BSTR::from(NAME), 0) })
        })
    }
    pub(crate) fn prompt(text: &str) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_SYSTEMMODAL,
            MB_TOPMOST, MB_YESNO,
        };
        let text = to_wide(text);
        let caption = to_wide("Clipmonger");
        // Safety: NUL-terminated message strings, no owner window; return IDYES only.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_YESNO
                    | MB_DEFBUTTON2
                    | MB_ICONQUESTION
                    | MB_SYSTEMMODAL
                    | MB_SETFOREGROUND
                    | MB_TOPMOST,
            ) == 6
        }
    }

    #[cfg(test)]
    mod account_tests {
        use super::{account_sid, process_token, token_sid, GetCurrentProcess};

        #[test]
        fn scheduler_account_names_resolve_to_the_registered_sid() {
            // Safety: current-process pseudo-handle; the opened token is owned.
            let own = process_token(unsafe { GetCurrentProcess() }).expect("own token");
            let sid = token_sid(&own).expect("own SID");
            let user = std::env::var("USERNAME").expect("USERNAME");
            let domain = std::env::var("USERDOMAIN").expect("USERDOMAIN");
            assert_eq!(account_sid(&user).expect("bare name"), sid);
            assert_eq!(
                account_sid(&format!("{domain}\\{user}")).expect("qualified"),
                sid
            );
            assert_eq!(account_sid(&sid).expect("SID text"), sid);
            assert_eq!(account_sid("").expect("empty"), "");
            assert!(account_sid("clipmonger-no-such-account-7f3a").is_err());
        }
    }

    #[cfg(test)]
    mod pin_tests {
        use super::{pin_component, wide_path, Handle};
        use std::path::{Path, PathBuf};
        use windows_sys::Win32::Foundation::{ERROR_SHARING_VIOLATION, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA, OPEN_EXISTING, READ_CONTROL,
        };

        struct Fixture {
            directory: PathBuf,
            file: PathBuf,
        }
        impl Fixture {
            fn new() -> Self {
                let nonce = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos();
                let directory = std::env::temp_dir()
                    .join(format!("clipmonger-pin-{}-{nonce}", std::process::id()));
                // Exclusive creation establishes ownership; never reuse an existing tree.
                std::fs::create_dir(&directory).expect("exclusive fixture directory");
                let file = directory.join("component.exe");
                let fixture = Self { directory, file };
                drop(
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&fixture.file)
                        .expect("exclusive fixture file"),
                );
                fixture
            }
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                // Only the two objects exclusively created by this fixture.
                let _ = std::fs::remove_file(&self.file);
                let _ = std::fs::remove_dir(&self.directory);
            }
        }

        fn mutation_handle(path: &Path, access: u32) -> Result<Handle, std::io::Error> {
            let wide = wide_path(path).map_err(std::io::Error::other)?;
            // Safety: open only this owned fixture, with no write or delete-on-close
            // operation. Share all access so rejection must come from the held pin.
            let raw = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(Handle(raw))
            }
        }

        #[test]
        fn synthetic_file_and_directory_pins_exclude_write_delete_until_drop() {
            let spec = &super::super::installed_pin::OPEN;
            assert_eq!(FILE_READ_DATA, FILE_LIST_DIRECTORY);
            assert_eq!(
                spec.access,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL
            );
            assert_eq!(spec.share, FILE_SHARE_READ);
            assert_eq!(spec.disposition, OPEN_EXISTING);
            assert_eq!(
                spec.flags,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
            );

            let fixture = Fixture::new();
            for path in [&fixture.file, &fixture.directory] {
                for access in [FILE_WRITE_DATA, DELETE] {
                    let existing = mutation_handle(path, access)
                        .expect("fixture mutation access must succeed before pin");
                    let error = pin_component(path)
                        .err()
                        .expect("existing mutation must block pin");
                    assert_eq!(
                        error.raw_os_error(),
                        Some(ERROR_SHARING_VIOLATION.cast_signed())
                    );
                    drop(existing);
                }
                let pin = pin_component(path).expect("pin owned fixture");
                for access in [FILE_WRITE_DATA, DELETE] {
                    let error = mutation_handle(path, access)
                        .err()
                        .expect("pin must block mutation access");
                    assert_eq!(
                        error.raw_os_error(),
                        Some(ERROR_SHARING_VIOLATION.cast_signed())
                    );
                }
                drop(pin);
                for access in [FILE_WRITE_DATA, DELETE] {
                    drop(mutation_handle(path, access).expect("Drop must release sharing pin"));
                }
            }
        }
    }
}

/// `VkKeyScanExW` for `ch` in the keyboard layout of `hwnd`'s thread: the
/// virtual key in the low byte, the shift state it needs in the high byte, or
/// -1 when the layout lacks the character.
#[cfg(windows)]
pub(crate) fn key_for_char(ch: char, hwnd: i64) -> i16 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, VkKeyScanExW};
    let Ok(unit) = u16::try_from(u32::from(ch)) else {
        return -1;
    };
    // Safety: both calls only query; a stale handle yields thread 0, which
    // names the calling thread's layout.
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd as HWND, std::ptr::null_mut());
        VkKeyScanExW(unit, GetKeyboardLayout(thread))
    }
}

/// Send virtual-key edges with explicit flags, including extended Insert.
/// Release any keys left down if Windows accepts only part of the batch.
#[cfg(windows)]
pub(crate) fn send_key_events(events: &[(u16, u32)]) -> std::result::Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};
    let input = |&(key, flags): &(u16, u32)| key_input(key, flags);
    let batch: Vec<INPUT> = events.iter().map(input).collect();
    if batch.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(batch.len()).map_err(|_| "input batch too large")?;
    let size = i32::try_from(std::mem::size_of::<INPUT>()).unwrap_or_default();
    // The buffer contains count initialized INPUT records and lives across FFI.
    let sent = unsafe { SendInput(count, batch.as_ptr(), size) };
    if sent == count {
        return Ok(());
    }
    let mut held = Vec::new();
    for &(key, flags) in events
        .iter()
        .take(usize::try_from(sent).unwrap_or_default())
    {
        if flags & 2 == 0 {
            held.push((key, flags));
        } else {
            held.retain(|&(pressed, _)| pressed != key);
        }
    }
    let releases: Vec<INPUT> = held
        .into_iter()
        .rev()
        .map(|(key, flags)| input(&(key, flags | 2)))
        .collect();
    if let Ok(count) = u32::try_from(releases.len()) {
        if count > 0 {
            // Same initialized-buffer contract as the original batch.
            unsafe {
                SendInput(count, releases.as_ptr(), size);
            }
        }
    }
    Err("SendInput refused the keys".into())
}

#[cfg(windows)]
fn key_input(key: u16, flags: u32) -> windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, MAPVK_VK_TO_VSC,
    };
    // SAFETY: MapVirtualKeyW reads the current keyboard mapping without pointers.
    let scan = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC) };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: u16::try_from(scan).unwrap_or_default(),
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

#[cfg(all(test, windows))]
mod paste_input_tests {
    #[test]
    fn insert_input_has_its_scan_code_and_extended_flag_on_both_edges() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MapVirtualKeyW, INPUT_KEYBOARD, MAPVK_VK_TO_VSC,
        };
        for flags in [1, 3] {
            let input = super::key_input(0x2d, flags);
            assert_eq!(input.r#type, INPUT_KEYBOARD);
            // SAFETY: key_input initializes the keyboard member of this INPUT union.
            let keyboard = unsafe { input.Anonymous.ki };
            assert_eq!(keyboard.wVk, 0x2d);
            assert_eq!(keyboard.dwFlags, flags);
            assert_ne!(keyboard.wScan, 0);
            // SAFETY: virtual-key lookup has no pointer arguments.
            assert_eq!(u32::from(keyboard.wScan), unsafe {
                MapVirtualKeyW(0x2d, MAPVK_VK_TO_VSC)
            });
        }
    }
}
