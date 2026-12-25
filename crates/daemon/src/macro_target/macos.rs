//! The macOS calls of [`super::native`]. A target is an application and the
//! window of it that had the focus; keys are those of the US layout's
//! positions.

use std::time::Duration;

use clipmonger_backend_macos::foreground::handle_for;
use clipmonger_backend_macos::mime::Item;
use clipmonger_backend_macos::{
    accessibility_trusted, pid_of, secure_input_enabled, wait_modifiers_released, FocusedWindow,
    MacForeground, MacKeys, MacPaste, MacTransfer,
};
use clipmonger_platform::keys::{send_strokes, KeyStroke};
use clipmonger_platform::paste_policy::{guarded_restore_decision, PasteMethod};
use clipmonger_platform::traits::ClipboardTransfer as _;
use clipmonger_platform::types::{ClipRef, PasteTarget, PlatformHandle};

use super::native::{Blocker, Desktop};
use super::Payloads;
use crate::DaemonState;

/// Largest clipboard saved, and value compared, as for a paste.
const SNAPSHOT_MAX: u64 = 64 << 20;
/// macOS does not tell when the pasteboard has been read.
const DWELL: Duration = Duration::from_millis(1200);
/// Programs that are the menu bar, the Dock or the login screen.
const SHELL_IDS: [&str; 5] = [
    "com.apple.dock",
    "com.apple.systemuiserver",
    "com.apple.controlcenter",
    "com.apple.notificationcenterui",
    "com.apple.loginwindow",
];

/// What the macro expects the pasteboard to hold.
struct Written {
    count: isize,
    mime: String,
    hash: u64,
}

#[derive(Default)]
pub(crate) struct Mac {
    saved: Option<Vec<Item>>,
    written: Option<Written>,
    window: Option<FocusedWindow>,
}

impl Mac {
    fn expect(&mut self, count: Option<isize>, payloads: &[(String, Vec<u8>)]) {
        let primary = payloads
            .iter()
            .find(|(mime, _)| mime.starts_with("text/plain"))
            .or_else(|| payloads.first());
        self.written = count.zip(primary).map(|(count, (mime, bytes))| Written {
            count,
            mime: mime.clone(),
            hash: clipmonger_core::hash::fnv1a64(bytes),
        });
    }
}

impl Desktop for Mac {
    fn dwell(&self) -> Duration {
        DWELL
    }

    fn front(&self) -> Option<PasteTarget> {
        MacForeground::new().ok()?.capture_target().ok()
    }

    fn focus(&self) -> Option<PlatformHandle> {
        MacForeground::focused_pid().map(handle_for)
    }

    fn note_window(&mut self, target: &PasteTarget) {
        self.window = pid_of(target)
            .and_then(|pid| MacForeground::focused_window(pid).ok())
            .flatten();
    }

    // Only the program is known of an application that does not say.
    fn same_window(&self, target: &PasteTarget) -> bool {
        let Some(noted) = &self.window else {
            return true;
        };
        pid_of(target)
            .and_then(|pid| MacForeground::focused_window(pid).ok())
            .is_none_or(|now| now.as_ref() == Some(noted))
    }

    fn target(&self, window: u64) -> Option<PasteTarget> {
        let pid = i32::try_from(window).ok()?;
        MacForeground::new().ok()?.target_for_pid(pid).ok()
    }

    fn usable(&self, window: &PasteTarget) -> bool {
        !SHELL_IDS.contains(&window.app.exe.as_str())
    }

    fn blocker(&self, _: &PasteTarget) -> Option<Blocker> {
        if secure_input_enabled() {
            Some(Blocker::SecureInput)
        } else {
            (!accessibility_trusted(false)).then_some(Blocker::Accessibility)
        }
    }

    fn can_send(&self, _: &PasteTarget, key: &str) -> bool {
        clipmonger_backend_macos::keys::code_of(key).is_ok()
    }

    fn activate(&self, window: &PasteTarget) {
        // The caller looks at the focus afterwards.
        if let (Some(pid), Ok(paste)) = (pid_of(window), MacPaste::new()) {
            let _ = paste.bring_to_front(pid);
        }
    }

