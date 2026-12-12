//! Whole-text colour recognition, independent of the GUI.

/// Parse one complete, single-line CSS colour into unmultiplied RGBA8.
/// Hue angles wrap around the colour wheel; other components must be in range.
#[must_use]
pub fn parse(text: &str) -> Option<[u8; 4]> {
    let text = text.trim();
    if text.contains(['\n', '\r']) {
        return None;
    }
    if let Some(hex) = text.strip_prefix('#') {
        return parse_hex(hex.as_bytes());
    }
    let (name, body) = text.strip_suffix(')')?.split_once('(')?;
    let name = name.to_ascii_lowercase();
    let hsl = match name.as_str() {
        "rgb" | "rgba" => false,
        "hsl" | "hsla" => true,
        _ => return None,
    };
    let (channels, alpha) = components(body)?;
    let alpha = alpha.map_or(Some(1.0), parse_alpha)?;
    let rgb = if hsl {
        parse_hsl(channels)?
    } else {
        // Legacy comma syntax requires all three channels to use the same unit.
        if body.contains(',')
            && channels.iter().any(|c| c.ends_with('%'))
            && !channels.iter().all(|c| c.ends_with('%'))
        {
            return None;
        }
        [
            parse_channel(channels[0])?,
            parse_channel(channels[1])?,
            parse_channel(channels[2])?,
        ]
    };
    Some([rgb[0], rgb[1], rgb[2], byte(alpha)])
}

fn parse_hex(hex: &[u8]) -> Option<[u8; 4]> {
    let short = matches!(hex.len(), 3 | 4);
    if !short && !matches!(hex.len(), 6 | 8) {
        return None;
    }
    let mut rgba = [255; 4];
    let stride = if short { 1 } else { 2 };
    for (out, digits) in rgba.iter_mut().zip(hex.chunks_exact(stride)) {
        let hi = hex_digit(digits[0])?;
        let lo = if short { hi } else { hex_digit(digits[1])? };
        *out = hi * 16 + lo;
    }
    Some(rgba)
}

