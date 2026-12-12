//! `privacy.ignore_patterns`: regular expressions for copies that are never
//! stored, such as tokens, card numbers or one-time codes. A copy is
//! skipped when any of its text formats matches any pattern anywhere;
//! `^` and `$` anchor the whole copy, so `^\d{6}$` is a copy of exactly six
//! digits. Patterns use Rust `regex` syntax: linear-time, with no
//! backreferences or look-around.

use regex::{RegexSet, RegexSetBuilder};

/// Most patterns kept; later ones are ignored.
pub const MAX_PATTERNS: usize = 100;

/// Longest pattern accepted, in bytes.
pub const MAX_PATTERN_LEN: usize = 1000;

/// Compiled size limit per pattern set, so a pattern cannot make every
/// capture slow or use a lot of memory.
const SIZE_LIMIT: usize = 4 << 20;

/// Why a pattern was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternError {
    /// Index of the refused pattern in the list.
    pub index: usize,
    /// What is wrong with it.
    pub message: String,
}

/// Check one pattern as the Settings window and `config.set` do.
///
/// # Errors
/// Returns the reason the pattern cannot be used.
pub fn validate(pattern: &str) -> Result<(), String> {
    if pattern.trim().is_empty() {
        return Err("empty pattern".to_string());
    }
    if pattern.len() > MAX_PATTERN_LEN {
        return Err(format!("longer than {MAX_PATTERN_LEN} characters"));
    }
    builder(&[pattern])
        .build()
        .map(|_| ())
        .map_err(|e| first_line(&e.to_string()))
}

/// Check a whole list: every pattern valid and at most [`MAX_PATTERNS`].
///
/// # Errors
/// Returns the first refused pattern.
pub fn validate_all(patterns: &[String]) -> Result<(), PatternError> {
    if patterns.len() > MAX_PATTERNS {
        return Err(PatternError {
            index: MAX_PATTERNS,
            message: format!("more than {MAX_PATTERNS} patterns"),
        });
    }
    for (index, pattern) in patterns.iter().enumerate() {
        validate(pattern).map_err(|message| PatternError { index, message })?;
    }
    builder(patterns)
        .build()
        .map(|_| ())
        .map_err(|e| PatternError {
            index: 0,
            message: first_line(&e.to_string()),
        })
}

/// A compiled pattern list. Invalid patterns (a hand-edited config) are
/// left out rather than disabling the rest.
#[derive(Debug, Clone, Default)]
pub struct IgnorePatterns {
    source: Vec<String>,
    set: Option<RegexSet>,
}

impl IgnorePatterns {
    /// Compile `patterns`, skipping any that [`validate`] refuses.
    #[must_use]
    pub fn compile(patterns: &[String]) -> Self {
        let usable: Vec<&str> = patterns
            .iter()
            .take(MAX_PATTERNS)
            .map(String::as_str)
            .filter(|p| validate(p).is_ok())
            .collect();
        let set = if usable.is_empty() {
            None
        } else {
            builder(&usable).build().ok()
        };
        Self {
            source: patterns.to_vec(),
            set,
        }
    }

    /// Whether this was compiled from exactly `patterns`.
    #[must_use]
    pub fn compiled_from(&self, patterns: &[String]) -> bool {
        self.source == patterns
    }

    /// Whether any text format of a capture matches a pattern. Only
    /// `text/*` payloads are tested (as UTF-8, invalid bytes replaced).
    #[must_use]
    pub fn matches(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        let Some(set) = &self.set else {
            return false;
        };
        payloads.iter().any(|(mime, bytes)| {
            mime.starts_with("text/") && set.is_match(&String::from_utf8_lossy(bytes))
        })
    }
}

fn builder<S: AsRef<str>>(patterns: &[S]) -> RegexSetBuilder {
    let mut builder = RegexSetBuilder::new(patterns.iter().map(AsRef::as_ref));
    builder.size_limit(SIZE_LIMIT).dfa_size_limit(SIZE_LIMIT);
    builder
}

fn first_line(message: &str) -> String {
    message
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with("error:"))
        .unwrap_or_else(|| message.lines().next().unwrap_or(message))
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Vec<(String, Vec<u8>)> {
        vec![(
            "text/plain;charset=utf-8".to_string(),
            t.as_bytes().to_vec(),
        )]
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn whole_copy_and_substring_patterns() {
        let patterns = IgnorePatterns::compile(&list(&[r"^\d{6}$", "ghp_[A-Za-z0-9]{36}"]));
        assert!(patterns.matches(&text("123456")));
        assert!(!patterns.matches(&text("code 123456")));
        assert!(patterns.matches(&text(&format!("token ghp_{} here", "a".repeat(36)))));
        assert!(!patterns.matches(&text("ordinary text")));
    }

    #[test]
    fn any_text_format_counts_and_pictures_are_not_tested() {
        let patterns = IgnorePatterns::compile(&list(&["secret"]));
        let html_only = vec![
            ("text/plain".to_string(), b"plain".to_vec()),
            ("text/html".to_string(), b"<b>secret</b>".to_vec()),
        ];
        assert!(patterns.matches(&html_only));
        let picture = vec![("image/png".to_string(), b"secret".to_vec())];
        assert!(!patterns.matches(&picture));
    }

    #[test]
    fn invalid_patterns_are_refused_and_skipped() {
        assert!(validate("(unclosed").is_err());
        assert!(validate("   ").is_err());
        assert!(validate(&"a".repeat(MAX_PATTERN_LEN + 1)).is_err());
        assert!(
            validate(r"(\w+)\1").is_err(),
            "backreferences are not supported"
        );
        let err = validate_all(&list(&["ok", "(bad"])).unwrap_err();
        assert_eq!(err.index, 1);
        let patterns = IgnorePatterns::compile(&list(&["(bad", "good"]));
        assert!(patterns.matches(&text("good")));
        assert!(!IgnorePatterns::compile(&[]).matches(&text("anything")));
    }

    #[test]
    fn too_many_patterns_are_refused() {
        let many: Vec<String> = (0..=MAX_PATTERNS).map(|n| format!("p{n}")).collect();
        assert_eq!(validate_all(&many).unwrap_err().index, MAX_PATTERNS);
        assert!(validate_all(&many[..MAX_PATTERNS]).is_ok());
    }

    #[test]
    fn compiled_from_tracks_the_source_list() {
        let source = list(&["a", "b"]);
        let patterns = IgnorePatterns::compile(&source);
        assert!(patterns.compiled_from(&source));
        assert!(!patterns.compiled_from(&list(&["a"])));
    }
}
