//! Search predicates shared by streamed history, URI names and permanents.
use std::sync::Arc;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::substring_matcher::SubstringMatcher;

/// Maximum UTF-8 bytes retained per logical text in regex mode.
pub const REGEX_TEXT_LIMIT: usize = 1024 * 1024;

/// Popup query interpretation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    /// Case-insensitive literal substring.
    #[default]
    Substring,
    /// Every whitespace-separated word must occur, in any order.
    Words,
    /// Query scalars in order, ignoring query whitespace.
    Fuzzy,
    /// Rust regex, case-insensitive unless the pattern contains uppercase.
    Regex,
}

impl SearchMode {
    /// Whitespace-only word and fuzzy queries browse ordinary history.
    #[must_use]
    pub fn effective_query(self, query: &str) -> &str {
        if matches!(self, Self::Words | Self::Fuzzy) && query.trim().is_empty() {
            ""
        } else {
            query
        }
    }
}

/// Validated query, compiled once before any scan is opened.
#[derive(Clone)]
pub struct SearchPattern {
    initial: SearchMatcher,
    mode: SearchMode,
    browse: bool,
}
impl SearchPattern {
    /// Compile a query without opening a store snapshot.
    ///
    /// # Errors
    /// Returns the regex syntax/size error for an invalid regex query.
    pub fn new(query: &str, mode: SearchMode) -> Result<Self, regex::Error> {
        let query = mode.effective_query(query);
        let state = match mode {
            SearchMode::Substring => MatcherState::Literal(SubstringMatcher::new(query)),
            SearchMode::Words => MatcherState::Words(
                query
                    .split_whitespace()
                    .map(SubstringMatcher::new)
                    .collect(),
            ),
            SearchMode::Fuzzy => MatcherState::Literal(SubstringMatcher::fuzzy(
                &query
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>(),
            )),
            SearchMode::Regex => MatcherState::Regex {
                // Bound interactive compilation to 1 MiB of compiled state and
                // 64 nested groups/classes, well above ordinary search patterns.
                // Share the Regex itself: Regex::clone creates a new cache pool.
                regex: Arc::new(
                    RegexBuilder::new(query)
                        .case_insensitive(!has_uppercase_literal(query)?)
                        .size_limit(1024 * 1024)
                        .nest_limit(64)
                        .build()?,
                ),
                text: String::new(),
                full: false,
            },
        };
        Ok(Self {
            initial: SearchMatcher { state, fed: false },
            mode,
            browse: query.is_empty() && matches!(mode, SearchMode::Words | SearchMode::Fuzzy),
        })
    }

    pub(crate) fn browsing(&self) -> bool {
        self.browse
    }

    /// Start an independent logical text, retaining state across chunks.
    #[must_use]
    pub fn matcher(&self) -> SearchMatcher {
        self.initial.clone()
    }

    /// Match independent parts, allowing words to occur in different parts.
    #[must_use]
    pub fn rank_parts(&self, parts: &[&str]) -> Option<u8> {
        if self.mode == SearchMode::Substring {
            return parts.iter().find_map(|part| self.rank(part));
        }
        if self.browse {
            return Some(0);
        }
        let mut matches = PartMatches::default();
        for part in parts {
            let mut matcher = self.matcher();
            for c in part.chars() {
                matcher.feed(c);
            }
            matches.absorb(matcher);
        }
        matches.finish()
    }

    /// Evaluate an in-memory text using the same rules as streamed history.
    #[must_use]
    pub fn rank(&self, text: &str) -> Option<u8> {
        let mut matcher = self.matcher();
        for c in text.chars() {
            matcher.feed(c);
        }
        matcher.finish()
    }
}

/// Per-text streaming state. Literal state is bounded by the query size.
#[derive(Clone)]
pub struct SearchMatcher {
    state: MatcherState,
    fed: bool,
}

#[derive(Clone)]
enum MatcherState {
    Literal(SubstringMatcher),
    Words(Vec<SubstringMatcher>),
    Regex {
        regex: Arc<Regex>,
        text: String,
        full: bool,
    },
}
impl SearchMatcher {
    /// Accept a complete scalar from any chunk, in text order.
    pub fn feed(&mut self, c: char) {
        self.fed = true;
        match &mut self.state {
            MatcherState::Literal(matcher) => matcher.feed(c),
            MatcherState::Words(matchers) => {
                for matcher in matchers {
                    matcher.feed(c);
                }
            }
            MatcherState::Regex { text, full, .. } => {
                // The regex crate cannot stream: retain only the first 1 MiB
                // of UTF-8, excluding a scalar that would cross the bound.
                if !*full && text.len() + c.len_utf8() <= REGEX_TEXT_LIMIT {
                    text.push(c);
                } else {
                    *full = true;
                }
            }
        }
    }

