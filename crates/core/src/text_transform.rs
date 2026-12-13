//! Text-only paste actions. Transforming never changes the stored clip.

/// The text transformations accepted by `paste.execute`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTransform {
    Plain,
    Trim,
    Upper,
    Lower,
    Title,
    Sentence,
    OneLine,
    NoBlankLines,
}

impl TextTransform {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "plain" => Self::Plain,
            "trim" => Self::Trim,
            "upper" => Self::Upper,
            "lower" => Self::Lower,
            "title" => Self::Title,
            "sentence" => Self::Sentence,
            "one_line" => Self::OneLine,
            "no_blank_lines" => Self::NoBlankLines,
            _ => return None,
        })
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Trim => "trim",
            Self::Upper => "upper",
            Self::Lower => "lower",
            Self::Title => "title",
            Self::Sentence => "sentence",
            Self::OneLine => "one_line",
            Self::NoBlankLines => "no_blank_lines",
        }
    }

    #[must_use]
    pub fn apply(self, text: &str) -> String {
        match self {
            Self::Plain => text.to_string(),
            Self::Trim => text.trim().to_string(),
            Self::Upper => text.to_uppercase(),
            Self::Lower => text.to_lowercase(),
            Self::Title => capitalise(text, true),
            Self::Sentence => capitalise(text, false),
            Self::OneLine => one_line(text),
            Self::NoBlankLines => no_blank_lines(text),
        }
    }
}

fn capitalise(text: &str, words: bool) -> String {
    let mut out = String::new();
    let mut first = true;
    let mut sentence_end = false;
    for c in text.to_lowercase().chars() {
        if c.is_whitespace() {
            first |= words || sentence_end;
        } else {
            sentence_end = matches!(c, '.' | '!' | '?')
                || (sentence_end && matches!(c, '"' | '\'' | ')' | ']' | '»' | '”' | '’'));
            if first && c.is_alphanumeric() {
                out.extend(c.to_uppercase());
                first = false;
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn line_break(c: char) -> bool {
    matches!(
        c,
        '\r' | '\n' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn one_line(text: &str) -> String {
    let text = text.trim();
    let mut out = String::with_capacity(text.len());
    let mut whitespace = String::new();
    let mut newline = false;
    for c in text.chars() {
        if c.is_whitespace() {
            whitespace.push(c);
            newline |= line_break(c);
        } else {
            if newline {
                out.push(' ');
            } else {
                out.push_str(&whitespace);
            }
            whitespace.clear();
            newline = false;
            out.push(c);
        }
    }
    out
}

fn no_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        if line_break(c) {
            let mut end = index + c.len_utf8();
            if c == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
                chars.next();
                end += 1;
            }
            let line = &text[start..end];
            if !line.trim().is_empty() {
                out.push_str(line);
            }
            start = end;
        }
    }
    if !text[start..].trim().is_empty() {
        out.push_str(&text[start..]);
    }
    out
}