fn hex_digit(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

fn components(body: &str) -> Option<([&str; 3], Option<&str>)> {
    if body.contains(',') {
        let parts: Vec<_> = body.split(',').map(str::trim).collect();
        if !matches!(parts.len(), 3 | 4) {
            return None;
        }
        return Some(([parts[0], parts[1], parts[2]], parts.get(3).copied()));
    }
    let mut parts = body.split('/');
    let channels: Vec<_> = parts.next()?.split_ascii_whitespace().collect();
    let alpha = parts.next().map(str::trim);
    if channels.len() != 3 || parts.next().is_some() {
        return None;
    }
    Some(([channels[0], channels[1], channels[2]], alpha))
}

fn number(text: &str) -> Option<f64> {
    let value = text.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn bounded(text: &str, max: f64) -> Option<f64> {
    let value = number(text)?;
    (0.0..=max).contains(&value).then_some(value / max)
}

fn percentage(text: &str) -> Option<f64> {
    bounded(text.strip_suffix('%')?, 100.0)
}

fn parse_channel(text: &str) -> Option<u8> {
    if text.ends_with('%') {
        Some(byte(percentage(text)?))
    } else {
        text.parse().ok()
    }
}

fn parse_alpha(text: &str) -> Option<f64> {
    if text.ends_with('%') {
        percentage(text)
    } else {
        bounded(text, 1.0)
    }
}

fn parse_hsl(channels: [&str; 3]) -> Option<[u8; 3]> {
    let hue = channels[0].to_ascii_lowercase();
    let sector = number(hue.strip_suffix("deg").unwrap_or(&hue))?.rem_euclid(360.0) / 60.0;
    let saturation = percentage(channels[1])?;
    let lightness = percentage(channels[2])?;
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let secondary = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let rgb = if sector < 1.0 {
        [chroma, secondary, 0.0]
    } else if sector < 2.0 {
        [secondary, chroma, 0.0]
    } else if sector < 3.0 {
        [0.0, chroma, secondary]
    } else if sector < 4.0 {
        [0.0, secondary, chroma]
    } else if sector < 5.0 {
        [secondary, 0.0, chroma]
    } else {
        [chroma, 0.0, secondary]
    };
    Some(rgb.map(|c| byte(c + lightness - chroma / 2.0)))
}

// Callers provide components in 0..=1; rounding keeps 50% at 128.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn byte(value: f64) -> u8 {
    (value * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn hex_forms() {
        for (text, expected) in [
            ("#f00", [255, 0, 0, 255]),
            ("#AbC8", [170, 187, 204, 136]),
            ("#0000", [0; 4]),
            ("#1e90FF", [30, 144, 255, 255]),
            ("#1E90ff80", [30, 144, 255, 128]),
            (" \t#fff \t", [255; 4]),
            ("#ff0000\n", [255, 0, 0, 255]),
            ("\r\n#ff0000\r\n", [255, 0, 0, 255]),
            ("\r#fff", [255; 4]),
        ] {
            assert_eq!(parse(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn rgb_forms() {
        for (text, expected) in [
            ("rgb(30, 144, 255)", [30, 144, 255, 255]),
            ("RGBA(255, 0, 128, .5)", [255, 0, 128, 128]),
            ("rgb(100%, 50%, 0%)", [255, 128, 0, 255]),
            ("rgba(0%, 50%, 100%, 25%)", [0, 128, 255, 64]),
            ("rgb(30 144 255 / 50%)", [30, 144, 255, 128]),
            ("rgb(100% 0% 50% / 0.5)", [255, 0, 128, 128]),
            ("rgba(0 128 255)", [0, 128, 255, 255]),
            ("rgba(1,2,3)", [1, 2, 3, 255]),
            ("rgb(1,2,3,0.5)", [1, 2, 3, 128]),
            ("rgba(1 2 3 / .5)", [1, 2, 3, 128]),
            ("rgb(50% 0 0)", [128, 0, 0, 255]),
            ("rgb(1\t2 3 / 0)", [1, 2, 3, 0]),
        ] {
            assert_eq!(parse(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn hsl_forms() {
        for (text, expected) in [
            ("hsl(0, 100%, 50%)", [255, 0, 0, 255]),
            ("HSLA(120deg, 100%, 50%, .5)", [0, 255, 0, 128]),
            ("hsl(180DEG 100% 50%)", [0, 255, 255, 255]),
            ("hsl(300 100% 50%)", [255, 0, 255, 255]),
            ("hsl(240deg 100% 50% / 25%)", [0, 0, 255, 64]),
            ("hsla(0 0% 50%)", [128, 128, 128, 255]),
            ("hsla(0, 100%, 50%)", [255, 0, 0, 255]),
            ("hsl(0, 100%, 50%, .5)", [255, 0, 0, 128]),
            ("hsla(0 100% 50% / .5)", [255, 0, 0, 128]),
            ("hsl(-120deg 100% 50%)", [0, 0, 255, 255]),
            ("hsl(480 100% 50%)", [0, 255, 0, 255]),
            ("hsl(60 100% 50% / 100%)", [255, 255, 0, 255]),
        ] {
            assert_eq!(parse(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn rejects_other_text_and_invalid_components() {
        for text in [
            "",
            " ",
            "add",
            "bee",
            "facade",
            "123456",
            "red",
            "#12345",
            "#ggg",
            "#éfff",
            "rgb(10%, 0, 0)",
            "hsl(1deg2 100% 50%)",
            "#fff extra",
            "#fff\n#000",
            "#ff\r0000",
            "rgb(1,2,3,)",
            "rgba(1,2)",
            "rgb(1,2,3,.5,.5)",
            "rgba(10%,0,0)",
            "rgb(300,0,0)",
            "rgb(-1,0,0)",
            "rgb(1.5,0,0)",
            "rgb(101% 0% 0%)",
            "rgb(1 2)",
            "rgb(1 2 3 4)",
            "rgb(1,2,3)junk",
            "rgb(1, 2 3)",
            "rgb(1,2,3 / .5)",
            "rgba(1,2,3,1.1)",
            "rgba(1,2,3,-.1)",
            "rgb(1 2 3 / 101%)",
            "rgb(1 2 3 / NaN)",
            "rgb(1 2 3 / inf)",
            "rgb(1 2 3 /)",
            "rgb(1 2 3 / .5 / .5)",
            "rgb(1\n2 3)",
            "hsl(0, 100, 50%)",
            "hsl(0 101% 50%)",
            "hsl(0 100% -1%)",
            "hsl(0rad 100% 50%)",
            "hsl(NaN 100% 50%)",
            "hsl(0 100% 50% / 2)",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }
}