    /// End the logical text and return its first match's quality tier.
    #[must_use]
    pub fn finish(self) -> Option<u8> {
        match self.state {
            MatcherState::Literal(matcher) => matcher.finish_rank(),
            MatcherState::Words(matchers) => {
                let mut first = None;
                for matcher in matchers {
                    let found = matcher.finish_position()?;
                    if first.is_none_or(|prior: (usize, u8)| found.0 < prior.0) {
                        first = Some(found);
                    }
                }
                Some(first.map_or(0, |(_, tier)| tier))
            }
            MatcherState::Regex { regex, text, .. } => (!text.is_empty())
                .then(|| {
                    regex
                        .find(&text)
                        .map(|found| match_tier(&text, found.start()))
                })
                .flatten(),
        }
    }
}

/// Match quality accumulated across independent, nonempty search parts.
#[derive(Default)]
pub(crate) struct PartMatches {
    best: Option<u8>,
    words: Option<Vec<Option<u8>>>,
}
impl PartMatches {
    pub(crate) fn absorb(&mut self, matcher: SearchMatcher) {
        if !matcher.fed {
            return;
        }
        if let MatcherState::Words(matchers) = matcher.state {
            let words = self.words.get_or_insert_with(|| vec![None; matchers.len()]);
            for (best, matcher) in words.iter_mut().zip(matchers) {
                if let Some(tier) = matcher.finish_rank() {
                    *best = Some(best.map_or(tier, |prior| prior.min(tier)));
                }
            }
        } else if let Some(tier) = matcher.finish() {
            self.best = Some(self.best.map_or(tier, |prior| prior.min(tier)));
        }
    }

    pub(crate) fn finish(self) -> Option<u8> {
        if let Some(words) = self.words {
            if words.is_empty() {
                Some(0)
            } else {
                words
                    .into_iter()
                    .try_fold(2, |best, tier| Some(best.min(tier?)))
            }
        } else {
            self.best
        }
    }
}

fn has_uppercase_literal(query: &str) -> Result<bool, regex::Error> {
    use regex_syntax::ast::{self, Ast, ClassSet, ClassSetItem, LiteralKind};
    fn literal(lit: &ast::Literal) -> bool {
        lit.kind == LiteralKind::Verbatim && lit.c.is_uppercase()
    }
    fn class_item(value: &ClassSetItem) -> bool {
        match value {
            ClassSetItem::Literal(lit) => literal(lit),
            ClassSetItem::Range(range) => literal(&range.start) || literal(&range.end),
            ClassSetItem::Bracketed(bracket) => class(&bracket.kind),
            ClassSetItem::Union(union) => union.items.iter().any(class_item),
            _ => false,
        }
    }
    fn class(set: &ClassSet) -> bool {
        match set {
            ClassSet::Item(value) => class_item(value),
            ClassSet::BinaryOp(op) => class(&op.lhs) || class(&op.rhs),
        }
    }
    fn inspect(node: &Ast) -> bool {
        match node {
            Ast::Literal(lit) => literal(lit),
            Ast::ClassBracketed(bracket) => class(&bracket.kind),
            Ast::Repetition(rep) => inspect(&rep.ast),
            Ast::Group(group) => inspect(&group.ast),
            Ast::Alternation(alt) => alt.asts.iter().any(inspect),
            Ast::Concat(concat) => concat.asts.iter().any(inspect),
            _ => false,
        }
    }
    let parsed = ast::parse::ParserBuilder::new()
        .nest_limit(64)
        .build()
        .parse(query)
        .map_err(|error| regex::Error::Syntax(error.to_string()))?;
    Ok(inspect(&parsed))
}

