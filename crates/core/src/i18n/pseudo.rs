//! A made-up language that shows which strings are translatable and which
//! layouts cannot take longer ones.

const PLAIN: &str = "acdeghijklnorstuwyzACDEGHIJKLNORSTUWYZ";
const ACCENTED: &str = "áçďéĝĥíĵķĺñöŕšţüŵýžÁÇĎÉĜĤÍĴĶĹÑÖŔŠŢÜŴÝŽ";

fn accented(c: char) -> char {
    PLAIN
        .chars()
        .zip(ACCENTED.chars())
        .find(|(plain, _)| *plain == c)
        .map_or(c, |(_, accented)| accented)
}

pub(super) fn transform(english: &str) -> String {
    let mut out = String::from("[");
    let mut rest = english;
    while let Some(c) = rest.chars().next() {
        let placeholder = rest
            .find('}')
            .map(|end| &rest[..=end])
            .filter(|token| c == '{' && super::catalog::placeholders(token).next().is_some())
            .filter(|token| token[1..].find('{').is_none());
        if let Some(token) = placeholder {
            out.push_str(token);
            rest = &rest[token.len()..];
        } else {
            out.push(accented(c));
            rest = &rest[c.len_utf8()..];
        }
    }
    // About 40% longer, in short words so that text can still wrap.
    let padding = (english.chars().count() * 2).div_ceil(5);
    for _ in 0..padding.div_ceil(4).max(1) {
        out.push_str(" ~~~");
    }
    out.push(']');
    out
}
