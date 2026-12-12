//! Streaming equivalent of `haystack.to_lowercase().contains(query.to_lowercase())`.
//!
//! The caller must bound the query and feed the entire logical row, including its
//! separator, in order. State grows only with the lowered query, never the row.

#[derive(Clone, Copy)]
struct MatchState {
    index: usize,
    matched: bool,
    tier: u8,
    start: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Cased,
    Ignorable,
    Uncased,
}

// Probe the same string lowercase implementation as the predicate. Each probe
// contains four scalars, including at most one variable-width scalar. Skipping
// ignorable characters before testing Cased also handles overlapping properties.
fn context(c: char) -> Context {
    if c.is_ascii() {
        return if c.is_ascii_alphabetic() {
            Context::Cased
        } else if matches!(c, '\'' | '.' | ':' | '^' | '`') {
            Context::Ignorable
        } else {
            Context::Uncased
        };
    }
    let probe = |suffix: char| {
        format!("AΣ{c}{suffix}")
            .to_lowercase()
            .chars()
            .nth(1)
            .expect("lowercasing retains the probe's first two scalars")
    };
    match (probe('A'), probe(' ')) {
        ('σ', 'σ') => Context::Cased,
        ('σ', 'ς') => Context::Ignorable,
        ('ς', 'ς') => Context::Uncased,
        pair => panic!("unexpected lowercase sigma probe: {pair:?}"),
    }
}

// These flags track independent matching and Unicode context properties.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone)]
pub(crate) struct SubstringMatcher {
    pattern: Vec<u8>,
    prefix: Vec<usize>,
    current: MatchState,
    // Alternative states after a sigma with unresolved following context:
    // first is medial σ, second is final ς.
    pending: Option<(MatchState, MatchState)>,
    preceding_cased: bool,
    fuzzy: bool,
    tiers: Vec<u8>,
    position: usize,
    leading: bool,
    previous_word: bool,
}

impl SubstringMatcher {
    pub(crate) fn new(query: &str) -> Self {
        let pattern = query.to_lowercase().into_bytes();
        let mut prefix = vec![0; pattern.len()];
        let mut k = 0;
        for i in 1..pattern.len() {
            while k > 0 && pattern[k] != pattern[i] {
                k = prefix[k - 1];
            }
            if pattern[k] == pattern[i] {
                k += 1;
            }
            prefix[i] = k;
        }
        let matched = pattern.is_empty();
        let tiers = vec![2; pattern.len().max(1)];
        Self {
            pattern,
            prefix,
            current: MatchState {
                index: 0,
                matched,
                tier: 0,
                start: 0,
            },
            pending: None,
            preceding_cased: false,
            fuzzy: false,
            tiers,
            position: 0,
            leading: true,
            previous_word: false,
        }
    }

    pub(crate) fn fuzzy(query: &str) -> Self {
        let mut matcher = Self::new(query);
        matcher.fuzzy = true;
        matcher
    }

    fn advance(&self, state: &mut MatchState, c: char, tier: u8) {
        if state.matched {
            return;
        }
        let mut buffer = [0; 4];
        let encoded = c.encode_utf8(&mut buffer).as_bytes();
        if self.fuzzy {
            if self.pattern[state.index..].starts_with(encoded) {
                if state.index == 0 {
                    state.tier = tier;
                    state.start = self.position;
                }
                state.index += encoded.len();
                state.matched = state.index == self.pattern.len();
            }
            return;
        }
        for (offset, &byte) in encoded.iter().enumerate() {
            while state.index > 0 && self.pattern[state.index] != byte {
                state.index = self.prefix[state.index - 1];
            }
            if self.pattern[state.index] == byte {
                state.index += 1;
                if state.index == self.pattern.len() {
                    let start = self.position + offset + 1 - self.pattern.len();
                    state.tier = self.tiers[start % self.tiers.len()];
                    state.start = start;
                    state.matched = true;
                    return;
                }
            }
        }
    }

    fn lower(&mut self, c: char, tier: u8) {
        let mut encoded = [0; 4];
        if !self.fuzzy && c.encode_utf8(&mut encoded).as_bytes()[0] == self.pattern[0] {
            self.tiers[self.position % self.pattern.len()] = tier;
        }
        if let Some((mut medial, mut final_sigma)) = self.pending {
            self.advance(&mut medial, c, tier);
            self.advance(&mut final_sigma, c, tier);
            self.pending = Some((medial, final_sigma));
        } else {
            let mut current = self.current;
            self.advance(&mut current, c, tier);
            self.current = current;
        }
        self.position += c.len_utf8();
    }

