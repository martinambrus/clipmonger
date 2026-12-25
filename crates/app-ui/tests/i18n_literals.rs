//! T-910: every text app-ui shows to people comes from the catalog. A literal
//! is reported when it reads as a phrase (two or more words), when it is
//! handed to an egui text method or a window title, or when it fills `{count}`
//! by hand (which ignores plural forms).
//!
//! Not scanned: `strings.rs` (the catalog), test code, attributes and the
//! messages of panics.

use std::fs;
use std::path::{Path, PathBuf};

/// Calls that show their text.
const SHOWN_BY: &[&str] = &[
    "button",
    "checkbox",
    "code",
    "collapsing",
    "colored_label",
    "heading",
    "hint_text",
    "hyperlink",
    "hyperlink_to",
    "label",
    "link",
    "menu_button",
    "monospace",
    "on_disabled_hover_text",
    "on_hover_text",
    "radio",
    "radio_value",
    "selectable_label",
    "selectable_value",
    "set_title",
    "small",
    "small_button",
    "strong",
    "title",
    "toggle_value",
    "weak",
    "with_title",
    "Button::new",
    "CollapsingHeader::new",
    "Label::new",
    "MenuItem::new",
    "MenuItem::with_id",
    "Submenu::new",
    "RichText::new",
    "Window::new",
];

/// Their literals are for whoever reads a crash report.
const PANICS: &[&str] = &[
    "assert!",
    "assert_eq!",
    "assert_ne!",
    "debug_assert!",
    "debug_assert_eq!",
    "expect",
    "expect_err",
    "panic!",
    "todo!",
    "unimplemented!",
    "unreachable!",
];

/// File (under `src`), literal as written, and why it stays out of the catalog.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "runner/drag.rs",
        r"cannot drag the popup: {error}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/drag.rs",
        r"no AppKit view",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/drag.rs",
        r"nothing to move",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "app/drag.rs",
        r"cannot save the popup position: {}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "feedback.rs",
        r"**What happened, or what would you like?**\n\n\n**What did you expect instead?**\n\n\n---\nClipmonger {version}\nSystem: {system}\n",
        "outline of a GitHub issue, which is written in English",
    ),
    (
        "linux_tray.rs",
        r"tray: no tray host yet ({reason:?}); waiting for one",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "linux_tray.rs",
        r"tray unavailable on Linux in this build: degraded, window still opens",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "main.rs",
        r"Local\\ClipmongerQuit-{pid}",
        "name of a system object",
    ),
    (
        "main.rs",
        r"tray unavailable: degraded, window still opens",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "main.rs",
        r"ui: runtime log init failed: {e}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "main.rs",
        r"clipmonger",
        "brand name, the popup window's title",
    ),
    (
        "main.rs",
        r"shell failed: {error}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/geometry.rs",
        r"cannot save Settings window geometry: {error}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/mod.rs",
        r"event loop: {e}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/mod.rs",
        r"native window: {e}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/mod.rs",
        r"cannot present a frame: {error}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/mod.rs",
        r"teardown timed out with {pending} pending after {:?}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/bar.rs",
        r"cannot create the clipboard bar: {error}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/bar.rs",
        r"the bar has no X11 window",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/bar.rs",
        r"no X11 screen",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/bar.rs",
        r"the bar has no native window",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/bar.rs",
        r"the bar has no AppKit view",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/bar.rs",
        r"cannot make the bar a panel",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/windows_popup.rs",
        r"the bar has no native Windows handle",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/windows_popup.rs",
        r"cannot install the bar's window policy",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/windows_popup.rs",
        r"cannot apply the bar's window policy",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/windows_popup.rs",
        r"popup has no native Windows handle",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/windows_popup.rs",
        r"cannot install popup native window policy",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/windows_popup.rs",
        r"cannot apply popup frame policy: {error}",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "runner/windows_popup.rs",
        r"cannot apply popup native window policy",
        "diagnostic on stderr, for a bug report",
    ),
    (
        "update_check.rs",
        r"Accept: application/vnd.github+json",
        "HTTP header",
    ),
    (
        "update_check.rs",
        r"--header=Accept: application/vnd.github+json",
        "HTTP header",
    ),
    (
        "windows_notice.rs",
        r"Local\\ClipmongerTray-{:032x}",
        "name of a system object",
    ),
    (
        "macro_editor.rs",
        r#"[KEY=\"010056CTRL+V\"]"#,
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"[DATE=\"%H:%M\"]"#,
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"[KEYS=\"IGNORENL\"]"#,
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"[CLIPBOARDFIND=\"\\t\" REPLACE=\" \"]"#,
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"[CLIPBOARDFINDCASE=\"A\" REPLACE=\"a\"]"#,
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r"[MOVECLIP=1 TO=0]",
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r"[RUN OUTPUT=PASTE]hostname[ENDRUN]",
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r"[RUN INPUT=CLIPBOARD OUTPUT=CLIPBOARD]sort[ENDRUN]",
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"[RUN NAME=\"name\"]command[ENDRUN]"#,
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"[RUN NAME=\"name\" OUTPUT=SCRIPT]command[ENDRUN]"#,
        "macro command, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"setClipboard(\"text\")"#,
        "script call, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"run(\"name\", \"input\")"#,
        "script call, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"alert(\"message\")"#,
        "script call, typed as it is in every language",
    ),
    (
        "macro_editor.rs",
        r#"paste(\"text\")"#,
        "script call, typed as it is in every language",
    ),
];

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Literal(String, usize),
    Punct(char),
}

/// Enough of Rust's lexical rules to tell literals from comments and code.
fn lex(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let mut tokens = Vec::new();
    let (mut i, mut line) = (0, 1);
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            let mut depth = 0;
            loop {
                if at(i) == '/' && at(i + 1) == '*' {
                    depth += 1;
                    i += 2;
                } else if at(i) == '*' && at(i + 1) == '/' {
                    depth -= 1;
                    i += 2;
                } else {
                    line += usize::from(at(i) == '\n');
                    i += 1;
                }
                if depth == 0 || i >= chars.len() {
                    break;
                }
            }
        } else if c == 'r' && (at(i + 1) == '"' || (at(i + 1) == '#' && "#\"".contains(at(i + 2))))
        {
            let hashes = chars[i + 1..].iter().take_while(|&&c| c == '#').count();
            let start = i + hashes + 2;
            let mut end = start;
            while end < chars.len()
                && !(chars[end] == '"' && (1..=hashes).all(|n| at(end + n) == '#'))
            {
                end += 1;
            }
            let text: String = chars[start..end].iter().collect();
            tokens.push(Token::Literal(text.clone(), line));
            line += text.matches('\n').count();
            i = end + hashes + 1;
        } else if c == '"' {
            let started = line;
            let mut text = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    if at(i + 1) == '\n' {
                        // A continued line: the break and indentation go.
                        while at(i + 1).is_whitespace() {
                            line += usize::from(at(i + 1) == '\n');
                            i += 1;
                        }
                        i += 1;
                        continue;
                    }
                    text.push(chars[i]);
                    i += 1;
                }
                line += usize::from(at(i) == '\n');
                text.push(at(i));
                i += 1;
            }
            i += 1;
            tokens.push(Token::Literal(text, started));
        } else if c == '\'' {
            // A character literal is skipped; a lifetime is only its quote.
            if at(i + 1) == '\\' {
                i += 3;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if at(i + 2) == '\'' {
                i += 3;
            } else {
                i += 1;
            }
        } else if c.is_alphanumeric() || c == '_' {
            let mut word = String::new();
            while at(i).is_alphanumeric() || at(i) == '_' {
                word.push(at(i));
                i += 1;
            }
            tokens.push(Token::Word(word));
        } else {
            tokens.push(Token::Punct(c));
            i += 1;
        }
    }
    tokens
}

