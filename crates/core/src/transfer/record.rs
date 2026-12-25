//! One line of the JSON Lines format, and the caps an import enforces.

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Serialize;

/// The record version written and the only one read.
const VERSION: u8 = 1;
/// The `text` payload's MIME type unless `text_mime` says otherwise, and the
/// other name platforms give the same text.
const TEXT_MIME: &str = "text/plain;charset=utf-8";
const OTHER_TEXT_MIME: &str = "text/plain";
/// How many unknown field names a line reports, and how much of each.
const UNKNOWN_NAMES: usize = 32;
const UNKNOWN_NAME_CHARS: usize = 40;

/// Longest line, in bytes, without its line feed.
pub const MAX_LINE_BYTES: usize = 128 * 1024 * 1024;
/// Most records in one export file.
pub const MAX_RECORDS: usize = 200_000;
/// Most payloads in one history record, `text` included.
pub const MAX_FORMATS: usize = 32;
/// Longest MIME type, in characters.
pub const MAX_MIME_CHARS: usize = 200;
/// Longest clip title, in characters.
pub const MAX_TITLE_CHARS: usize = crate::store::MAX_TITLE_CHARS;
/// Longest group or permanent name, in characters.
pub const MAX_NAME_CHARS: usize = 200;
/// Most permanent groups an import leaves in the store: the group list has
/// to fit one reply.
pub const MAX_GROUPS: usize = 1000;
/// Longest hotkey, in characters.
pub const MAX_HOTKEY_CHARS: usize = 100;
/// Longest `source_app` or `source_os`, in characters.
pub const MAX_SOURCE_CHARS: usize = 500;
/// Longest serialized permanent record, in bytes: permanent lists travel
/// over IPC lines of at most 1 MiB.
pub const MAX_PERMANENT_BYTES: usize = 512 * 1024;
/// Largest settings text, the same as the config file restore accepts.
pub const MAX_SETTINGS_BYTES: u64 = crate::store::CONFIG_MAX_BYTES;
/// Largest single ZIP entry, the same as restore accepts.
pub const MAX_ENTRY_BYTES: u64 = crate::store::RESTORE_MAX_ENTRY;
/// Largest JSON Lines file or unpacked ZIP, the same as restore accepts.
pub const MAX_TOTAL_BYTES: u64 = crate::store::RESTORE_MAX_TOTAL;

/// Which cap a record is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cap {
    Line,
    Formats,
    Mime,
    Title,
    Name,
    Hotkey,
    Source,
    Permanent,
    /// A group more than [`MAX_GROUPS`].
    Groups,
}

/// A history clip as it travels.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryRecord {
    /// `None`: the importer uses the current time.
    pub created_ms: Option<i64>,
    /// `None`: the importer uses `created_ms`.
    pub used_ms: Option<i64>,
    pub pinned: bool,
    pub title: String,
    /// `(mime, bytes)` pairs.
    pub payloads: Vec<(String, Vec<u8>)>,
    pub source_app: Option<String>,
    pub source_os: Option<String>,
}

/// A permanent clip of the paste or macro kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermanentRecord {
    pub group: String,
    pub name: String,
    pub hotkey: Option<String>,
    pub text: String,
    /// Of the macro kind; a paste clip otherwise.
    pub is_macro: bool,
    /// The macro's script.
    pub js: Option<String>,
}

/// One line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    History(HistoryRecord),
    Permanent(PermanentRecord),
    /// A permanent group, so that an empty one travels too.
    Group(String),
    /// A group whose clips are for hotkeys only.
    SystemGroup(String),
}

/// A decoded line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub record: Record,
    /// Names, cleaned and shortened, of fields that were ignored.
    pub unknown_fields: Vec<String>,
}

/// Why a line was not decoded. Never carries anything from the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// `v` is not 1: the whole file is to be refused.
    #[error("the file is of a newer format")]
    NewerFormat,
    /// `type` names no record this version knows.
    #[error("unknown record type")]
    UnknownType,
    #[error("record over a limit: {0:?}")]
    OverCap(Cap),
    #[error("invalid record: {0}")]
    Invalid(&'static str),
}

