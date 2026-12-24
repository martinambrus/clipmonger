//! Text changes and date formats of macro commands.

use jiff::fmt::strtime::{BrokenDownTime, Config};
use jiff::ZonedDateTime;

#[must_use]
pub fn upper(text: &str) -> String {
    text.to_uppercase()
}

#[must_use]
pub fn lower(text: &str) -> String {
    text.to_lowercase()
}

/// Lower-cases everything, then upper-cases the first letter of each word.
/// An apostrophe does not start a word.
#[must_use]
pub fn capwords(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_word = false;
    for c in text.to_lowercase().chars() {
        if c.is_alphabetic() && !in_word {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        // U+0300..U+036F: combining marks of a decomposed letter.
        in_word = c.is_alphanumeric() || matches!(c, '\'' | '\u{2019}' | '\u{300}'..='\u{36f}');
    }
    out
}

/// Swaps the case of each letter.
#[must_use]
pub fn inverse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_lowercase() {
            out.extend(c.to_uppercase());
        } else if c.is_uppercase() {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Removes whitespace and control characters at both ends.
#[must_use]
pub fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c.is_control())
}

/// One character for one, so that matches map back to the original.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// The characters of a text with their byte lengths in it; with `join_breaks`,
/// CR LF is one `\n`.
fn units(text: &str, join_breaks: bool) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut chars = text.chars().peekable();
    std::iter::from_fn(move || {
        let c = chars.next()?;
        if join_breaks && c == '\r' && chars.next_if_eq(&'\n').is_some() {
            return Some((2, '\n'));
        }
        Some((c.len_utf8(), c))
    })
}

/// Replaces every occurrence of `find`. A line break in `find` matches CR LF
/// and LF; one in `replace` is written the way the text writes its own.
/// Returns `None` when the result would be longer than `max` bytes.
#[must_use]
pub fn find_replace(
    text: &str,
    find: &str,
    replace: &str,
    match_case: bool,
    max: usize,
) -> Option<String> {
    if find.is_empty() {
        return (text.len() <= max).then(|| text.to_string());
    }
    let breaks = find.contains('\n');
    let key = |c: char| if match_case { c } else { fold(c) };
    let needle: String = units(find, breaks).map(|(_, c)| key(c)).collect();
    let haystack: String = units(text, breaks).map(|(_, c)| key(c)).collect();
    let line_break = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let replace = replace.replace("\r\n", "\n").replace('\n', line_break);

    let mut rest = units(text, breaks);
    let (mut in_haystack, mut in_text, mut copied) = (0, 0, 0);
    // Offset in `text` of an offset in `haystack`; offsets only grow.
    let mut original = |target: usize| {
        while in_haystack < target {
            let Some((len, c)) = rest.next() else { break };
            in_haystack += key(c).len_utf8();
            in_text += len;
        }
        in_text
    };
    let mut out = String::new();
    for (at, found) in haystack.match_indices(&needle) {
        let start = original(at);
        let end = original(at + found.len());
        out.push_str(&text[copied..start]);
        out.push_str(&replace);
        copied = end;
        if out.len() > max {
            return None;
        }
    }
    out.push_str(&text[copied..]);
    (out.len() <= max).then_some(out)
}

/// Formats a `[DATE]`: strftime codes when the format holds a `%`, otherwise
/// the codes of `ArsClip`. Names are English.
#[must_use]
pub fn date(format: &str, now: &ZonedDateTime) -> String {
    if format.contains('%') {
        strftime(format, now)
    } else {
        arsclip_date(format, now)
    }
}

fn strftime(format: &str, now: &ZonedDateTime) -> String {
    // Lenient: an unknown code stays as it is written.
    BrokenDownTime::from(now)
        .to_string_with_config(&Config::new().lenient(true), format)
        .unwrap_or_default()
}

enum DatePart<'a> {
    /// A run of one code letter, lower-cased.
    Code(char, usize),
    /// `am/pm`, `a/p` or `ampm` as written.
    Half(&'a str),
    Literal(&'a str),
}

fn date_parts(format: &str) -> Vec<DatePart<'_>> {
    let mut parts = Vec::new();
    let mut rest = format;
    while let Some(c) = rest.chars().next() {
        let half = ["am/pm", "a/p", "ampm"].into_iter().find(|tag| {
            rest.as_bytes()
                .get(..tag.len())
                .is_some_and(|f| f.eq_ignore_ascii_case(tag.as_bytes()))
        });
        let used = if let Some(tag) = half {
            parts.push(DatePart::Half(&rest[..tag.len()]));
            tag.len()
        } else if c == '\'' || c == '"' {
            let body = &rest[1..];
            let end = body.find(c).unwrap_or(body.len());
            parts.push(DatePart::Literal(&body[..end]));
            (end + 2).min(rest.len())
        } else if "ymdhnsztc".contains(c.to_ascii_lowercase()) {
            let code = c.to_ascii_lowercase();
            let run = rest
                .bytes()
                .take_while(|b| char::from(b.to_ascii_lowercase()) == code)
                .count();
            parts.push(DatePart::Code(code, run));
            run
        } else {
            parts.push(DatePart::Literal(&rest[..c.len_utf8()]));
            c.len_utf8()
        };
        rest = &rest[used..];
    }
    parts
}

fn arsclip_date(format: &str, now: &ZonedDateTime) -> String {
    const SHORT_DATE: &str = "%-m/%-d/%Y";
    const LONG_DATE: &str = "%A, %B %-d, %Y";
    const LONG_TIME: &str = "%H:%M:%S";

    let parts = date_parts(format);
    let twelve_hours = parts.iter().any(|p| matches!(p, DatePart::Half(_)));
    let afternoon = now.hour() >= 12;
    let mut after_hour = false;
    let mut out = String::new();
    for part in parts {
        match part {
            DatePart::Literal(text) => out.push_str(text),
            DatePart::Half(tag) => {
                if tag.eq_ignore_ascii_case("ampm") {
                    out.push_str(if afternoon { "PM" } else { "AM" });
                } else if let Some((before, after)) = tag.split_once('/') {
                    out.push_str(if afternoon { after } else { before });
                }
            }
            DatePart::Code(code, run) => {
                let short = run == 1;
                let directive = match code {
                    'y' if run <= 2 => "%y",
                    'y' => "%Y",
                    'm' if after_hour && run <= 2 => {
                        if short {
                            "%-M"
                        } else {
                            "%M"
                        }
                    }
                    'm' => ["%-m", "%m", "%b", "%B"][run.min(4) - 1],
                    'd' => ["%-d", "%d", "%a", "%A", SHORT_DATE, LONG_DATE][run.min(6) - 1],
                    'h' if twelve_hours && short => "%-I",
                    'h' if twelve_hours => "%I",
                    'h' if short => "%-H",
                    'h' => "%H",
                    'n' if short => "%-M",
                    'n' => "%M",
                    's' if short => "%-S",
                    's' => "%S",
                    'z' if run <= 2 => {
                        out.push_str(&now.millisecond().to_string());
                        ""
                    }
                    'z' => "%3f",
                    't' if short => "%-H:%M",
                    't' => LONG_TIME,
                    _ => "%-m/%-d/%Y %H:%M:%S",
                };
                out.push_str(&strftime(directive, now));
                after_hour = code == 'h';
            }
        }
    }
    out
}