/// The index after the bracket that closes the one at `open`.
fn after_closing(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate().skip(open) {
        match token {
            Token::Punct('(' | '[' | '{') => depth += 1,
            Token::Punct(')' | ']' | '}') => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

/// The tokens without attributes and without the items built for tests only.
fn program(tokens: &[Token]) -> Vec<Token> {
    let mut kept = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let inner = usize::from(tokens.get(i + 1) == Some(&Token::Punct('!')));
        if tokens[i] != Token::Punct('#') || tokens.get(i + 1 + inner) != Some(&Token::Punct('[')) {
            kept.push(tokens[i].clone());
            i += 1;
            continue;
        }
        let end = after_closing(tokens, i + 1 + inner);
        let words: Vec<&str> = tokens[i..end]
            .iter()
            .filter_map(|token| match token {
                Token::Word(word) => Some(word.as_str()),
                _ => None,
            })
            .collect();
        i = end;
        let test_only = words.first() == Some(&"test")
            || (words.first() == Some(&"cfg")
                && words.contains(&"test")
                && !words.contains(&"not")
                && !words.contains(&"any"));
        if !test_only {
            continue;
        }
        // The item ends at its block or at a top-level semicolon or comma.
        while i < tokens.len() {
            match tokens[i] {
                Token::Punct('{') => {
                    i = after_closing(tokens, i);
                    break;
                }
                Token::Punct(';' | ',') => {
                    i += 1;
                    break;
                }
                Token::Punct('(' | '[') => i = after_closing(tokens, i),
                Token::Punct(')' | ']' | '}') => break,
                _ => i += 1,
            }
        }
    }
    kept
}

/// The name of the call whose `(` is at `open`: `label`, `Window::new`,
/// `panic!`, or nothing for a plain group.
fn callee(tokens: &[Token], open: usize) -> String {
    let word = |i: Option<usize>| match i.and_then(|i| tokens.get(i)) {
        Some(Token::Word(word)) => Some(word.as_str()),
        _ => None,
    };
    let punct = |i: Option<usize>, c| i.and_then(|i| tokens.get(i)) == Some(&Token::Punct(c));
    if punct(open.checked_sub(1), '!') {
        return word(open.checked_sub(2)).map_or(String::new(), |name| format!("{name}!"));
    }
    let Some(name) = word(open.checked_sub(1)) else {
        return String::new();
    };
    // Calls on a type are told apart by it: `Window::new`.
    if punct(open.checked_sub(2), ':') {
        if let Some(of) = word(open.checked_sub(4)) {
            if of.starts_with(char::is_uppercase) {
                return format!("{of}::{name}");
            }
        }
    }
    name.to_string()
}

fn words(literal: &str) -> usize {
    let mut plain = String::new();
    let mut depth = 0;
    let mut chars = literal.chars();
    while let Some(c) = chars.next() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            '\\' => {
                chars.next();
                plain.push(' ');
            }
            _ if depth <= 0 => plain.push(c),
            _ => {}
        }
    }
    plain
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphabetic))
        .count()
}

