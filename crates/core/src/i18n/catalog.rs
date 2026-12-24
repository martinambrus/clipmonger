//! The TOML catalog format: reading, the strict check and the English template.

use std::collections::HashMap;
use std::fmt::Write as _;

use super::plural::{self, Category};
use super::{valid_tag, ID_SET_VERSION, MAX_FILE_BYTES, MAX_MESSAGE_BYTES};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Message<S> {
    Text(S),
    Plural(Vec<(Category, S)>),
}

#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub name: Option<String>,
    pub draft: bool,
    /// Each message, or why it cannot be used.
    pub messages: Vec<(String, Result<Message<String>, String>)>,
    /// What is wrong outside the messages; the strict check reports it.
    pub problems: Vec<String>,
}

pub(super) fn parse(text: &str) -> Result<Parsed, String> {
    if text.len() > MAX_FILE_BYTES {
        return Err(format!("larger than {MAX_FILE_BYTES} bytes"));
    }
    // Editors on Windows may start the file with a byte order mark.
    let table: toml::Table = text
        .trim_start_matches('\u{feff}')
        .parse()
        .map_err(|error: toml::de::Error| format!("not valid TOML: {}", error.message()))?;
    let mut parsed = Parsed::default();
    let mut has_catalog = false;
    for (key, value) in table {
        match (key.as_str(), value) {
            ("catalog", toml::Value::Table(catalog)) => {
                has_catalog = true;
                parse_header(catalog, &mut parsed);
            }
            ("messages", toml::Value::Table(messages)) => {
                parsed.messages = messages
                    .into_iter()
                    .map(|(id, value)| (id, parse_message(value)))
                    .collect();
            }
            ("catalog" | "messages", _) => parsed.problems.push(format!("{key} is not a table")),
            _ => parsed.problems.push(format!("unknown entry {key}")),
        }
    }
    if !has_catalog {
        parsed.problems.push("[catalog] is missing".to_owned());
    }
    Ok(parsed)
}

fn parse_header(mut catalog: toml::Table, parsed: &mut Parsed) {
    for key in ["name", "translator"] {
        let value = match catalog.remove(key) {
            Some(toml::Value::String(value)) if !value.trim().is_empty() => Some(value),
            _ => {
                parsed
                    .problems
                    .push(format!("catalog.{key} must be a non-empty string"));
                None
            }
        };
        if key == "name" {
            parsed.name = value;
        }
    }
    for (key, range) in [
        ("ids", 1..=i64::from(ID_SET_VERSION)),
        ("coverage", 0..=100),
    ] {
        let value = catalog.remove(key).and_then(|value| value.as_integer());
        if !value.is_some_and(|value| range.contains(&value)) {
            parsed.problems.push(format!(
                "catalog.{key} must be a number from {} to {}",
                range.start(),
                range.end()
            ));
        }
    }
    match catalog.remove("draft") {
        None => {}
        Some(toml::Value::Boolean(draft)) => parsed.draft = draft,
        Some(_) => {
            // Unclear counts as a draft, so it cannot reach users by mistake.
            parsed.draft = true;
            parsed
                .problems
                .push("catalog.draft must be true or false".to_owned());
        }
    }
    for key in catalog.keys() {
        parsed.problems.push(format!("unknown entry catalog.{key}"));
    }
}

fn parse_message(value: toml::Value) -> Result<Message<String>, String> {
    match value {
        toml::Value::String(text) => usable(text).map(Message::Text),
        toml::Value::Table(table) if !table.is_empty() => table
            .into_iter()
            .map(|(name, value)| {
                let category = Category::from_name(&name)
                    .ok_or_else(|| format!("unknown plural category {name}"))?;
                let toml::Value::String(text) = value else {
                    return Err(format!("plural form {name} is not a string"));
                };
                usable(text).map(|text| (category, text))
            })
            .collect::<Result<_, _>>()
            .map(Message::Plural),
        _ => Err("neither a string nor a plural table".to_owned()),
    }
}

fn usable(text: String) -> Result<String, String> {
    if text.trim().is_empty() {
        Err("empty string".to_owned())
    } else if text.len() > MAX_MESSAGE_BYTES {
        Err(format!("longer than {MAX_MESSAGE_BYTES} bytes"))
    } else {
        Ok(text)
    }
}

/// The `{name}` placeholders of a message.
pub(super) fn placeholders(text: &str) -> impl Iterator<Item = &str> {
    text.split('{').skip(1).filter_map(|rest| {
        let (name, _) = rest.split_once('}')?;
        let valid = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        valid.then_some(name)
    })
}

/// Whether `text` has the placeholders of `english`; `{count}` may be added or
/// left out only where the caller says so.
pub(super) fn same_placeholders(
    text: &str,
    english: &str,
    may_add_count: bool,
    may_omit_count: bool,
) -> bool {
    placeholders(text).all(|name| {
        (may_add_count && name == "count") || placeholders(english).any(|other| other == name)
    }) && placeholders(english).all(|name| {
        (may_omit_count && name == "count") || placeholders(text).any(|other| other == name)
    })
}

