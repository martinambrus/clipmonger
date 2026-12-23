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
        } else if let Some(body) = doctype_body(text) {
            let Some(rest) = after_doctype(body) else {
                return false;
            };
            text = rest;
        } else if text.starts_with('<') {
            let Some((name, closing, rest)) = tag(text) else {
                return false;
            };
            if !closing && has_background_picture(&text[..text.len() - rest.len()]) {
                return false;
            }
            if matches!(
                name.as_str(),
                "img"
                    | "image"
                    | "button"
                    | "select"
                    | "textarea"
                    | "xmp"
                    | "plaintext"
                    | "noembed"
                    | "noframes"
                    | "title"
                    | "noscript"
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
                    // A list item draws its marker even when empty.
                    | "li"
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

fn doctype_body(text: &str) -> Option<&str> {
    const START: &str = "<!doctype";
    let start = text.get(..START.len())?;
    let body = &text[START.len()..];
    (start.eq_ignore_ascii_case(START)
        && body.starts_with(|c: char| c.is_ascii_whitespace() || c == '>'))
    .then_some(body)
}

/// Ends at the first `>`, even a quoted one, as browsers do: skipping further
/// could hide content that renders.
fn after_doctype(body: &str) -> Option<&str> {
    body.split_once('>').map(|(_, rest)| rest)
}

/// A CSS or HTML background can paint a picture on an element without text.
fn has_background_picture(tag: &str) -> bool {
    let tag = tag.to_ascii_lowercase();
    if tag.contains("background") && tag.contains("url(") {
        return true;
    }
    // The old HTML attribute names the picture without `url()`.
    tag.match_indices("background").any(|(at, word)| {
        tag[..at].ends_with(|c: char| c.is_ascii_whitespace() || matches!(c, '/' | '"' | '\''))
            && tag[at + word.len()..].trim_start().starts_with('=')
    })
}

fn after_office_marker(text: &str) -> Option<&str> {
    if let Some(body) = text.strip_prefix("<?xml") {
        if !body.starts_with(char::is_whitespace) {
            return None;
        }
        let end = body.find('>')?;
        if !body[..end].ends_with('?') {
            return None;
        }
        return Some(&body[end + 1..]);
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
    BeforeName,
    Name,
    AfterName,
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
    let tail = &body[name_end..];
    if !tail.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, '/' | '>')) {
        return None;
    }
    let mut state = AttributeState::BeforeName;
    for (i, c) in tail.char_indices() {
        if let AttributeState::Quoted(q) = state {
            if c == q {
                state = AttributeState::BeforeName;
            }
            continue;
        }
        match c {
            '>' => return Some((name, closing, &body[name_end + i + 1..])),
            '<' => return None,
            c if c.is_ascii_whitespace() => {
                state = match state {
                    AttributeState::Name => AttributeState::AfterName,
                    AttributeState::Unquoted => AttributeState::BeforeName,
                    state => state,
                };
            }
            '=' if matches!(state, AttributeState::BeforeName) => return None,
            '=' if matches!(state, AttributeState::Name | AttributeState::AfterName) => {
                state = AttributeState::BeforeValue;
            }
            '\'' | '"' => match state {
                AttributeState::BeforeValue => state = AttributeState::Quoted(c),
                AttributeState::Unquoted => {}
                _ => return None,
            },
            _ if matches!(state, AttributeState::BeforeValue) => state = AttributeState::Unquoted,
            '/' if !matches!(state, AttributeState::Unquoted) => {
                state = AttributeState::BeforeName;
            }
            _ if matches!(
                state,
                AttributeState::BeforeName | AttributeState::AfterName
            ) =>
            {
                state = AttributeState::Name;
            }
            _ => {}
        }
    }
    None
}

fn after_raw_element<'a>(mut text: &'a str, name: &str) -> Option<&'a str> {
    while let Some(start) = text.find("</") {
        text = &text[start..];
        // An uncertain closing boundary may expose content after this element.
        let (found, closing, rest) = tag(text)?;
        if closing && found == name {
            return Some(rest);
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

fn rtf(text: &str) -> bool {
    let mut text = text.trim();
    let Some(header) = text.strip_prefix(r"{\rtf") else {
        return false;
    };
    if !header.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    let mut depth = 0_u16;
    while let Some(c) = text.chars().next() {
        text = &text[c.len_utf8()..];
        match c {
            '{' => {
                depth += 1;
                // Rich alternatives this deeply nested are uncertain, so keep them.
                if depth > 256 {
                    return false;
                }
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return text.is_empty();
                }
            }
            '\\' if !rtf_control(&mut text) => return false,
            _ => {}
        }
    }
    false
}

fn rtf_control(text: &mut &str) -> bool {
    let mut chars = text.chars();
    let Some(c) = chars.next() else {
        return false;
    };
    if !c.is_ascii_alphabetic() {
        if c == '\'' {
            for _ in 0..2 {
                if !chars.next().is_some_and(|c| c.is_ascii_hexdigit()) {
                    return false;
                }
            }
        }
        *text = chars.as_str();
        return true;
    }
    // Borrow even unusually long control words instead of allocating for them.
    let word_len = 1 + chars
        .as_str()
        .bytes()
        .take_while(u8::is_ascii_alphabetic)
        .count();
    let word = &text[..word_len];
    *text = &text[word_len..];
    *text = text.strip_prefix('-').unwrap_or(text);
    *text = text.trim_start_matches(|c: char| c.is_ascii_digit());
    *text = text.strip_prefix(' ').unwrap_or(text);
    // Plain text already decides whether text is blank. Fields may render
    // content we cannot classify, even without an explicit picture or object.
    !word.starts_with("shp")
        && !matches!(
            word,
            "pict" | "object" | "objdata" | "nonshppict" | "bin" | "do" | "field" | "fldinst"
        )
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
    fn html_keeps_quotes_and_equals_without_attribute_names() {
        for html in [
            r#"<span ="y> <img src=x">"#,
            r#"<span = "y> <img src=x">"#,
            r#"<span a="x"="y> <img src=x">"#,
            r#"<a="> <img src=x> ">"#,
            r#"<span/="y> <img src=x">"#,
            r#"<style> </style ="x> <img src=x> ">"#,
            r#"<style> </style ="x> <img src=x> "> </style>"#,
            r#"<span"y> <img src=x>">"#,
            r#"<span "y> <img src=x>">"#,
            r#"<span a="x""y> <img src=x>">"#,
            r#"<span/"y> <img src=x>">"#,
            r#"<span_="y> <img src=x>">"#,
        ] {
            assert!(!drops(html), "{html}");
        }
        for html in [
            r#"<span a = "x>y"> </span>"#,
            r#"<span a=b"c> </span>"#,
            r"<span a=b=c> </span>",
            r#"<span a=="x> </span>"#,
            r#"<span a='x'b=" > "> </span>"#,
            r#"<span a=" > "/>"#,
        ] {
            assert!(drops(html), "{html}");
        }
    }

    #[test]
    fn html_keeps_xml_markers_ending_before_question_mark() {
        for html in [
            "<?xml a> <img src=x> <?xml b?>",
            "<?xml version=\"1.0\"> <img src=x> ?>",
            "<?xml a=\">\"?> <img src=x>",
        ] {
            assert!(!drops(html), "{html}");
        }
        assert!(drops(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?> <span> </span>"
        ));
    }

    #[test]
    fn html_keeps_uncertain_raw_text_elements() {
        for name in [
            "xmp",
            "plaintext",
            "noembed",
            "noframes",
            "title",
            "noscript",
        ] {
            for name in [name.to_owned(), name.to_ascii_uppercase()] {
                assert!(!drops(&format!("<{name}><b></{name}>")), "{name}");
                assert!(!drops(&format!("<{name}></{name}>")), "{name}");
            }
        }
        assert!(!drops("<plaintext><b>"));
    }

    #[test]
    fn html_skips_doctype_with_quoted_identifiers() {
        let xhtml = r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd">"#;
        for doctype in [xhtml, "<!doctype html>"] {
            assert!(drops(&format!("{doctype} <span> </span>")), "{doctype}");
            assert!(!drops(&format!("{doctype}<img src=x>")), "{doctype}");
        }
        // Browsers end a DOCTYPE at its first `>`, so this picture renders.
        assert!(!drops(r#"<!DOCTYPE html PUBLIC "><img src=x>">"#));
        assert!(drops(r#"<!DOCTYPE html PUBLIC "unterminated>"#));
        for html in [
            "<!DocType html SYSTEM 'a>b'>",
            "<!DOCTYPE html",
            "<!DOCTYPEhtml>",
        ] {
            assert!(!drops(html), "{html}");
        }
    }

    #[test]
    fn html_keeps_list_markers_and_background_pictures() {
        for html in [
            "<ul><li> </li></ul>",
            "<OL><LI></OL>",
            r#"<div style="background-image: url(a.png)"> </div>"#,
            r#"<td STYLE="BACKGROUND: URL('a.png') no-repeat"> </td>"#,
            r#"<body background="x" style="list-style: url(a)"> </body>"#,
            r#"<body background="picture.png"> </body>"#,
            "<table><tr><td class=a\nBACKGROUND = picture.png> </td></tr></table>",
        ] {
            assert!(!drops(html), "{html}");
        }
        for html in [
            r#"<div style="background-color: red"> </div>"#,
            r#"<div style="cursor: url(a.cur)"> </div>"#,
            r#"<div data-background="x"> </div>"#,
            "<ul> </ul><link rel=x>",
        ] {
            assert!(drops(html), "{html}");
        }
    }

    #[test]
    fn html_keeps_uppercase_img() {
        assert!(!drops("<IMG src=x>"));
    }

    /// Compares two sizes instead of the clock, which a slow machine fails.
    #[test]
    fn html_scan_time_grows_with_the_size_only() {
        let scan = |size: usize| {
            let chunk = "<span title=\" > \"> </span><!-- -->";
            let mut html = chunk.repeat(size / chunk.len());
            html.extend(std::iter::repeat_n(' ', size - html.len()));
            let payloads = [
                ("text/plain".into(), b" ".to_vec()),
                ("text/html".into(), html.into_bytes()),
            ];
            (0..5)
                .map(|_| {
                    let start = std::time::Instant::now();
                    assert!(super::capture(&payloads));
                    start.elapsed()
                })
                .min()
                .unwrap()
        };
        let quarter = scan(256 * 1024);
        let whole = scan(1024 * 1024);
        eprintln!("HTML scan: 256 KiB {quarter:?}, 1 MiB {whole:?}");
        // Four times the text: about 4x when linear, 16x when quadratic.
        assert!(whole < quarter * 8, "{quarter:?} -> {whole:?}");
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
    fn rtf_keeps_all_fields_and_instructions() {
        for rtf in [
            r"{\rtf1{\field{\*\fldinst DATE}{\fldrslt 1.1.}}}",
            r"{\rtf1{\*\fldinst DATE}}",
            "{\\rtf1{\\field{\\*\\fldinst INCLUDE\r\nPICTURE \"x.png\"}{\\fldrslt }}}",
            "{\\rtf1{\\*\\fldinst INCLUDE\r\nPICTURE \"x.png\"}}",
        ] {
            assert!(!drops(rtf), "{rtf}");
        }
    }

    fn nested_rtf(depth: usize) -> String {
        format!(r"{{\rtf1{}{}", "{".repeat(depth - 1), "}".repeat(depth))
    }

    #[test]
    fn rtf_keeps_nesting_deeper_than_256() {
        assert!(drops(&nested_rtf(256)));
        assert!(!drops(&nested_rtf(257)));
    }

    #[test]
    fn rtf_scans_sixteen_mebibytes_in_linear_time() {
        const SIZE: usize = 16 * 1024 * 1024;
        // Check the bound before trying input that would overwhelm an unbounded scanner.
        assert!(!super::rtf(&nested_rtf(257)));
        let depth = 1024 * 1024;
        let mut rtf = String::with_capacity(SIZE);
        rtf.push_str(r"{\rtf1{\field");
        rtf.extend(std::iter::repeat_n('{', depth));
        let pair = r"{\*\fldinst A}{}";
        let count = (SIZE - rtf.len() - depth - 2) / pair.len();
        rtf.push_str(&pair.repeat(count));
        rtf.extend(std::iter::repeat_n('}', depth + 2));
        rtf.extend(std::iter::repeat_n(' ', SIZE - rtf.len()));
        assert_eq!(rtf.len(), SIZE);
        let start = std::time::Instant::now();
        assert!(!super::rtf(&rtf));
        let elapsed = start.elapsed();
        eprintln!("16 MiB deeply nested RTF with field instructions: {elapsed:?}");
        assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");

        rtf.replace_range(7..13, "      ");
        let start = std::time::Instant::now();
        assert!(!super::rtf(&rtf));
        let elapsed = start.elapsed();
        eprintln!("16 MiB deeply nested RTF without a field control: {elapsed:?}");
        assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");

        // A complete scan at the supported depth limit must grow linearly:
        // 16 times the input may take about 16 times as long, a quadratic scan
        // about 256 times. Wall-clock bounds alone are flaky on slow CI hosts.
        let small = complete_scan_at_depth_limit(SIZE / 16);
        let large = complete_scan_at_depth_limit(SIZE);
        eprintln!("1 MiB and 16 MiB RTF at depth limit: {small:?}, {large:?}");
        assert!(
            large < small * 64 + std::time::Duration::from_millis(250),
            "{small:?} for 1 MiB, {large:?} for 16 MiB"
        );
    }

    fn complete_scan_at_depth_limit(size: usize) -> std::time::Duration {
        let mut rtf = nested_rtf(255);
        rtf.truncate(rtf.len() - 255);
        rtf.push_str(&"{}".repeat((size - rtf.len() - 255) / 2));
        rtf.extend(std::iter::repeat_n(' ', size - rtf.len() - 255));
        rtf.extend(std::iter::repeat_n('}', 255));
        assert_eq!(rtf.len(), size);
        let start = std::time::Instant::now();
        assert!(super::rtf(&rtf));
        start.elapsed()
    }

    #[test]
    fn rtf_tokenizes_controls_without_confusing_words_and_escapes() {
        for rtf in [
            r"{\rtf1\u-8192?\'ff\\\{\}\~}",
            r"{\rtf1\fieldx\fldinstx}",
            r"{\rtf1\'7b\'7d}",
        ] {
            assert!(drops(rtf), "{rtf}");
        }
        for rtf in [r"{\rtf1\'f}", r"{\rtf1\'xz}", r"{\rtf1}{}"] {
            assert!(!drops(rtf), "{rtf}");
        }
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