impl Record {
    /// The line for this record, without a line feed.
    ///
    /// # Errors
    ///
    /// Returns the cap an import would refuse the record for.
    pub fn encode(&self) -> Result<String, Cap> {
        self.check_fields()?;
        // Refuse by the raw size first, so that no huge line is built.
        match self {
            Self::History(history) => {
                let bytes: usize = history.payloads.iter().map(|p| p.1.len()).sum();
                if bytes > MAX_LINE_BYTES {
                    return Err(Cap::Line);
                }
            }
            Self::Permanent(permanent) if permanent.text.len() > MAX_PERMANENT_BYTES => {
                return Err(Cap::Permanent);
            }
            Self::Permanent(_) | Self::Group(_) | Self::SystemGroup(_) => {}
        }
        // Strings, integers and string-keyed maps always serialize.
        let line = serde_json::to_string(&Line::from(self)).map_err(|_| Cap::Line)?;
        match self {
            Self::Permanent(_) if line.len() > MAX_PERMANENT_BYTES => Err(Cap::Permanent),
            _ if line.len() > MAX_LINE_BYTES => Err(Cap::Line),
            _ => Ok(line),
        }
    }

    /// Read one line, without its line feed.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`], which holds nothing from the line.
    pub fn decode(line: &[u8]) -> Result<Decoded, DecodeError> {
        const NOT_JSON: DecodeError = DecodeError::Invalid("not a JSON object");
        if line.len() > MAX_LINE_BYTES {
            return Err(DecodeError::OverCap(Cap::Line));
        }
        let line = std::str::from_utf8(line).map_err(|_| DecodeError::Invalid("not UTF-8"))?;
        if !line.trim_start().starts_with('{') {
            return Err(NOT_JSON);
        }
        // The version and type come first: a newer record must be called
        // newer, not invalid. serde's own messages can quote the line, so
        // none is passed on.
        let head: Head = serde_json::from_str(line).map_err(|_| NOT_JSON)?;
        if !matches!(head.v, Tag::Missing | Tag::Version) {
            return Err(DecodeError::NewerFormat);
        }
        let kind = match head.kind {
            Tag::Missing | Tag::History => Tag::History,
            Tag::Permanent if line.len() > MAX_PERMANENT_BYTES => {
                return Err(DecodeError::OverCap(Cap::Permanent));
            }
            kind @ (Tag::Permanent | Tag::Group) => kind,
            Tag::Version | Tag::Other => return Err(DecodeError::UnknownType),
        };
        let mut json = serde_json::Deserializer::from_str(line);
        let body = (&mut json)
            .deserialize_map(BodyVisitor(kind))
            .map_err(|_| DecodeError::Invalid("a field is repeated or of the wrong type"))?;
        body.into_decoded(kind)
    }

    /// The caps on single fields, shared by both directions.
    pub(crate) fn check_fields(&self) -> Result<(), Cap> {
        fn within(text: &str, chars: usize, cap: Cap) -> Result<(), Cap> {
            if text.chars().nth(chars).is_some() {
                return Err(cap);
            }
            Ok(())
        }
        match self {
            Self::History(history) => {
                if history.payloads.len() > MAX_FORMATS {
                    return Err(Cap::Formats);
                }
                for (mime, _) in &history.payloads {
                    within(mime, MAX_MIME_CHARS, Cap::Mime)?;
                }
                within(&history.title, MAX_TITLE_CHARS, Cap::Title)?;
                for source in [&history.source_app, &history.source_os]
                    .into_iter()
                    .flatten()
                {
                    within(source, MAX_SOURCE_CHARS, Cap::Source)?;
                }
                Ok(())
            }
            Self::Permanent(permanent) => {
                within(&permanent.group, MAX_NAME_CHARS, Cap::Name)?;
                within(&permanent.name, MAX_NAME_CHARS, Cap::Name)?;
                within(
                    permanent.hotkey.as_deref().unwrap_or_default(),
                    MAX_HOTKEY_CHARS,
                    Cap::Hotkey,
                )
            }
            Self::Group(name) | Self::SystemGroup(name) => within(name, MAX_NAME_CHARS, Cap::Name),
        }
    }
}

