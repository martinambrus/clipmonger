//! The Windows calls of [`super::native`].

use std::time::Duration;

use clipmonger_backend_windows::foreground::target_for_hwnd;
use clipmonger_backend_windows::paste::{press_method, settle_foreground, ClipboardSwap};
use clipmonger_backend_windows::sys::{foreground_hwnd, is_visible, wait_modifiers_released};
use clipmonger_backend_windows::{
    current_process_integrity, target_integrity, window_class, Integrity, WinKeys, WinPaste,
};
use clipmonger_platform::keys::{send_strokes, KeyStroke};
use clipmonger_platform::live::CLEARED_MARKER;
use clipmonger_platform::paste_policy::PasteMethod;
use clipmonger_platform::traits::PasteEngine as _;
use clipmonger_platform::types::{PasteTarget, PlatformHandle};

use super::native::{Blocker, Desktop};
use super::Payloads;
use crate::{DaemonState, WindowsWriteObserver};

/// The taskbar, the tray's overflow and the desktop.
const SHELL_CLASSES: [&str; 6] = [
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "Progman",
    "WorkerW",
];

#[derive(Default)]
pub(crate) struct Windows {
    /// The clipboard as it was, where it is to be put back.
    swap: Option<ClipboardSwap>,
}

fn hwnd(window: &PasteTarget) -> i64 {
    match window.handle {
        PlatformHandle::WinHwnd(hwnd) => hwnd,
        _ => 0,
    }
}

/// The marker of a cleared clipboard is written under its own name.
fn native_names(payloads: &[(String, Vec<u8>)]) -> Payloads {
    payloads
        .iter()
        .map(|(mime, bytes)| {
            let mime = if mime == CLEARED_MARKER {
                format!("x-os/{mime}")
            } else {
                mime.clone()
            };
            (mime, bytes.clone())
        })
        .collect()
}

fn put(state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> Option<ClipboardSwap> {
    let observer = WindowsWriteObserver(state);
    ClipboardSwap::begin_with(&native_names(payloads), false, Some(&observer)).ok()
}

impl Desktop for Windows {
    fn dwell(&self) -> Duration {
        Duration::ZERO
    }

    fn front(&self) -> Option<PasteTarget> {
        WinPaste::new(0).capture_target().ok()
    }

    fn focus(&self) -> Option<PlatformHandle> {
        foreground_hwnd().map(|hwnd| PlatformHandle::WinHwnd(hwnd as i64))
    }

    fn target(&self, window: u64) -> Option<PasteTarget> {
        target_for_hwnd(window.cast_signed()).ok()
    }

    fn usable(&self, window: &PasteTarget) -> bool {
        is_visible(hwnd(window)) && !SHELL_CLASSES.contains(&window_class(&window.handle).as_str())
    }

    fn blocker(&self, window: &PasteTarget) -> Option<Blocker> {
        (target_integrity(&window.handle) == Integrity::High
            && current_process_integrity() != Integrity::High)
            .then_some(Blocker::Elevated)
    }

    fn can_send(&self, window: &PasteTarget, key: &str) -> bool {
        WinKeys::new(window).is_ok_and(|keys| keys.can_send(key))
    }

    fn activate(&self, window: &PasteTarget) {
        // The caller looks at the focus afterwards.
        let _ = settle_foreground(hwnd(window) as _);
    }

    fn modifiers_released(&self, wait: Duration) -> bool {
        wait_modifiers_released(wait).is_ok()
    }

    fn send(
        &self,
        window: &PasteTarget,
        strokes: &[KeyStroke],
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<usize> {
        let mut keys = WinKeys::new(window).ok()?;
        send_strokes(&mut keys, strokes, keep_going).ok()
    }

    fn method(&self, state: &DaemonState, window: &PasteTarget) -> PasteMethod {
        state.resolved_paste_method(&[window.app.exe.as_str()], false)
    }

    fn save(&mut self, state: &DaemonState) -> bool {
        if !state.paste_budget().3 {
            return true;
        }
        let observer = WindowsWriteObserver(state);
        self.swap = ClipboardSwap::save(Some(&observer)).ok();
        self.swap.is_some()
    }

    fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> bool {
        let Some(written) = put(state, payloads) else {
            return false;
        };
        if let Some(swap) = self.swap.as_mut() {
            swap.adopt(written);
        }
        true
    }

    fn paste(
        &mut self,
        state: &DaemonState,
        window: &PasteTarget,
        method: PasteMethod,
        payloads: &[(String, Vec<u8>)],
    ) -> bool {
        self.write(state, payloads)
            && self.focus().as_ref() == Some(&window.handle)
            && press_method(method).is_ok()
    }

    fn copied(&mut self, _: &DaemonState, payloads: &[(String, Vec<u8>)]) {
        if let Some(swap) = self.swap.as_mut() {
            swap.expect(payloads);
        }
    }

    fn forget(&mut self) {
        self.swap = None;
    }

    fn restore(&mut self, state: &DaemonState, value: Option<Payloads>) {
        let Some(mut swap) = self.swap.take() else {
            return;
        };
        if let Some(value) = value {
            if swap.put_back(&native_names(&value)).is_err() {
                return;
            }
        }
        let observer = WindowsWriteObserver(state);
        swap.finish_with(0, true, Some(&observer));
    }
}