/// Whether what follows is the value of a field such as `popup_title`.
fn titles(before: &[Token]) -> bool {
    matches!(before, [.., Token::Word(field), Token::Punct(':')] if field.ends_with("title"))
}

/// The reported literals of one source file, with their line numbers.
fn findings(source: &str) -> Vec<(usize, String)> {
    let tokens = program(&lex(&source.replace("\r\n", "\n")));
    let mut calls: Vec<String> = Vec::new();
    let mut found = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        match token {
            Token::Punct('(') => calls.push(callee(&tokens, i)),
            Token::Punct('[' | '{') => calls.push(String::new()),
            Token::Punct(')' | ']' | '}') => {
                calls.pop();
            }
            Token::Literal(text, line) => {
                if calls.iter().any(|call| PANICS.contains(&call.as_str())) {
                    continue;
                }
                // `format!` only builds the text of the call around it.
                let into = calls
                    .iter()
                    .rev()
                    .find(|call| !call.is_empty() && *call != "format!");
                let shown = into.is_some_and(|call| SHOWN_BY.contains(&call.as_str()))
                    || titles(&tokens[..i]);
                if words(text) >= 2 || (shown && words(text) >= 1) || text == "{count}" {
                    found.push((*line, text.clone()));
                }
            }
            _ => {}
        }
    }
    found
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let test_code =
            name.ends_with("_tests.rs") || name.ends_with("_test_rig.rs") || name == "test_dir.rs";
        let rust = path.extension().is_some_and(|ext| ext == "rs");
        if rust && name != "strings.rs" && !test_code {
            out.push(path);
        }
    }
}

#[test]
fn every_shown_text_comes_from_the_catalog() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    files.sort();
    let mut used = vec![false; ALLOWED.len()];
    let mut report = Vec::new();
    for path in files {
        let file = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for (line, text) in findings(&fs::read_to_string(&path).unwrap()) {
            match ALLOWED
                .iter()
                .position(|(of, literal, _)| *of == file && *literal == text)
            {
                Some(entry) => used[entry] = true,
                None => report.push(format!("src/{file}:{line}: {text:?}")),
            }
        }
    }
    assert!(
        report.is_empty(),
        "{} literals are not looked up:\n{}",
        report.len(),
        report.join("\n")
    );
    let unused: Vec<_> = ALLOWED.iter().zip(used).filter(|(_, used)| !used).collect();
    assert!(unused.is_empty(), "allowed but absent: {unused:?}");
}

#[test]
fn the_scan_sees_what_it_should() {
    let source = r##"
        // "a comment here"
        #[allow(clippy::x, reason = "not shown text")]
        fn a<'a>(ui: &mut Ui, c: char) {
            let _ = c == '"';
            ui.label("Two words");
            ui.button(format!("{n} lines"));
            egui::Window::new("Title");
            Config { popup_title: "brand".to_string() };
            x.replace("{count}", "1");
            ui.label(strings::text("popup.empty"));
            ui.label(format!("{a}: {b}"));
            value.expect("never happens here");
            panic!("never happens {here}");
            let id = "single";
            let raw = r#"raw "quoted" words"#;
        }
        #[cfg(test)]
        mod tests {
            fn b() { let _ = "in a test"; }
        }
        #[cfg(not(test))]
        fn d() { let _ = "in the program"; }
    "##;
    let found: Vec<String> = findings(source).into_iter().map(|(_, text)| text).collect();
    assert_eq!(
        found,
        [
            "Two words",
            "{n} lines",
            "Title",
            "brand",
            "{count}",
            "raw \"quoted\" words",
            "in the program",
        ]
    );
}

/// Windows checks the sources out with CRLF line endings.
#[test]
fn a_continued_literal_reads_the_same_with_either_line_ending() {
    let source = "fn a() {\n    say(\"Two \\\n         words\\n\\\n         more\");\n}\n";
    let expected = vec![(2, r"Two words\nmore".to_string())];
    assert_eq!(findings(source), expected);
    assert_eq!(findings(&source.replace('\n', "\r\n")), expected);
}
