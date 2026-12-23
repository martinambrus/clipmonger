//! The plain text of a clip, for "paste as plain text": its text payload,
//! or for a list of files their paths, one per line. Pictures and other
//! payloads have no plain text. This module never touches the paths it names.

use crate::store::PREVIEW_CHARS;

/// Largest text this produces (bytes), so a stray huge payload is refused.
pub const PLAIN_TEXT_LIMIT: usize = 16 * 1024 * 1024;

/// A MIME type without its parameters, in lower case.
fn base(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// Whether [`plain_text`] looks at payloads of this MIME type.
pub(crate) fn reads(mime: &str) -> bool {
    matches!(base(mime).as_str(), "text/plain" | "text/uri-list")
}

/// The history row's preview and the text search looks in, for a clip with
/// these payloads. A list of files previews as its names.
#[must_use]
pub fn preview_and_search_text(payloads: &[(String, Vec<u8>)]) -> (String, String) {
    let text = payloads
        .iter()
        .find(|(mime, _)| mime.split(';').next().map(str::trim) == Some("text/plain"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned());
    let preview = text
        .as_deref()
        .map(|t| t.chars().take(PREVIEW_CHARS).collect::<String>())
        .or_else(|| {
            payloads
                .iter()
                .find(|(mime, _)| mime == "text/uri-list")
                .and_then(|(_, bytes)| crate::uri_search::basenames(bytes).ok())
                .map(|names| names.chars().take(PREVIEW_CHARS).collect())
        })
        .unwrap_or_default();
    (preview, text.unwrap_or_default())
}

/// The plain text of `payloads` (`(mime, bytes)` pairs), or `None` when
/// they hold no text and no file list. A UTF-8 `text/plain` payload wins;
/// a `text/uri-list` gives its entries, `file:` URIs as local paths.
#[must_use]
pub fn plain_text(payloads: &[(String, Vec<u8>)]) -> Option<String> {
    let text = payloads
        .iter()
        .filter(|(mime, bytes)| base(mime) == "text/plain" && bytes.len() <= PLAIN_TEXT_LIMIT)
        .find_map(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .filter(|text| !text.is_empty());
    if let Some(text) = text {
        return Some(text.to_string());
    }
    payloads
        .iter()
        .filter(|(mime, bytes)| base(mime) == "text/uri-list" && bytes.len() <= PLAIN_TEXT_LIMIT)
        .find_map(|(_, bytes)| uri_list_paths(std::str::from_utf8(bytes).ok()?))
}

/// The entries of a URI list, `file:` URIs decoded to local paths, one per
/// line; `None` when it names nothing.
fn uri_list_paths(list: &str) -> Option<String> {
    let entries: Vec<String> = list
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| file_uri_path(line).unwrap_or_else(|| line.to_string()))
        .collect();
    (!entries.is_empty()).then(|| entries.join(if cfg!(windows) { "\r\n" } else { "\n" }))
}

/// The local path of a `file:` URI: escapes decoded, a `localhost` host
/// dropped, and on Windows a drive path in backslash form. `None` for any
/// other URI or an escape that is not valid UTF-8.
fn file_uri_path(uri: &str) -> Option<String> {
    let rest = uri
        .get(..5)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file:"))
        .map(|_| &uri[5..])?;
    let path = match rest.strip_prefix("//") {
        Some(authority) => {
            let slash = authority.find('/')?;
            let host = &authority[..slash];
            let path = &authority[slash..];
            if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
                path.to_string()
            } else {
                // A share: keep the host as a UNC path.
                format!("//{host}{path}")
            }
        }
        None => rest.to_string(),
    };
    let decoded = percent_decode(&path)?;
    Some(native_form(&decoded))
}

fn percent_decode(text: &str) -> Option<String> {
    let raw = text.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = std::str::from_utf8(raw.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `/C:/x` as `C:\x` and `//host/share` as `\\host\share` on Windows; the
/// path unchanged elsewhere.
fn native_form(path: &str) -> String {
    if !cfg!(windows) {
        return path.to_string();
    }
    let b = path.as_bytes();
    let trimmed = if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        &path[1..]
    } else {
        path
    };
    trimmed.replace('/', "\\")
}

#[cfg(test)]
mod tests {
    use super::plain_text;

    fn payload(mime: &str, text: &str) -> (String, Vec<u8>) {
        (mime.to_string(), text.as_bytes().to_vec())
    }

    #[test]
    fn text_wins_over_rich_formats() {
        let payloads = [
            payload("text/html", "<b>bold</b>"),
            payload("text/plain;charset=utf-8", "bold"),
        ];
        assert_eq!(plain_text(&payloads).as_deref(), Some("bold"));
    }

    #[test]
    fn a_file_list_gives_its_paths() {
        let payloads = [payload(
            "text/uri-list",
            "# comment\r\nfile:///home/me/My%20Notes.txt\r\nfile://localhost/tmp/a\r\nhttps://example.com/x\r\n",
        )];
        let text = plain_text(&payloads).expect("paths");
        let lines: Vec<&str> = text.lines().collect();
        if cfg!(windows) {
            assert_eq!(
                lines,
                [
                    "\\home\\me\\My Notes.txt",
                    "\\tmp\\a",
                    "https://example.com/x"
                ]
            );
        } else {
            assert_eq!(
                lines,
                ["/home/me/My Notes.txt", "/tmp/a", "https://example.com/x"]
            );
        }
    }

    #[test]
    fn windows_drive_and_share_uris() {
        let payloads = [payload(
            "text/uri-list",
            "file:///C:/Users/me/a%C3%A9.txt\nfile://server/share/b.txt\n",
        )];
        let text = plain_text(&payloads).expect("paths");
        let lines: Vec<&str> = text.lines().collect();
        if cfg!(windows) {
            assert_eq!(lines, ["C:\\Users\\me\\aé.txt", "\\\\server\\share\\b.txt"]);
        } else {
            assert_eq!(lines, ["/C:/Users/me/aé.txt", "//server/share/b.txt"]);
        }
    }

    #[test]
    fn pictures_and_empty_text_have_no_plain_text() {
        assert_eq!(plain_text(&[("image/png".into(), vec![0x89, b'P'])]), None);
        assert_eq!(plain_text(&[payload("text/plain", "")]), None);
        assert_eq!(plain_text(&[("text/plain".into(), vec![0xff, 0xfe])]), None);
        assert_eq!(
            plain_text(&[payload("text/uri-list", "# only a comment\n")]),
            None
        );
    }
}