/// The id a `<id>_one` entry is the singular of, when that id exists.
fn plural_base<'a>(id: &'a str, english: &HashMap<&str, &str>) -> Option<&'a str> {
    id.strip_suffix("_one")
        .filter(|base| english.contains_key(base))
}

/// What the strict check found in one catalog.
#[derive(Debug)]
pub struct Report {
    pub problems: Vec<String>,
    pub translated: usize,
    pub total: usize,
}

/// Check a catalog against the English strings. A missing id is not a problem.
#[must_use]
pub fn check(tag: &str, text: &str, english: &[(&str, &str)]) -> Report {
    let known: HashMap<&str, &str> = english.iter().copied().collect();
    let total = known
        .keys()
        .filter(|id| plural_base(id, &known).is_none())
        .count();
    let mut report = Report {
        problems: Vec::new(),
        translated: 0,
        total,
    };
    if !valid_tag(tag) {
        report
            .problems
            .push(format!("{tag} is not a language tag like sk or pt-BR"));
    }
    let parsed = match parse(text) {
        Ok(parsed) => parsed,
        Err(error) => {
            report.problems.push(error);
            return report;
        }
    };
    report.problems.extend(parsed.problems);
    let required = plural::required(tag);
    for (id, message) in parsed.messages {
        let problem = match (known.get(id.as_str()), plural_base(&id, &known), message) {
            (_, Some(base), _) => Some(format!("write it as the plural table of {base}")),
            (None, None, _) => Some("unknown id".to_owned()),
            (Some(_), None, Err(error)) => Some(error),
            (Some(source), None, Ok(message)) => {
                let paired = known.contains_key(format!("{id}_one").as_str());
                check_message(&message, source, paired, &required)
            }
        };
        match problem {
            Some(problem) => report.problems.push(format!("{id}: {problem}")),
            None => report.translated += 1,
        }
    }
    report
}

fn check_message(
    message: &Message<String>,
    english: &str,
    paired: bool,
    required: &[Category],
) -> Option<String> {
    let counts = placeholders(english).any(|name| name == "count");
    match message {
        Message::Text(_) if paired && counts && required.len() > 1 => {
            Some("needs a plural table".to_owned())
        }
        Message::Text(text) => (!same_placeholders(text, english, false, false))
            .then(|| "placeholders differ from English".to_owned()),
        Message::Plural(_) if !counts => {
            Some("a plural table needs {count} in the English".to_owned())
        }
        Message::Plural(forms) => {
            let has = |wanted| forms.iter().any(|(category, _)| *category == wanted);
            if let Some(missing) = required.iter().find(|category| !has(**category)) {
                return Some(format!("missing plural form {}", missing.name()));
            }
            forms.iter().find_map(|(category, text)| {
                if *category != Category::Other && !required.contains(category) {
                    Some(format!(
                        "plural form {} is not used by this language",
                        category.name()
                    ))
                } else if !same_placeholders(text, english, false, true) {
                    Some(format!(
                        "placeholders of plural form {} differ from English",
                        category.name()
                    ))
                } else {
                    None
                }
            })
        }
    }
}

const TEMPLATE_HEADER: &str = r#"# Clipmonger translation template. Generated from the program: do not edit.
#
# To translate:
#   1. Copy this file to <tag>.toml, named after the language (sk, pt-BR, sr-Latn-RS).
#      To try it, put it in the "locales" folder of your Clipmonger profile.
#   2. Translate the values under [messages]; keep the ids. Remove what you do
#      not translate: it is then shown in the fallback language or in English.
#   3. Fill in [catalog]: the language's name in that language, your name, and
#      coverage in percent. Keep ids. Set draft = true until it is reviewed.
#   4. Plurals: an entry written as { one = "...", other = "..." } needs the
#      forms your language uses for whole numbers, out of zero, one, two, few,
#      many and other (Slovak: one, few, other; Japanese: other).
#   5. Placeholders such as {count} or {name} stay exactly as written. You may
#      move them, and a plural form may leave {count} out.
"#;

/// `en.toml`: every English string in the catalog format.
#[must_use]
pub fn template(english: &[(&str, &str)]) -> String {
    let known: HashMap<&str, &str> = english.iter().copied().collect();
    let mut out = format!(
        "{TEMPLATE_HEADER}\n[catalog]\nname = \"English\"\ntranslator = \"Clipmonger\"\n\
         ids = {ID_SET_VERSION}\ncoverage = 100\ndraft = false\n\n[messages]\n"
    );
    for (id, value) in english {
        if plural_base(id, &known).is_some() {
            continue;
        }
        let one = known
            .get(format!("{id}_one").as_str())
            .filter(|_| placeholders(value).any(|name| name == "count"));
        let written = match one {
            Some(one) => format!("{{ one = {}, other = {} }}", quoted(one), quoted(value)),
            None => quoted(value),
        };
        let _ = writeln!(out, "{} = {written}", quoted(id));
    }
    out
}

fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