    // ASCII needs neither contextual lowercase branches nor UTF-8 encoding.
    // Record a tier only at a possible match start, keeping ranking cheap on
    // long texts whose first query character rarely occurs.
    fn feed_ascii(&mut self, byte: u8) {
        let tier = if self.leading {
            0
        } else if !self.previous_word {
            1
        } else {
            2
        };
        self.leading &= matches!(byte, b' ' | b'\t'..=b'\r');
        self.previous_word = byte.is_ascii_alphanumeric() || byte == b'_';
        if byte.is_ascii_alphabetic() {
            self.preceding_cased = true;
        } else if !matches!(byte, b'\'' | b'.' | b':' | b'^' | b'`') {
            self.preceding_cased = false;
        }
        let byte = byte.to_ascii_lowercase();
        let state = &mut self.current;
        if self.fuzzy {
            if self.pattern[state.index] == byte {
                if state.index == 0 {
                    state.tier = tier;
                    state.start = self.position;
                }
                state.index += 1;
                state.matched = state.index == self.pattern.len();
            }
        } else {
            if byte == self.pattern[0] {
                self.tiers[self.position % self.pattern.len()] = tier;
            }
            while state.index > 0 && self.pattern[state.index] != byte {
                state.index = self.prefix[state.index - 1];
            }
            if self.pattern[state.index] == byte {
                state.index += 1;
                if state.index == self.pattern.len() {
                    state.start = self.position + 1 - self.pattern.len();
                    state.tier = self.tiers[state.start % self.pattern.len()];
                    state.matched = true;
                }
            }
        }
        self.position += 1;
    }

    /// Feed one complete Unicode scalar; calls may be split at any scalar boundary.
    pub(crate) fn feed(&mut self, c: char) {
        if self.is_match() && self.pending.is_none_or(|(a, b)| a.start == b.start) {
            return;
        }
        if c.is_ascii() && self.pending.is_none() {
            self.feed_ascii(u8::try_from(u32::from(c)).expect("ASCII scalar"));
            return;
        }
        let tier = if self.leading {
            0
        } else if !self.previous_word {
            1
        } else {
            2
        };
        self.leading &= c.is_whitespace();
        self.previous_word = c.is_alphanumeric() || c == '_';
        let class = context(c);
        if let Some((medial, final_sigma)) = self.pending.take() {
            if class == Context::Ignorable {
                self.pending = Some((medial, final_sigma));
            } else {
                self.current = if class == Context::Cased {
                    medial
                } else {
                    final_sigma
                };
            }
        }
        if c == 'Σ' && self.preceding_cased {
            if !self.fuzzy && self.pattern[0] == 0xcf {
                self.tiers[self.position % self.pattern.len()] = tier;
            }
            let mut medial = self.current;
            let mut final_sigma = self.current;
            self.advance(&mut medial, 'σ', tier);
            self.advance(&mut final_sigma, 'ς', tier);
            self.pending = Some((medial, final_sigma));
            self.position += 'σ'.len_utf8();
        } else {
            for lower in c.to_lowercase() {
                self.lower(lower, tier);
            }
        }
        match class {
            Context::Cased => self.preceding_cased = true,
            Context::Uncased => self.preceding_cased = false,
            Context::Ignorable => {}
        }
    }

    /// True only if every still-possible lowercase stream has matched.
    fn is_match(&self) -> bool {
        match self.pending {
            Some((medial, final_sigma)) => medial.matched && final_sigma.matched,
            None => self.current.matched,
        }
    }

    /// Resolve any trailing sigma at the true end of the logical row.
    #[cfg(test)]
    pub(crate) fn finish(self) -> bool {
        self.finish_rank().is_some()
    }

    pub(crate) fn finish_rank(self) -> Option<u8> {
        self.finish_position().map(|(_, tier)| tier)
    }