/// A record as serialized.
#[derive(Default, Serialize)]
struct Line<'a> {
    v: u8,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "kind", skip_serializing_if = "Option::is_none")]
    clip_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    used_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hotkey: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_mime: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    js: Option<&'a str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    formats: BTreeMap<&'a str, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_app: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_os: Option<&'a str>,
}

impl<'a> From<&'a Record> for Line<'a> {
    fn from(record: &'a Record) -> Self {
        let mut line = Line {
            v: VERSION,
            ..Line::default()
        };
        match record {
            Record::History(history) => {
                line.kind = "history";
                line.created_ms = history.created_ms;
                line.used_ms = history.used_ms;
                line.pinned = Some(history.pinned);
                line.title = Some(history.title.as_str()).filter(|t| !t.is_empty());
                line.source_app = history.source_app.as_deref();
                line.source_os = history.source_os.as_deref();
                // The UTF-8 plain text is readable in "text"; all else,
                // text that is not UTF-8 included, is base64.
                let text = [TEXT_MIME, OTHER_TEXT_MIME].into_iter().find_map(|wanted| {
                    let (mime, bytes) = history.payloads.iter().find(|p| p.0 == wanted)?;
                    Some((mime.as_str(), std::str::from_utf8(bytes).ok()?))
                });
                if let Some((mime, text)) = text {
                    line.text_mime = Some(mime).filter(|m| *m != TEXT_MIME);
                    line.text = Some(Cow::Borrowed(text));
                }
                line.formats = history
                    .payloads
                    .iter()
                    .filter(|(mime, _)| text.is_none_or(|(taken, _)| taken != mime))
                    .map(|(mime, bytes)| (mime.as_str(), base64_encode(bytes)))
                    .collect();
            }
            Record::Permanent(permanent) => {
                line.kind = "permanent";
                line.group = Some(&permanent.group);
                line.name = Some(&permanent.name);
                line.hotkey = permanent.hotkey.as_deref();
                line.text = Some(Cow::Borrowed(&permanent.text));
                line.clip_kind = permanent.is_macro.then_some("macro");
                line.js = permanent.js.as_deref();
            }
            Record::Group(name) => {
                line.kind = "group";
                line.name = Some(name);
            }
            Record::SystemGroup(name) => {
                line.kind = "group";
                line.name = Some(name);
                line.system = Some(true);
            }
        }
        line
    }
}

/// The value of `v` or `type`, kept without allocating whatever it holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Tag {
    #[default]
    Missing,
    Version,
    History,
    Permanent,
    Group,
    Other,
}

#[derive(serde::Deserialize)]
struct Head {
    #[serde(default)]
    v: Tag,
    #[serde(default, rename = "type")]
    kind: Tag,
}

impl<'de> Deserialize<'de> for Tag {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TagVisitor)
    }
}

struct TagVisitor;

impl<'de> Visitor<'de> for TagVisitor {
    type Value = Tag;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a version or a type")
    }

    fn visit_u64<E>(self, value: u64) -> Result<Tag, E> {
        Ok(if value == u64::from(VERSION) {
            Tag::Version
        } else {
            Tag::Other
        })
    }

    fn visit_str<E>(self, value: &str) -> Result<Tag, E> {
        Ok(match value {
            "history" => Tag::History,
            "permanent" => Tag::Permanent,
            "group" => Tag::Group,
            _ => Tag::Other,
        })
    }

    fn visit_bool<E>(self, _: bool) -> Result<Tag, E> {
        Ok(Tag::Other)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Tag, E> {
        Ok(Tag::Other)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Tag, E> {
        Ok(Tag::Other)
    }

    fn visit_unit<E>(self) -> Result<Tag, E> {
        Ok(Tag::Other)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Tag, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Tag::Other)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tag, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Tag::Other)
    }
}

/// The `formats` object, never holding more entries than it takes to know
/// that there are too many.
struct Formats(Vec<(String, String)>);

