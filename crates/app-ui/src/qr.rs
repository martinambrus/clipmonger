//! QR encoding and physical-pixel sizing, independent of popup state.

use qrcode::{Color, EcLevel, QrCode};

/// Maximum UTF-8 bytes at QR version 40, error correction L.
pub use crate::ipc_bridge::QR_MAX_BYTES as MAX_BYTES;
/// White border required on every side of the module grid.
pub const QUIET_ZONE: usize = 4;

/// A square grid in row-major order, without the quiet zone.
pub struct Grid {
    /// Number of modules on one side.
    pub width: usize,
    /// True for a dark module.
    pub modules: Vec<bool>,
}

/// Encode text with error correction L, enforcing the byte-mode limit even
/// when numeric or alphanumeric compression could encode more.
///
/// # Errors
/// Returns an error for empty text, text over the byte limit or encoder failure.
pub fn encode(text: &str) -> Result<Grid, qrcode::types::QrError> {
    if text.is_empty() || text.len() > MAX_BYTES {
        return Err(qrcode::types::QrError::DataTooLong);
    }
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L)?;
    Ok(Grid {
        width: code.width(),
        modules: code
            .to_colors()
            .into_iter()
            .map(|c| c == Color::Dark)
            .collect(),
    })
}

/// Largest whole physical module size that fits, including the quiet zone.
/// Below three physical pixels per module, the popup must grow first.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn module_pixels(width: usize, available_points: f32, pixels_per_point: f32) -> Option<usize> {
    let pixels = (available_points * pixels_per_point / (width + 2 * QUIET_ZONE) as f32).floor();
    (pixels.is_finite() && pixels >= 3.0).then_some(pixels as usize)
}