    pub(crate) fn finish_position(self) -> Option<(usize, u8)> {
        let state = self
            .pending
            .map_or(self.current, |(_, final_sigma)| final_sigma);
        state.matched.then_some((state.start, state.tier))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(row: &str, query: &str, width: usize) {
        let expected = row.to_lowercase().contains(&query.to_lowercase());
        let mut matcher = SubstringMatcher::new(query);
        let scalars: Vec<_> = row.chars().collect();
        for chunk in scalars.chunks(width) {
            for &c in chunk {
                matcher.feed(c);
                if matcher.is_match() {
                    assert!(expected, "premature match: {row:?} {query:?}");
                }
            }
        }
        assert_eq!(
            matcher.finish(),
            expected,
            "row={row:?} query={query:?} width={width}"
        );
    }

    #[test]
    fn settled_match_stops_tracking_context() {
        for query in ["", "hit"] {
            let mut m = SubstringMatcher::new(query);
            for c in "hit".chars() {
                m.feed(c);
            }
            assert!(m.is_match());
            let preceding = m.preceding_cased;
            for c in " Σ\u{301} ".chars() {
                m.feed(c);
            }
            assert_eq!(m.preceding_cased, preceding);
            assert!(m.finish());
        }
        let mut m = SubstringMatcher::new("\u{301}");
        for c in "AΣ\u{301}".chars() {
            m.feed(c);
        }
        assert!(m.is_match());
        assert!(m.pending.is_some());
        m.feed(' ');
        assert!(m.pending.is_some());
        assert!(m.finish());
    }

    #[test]
    fn ascii_context_matches_lowercase_probe() {
        for byte in 0..=127 {
            let c = char::from(byte);
            let probe = |suffix| {
                format!("AΣ{c}{suffix}")
                    .to_lowercase()
                    .chars()
                    .nth(1)
                    .unwrap()
            };
            let expected = match (probe('A'), probe(' ')) {
                ('σ', 'σ') => Context::Cased,
                ('σ', 'ς') => Context::Ignorable,
                ('ς', 'ς') => Context::Uncased,
                _ => panic!("unexpected probe for {byte}"),
            };
            assert!(context(c) == expected, "ASCII {byte}");
            for suffix in ['A', ' '] {
                check(&format!("AΣ{c}{suffix}"), "ς", 1);
            }
        }
    }

    #[test]
    fn streaming_substring_cases() {
        let rows = [
            "",
            "Hello, WORLD!\0",
            "İSTANBUL",
            "AΣ",
            "AΣA",
            "AΣ\u{301}A",
            "AΣ\u{301} ",
            "AΣΣ",
            "AΣ\nA",
            "abababac",
            "AΣ\u{345}A",
        ];
        let queries = [
            "",
            "world",
            "!\0",
            "i\u{307}",
            "σ",
            "ς",
            "σ\u{301}",
            "ς\u{301}",
            "σς",
            "ς\n",
            "\nA",
            "ababac",
            "missing",
        ];
        for row in rows {
            for query in queries {
                for width in [1, 2, 7] {
                    check(row, query, width);
                }
            }
        }
        let row = format!("AΣ{} ", "\u{301}".repeat(20_000));
        check(&row, "ς\u{301}\u{301}", 31);
        check(&row, "σ\u{301}\u{301}", 31);
    }

    #[test]
    fn tentative_and_definite_branches() {
        let mut m = SubstringMatcher::new("σ");
        for c in "AΣ".chars() {
            m.feed(c);
        }
        assert!(!m.is_match());
        m.feed(' ');
        assert!(!m.finish());
        let mut m = SubstringMatcher::new("\u{301}");
        for c in "AΣ\u{301}".chars() {
            m.feed(c);
        }
        assert!(m.is_match());
        assert!(m.finish());
    }

    #[test]
    fn deterministic_adversarial_differential() {
        let alphabet = [
            'A', 'Σ', 'σ', 'ς', '\u{301}', '\u{345}', 'İ', '\0', '\n', ' ', 'a', 'b', '\u{200d}',
        ];
        let mut seed = 0x9e37_79b9_u64;
        for _ in 0..1200 {
            let mut next = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let row: String = (0..(next() % 35))
                .map(|_| {
                    alphabet
                        [usize::try_from(next() % u64::try_from(alphabet.len()).unwrap()).unwrap()]
                })
                .collect();
            let query: String = (0..(next() % 6))
                .map(|_| {
                    alphabet
                        [usize::try_from(next() % u64::try_from(alphabet.len()).unwrap()).unwrap()]
                })
                .collect();
            for width in [1, 3, 11] {
                check(&row, &query, width);
            }
        }
    }

    #[test]
    fn all_scalars_sigma_context_differential() {
        for value in 0..=0x0010_ffff {
            let Some(c) = char::from_u32(value) else {
                continue;
            };
            for row in [format!("AΣ{c}A"), format!("AΣ{c} "), format!("A{c}Σ ")] {
                check(&row, "ς", 4);
            }
        }
    }
}