fn match_tier(text: &str, start: usize) -> u8 {
    if text[..start].chars().all(char::is_whitespace) {
        0
    } else if text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_')
    {
        1
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(mode: SearchMode, query: &str, text: &str, split: usize) -> Option<u8> {
        let mut matcher = SearchPattern::new(query, mode).unwrap().matcher();
        for chunk in [&text[..split], &text[split..]] {
            for c in chunk.chars() {
                matcher.feed(c);
            }
        }
        matcher.finish()
    }

    #[test]
    fn modes_match_at_every_chunk_boundary() {
        for (mode, query, text, expected) in [
            (SearchMode::Substring, "world", "  WORLD!", Some(0)),
            (
                SearchMode::Words,
                "world hello",
                "Hello brave WORLD",
                Some(0),
            ),
            (SearchMode::Fuzzy, " h w d ", "Hello world", Some(0)),
            (SearchMode::Regex, "w.rld", "hello WORLD", Some(1)),
            (SearchMode::Regex, "World", "world", None),
            (SearchMode::Words, "hello absent", "hello world", None),
            (SearchMode::Fuzzy, "wlh", "hello world", None),
            (SearchMode::Substring, "hit", "xxhit hit", Some(2)),
            (SearchMode::Words, "hit", "a hit", Some(1)),
            (SearchMode::Fuzzy, "ht", "a hit", Some(1)),
        ] {
            for split in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
                assert_eq!(
                    rank(mode, query, text, split),
                    expected,
                    "{mode:?} {query:?} {text:?} split {split}"
                );
            }
        }
    }

    #[test]
    fn fix1_regex_smart_case_uses_parsed_literals() {
        for (query, text, expected) in [
            (r"\Wfoo", " FOO", true),
            (r"\Sfoo", "xFOO", true),
            (r"\Dfoo", "xFOO", true),
            (r"\Bfoo", "xFOO", true),
            (r"\Afoo", "FOO", true),
            (r"\p{L}+foo", "xFOO", true),
            (r"\p{Lu}+foo", "XFOO", true),
            (r"\x4Ffoo", "oFOO", true),
            (r"(?P<Name>foo)", "FOO", true),
            (r"Foo", "foo", false),
            (r"[A-Z]foo", "xfoo", false),
            (r"(?i)Foo", "foo", true),
            (r"(?-i)foo", "FOO", false),
            (r"(?i:Foo)(?-i:bar)", "foobar", true),
            (r"(?i:Foo)(?-i:bar)", "fooBAR", false),
        ] {
            assert_eq!(
                SearchPattern::new(query, SearchMode::Regex)
                    .unwrap()
                    .rank(text)
                    .is_some(),
                expected,
                "{query}"
            );
        }
    }

    #[test]
    fn unicode_modes_keep_contextual_lowercase() {
        for mode in [SearchMode::Substring, SearchMode::Words, SearchMode::Fuzzy] {
            for (query, text, expected) in [
                ("i\u{307}", "İ", Some(0)),
                ("ς", "AΣ", Some(2)),
                ("σ", "AΣ ", None),
                ("σ", "AΣA", Some(2)),
            ] {
                for split in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
                    assert_eq!(
                        rank(mode, query, text, split),
                        expected,
                        "{mode:?} {text:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn fix1_rows_share_the_compiled_regex_and_cache_pool() {
        let pattern = SearchPattern::new("foo", SearchMode::Regex).unwrap();
        let first = pattern.matcher();
        let second = pattern.matcher();
        let (MatcherState::Regex { regex: first, .. }, MatcherState::Regex { regex: second, .. }) =
            (first.state, second.state)
        else {
            panic!("expected regex state");
        };
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn fix1_regex_cost_limits_reject_expensive_patterns() {
        assert!(SearchPattern::new(
            &format!("{}foo{}", "(".repeat(65), ")".repeat(65)),
            SearchMode::Regex
        )
        .is_err());
        assert!(SearchPattern::new(r"\w{1000}", SearchMode::Regex).is_err());
        assert!(SearchPattern::new(r"[a-z]{64}", SearchMode::Regex).is_ok());
    }

    #[test]
    fn regex_validation_and_one_mebibyte_bound() {
        assert!(SearchPattern::new("[", SearchMode::Regex).is_err());
        let text = format!("{}hit", "x".repeat(REGEX_TEXT_LIMIT));
        assert_eq!(rank(SearchMode::Regex, "hit", &text, 65536), None);
        let text = format!("{}hit", "x".repeat(REGEX_TEXT_LIMIT - 3));
        assert_eq!(rank(SearchMode::Regex, "hit$", &text, 65536), Some(2));
        let text = format!("{}éhit", "x".repeat(REGEX_TEXT_LIMIT - 1));
        assert_eq!(rank(SearchMode::Regex, "hit", &text, 65536), None);
    }
}
