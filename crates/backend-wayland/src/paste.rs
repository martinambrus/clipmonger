//! Wayland v1 paste: clipboard-write + toast fallback (seg-06 S7).
//!
//! This engine only writes: with a data-control write path the daemon
//! writes the payload, then presses the chord itself where it can
//! ([`crate::fake_input`] on `KWin`, [`crate::virtual_keyboard`] on
//! wlroots-family compositors) or the UI toasts `paste.press_ctrl_v`;
//! without a write path there is no paste path
//! ([`Error::Unavailable`]). The trait `paste_to` stays `Unsupported`,
//! mirroring the sibling backends (the trait carries only `ClipRef`, never
//! payload bytes).

use clipmonger_platform::traits::PasteEngine;
use clipmonger_platform::types::{Affinity, ClipRef, Error, PasteStrategy, PasteTarget, Result};

use crate::paste_logic::PRESS_CTRL_V_TOAST_ID;
use crate::transfer::WlTransfer;

/// v1 paste outcome: write + toast, never `Full`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteOutcome {
    /// Delivery strategy used.
    pub strategy: PasteStrategy,
    /// Toast string id rendered after a fallback write.
    pub toast: Option<&'static str>,
}

/// Wayland paste engine (v1 fallback only).
pub struct WlPaste {
    write_available: bool,
}

impl WlPaste {
    /// Create the fallback engine: `has_data_control` mirrors
    /// [`crate::probe::has_data_control`] at backend start.
    #[must_use]
    pub fn new(has_data_control: bool) -> Self {
        Self {
            write_available: has_data_control,
        }
    }

    /// Write stored `payloads` to the clipboard for manual Ctrl+V.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] without a data-control write path
    /// (WSLg-style sessions) or when the write itself fails.
    pub fn paste_payloads(&self, payloads: &[(String, Vec<u8>)]) -> Result<PasteOutcome> {
        if !self.write_available {
            return Err(Error::Unavailable(
                "wayland paste unavailable: no data-control write path".to_string(),
            ));
        }
        let transfer = WlTransfer::connect()?;
        transfer.write(payloads)?;
        Ok(PasteOutcome {
            strategy: PasteStrategy::WriteAndToast,
            toast: Some(PRESS_CTRL_V_TOAST_ID),
        })
    }
}

impl PasteEngine for WlPaste {
    const AFFINITY: Affinity = Affinity::Worker;

    fn strategy(&self) -> PasteStrategy {
        if self.write_available {
            PasteStrategy::WriteAndToast
        } else {
            PasteStrategy::Unavailable
        }
    }

    fn capture_target(&self) -> Result<PasteTarget> {
        Err(Error::Unsupported(
            "wayland v1 has no foreground target: paste skips refocus".to_string(),
        ))
    }

    fn paste_to(&self, _target: &PasteTarget, _clip: &ClipRef) -> Result<()> {
        Err(Error::Unsupported(
            "wayland v1 paste needs stored payloads via paste_payloads".to_string(),
        ))
    }
}

/// Temporary PRIMARY text for a Shift+Insert paste. Data-control has no
/// comparable owner token, so a private offered MIME identifies this source.
pub struct PrimaryPaste {
    transfer: WlTransfer,
    saved: Option<Vec<u8>>,
    written: Vec<u8>,
    marker: String,
    mime: String,
}

/// Hook used to register PRIMARY writes before the compositor sees them.
pub type PrimaryWriteHook<'a> =
    dyn FnMut(&[(String, Vec<u8>)], &mut dyn FnMut() -> Result<()>) -> Result<()> + 'a;

impl PrimaryPaste {
    /// Save readable text and publish the clip to PRIMARY.
    ///
    /// # Errors
    /// Returns an error if the PRIMARY write or its hook fails.
    pub fn begin(
        payloads: &[(String, Vec<u8>)],
        restore: bool,
        write: &mut PrimaryWriteHook<'_>,
    ) -> Result<Self> {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let transfer = WlTransfer::connect()?;
        let saved = restore
            .then(|| {
                transfer
                    .read_primary("text/plain;charset=utf-8", 64 << 20)
                    .ok()
                    .or_else(|| transfer.read_primary("text/plain", 64 << 20).ok())
            })
            .flatten();
        let marker = format!(
            "application/x-clipmonger-primary-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let mut offered = payloads.to_vec();
        offered.push((marker.clone(), Vec::new()));
        write(payloads, &mut || transfer.write_primary(&offered))?;
        let comparison = payloads
            .iter()
            .find(|(mime, _)| mime == "text/plain;charset=utf-8")
            .or_else(|| payloads.iter().find(|(mime, _)| mime == "text/plain"))
            .or_else(|| payloads.first());
        let written = comparison
            .map(|(_, bytes)| bytes.clone())
            .unwrap_or_default();
        let mime = comparison.map(|(mime, _)| mime.clone()).unwrap_or_default();
        Ok(Self {
            transfer,
            saved,
            written,
            marker,
            mime,
        })
    }

    /// Restore after the X11 paste dwell, leaving any different user selection alone.
    ///
    /// # Errors
    /// Returns an error if restoring or releasing PRIMARY fails.
    pub fn finish(self, write: &mut PrimaryWriteHook<'_>) -> Result<()> {
        self.finish_after_injection(write, true)
    }

    /// Restore immediately when injection was skipped, otherwise allow the target to read.
    ///
    /// # Errors
    /// Returns an error if restoring or releasing PRIMARY fails.
    pub fn finish_after_injection(
        self,
        write: &mut PrimaryWriteHook<'_>,
        injected: bool,
    ) -> Result<()> {
        if injected {
            std::thread::sleep(std::time::Duration::from_millis(1200));
        }
        let current = self.transfer.read_primary(&self.mime, 64 << 20).ok();
        let still_ours = wl_clipboard_rs::paste::get_mime_types(
            wl_clipboard_rs::paste::ClipboardType::Primary,
            wl_clipboard_rs::paste::Seat::Unspecified,
        )
        .is_ok_and(|types| types.contains(&self.marker));
        if still_ours && current.as_deref() == Some(self.written.as_slice()) {
            if let Some(bytes) = self.saved {
                let payloads =
                    crate::transfer::with_text_twin(&[("text/plain;charset=utf-8".into(), bytes)]);
                write(&payloads, &mut || self.transfer.write_primary(&payloads))?;
            } else {
                self.transfer.clear_primary()?;
            }
        }
        Ok(())
    }
}
