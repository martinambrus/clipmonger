//! Conservative blank detection for clipboard text and its rich alternatives.

use super::is_blank_character;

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
                text.chars().all(is_blank_character)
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
            let Some(rest) = after_comment(comment) else {
                return false;
            };
            text = rest;
        } else if text.starts_with("<?xml") || text.starts_with("<![") {
            let Some(rest) = after_office_marker(text) else {
                return false;
            };
            text = rest;
        } else if text.starts_with('<') {
            let Some((name, closing, rest)) = tag(text) else {
                return false;
            };
            if matches!(
                name.as_str(),
                "img"
                    | "image"
                    | "button"
                    | "select"
                    | "textarea"
                    | "progress"
                    | "meter"
                    | "frame"
                    | "frameset"
                    | "applet"
                    | "marquee"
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

fn after_comment(comment: &str) -> Option<&str> {
    if let Some(rest) = comment
        .strip_prefix('>')
        .or_else(|| comment.strip_prefix("->"))
    {
        return Some(rest);
    }
    let bytes = comment.as_bytes();
    // Stop at the first ending: scanning the entire remainder for each possible
    // ending makes a document with many ordinary comments quadratic.
    let (end, len) = bytes.windows(3).enumerate().find_map(|(i, window)| {
        if window == b"-->" {
            Some((i, 3))
        } else if window == b"--!" && bytes.get(i + 3) == Some(&b'>') {
            Some((i, 4))
        } else {
            None
        }
    })?;
    Some(&comment[end + len..])
}

fn after_office_marker(text: &str) -> Option<&str> {
    if let Some(body) = text.strip_prefix("<?xml") {
        if !body.starts_with(char::is_whitespace) {
            return None;
        }
        return body.find("?>").map(|end| &body[end + 2..]);
    }
    if let Some(rest) = text.strip_prefix("<![endif]>") {
        return Some(rest);
    }
    let body = text.strip_prefix("<![if")?;
    if !body.starts_with(char::is_whitespace) {
        return None;
    }
    // Only the marker is hidden; the conditional body can contain a picture.
    let end = body.find("]>")?;
    if body[..end].contains(['<', '>']) {
        return None;
    }
    Some(&body[end + 2..])
}

#[derive(Clone, Copy)]
enum AttributeState {
    Name,
    BeforeValue,
    Unquoted,
    Quoted(char),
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
    let mut state = AttributeState::Name;
    for (i, c) in body[name_end..].char_indices() {
        if let AttributeState::Quoted(q) = state {
            if c == q {
                state = AttributeState::Name;
            }
            continue;
        }
        match c {
            '>' => return Some((name, closing, &body[name_end + i + 1..])),
            '<' => return None,
            c if c.is_ascii_whitespace() => {
                if !matches!(state, AttributeState::BeforeValue) {
                    state = AttributeState::Name;
                }
            }
            '=' if matches!(state, AttributeState::Name) => state = AttributeState::BeforeValue,
            '\'' | '"' if matches!(state, AttributeState::BeforeValue) => {
                state = AttributeState::Quoted(c);
            }
            _ if matches!(state, AttributeState::BeforeValue) => state = AttributeState::Unquoted,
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
            if !is_blank_character(c) {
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
        if !decoded.is_some_and(is_blank_character) {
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
    let value = u32::from_str_radix(digits, radix).ok()?;
    // HTML remaps this range through Windows-1252, including visible symbols.
    if (0x80..=0x9f).contains(&value) {
        return None;
    }
    char::from_u32(value)
}

#[derive(Default)]
struct RtfGroup {
    field: bool,
    has_instruction: bool,
    instruction: Option<String>,
}

fn rtf(text: &str) -> bool {
    let text = text.trim();
    let Some(header) = text.strip_prefix(r"{\rtf") else {
        return false;
    };
    if !header.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    let mut groups: Vec<RtfGroup> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                // Formatting nested inside an instruction is uncertain.
                if groups.last().is_some_and(|g| g.instruction.is_some()) {
                    return false;
                }
                groups.push(RtfGroup::default());
            }
            '}' => {
                if !finish_rtf_group(&mut groups) {
                    return false;
                }
                if groups.is_empty() {
                    return chars.peek().is_none();
                }
            }
            '\\' => {
                let Some(group) = groups.last_mut() else {
                    return false;
                };
                if !rtf_control(&mut chars, group) {
                    return false;
                }
            }
            c => {
                if let Some(instruction) = groups.last_mut().and_then(|g| g.instruction.as_mut()) {
                    instruction.push(c);
                }
            }
        }
    }
    false
}

fn finish_rtf_group(groups: &mut Vec<RtfGroup>) -> bool {
    let Some(group) = groups.pop() else {
        return false;
    };
    if group.field && !group.has_instruction {
        return false;
    }
    if let Some(instruction) = group.instruction {
        let keyword = instruction.split_whitespace().next().unwrap_or_default();
        if keyword.is_empty()
            || !keyword.chars().all(|c| c.is_ascii_alphabetic())
            || keyword.eq_ignore_ascii_case("INCLUDEPICTURE")
        {
            return false;
        }
        let Some(field) = groups.iter_mut().rev().find(|g| g.field) else {
            return false;
        };
        field.has_instruction = true;
    }
    true
}

fn rtf_control(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, group: &mut RtfGroup) -> bool {
    let Some(c) = chars.next() else {
        return false;
    };
    if !c.is_ascii_alphabetic() {
        let decoded = match c {
            '\'' => {
                let hex: String = chars.take(2).collect();
                let Ok(byte) = u8::from_str_radix(&hex, 16) else {
                    return false;
                };
                if hex.len() != 2 || (group.instruction.is_some() && !byte.is_ascii()) {
                    return false;
                }
                char::from(byte)
            }
            c => c,
        };
        if let Some(instruction) = &mut group.instruction {
            match c {
                '\'' | '\\' | '{' | '}' => instruction.push(decoded),
                _ => return false,
            }
        }
        return true;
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
    // Plain text already decides whether text is blank. Only embedded content
    // in the RTF alternative can change that decision, including hidden groups.
    if word.starts_with("shp")
        || matches!(
            word.as_str(),
            "pict" | "object" | "objdata" | "nonshppict" | "bin" | "do"
        )
        || group.instruction.is_some()
    {
        return false;
    }
    match word.as_str() {
        "field" => group.field = true,
        "fldinst" => group.instruction = Some(String::new()),
        _ => {}
    }
    true
}

#[cfg(test)]
mod html_tests {
    use super::capture;

    fn drops(html: &str) -> bool {
        capture(&[
            ("text/plain".into(), b" ".to_vec()),
            ("text/html".into(), html.as_bytes().to_vec()),
        ])
    }

    #[test]
    fn html_keeps_content_after_abrupt_comments_and_unquoted_attributes() {
        for html in [
            "<!--><img src=x><!-- -->",
            "<!---><img src=x>",
            "<!-- a --!><img src=x>",
            "<span title=a\"b> <img src=x\">",
        ] {
            assert!(!drops(html), "{html}");
        }
        for html in ["<!--> ", "<!---> ", "<!-- a --!> "] {
            assert!(drops(html), "{html}");
        }
    }

    #[test]
    fn html_keeps_uppercase_img() {
        assert!(!drops("<IMG src=x>"));
    }

    #[test]
    fn html_scans_one_mebibyte_well_under_one_second() {
        let chunk = "<span title=\" > \"> </span><!-- -->";
        let mut html = chunk.repeat((1024 * 1024) / chunk.len());
        html.extend(std::iter::repeat_n(' ', 1024 * 1024 - html.len()));
        let payloads = [
            ("text/plain".into(), b" ".to_vec()),
            ("text/html".into(), html.into_bytes()),
        ];
        let start = std::time::Instant::now();
        assert!(super::capture(&payloads));
        let elapsed = start.elapsed();
        eprintln!("1 MiB HTML scan: {elapsed:?}");
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "{elapsed:?}"
        );
    }

    #[test]
    fn html_keeps_images_and_empty_widgets() {
        for name in [
            "image", "button", "select", "textarea", "progress", "meter", "frame", "frameset",
            "applet", "marquee",
        ] {
            assert!(!drops(&format!("<{name}></{name}>")), "{name}");
        }
    }

    #[test]
    fn html_keeps_windows_1252_numeric_references() {
        for value in 0x80..=0x9f {
            assert!(!drops(&format!("&#{value};")), "decimal {value}");
            assert!(!drops(&format!("&#x{value:x};")), "hex {value}");
        }
    }

    #[test]
    fn html_skips_office_markers_but_scans_their_content() {
        for prefix in ["", "<?xml version=\"1.0\"?>"] {
            assert!(drops(&format!(
                "{prefix}<![if !supportLists]><span> </span><![endif]>"
            )));
            for content in ["<img src=x>", "visible"] {
                assert!(!drops(&format!(
                    "{prefix}<![if !supportLists]>{content}<![endif]>"
                )));
            }
        }
        for html in ["<?xml unfinished", "<![if unfinished", "<![unknown]>"] {
            assert!(!drops(html), "{html}");
        }
    }
}

#[cfg(test)]
mod rtf_tests {
    fn drops(rtf: &str) -> bool {
        super::capture(&[
            ("text/plain".into(), b" ".to_vec()),
            ("text/rtf".into(), rtf.as_bytes().to_vec()),
        ])
    }

    #[test]
    fn rtf_blank_space_and_nested_picture() {
        assert!(drops(r"{\rtf1\~}"));
        assert!(!drops(r"{\rtf1{\*\shppict{\pict}}}"));
    }

    #[test]
    fn rtf_uses_plain_payload_instead_of_formatting_or_text() {
        for rtf in [
            r"{\rtf1\adeflang1025\ansi\ansicpg1252\uc1\adeff31507\deff0{\fonttbl{\f0 Arial;}}\paperw12240\margl1440\sectd\pard\plain \par}",
            r"{\rtf1\ansi\ansicpg1252\cocoartf2761\cocoatextscaling0{\fonttbl\f0\fswiss Helvetica;}\f0\fs24 \cf0  }",
            r"{\rtf1\ansi\deff0\adeflang1025{\fonttbl{\f0\froman Times New Roman;}}\deftab709\viewscale100\nouicompat\pard\plain\ltrpar\lang1033 \par}",
            r"{\rtf1\info visible}",
            r"{\rtf1\fonttbl visible}",
            r"{\rtf1\emdash\'78\u120?\unknown visible}",
            r"{\rtf1{\*\unknown visible}}",
            r"{\rtf1\dobx100\doby100}",
            r"{\rtf1{\field{\*\fldinst DATE}{\fldrslt today}}}",
            r"{\rtf1\\pict \{object\} \'5cobject}",
        ] {
            assert!(drops(rtf), "{rtf}");
        }
    }

    #[test]
    fn rtf_keeps_embedded_content_in_any_group() {
        for word in [
            "pict",
            "object",
            "objdata",
            "shp",
            "shppict",
            "shpinst",
            "shpunknown",
            "nonshppict",
            "bin",
            "do",
        ] {
            for rtf in [
                format!(r"{{\rtf1\{word} }}"),
                format!(r"{{\rtf1{{\*\info{{\{word}123 }}}}}}"),
            ] {
                assert!(!drops(&rtf), "{rtf}");
            }
        }
        for rtf in [
            r"{\rtf1{\*\shppict{\pict 0011}}}",
            r"{\rtf1{\object\objemb{\*\objdata 0011}}}",
            r"{\rtf1{\field{\*\fldinst INCLUDEPICTURE image.png}{\fldrslt }}}",
            r"{\rtf1{\field{\*\fldinst includepicture image.png}}}",
            r"{\rtf1{\field{\*\fldinst INCLU\'44EPICTURE image.png}}}",
            r"{\rtf1{\field{\*\fldinst \u73?NCLUDEPICTURE image.png}}}",
            r"{\rtf1{\field}}",
            r"{\rtf1\'zz}",
            r"{\rtf1\par",
        ] {
            assert!(!drops(rtf), "{rtf}");
        }
        assert!(!super::capture(&[
            ("text/plain".into(), b" ".to_vec()),
            (
                "text/rtf".into(),
                vec![b'{', b'\\', b'r', b't', b'f', b'1', 0xff, b'}']
            ),
        ]));
    }
}