impl<'de> Deserialize<'de> for Formats {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(FormatsVisitor)
    }
}

struct FormatsVisitor;

impl<'de> Visitor<'de> for FormatsVisitor {
    type Value = Formats;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object of base64 strings")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Formats, A::Error> {
        let mut formats: Vec<(String, String)> = Vec::new();
        while formats.len() <= MAX_FORMATS {
            let Some(entry) = map.next_entry::<String, String>()? else {
                return Ok(Formats(formats));
            };
            if formats.iter().any(|(mime, _)| *mime == entry.0) {
                return Err(serde::de::Error::custom("repeated format"));
            }
            formats.push(entry);
        }
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Formats(formats))
    }
}

/// The fields of one line that its type knows.
#[derive(Default)]
struct Body {
    created_ms: Option<i64>,
    used_ms: Option<i64>,
    pinned: Option<bool>,
    title: Option<String>,
    group: Option<String>,
    name: Option<String>,
    hotkey: Option<String>,
    clip_kind: Option<String>,
    system: Option<bool>,
    text_mime: Option<String>,
    text: Option<String>,
    formats: Option<Formats>,
    js: Option<String>,
    source_app: Option<String>,
    source_os: Option<String>,
    unknown: Vec<String>,
}

struct BodyVisitor(Tag);

impl<'de> Visitor<'de> for BodyVisitor {
    type Value = Body;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a record")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Body, A::Error> {
        /// Read a field that may appear once; `null` is as good as absent.
        fn once<'de, T: Deserialize<'de>, A: MapAccess<'de>>(
            slot: &mut Option<T>,
            map: &mut A,
        ) -> Result<(), A::Error> {
            if slot.is_some() {
                return Err(serde::de::Error::custom("repeated field"));
            }
            *slot = map.next_value()?;
            Ok(())
        }
        let kind = self.0;
        let history = kind == Tag::History;
        let permanent = kind == Tag::Permanent;
        let mut body = Body::default();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "v" | "type" => {
                    map.next_value::<IgnoredAny>()?;
                }
                "created_ms" if history => once(&mut body.created_ms, &mut map)?,
                "used_ms" if history => once(&mut body.used_ms, &mut map)?,
                "pinned" if history => once(&mut body.pinned, &mut map)?,
                "title" if history => once(&mut body.title, &mut map)?,
                "text_mime" if history => once(&mut body.text_mime, &mut map)?,
                "formats" if history => once(&mut body.formats, &mut map)?,
                "source_app" if history => once(&mut body.source_app, &mut map)?,
                "source_os" if history => once(&mut body.source_os, &mut map)?,
                "text" if history || permanent => once(&mut body.text, &mut map)?,
                "group" if permanent => once(&mut body.group, &mut map)?,
                "hotkey" if permanent => once(&mut body.hotkey, &mut map)?,
                "kind" if permanent => once(&mut body.clip_kind, &mut map)?,
                "js" if permanent => once(&mut body.js, &mut map)?,
                "system" if kind == Tag::Group => once(&mut body.system, &mut map)?,
                "name" if !history => once(&mut body.name, &mut map)?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                    note_unknown(&mut body.unknown, &key);
                }
            }
        }
        Ok(body)
    }
}

