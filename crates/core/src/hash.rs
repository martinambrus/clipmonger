//! Canonical content hash (D-F4) and stable search text (seg-03 S8).

use sha2::{Digest, Sha256};

/// Hash payloads per D-F4: sorted canonical MIME keys, each followed by
/// `mime + 0x00 + u64LE len + normalized bytes`. Text is CRLF-normalized,
/// uri-lists are sorted, and a PNG hashes as its decoded RGBA pixels, so
/// the same picture from two encoders is one clip (seg-03 §8). A PNG that
/// does not decode hashes as its bytes. `x-os/*` natives are excluded so
/// equal content hashes equal cross-OS.
#[must_use]
pub fn content_hash(payloads: &[(String, Vec<u8>)]) -> String {
    hash_payloads(payloads, true)
}

/// The v1 (0.5.x) hash: [`content_hash`] with PNGs hashed as stored bytes.
/// Clips captured before the pixel hash carry a 16-digit identity and are
/// still compared this way, so an upgrade never decodes old images.
#[must_use]
pub fn legacy_content_hash(payloads: &[(String, Vec<u8>)]) -> String {
    hash_payloads(payloads, false)
}

/// Whether a stored clip identity is a [`content_hash`] value (64 hex
/// digits); capture identities from before it are 16 digits.
#[must_use]
pub fn is_canonical_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hash_payloads(payloads: &[(String, Vec<u8>)], pixels: bool) -> String {
    let items = normalized_items(payloads, pixels);
    digest(items.iter().map(|(mime, bytes)| (*mime, bytes.as_slice())))
}

/// The two names platforms give the same UTF-8 plain text.
const TEXT_SPELLINGS: [&str; 2] = ["text/plain", "text/plain;charset=utf-8"];

/// The hash of `payloads` ([`content_hash`] with `pixels`, else
/// [`legacy_content_hash`]) first, followed by the hashes they would have
/// with their plain text under each spelling and under both. Only UTF-8 text
/// whose entries agree has other spellings.
pub(crate) fn spelling_hashes(payloads: &[(String, Vec<u8>)], pixels: bool) -> Vec<String> {
    let items = normalized_items(payloads, pixels);
    let borrowed = || items.iter().map(|(mime, bytes)| (*mime, bytes.as_slice()));
    let mut hashes = vec![digest(borrowed())];
    let mut texts = payloads
        .iter()
        .filter(|(mime, _)| TEXT_SPELLINGS.contains(&mime.as_str()));
    let Some((_, text)) = texts.next() else {
        return hashes;
    };
    if texts.any(|(_, other)| other != text) || std::str::from_utf8(text).is_err() {
        return hashes;
    }
    let normalized = normalize(TEXT_SPELLINGS[0], text);
    let [plain, utf8] = TEXT_SPELLINGS;
    for spellings in [&[plain][..], &[utf8], &[plain, utf8]] {
        let mut variant: Vec<(&str, &[u8])> = borrowed()
            .filter(|(mime, _)| !TEXT_SPELLINGS.contains(mime))
            .chain(spellings.iter().map(|mime| (*mime, normalized.as_slice())))
            .collect();
        variant.sort_by(|a, b| a.0.cmp(b.0));
        hashes.push(digest(variant.into_iter()));
    }
    hashes
}

/// Hashed entries in canonical order.
fn normalized_items(payloads: &[(String, Vec<u8>)], pixels: bool) -> Vec<(&str, Vec<u8>)> {
    let mut items: Vec<(&str, Vec<u8>)> = Vec::with_capacity(payloads.len());
    for (mime, bytes) in payloads {
        if is_native(mime) {
            continue;
        }
        let normalized = if pixels && mime == "image/png" {
            png_pixel_digest(bytes).unwrap_or_else(|| bytes.clone())
        } else {
            normalize(mime, bytes)
        };
        items.push((mime.as_str(), normalized));
    }
    items.sort_by(|a, b| a.0.cmp(b.0));
    items
}

