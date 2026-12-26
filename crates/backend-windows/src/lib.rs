//! Windows session backend (seg-04): monitor, transfer, hotkeys, paste,
//! foreground/integrity, and autostart over direct Win32 APIs.
//!
//! Pure logic (`html`, `optout`, `formats`, `caps`, `autostart_logic`) is
//! headless-testable. Session modules (`sys`, `monitor`, `transfer`,
//! `hotkeys`, `paste`, `foreground`, `autostart`) compile everywhere but only
//! operate on Windows; elsewhere they report `Error::Unavailable`.
//!
//! Unsafe policy (WIN-F1): `unsafe` is isolated to the Windows FFI boundary,
//! primarily in `sys.rs` (Win32 wrappers); minimal additional `unsafe` blocks
//! live in `helper.rs`, `hotkeys.rs`, and `text_encoding.rs` for direct
//! Win32 calls. Task registration and consent FFI live in `sys.rs`;
//! `elevated_task.rs` uses safe Rust. These direct Win32 calls are
//! `cfg(windows)`-gated; other modules use safe Rust.

pub mod autostart;
pub mod autostart_logic;
pub mod caps;
mod capture_policy;
#[cfg(any(windows, test))]
mod clip_orchestrator;
pub mod dib;
pub mod elevated_task;
pub mod foreground;
pub mod formats;
pub mod helper;
pub mod hotkeys;
pub mod html;
pub mod keys;
#[cfg(windows)]
pub mod live;
pub mod monitor;
pub mod optout;
pub mod paste;
pub mod pointer;
#[cfg(any(windows, test))]
mod pump_startup;
pub mod right_hold;
pub mod sys;
#[cfg(any(windows, test))]
mod text_encoding;
pub mod transfer;
pub mod uri;
pub mod window_rect;

pub use autostart::WinAutostart;
pub use capture_policy::CapturePolicy;
pub use foreground::{current_process_integrity, target_integrity, Integrity};
pub use hotkeys::WinHotkeys;
#[cfg(windows)]
pub use keys::WinKeys;
pub use monitor::{SelfWriteProbe, WinMonitor};
pub use paste::WinPaste;
/// Elevated-helper spawn/auth primitives (Windows only; the runas served
/// leg is manual QA, never automated).
#[cfg(windows)]
pub use sys::{
    allow_set_foreground, foreground_window_id, hwnd_owner_pid, pipe_client_pid, pipe_server_pid,
    process_image_path, process_token_high, program_files_dir, show_owned_window,
    spawn_elevated_worker, window_class,
};
pub use transfer::{WinCaptureTransfer, WinTransfer};

/// Healthy capability matrix for this backend (carries the `image/png`
/// note via [`caps::normal_caps`]).
#[must_use]
pub fn caps() -> clipmonger_platform::types::BackendCaps {
    caps::normal_caps()
}