/// Add `key`, cleaned and shortened, to the names of ignored fields.
pub(super) fn note_unknown(names: &mut Vec<String>, key: &str) {
    let name: String = key
        .chars()
        .take(UNKNOWN_NAME_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if names.len() < UNKNOWN_NAMES && !names.contains(&name) {
        names.push(name);
    }
}

impl Body {
    fn into_decoded(self, kind: Tag) -> Result<Decoded, DecodeError> {
        const MISSING: DecodeError = DecodeError::Invalid("a required field is missing");
        let record = match kind {
            Tag::Permanent => Record::Permanent(PermanentRecord {
                group: self.group.ok_or(MISSING)?,
                name: self.name.ok_or(MISSING)?,
                hotkey: self.hotkey,
                text: self.text.ok_or(MISSING)?,
                is_macro: match self.clip_kind.as_deref() {
                    None | Some("paste") => false,
                    Some("macro") => true,
                    Some(_) => return Err(DecodeError::Invalid("unknown clip kind")),
                },
                js: self.js,
            }),
            Tag::Group if self.system == Some(true) => {
                Record::SystemGroup(self.name.ok_or(MISSING)?)
            }
            Tag::Group => Record::Group(self.name.ok_or(MISSING)?),
            _ => {
                let mut payloads = Vec::new();
                match (self.text, self.text_mime) {
                    (Some(text), mime) => {
                        let mime = mime.unwrap_or_else(|| TEXT_MIME.to_string());
                        if mime != TEXT_MIME && mime != OTHER_TEXT_MIME {
                            return Err(DecodeError::Invalid("text_mime is not plain text"));
                        }
                        payloads.push((mime, text.into_bytes()));
                    }
                    (None, Some(_)) => {
                        return Err(DecodeError::Invalid("text_mime without text"));
                    }
                    (None, None) => {}
                }
                for (mime, coded) in self.formats.map(|f| f.0).unwrap_or_default() {
                    if payloads.iter().any(|(taken, _)| *taken == mime) {
                        return Err(DecodeError::Invalid("a format is given twice"));
                    }
                    let bytes = base64_decode(&coded).ok_or(DecodeError::Invalid("bad base64"))?;
                    payloads.push((mime, bytes));
                }
                Record::History(HistoryRecord {
                    created_ms: self.created_ms,
                    used_ms: self.used_ms,
                    pinned: self.pinned.unwrap_or_default(),
                    title: self.title.unwrap_or_default(),
                    payloads,
                    source_app: self.source_app,
                    source_os: self.source_os,
                })
            }
        };
        record.check_fields().map_err(DecodeError::OverCap)?;
        Ok(Decoded {
            record,
            unknown_fields: self.unknown,
        })
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 with padding (RFC 4648 section 4).
#[must_use]
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut group = [0; 4];
        group[1..=chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes(group);
        // One character more than there are bytes, then padding.
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= chunk.len() {
                char::from(ALPHABET[(bits >> shift) as usize & 63])
            } else {
                '='
            });
        }
    }
    out
}

