//! Backend traits; every trait declares its thread affinity.

use std::time::Duration;

use crate::types::{
    Affinity, AppId, CaptureEvent, ClipRef, HotkeyId, PasteStrategy, PasteTarget, PayloadMap,
    Result, SubscribeKind, TrayEvent, TrayState,
};

/// Clipboard change observations (poll-based for all backends).
pub trait ClipboardMonitor: Send {
    /// Thread affinity of this service.
    const AFFINITY: Affinity;

    /// Subscribe to clipboard kinds.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the backend refuses.
    fn subscribe(&mut self, kinds: &[SubscribeKind]) -> Result<()>;

    /// Return queued capture events (empty when idle).
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the backend fails.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<CaptureEvent>>;
}

/// Synchronous clipboard data transfer.
pub trait ClipboardTransfer: Send {
    /// Thread affinity of this service.
    const AFFINITY: Affinity;

    /// List available format names.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the backend fails.
    fn formats(&self) -> Result<Vec<String>>;

    /// Read one format, capped at `max_bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the backend fails.
    /// Use [`crate::types::Error::ReadLimit`] when this cap stops the read;
    /// native allocation and decoder guards use [`crate::types::Error::TooLarge`].
    fn read(&self, mime: &str, max_bytes: u64) -> Result<Vec<u8>>;

    /// Read the selection named by a capture event. Backends with PRIMARY
    /// override this; other backends have only the ordinary clipboard.
    ///
    /// # Errors
    /// Returns an error when the selection cannot be read within the cap.
    fn read_capture(
        &self,
        _origin: crate::types::CaptureOrigin,
        mime: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        self.read(mime, max_bytes)
    }

    /// Bind native capture reads to one immutable offer when supported.
    ///
    /// # Errors
    /// Returns an error when the selection snapshot is unavailable.
    fn capture_snapshot(&self, _event: &CaptureEvent) -> Result<Option<CaptureSnapshot>> {
        Ok(None)
    }

    /// Fence multi-format reads against selection changes.
    ///
    /// # Errors
    /// Returns `CaptureChanged` when an event no longer names the selection.
    fn capture_read_guard(&self, _event: &CaptureEvent) -> Result<Option<String>> {
        Ok(None)
    }

    /// Recheck a capture against the guard measured before its payload reads.
    /// Backends can use `before` when a reconnect leaves part of their token unknown.
    ///
    /// # Errors
    /// Returns `CaptureChanged` when the guard observed a different selection.
    fn capture_read_guard_after(
        &self,
        event: &CaptureEvent,
        _before: &str,
    ) -> Result<Option<String>> {
        self.capture_read_guard(event)
    }

    /// Multi-format atomic write.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the backend fails.
    fn write(&self, payload: &PayloadMap) -> Result<()>;

    /// Backend unchanged-indicator (sequence number / changeCount /
    /// owner+serial / offer token) for the guarded-restore check.
    fn unchanged_indicator(&self) -> Option<String>;

    /// Server-observed selection owner and timestamp for associating deferred capture reads.
    /// Unknown indicators must not authorize a companion picture.
    fn capture_indicator(&self, _selection: crate::types::CaptureOrigin) -> Option<String> {
        None
    }

    /// Check deferred reads against the selection observed by the monitor.
    fn capture_event_indicator(&self, event: &crate::types::CaptureEvent) -> Option<String> {
        let expected = event.selection_indicator.as_ref()?;
        let current = self.capture_indicator(event.origin)?;
        (*expected == current).then_some(current)
    }

    /// Whether what the selection named by `_event` offers now is marked as a
    /// password. The read guard cannot always see that the selection was taken
    /// again, so this is asked once the payloads are read.
    fn capture_marked_secret(&self, _event: &CaptureEvent) -> bool {
        false
    }
}

/// Global hotkey registration and firing.
pub trait HotkeyManager: Send {
    /// Thread affinity of this service.
    const AFFINITY: Affinity;

    /// Register `id` for `chord` (parsed via [`crate::chord::parse`]).
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when registration fails.
    fn register(&mut self, id: HotkeyId, chord: &str) -> Result<()>;

    /// Remove a registration.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when removal fails.
    fn unregister(&mut self, id: HotkeyId) -> Result<()>;