fn digest<'a>(items: impl Iterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut hasher = Sha256::new();
    for (mime, bytes) in items {
        hasher.update(mime.as_bytes());
        hasher.update([0x00]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hex_encode(&hasher.finalize())
}

/// Stable width-independent search text: full text + newline + URI
/// basenames + newline + `source_app` (omitted when `strict`).
#[must_use]
pub fn make_search_text(
    text: &str,
    uris: &[String],
    source_app: Option<&str>,
    strict: bool,
) -> String {
    let mut out = String::from(text);
    out.push('\n');
    let mut first = true;
    for uri in uris {
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(basename(uri));
    }
    out.push('\n');
    if !strict {
        if let Some(app) = source_app {
            out.push_str(app);
        }
    }
    out
}

/// True for native passthrough formats excluded from the canonical hash.
pub(crate) fn is_native(mime: &str) -> bool {
    mime.starts_with("x-os/") || mime.starts_with("x-os:")
}

/// Normalize payload bytes for hashing.
fn normalize(mime: &str, bytes: &[u8]) -> Vec<u8> {
    if mime == "text/uri-list" {
        // Sorted URI list: normalize endings, drop blanks, sort, rejoin.
        let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
        let text = text.replace('\r', "\n");
        let mut lines: Vec<&str> = text.split('\n').filter(|l| !l.trim().is_empty()).collect();
        lines.sort_unstable();
        return lines.join("\n").into_bytes();
    }
    if mime.starts_with("text/") {
        // UTF-8 text with CRLF -> LF.
        let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
        return text.replace('\r', "\n").into_bytes();
    }
    bytes.to_vec()
}

/// Most pixels a PNG may have to be hashed by its pixels (8K x 8K); a
/// larger one hashes as its bytes, so a small, highly compressed file
/// cannot make every capture hash gigabytes.
const MAX_HASHED_PIXELS: u64 = 1 << 26;

/// Largest whole-image buffer an interlaced PNG may decode into.
const MAX_INTERLACED_BYTES: usize = 64 << 20;

/// Domain tag of [`png_pixel_digest`], so pixel digests never equal the
/// bytes of a PNG that failed to decode.
const PIXEL_TAG: &[u8] = b"clipmonger-rgba8-v1\0";

/// Width, height and SHA-256 of a PNG's pixels as 8-bit RGBA, whatever
/// its colour type, bit depth or palette; ancillary chunks (gamma, ICC,
/// text, time) are ignored. Rows are hashed as they decode, so memory stays
/// one row, except for interlaced files (rare on clipboards), which decode
/// whole within [`MAX_INTERLACED_BYTES`]. `None` when it does not
/// decode or is too large.
fn png_pixel_digest(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let (width, height, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    if u64::from(width) * u64::from(height) > MAX_HASHED_PIXELS {
        return None;
    }
    let (color, depth) = reader.output_color_type();
    if depth != png::BitDepth::Eight {
        return None;
    }
    let channels = match color {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return None,
    };
    let row_len = usize::try_from(width).ok()? * channels;
    let mut hasher = Sha256::new();
    let mut rgba = Vec::with_capacity(usize::try_from(width).ok()? * 4);
    let mut rows = 0u32;
    let mut add_row = |row: &[u8], hasher: &mut Sha256| -> Option<()> {
        let row = row.get(..row_len)?;
        rgba.clear();
        for px in row.chunks_exact(channels) {
            match *px {
                [g] => rgba.extend_from_slice(&[g, g, g, 0xff]),
                [g, a] => rgba.extend_from_slice(&[g, g, g, a]),
                [r, g, b] => rgba.extend_from_slice(&[r, g, b, 0xff]),
                [r, g, b, a] => rgba.extend_from_slice(&[r, g, b, a]),
                _ => return None,
            }
        }
        hasher.update(&rgba);
        Some(())
    };
    if interlaced {
        let size = reader.output_buffer_size()?;
        if size > MAX_INTERLACED_BYTES {
            return None;
        }
        let mut frame = vec![0; size];
        let info = reader.next_frame(&mut frame).ok()?;
        for row in frame
            .chunks(info.line_size)
            .take(usize::try_from(height).ok()?)
        {
            add_row(row, &mut hasher)?;
            rows += 1;
        }
    } else {
        while let Some(row) = reader.next_row().ok()? {
            add_row(row.data(), &mut hasher)?;
            rows += 1;
        }
    }
    if rows != height {
        return None;
    }
    let mut out = Vec::with_capacity(PIXEL_TAG.len() + 8 + 32);
    out.extend_from_slice(PIXEL_TAG);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&hasher.finalize());
    Some(out)
}

/// Basename of a URI (after the last `/` or `\`).
fn basename(uri: &str) -> &str {
    let uri = uri.trim();
    let after_slash = uri.rsplit('/').next().unwrap_or(uri);
    after_slash.rsplit('\\').next().unwrap_or(after_slash)
}

pub const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
pub const FNV_PRIME: u64 = 0x0100_0000_01b3;

#[must_use]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[must_use]
pub fn fnv1a64_update(hash: u64, bytes: &[u8]) -> u64 {
    let mut h = hash;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod fnv_tests {
    use super::*;

    #[test]
    fn fnv1a64_vectors_match_canonical() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(fnv1a64(b"fo"), 0x0898_5907_b541_d342);
        assert_eq!(format!("{:016x}", fnv1a64(b"fo")), "08985907b541d342");
        assert_eq!(format!("{:x}", fnv1a64(b"fo")), "8985907b541d342");
    }

    #[test]
    fn fnv1a64_update_is_split_equivalent() {
        assert_eq!(fnv1a64(b"foobar"), fnv1a64_update(fnv1a64(b"foo"), b"bar"));
        assert_eq!(fnv1a64(b"foobar"), fnv1a64_update(fnv1a64(b""), b"foobar"));
        assert_eq!(fnv1a64(b"fo"), fnv1a64_update(fnv1a64(b"f"), b"o"));
        assert_eq!(
            fnv1a64(b"hello world"),
            fnv1a64_update(fnv1a64_update(FNV_OFFSET_BASIS, b"hello"), b" world")
        );
    }

    #[test]
    fn fnv1a64_update_chaining_matches_sequential_bytes() {
        let mut h = FNV_OFFSET_BASIS;
        h = fnv1a64_update(h, b"text/plain");
        h = fnv1a64_update(h, b"text/html");
        let mut expected = FNV_OFFSET_BASIS;
        for b in b"text/plaintext/html" {
            expected ^= u64::from(*b);
            expected = expected.wrapping_mul(FNV_PRIME);
        }
        assert_eq!(h, expected);
    }
}

#[cfg(test)]
mod pixel_hash_tests {
    use super::*;

    /// Encode a 2x2 PNG with the given colour type, compression and
    /// optional palette.
    fn png(
        color: png::ColorType,
        data: &[u8],
        compression: png::Compression,
        palette: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, 2, 2);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(compression);
        if let Some(palette) = palette {
            encoder.set_palette(palette.to_vec());
        }
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        out
    }

    const RGB: [u8; 12] = [255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9];

    fn rgba() -> Vec<u8> {
        RGB.chunks(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect()
    }

    fn image(bytes: Vec<u8>) -> Vec<(String, Vec<u8>)> {
        vec![("image/png".to_string(), bytes)]
    }

    #[test]
    fn same_picture_from_different_encodings_hashes_equal() {
        let rgb = png(png::ColorType::Rgb, &RGB, png::Compression::Fastest, None);
        let rgba = png(png::ColorType::Rgba, &rgba(), png::Compression::High, None);
        let palette = png(
            png::ColorType::Indexed,
            &[0, 1, 2, 3],
            png::Compression::NoCompression,
            Some(&RGB),
        );
        assert_ne!(rgb, rgba);
        let expected = content_hash(&image(rgb.clone()));
        assert_eq!(content_hash(&image(rgba.clone())), expected);
        assert_eq!(content_hash(&image(palette)), expected);
        assert_ne!(
            legacy_content_hash(&image(rgb)),
            legacy_content_hash(&image(rgba))
        );
    }

    #[test]
    fn grey_pixels_hash_as_their_rgba() {
        let grey = png(
            png::ColorType::Grayscale,
            &[7, 8, 9, 10],
            png::Compression::Fastest,
            None,
        );
        let rgb: Vec<u8> = [7u8, 8, 9, 10].iter().flat_map(|&g| [g, g, g]).collect();
        let rgb = png(png::ColorType::Rgb, &rgb, png::Compression::Fastest, None);
        assert_eq!(content_hash(&image(grey)), content_hash(&image(rgb)));
    }

    #[test]
    fn one_changed_pixel_or_alpha_changes_the_hash() {
        let base = content_hash(&image(png(
            png::ColorType::Rgba,
            &rgba(),
            png::Compression::Fastest,
            None,
        )));
        let mut pixel = rgba();
        pixel[0] = 254;
        let mut alpha = rgba();
        alpha[3] = 0;
        for changed in [pixel, alpha] {
            let other = png(
                png::ColorType::Rgba,
                &changed,
                png::Compression::Fastest,
                None,
            );
            assert_ne!(content_hash(&image(other)), base);
        }
    }

    #[test]
    fn undecodable_png_and_text_hash_as_in_v1() {
        let broken = image(b"not a png".to_vec());
        assert_eq!(content_hash(&broken), legacy_content_hash(&broken));
        let text = vec![("text/plain".to_string(), b"a\r\nb".to_vec())];
        assert_eq!(content_hash(&text), legacy_content_hash(&text));
        let mut truncated = png(
            png::ColorType::Rgb,
            &RGB,
            png::Compression::NoCompression,
            None,
        );
        truncated.truncate(truncated.len() - 20);
        let truncated = image(truncated);
        assert_eq!(content_hash(&truncated), legacy_content_hash(&truncated));
    }

    #[test]
    fn canonical_hashes_are_told_from_v1_capture_identities() {
        assert!(is_canonical_hash(&content_hash(&image(b"x".to_vec()))));
        assert!(!is_canonical_hash(&format!("{:016x}", fnv1a64(b"x"))));
        assert!(!is_canonical_hash(&"A".repeat(64)));
    }
}