/// Decode [`base64_encode`] output; `None` for anything else, white space
/// and non-zero trailing bits included.
#[must_use]
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let padding = text.iter().rev().take_while(|&&c| c == b'=').count();
    if padding > 2 {
        return None;
    }
    let data = &text[..text.len() - padding];
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 2);
    let (mut bits, mut held) = (0_u32, 0);
    for &c in data {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            // The low byte: the bits above it are already written.
            out.push((bits >> held).to_be_bytes()[3]);
        }
    }
    (bits & ((1 << held) - 1) == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(plain.as_bytes()), coded);
            assert_eq!(base64_decode(coded).unwrap(), plain.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&all)).unwrap(), all);
    }

    #[test]
    fn base64_refuses_bad_input() {
        for bad in [
            "Zg",
            "Zg=",
            "Zg===",
            "Z===",
            "====",
            "Zm9v Zg==",
            "Zm9v\n",
            "Zm!v",
            "Zg==Zm9v",
            "Zm=v",
            "Zh==",
            "Zm9=",
            "Zm-_",
        ] {
            assert_eq!(base64_decode(bad), None, "{bad:?}");
        }
    }

    fn history(payloads: &[(&str, &[u8])]) -> HistoryRecord {
        HistoryRecord {
            created_ms: Some(10),
            used_ms: Some(20),
            pinned: true,
            title: "Title".into(),
            payloads: payloads
                .iter()
                .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
                .collect(),
            source_app: None,
            source_os: None,
        }
    }

    fn sorted(mut record: Record) -> Record {
        if let Record::History(history) = &mut record {
            history.payloads.sort();
        }
        record
    }

    fn round_trip(record: &Record) -> serde_json::Value {
        let line = record.encode().unwrap();
        assert!(!line.contains('\n'));
        let decoded = Record::decode(line.as_bytes()).unwrap();
        assert_eq!(decoded.unknown_fields, Vec::<String>::new());
        assert_eq!(sorted(decoded.record), sorted(record.clone()));
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn records_round_trip() {
        let png: &[u8] = b"\x89PNG\r\n\x1a\n\0\xff";
        let json = round_trip(&Record::History(history(&[
            ("text/plain;charset=utf-8", "h\u{e9}\n\"q\"".as_bytes()),
            ("text/html", b"<b>h</b>"),
            ("image/png", png),
        ])));
        assert_eq!(json["text"], "h\u{e9}\n\"q\"");
        assert!(json.get("text_mime").is_none());
        assert_eq!(json["v"], 1);
        assert_eq!(json["type"], "history");

        let json = round_trip(&Record::History(history(&[("text/plain", b"x")])));
        assert_eq!(json["text_mime"], "text/plain");

        // Both spellings: one is "text", the other a format.
        let json = round_trip(&Record::History(history(&[
            ("text/plain", b"a"),
            ("text/plain;charset=utf-8", b"b"),
        ])));
        assert_eq!(json["text"], "b");
        assert!(json["formats"]["text/plain"].is_string());

        let json = round_trip(&Record::History(history(&[(
            "text/plain;charset=utf-8",
            b"\xff\xfe",
        )])));
        assert!(json.get("text").is_none());
        assert!(json["formats"]["text/plain;charset=utf-8"].is_string());

        let mut sourced = history(&[("text/plain", b"x")]);
        sourced.source_app = Some("app".into());
        sourced.source_os = Some("linux".into());
        round_trip(&Record::History(sourced));

        round_trip(&Record::Permanent(PermanentRecord {
            group: "g".into(),
            name: "n".into(),
            hotkey: Some("ctrl+alt+1".into()),
            text: "body".into(),
            is_macro: false,
            js: None,
        }));
        round_trip(&Record::Permanent(PermanentRecord {
            group: "g".into(),
            name: "s".into(),
            hotkey: None,
            text: String::new(),
            is_macro: true,
            js: Some("paste('a')".into()),
        }));
        round_trip(&Record::Group("empty".into()));
    }

    #[test]
    fn a_bare_text_line_is_a_history_record() {
        let decoded = Record::decode(br#"{"text":"hi"}"#).unwrap();
        let Record::History(history) = decoded.record else {
            panic!("not history");
        };
        assert_eq!((history.created_ms, history.used_ms), (None, None));
        assert_eq!(
            history.payloads,
            [("text/plain;charset=utf-8".to_string(), b"hi".to_vec())]
        );
    }

    #[test]
    fn decode_refuses_without_quoting_the_line() {
        let refused = |line: &str| {
            let error = Record::decode(line.as_bytes()).unwrap_err();
            assert!(!error.to_string().contains("secret"), "{error}");
            assert!(!format!("{error:?}").contains("secret"), "{error:?}");
            error
        };
        for line in [
            r#"{"v":2,"text":"secret"}"#,
            r#"{"v":"secret","text":"a"}"#,
            r#"{"v":null}"#,
            // Refused for the version even when other fields make no sense.
            r#"{"created_ms":"secret","v":2}"#,
        ] {
            assert_eq!(refused(line), DecodeError::NewerFormat, "{line}");
        }
        assert_eq!(refused(r#"{"type":"secret"}"#), DecodeError::UnknownType);
        for line in [
            "secret",
            r#"["secret"]"#,
            "",
            r#"{"text":"secret""#,
            r#"{"text":"secret"} secret"#,
            r#"{"text":7}"#,
            r#"{"created_ms":"secret"}"#,
            r#"{"pinned":"secret"}"#,
            r#"{"text":"a","text":"secret"}"#,
            r#"{"formats":{"text/html":"secret!"}}"#,
            r#"{"formats":{"a/b":"","a/b":""}}"#,
            r#"{"text":"a","formats":{"text/plain;charset=utf-8":""}}"#,
            r#"{"text_mime":"text/plain"}"#,
            r#"{"text":"a","text_mime":"text/secret"}"#,
            r#"{"type":"permanent","group":"g","name":"secret"}"#,
            r#"{"type":"group"}"#,
        ] {
            assert!(matches!(refused(line), DecodeError::Invalid(_)), "{line}");
        }
        assert!(matches!(
            Record::decode(b"{\"text\":\"\xff\"}"),
            Err(DecodeError::Invalid(_))
        ));
    }

    #[test]
    fn unknown_fields_are_named_cleaned_and_shortened() {
        let line = format!(
            r#"{{"type":"group","name":"g","zz":"secret","a\nb":[1,{{"c":2}}],"{}":1}}"#,
            "k".repeat(500)
        );
        let decoded = Record::decode(line.as_bytes()).unwrap();
        assert_eq!(decoded.record, Record::Group("g".into()));
        assert_eq!(
            decoded.unknown_fields,
            ["zz".to_string(), "a b".to_string(), "k".repeat(40)]
        );
        let many: Vec<String> = (0..100).map(|i| format!("\"f{i}\":1")).collect();
        let line = format!("{{{}}}", many.join(","));
        let decoded = Record::decode(line.as_bytes()).unwrap();
        assert_eq!(decoded.unknown_fields.len(), 32);
    }

    #[test]
    fn caps_hold_on_both_sides() {
        let long = |n: usize| "n".repeat(n);
        let permanent = |group: String, name: String, hotkey: Option<String>, text: String| {
            Record::Permanent(PermanentRecord {
                group,
                name,
                hotkey,
                text,
                is_macro: false,
                js: None,
            })
        };
        let one = || long(1);
        let mut many = history(&[]);
        many.payloads = (0..=MAX_FORMATS)
            .map(|i| (format!("a/{i}"), vec![1]))
            .collect();
        let mut title = history(&[]);
        title.title = long(MAX_TITLE_CHARS + 1);
        let mut source = history(&[]);
        source.source_app = Some(long(MAX_SOURCE_CHARS + 1));
        let cases = [
            (Record::History(many), Cap::Formats),
            (
                Record::History(history(&[(&long(MAX_MIME_CHARS + 1), b"")])),
                Cap::Mime,
            ),
            (Record::History(title), Cap::Title),
            (Record::History(source), Cap::Source),
            (Record::Group(long(MAX_NAME_CHARS + 1)), Cap::Name),
            (permanent(long(201), one(), None, one()), Cap::Name),
            (permanent(one(), long(201), None, one()), Cap::Name),
            (permanent(one(), one(), Some(long(101)), one()), Cap::Hotkey),
            (
                permanent(one(), one(), None, long(MAX_PERMANENT_BYTES)),
                Cap::Permanent,
            ),
        ];
        for (record, cap) in cases {
            assert_eq!(record.encode(), Err(cap));
        }
        Record::Group("\u{e9}".repeat(MAX_NAME_CHARS))
            .encode()
            .unwrap();
        let line = format!(
            r#"{{"type":"group","name":"{}"}}"#,
            long(MAX_NAME_CHARS + 1)
        );
        assert_eq!(
            Record::decode(line.as_bytes()),
            Err(DecodeError::OverCap(Cap::Name))
        );
        let line = format!(
            r#"{{"type":"permanent","group":"g","name":"n","text":"{}"}}"#,
            long(MAX_PERMANENT_BYTES)
        );
        assert_eq!(
            Record::decode(line.as_bytes()),
            Err(DecodeError::OverCap(Cap::Permanent))
        );
        let formats: Vec<String> = (0..=MAX_FORMATS)
            .map(|i| format!("\"a/{i}\":\"\""))
            .collect();
        let line = format!(r#"{{"formats":{{{}}}}}"#, formats.join(","));
        assert_eq!(
            Record::decode(line.as_bytes()),
            Err(DecodeError::OverCap(Cap::Formats))
        );
        assert_eq!(
            Record::decode(&vec![b' '; MAX_LINE_BYTES + 1]),
            Err(DecodeError::OverCap(Cap::Line))
        );
    }
}