    /// Return fired hotkey ids (empty when idle).
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the backend fails.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<HotkeyId>>;

    /// Return firings with optional per-event activation metadata.
    ///
    /// # Errors
    /// Returns an error when the backend fails.
    fn poll_events(&mut self, timeout: Duration) -> Result<Vec<crate::types::HotkeyEvent>> {
        self.poll(timeout).map(|ids| {
            ids.into_iter()
                .map(|id| crate::types::HotkeyEvent {
                    id,
                    activation: crate::types::HotkeyActivation::default(),
                })
                .collect()
        })
    }

    /// Discard queued events before assigning newly registered chords.
    ///
    /// # Errors
    /// Returns an error when the backend cannot establish a fresh queue.
    fn discard_pending(&mut self) -> Result<()> {
        Err(crate::types::Error::Unsupported(
            "hotkey queue drain unavailable".into(),
        ))
    }
}

/// Paste delivery into a revalidated target.
pub trait PasteEngine: Send {
    /// Thread affinity of this service.
    const AFFINITY: Affinity;

    /// Delivery strategy of this backend.
    fn strategy(&self) -> PasteStrategy;

    /// Capture the current paste target (before the popup opens).
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when no target is available.
    fn capture_target(&self) -> Result<PasteTarget>;

    /// Paste into `target` after revalidating it; stale targets error,
    /// never paste into the popup itself.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] on stale/dead targets or failure.
    fn paste_to(&self, target: &PasteTarget, clip: &ClipRef) -> Result<()>;
}

/// System tray icon + menu, hosted by app-ui.
pub trait TrayController: Send {
    /// Thread affinity of this service.
    const AFFINITY: Affinity;

    /// Set attention state.
    fn set_state(&mut self, state: TrayState);

    /// Set tooltip text.
    fn set_tooltip(&mut self, tooltip: &str);

    /// Replace the menu items.
    fn set_menu(&mut self, items: &[String]);

    /// Drain queued tray UI events.
    fn poll_events(&mut self) -> Vec<TrayEvent>;
}

/// Per-OS autostart (login item / registry / desktop file).
pub trait AutostartManager: Send {
    /// Thread affinity of this service.
    const AFFINITY: Affinity;

    /// Enable autostart.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the OS call fails.
    fn enable(&mut self) -> Result<()>;

    /// Disable autostart.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the OS call fails.
    fn disable(&mut self) -> Result<()>;

    /// Query autostart state.
    ///
    /// # Errors
    ///
    /// Returns [`crate::types::Error`] when the OS call fails.
    fn is_enabled(&self) -> Result<bool>;
}

/// Foreground application query for `AutoSwitch` (v2).
pub trait ForegroundApp: Send {
    /// Thread affinity of this service.
    const AFFINITY: Affinity;

    /// Currently active application, if known.
    fn active(&self) -> Option<AppId>;
}

/// One immutable native offer and its bounded reader, retained for a whole capture.
pub struct CaptureSnapshot {
    /// Privacy and format metadata belonging to this offer.
    pub event: CaptureEvent,
    reader: std::sync::Mutex<Box<CaptureReader>>,
}

type CaptureReader = dyn FnMut(&str, u64) -> Result<Vec<u8>> + Send;

impl CaptureSnapshot {
    /// Retain the reader and its native offer for the lifetime of a capture.
    #[must_use]
    pub fn new(
        event: CaptureEvent,
        reader: impl FnMut(&str, u64) -> Result<Vec<u8>> + Send + 'static,
    ) -> Self {
        Self {
            event,
            reader: std::sync::Mutex::new(Box::new(reader)),
        }
    }
}

impl ClipboardTransfer for CaptureSnapshot {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> Result<Vec<String>> {
        Ok(self
            .event
            .offers
            .iter()
            .map(|offer| offer.mime.clone())
            .collect())
    }
    fn read(&self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        self.reader
            .lock()
            .map_err(|_| crate::types::Error::Unavailable("capture offer poisoned".into()))?(
            mime, max_bytes,
        )
    }
    fn write(&self, _: &PayloadMap) -> Result<()> {
        Err(crate::types::Error::Unsupported(
            "capture offer is read-only".into(),
        ))
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
    fn capture_event_indicator(&self, _: &CaptureEvent) -> Option<String> {
        Some("retained-offer".into())
    }
}
