//! Conservative blank detection for clipboard text and its rich alternatives.

fn blank(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{200b}' | '\u{feff}')
}

pub(super) fn capture(payloads: &[(String, Vec<u8>)]) -> bool {
    let mut has_plain = false;
    for (mime, bytes) in payloads {
        let base = mime.split(';').next().unwrap_or_default().trim();
        let Ok(text) = std::str::from_utf8(bytes) else {
            return false;
        };
        let empty = match base.to_ascii_lowercase().as_str() {
            "text/plain" | "utf8_string" | "string" | "text" => {
                // X11 canonicalizes these atoms to text/plain before capture.
                has_plain = true;
                text.chars().all(blank)
            }
            "text/html" => html(text),
            "text/rtf" | "application/rtf" => rtf(text),
            _ => false,
        };
        if !empty {
            return false;
        }
    }
    has_plain
}

fn html(mut text: &str) -> bool {
    while !text.is_empty() {
        if let Some(comment) = text.strip_prefix("<!--") {
            let Some(end) = comment.find("-->") else {
                return false;
            };
            text = &comment[end + 3..];
        } else if text.starts_with('<') {
            let Some((name, closing, rest)) = tag(text) else {
                return false;
            };
            if matches!(
                name.as_str(),
                "img"
                    | "svg"
                    | "picture"
                    | "video"
                    | "audio"
                    | "canvas"
                    | "object"
                    | "embed"
                    | "iframe"
                    | "input"
                    | "hr"
                    | "math"
            ) {
                return false;
            }
            text = if !closing && matches!(name.as_str(), "style" | "script") {
                let Some(rest) = after_raw_element(rest, &name) else {
                    return false;
                };
                rest
            } else {
                rest
            };
        } else {
            let end = text.find('<').unwrap_or(text.len());
            if !html_text(&text[..end]) {
                return false;
            }
            text = &text[end..];
        }
    }
    true
}

/// Read the tag boundary without mistaking a quoted attribute's `>` for it.
fn tag(text: &str) -> Option<(String, bool, &str)> {
    let body = text.strip_prefix('<')?;
    let closing = body.starts_with('/');
    let body = body.strip_prefix('/').unwrap_or(body);
    let name_end = body
        .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | ':' | '!'))
        .unwrap_or(body.len());
    let name = body[..name_end].to_ascii_lowercase();
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) && name != "!doctype" {
        return None;
    }
    let mut quote = None;
    for (i, c) in body[name_end..].char_indices() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if q == c => quote = None,
            (None, '>') => return Some((name, closing, &body[name_end + i + 1..])),
            (None, '<') => return None,
            _ => {}
        }
    }
    None
}

fn after_raw_element<'a>(mut text: &'a str, name: &str) -> Option<&'a str> {
    while let Some(start) = text.find("</") {
        text = &text[start..];
        if let Some((found, true, rest)) = tag(text) {
            if found == name {
                return Some(rest);
            }
        }
        text = &text[2..];
    }
    None
}

fn html_text(mut text: &str) -> bool {
    while let Some(c) = text.chars().next() {
        if c != '&' {
            if !blank(c) {
                return false;
            }
            text = &text[c.len_utf8()..];
            continue;
        }
        let Some(end) = text.find(';') else {
            return false;
        };
        let entity = &text[1..end];
        let decoded = if let Some(hex) = entity
            .strip_prefix("#x")
            .or_else(|| entity.strip_prefix("#X"))
        {
            numeric_entity(hex, 16)
        } else if let Some(decimal) = entity.strip_prefix('#') {
            numeric_entity(decimal, 10)
        } else {
            match entity {
                "nbsp" => Some('\u{a0}'),
                "Tab" => Some('\t'),
                "NewLine" => Some('\n'),
                "ensp" | "emsp" | "thinsp" | "ZeroWidthSpace" => Some(' '),
                _ => None,
            }
        };
        if !decoded.is_some_and(blank) {
            return false;
        }
        text = &text[end + 1..];
    }
    true
}

fn numeric_entity(digits: &str, radix: u32) -> Option<char> {
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    char::from_u32(u32::from_str_radix(digits, radix).ok()?)
}

fn rtf(text: &str) -> bool {
    let text = text.trim();
    if !text.starts_with("{\\rtf1") {
        return false;
    }
    let mut groups = Vec::new();
    let mut ignored = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => groups.push(ignored),
            '}' => {
                let Some(parent) = groups.pop() else {
                    return false;
                };
                ignored = parent;
                if groups.is_empty() {
                    return chars.peek().is_none();
                }
            }
            '\\' => {
                if !rtf_control(&mut chars, &mut ignored) {
                    return false;
                }
            }
            // Raw non-ASCII bytes depend on the RTF code page, unlike its
            // Unicode escapes. Preserve them when the encoding is uncertain.
            c if ignored || (c.is_ascii() && blank(c)) => {}
            _ => return false,
        }
    }
    false
}

fn rtf_control(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, ignored: &mut bool) -> bool {
    let Some(c) = chars.next() else {
        return false;
    };
    if !c.is_ascii_alphabetic() {
        return match c {
            '*' | '~' | '\r' | '\n' => true,
            '\'' => {
                let hex: String = chars.take(2).collect();
                hex.len() == 2
                    && u8::from_str_radix(&hex, 16)
                        .is_ok_and(|b| *ignored || (b.is_ascii() && blank(char::from(b))))
            }
            '\\' | '{' | '}' => *ignored,
            _ => false,
        };
    }
    let mut word = String::from(c);
    while chars.peek().is_some_and(char::is_ascii_alphabetic) {
        word.push(chars.next().unwrap());
    }
    if chars.peek() == Some(&'-') {
        chars.next();
    }
    while chars.peek().is_some_and(char::is_ascii_digit) {
        chars.next();
    }
    if chars.peek() == Some(&' ') {
        chars.next();
    }
    match word.as_str() {
        "pict" | "object" | "shp" | "bin" => false,
        "fonttbl" | "colortbl" | "stylesheet" | "info" | "generator" => {
            *ignored = true;
            true
        }
        _ if *ignored => true,
        // Unknown controls may emit visible text (symbols, fields, Unicode
        // escapes). Keep them until their rendering can be established.
        _ => matches!(
            word.as_str(),
            "rtf"
                | "ansi"
                | "ansicpg"
                | "deff"
                | "deflang"
                | "deflangfe"
                | "viewkind"
                | "uc"
                | "pard"
                | "plain"
                | "f"
                | "af"
                | "fs"
                | "b"
                | "i"
                | "ul"
                | "ulnone"
                | "strike"
                | "cf"
                | "highlight"
                | "lang"
                | "langfe"
                | "loch"
                | "hich"
                | "dbch"
                | "ltrch"
                | "rtlch"
                | "ltrpar"
                | "rtlpar"
                | "ql"
                | "qc"
                | "qr"
                | "qj"
                | "li"
                | "ri"
                | "fi"
                | "sb"
                | "sa"
                | "sl"
                | "slmult"
                | "keep"
                | "keepn"
                | "widctlpar"
                | "nowidctlpar"
                | "expnd"
                | "expndtw"
                | "kerning"
                | "super"
                | "sub"
                | "nosupersub"
                | "par"
                | "line"
                | "tab"
        ),
    }
}