    fn modifiers_released(&self, wait: Duration) -> bool {
        wait_modifiers_released(wait).is_ok()
    }

    fn send(
        &self,
        _: &PasteTarget,
        strokes: &[KeyStroke],
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<usize> {
        send_strokes(&mut MacKeys::new(), strokes, keep_going).ok()
    }

    fn method(&self, state: &DaemonState, window: &PasteTarget) -> PasteMethod {
        let ids = MacForeground::new().map_or_else(
            |_| vec![window.app.exe.clone()],
            |foreground| foreground.identities_for_target(window),
        );
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        state.resolved_paste_method(&ids, false)
    }

    // As for a paste, a clipboard that cannot be saved is not put back.
    fn save(&mut self, state: &DaemonState) -> bool {
        if state.paste_budget().3 {
            self.saved = MacTransfer::new()
                .and_then(|transfer| transfer.snapshot(SNAPSHOT_MAX))
                .ok()
                .filter(|items| !items.is_empty());
        }
        true
    }

    fn write(&mut self, state: &DaemonState, payloads: &[(String, Vec<u8>)]) -> bool {
        let Ok(transfer) = MacTransfer::new() else {
            return false;
        };
        let count = state
            .self_write_with(payloads, None, "macos", || transfer.write_counted(payloads))
            .ok();
        self.expect(count, payloads);
        count.is_some()
    }

    fn paste(
        &mut self,
        state: &DaemonState,
        window: &PasteTarget,
        method: PasteMethod,
        payloads: &[(String, Vec<u8>)],
    ) -> bool {
        let (Ok(paste), Ok(transfer)) = (MacPaste::new(), MacTransfer::new()) else {
            return false;
        };
        let mut count = None;
        let pasted = paste.with_method(method).paste_payloads_restoring(
            window,
            &ClipRef(uuid::Uuid::nil()),
            payloads,
            false,
            &mut |payload, write| {
                state.self_write_with(payload, None, "macos", &mut *write)?;
                count = transfer.change_count().ok();
                Ok(())
            },
        );
        // Also after a failure: the value may have been written.
        self.expect(count, payloads);
        pasted.is_ok()
    }

    fn copied(&mut self, _: &DaemonState, payloads: &[(String, Vec<u8>)]) {
        let count = MacTransfer::new()
            .and_then(|transfer| transfer.change_count())
            .ok();
        self.expect(count, payloads);
    }

    fn forget(&mut self) {
        self.saved = None;
    }

    fn restore(&mut self, state: &DaemonState, value: Option<Payloads>) {
        let saved = self.saved.take();
        let (Some(written), Ok(transfer)) = (self.written.take(), MacTransfer::new()) else {
            return;
        };
        let count_same = transfer.change_count().ok() == Some(written.count);
        let hash_same = transfer
            .read(&written.mime, SNAPSHOT_MAX)
            .is_ok_and(|bytes| clipmonger_core::hash::fnv1a64(&bytes) == written.hash);
        if !guarded_restore_decision(count_same, hash_same) {
            return;
        }
        // A failed restore leaves the macro's value on the clipboard.
        let mut sequence = None;
        if let Some(value) = value {
            let _ = state.restore_write(&value, true, || {
                state.self_write_with(&value, None, "macos", || {
                    sequence = Some(transfer.write_counted(&value)?);
                    Ok::<_, clipmonger_platform::types::Error>(())
                })
            });
        } else if let Some(saved) = saved {
            let canonical = transfer.canonical(&saved);
            let _ = state.restore_write(&canonical, true, || {
                state.self_write_with(&canonical, None, "macos", || {
                    sequence = Some(transfer.restore(&saved)?);
                    Ok::<_, clipmonger_platform::types::Error>(())
                })
            });
        }
        // Names the restore, for a refused copy that came back.
        if let Some(sequence) = sequence.and_then(|count| u32::try_from(count).ok()) {
            state.restore_numbered(sequence);
        }
    }
}
