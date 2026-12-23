//! Pure, bounded derivation of searchable file names from stored URI lists.
//! This module never accesses the paths named by the list.

pub const URI_PAYLOAD_LIMIT: usize = 16 * 1024 * 1024;
pub const URI_SEARCH_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UriSearchError {
    TooLarge,
    InvalidUtf8,
    InvalidEntry,
}

/// Derive names, rejecting an entire list if any non-comment entry cannot be
/// represented. A caller must leave such a list pending for repair or retry.
///
/// # Errors
/// Returns an error if input or output exceeds its limit, is not UTF-8, or contains an invalid entry.
pub fn basenames(bytes: &[u8]) -> Result<String, UriSearchError> {
    if bytes.len() > URI_PAYLOAD_LIMIT {
        return Err(UriSearchError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| UriSearchError::InvalidUtf8)?;
    let mut output = String::new();
    for line in text.split(['\r', '\n']).map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (path, escapes) = if line
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
        {
            let rest = &line[5..];
            if !rest.starts_with('/') || rest.contains(['?', '#']) {
                return Err(UriSearchError::InvalidEntry);
            }
            if let Some(authority) = rest.strip_prefix("//") {
                if !authority.contains('/') {
                    return Err(UriSearchError::InvalidEntry);
                }
            }
            (rest, true)
        } else {
            let b = line.as_bytes();
            let drive = b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'/' | b'\\');
            if !drive && !line.starts_with("\\\\") && !line.starts_with("//") {
                return Err(UriSearchError::InvalidEntry);
            }
            (line, false)
        };
        let (decoded, segment_start) = decode(path, escapes)?;
        let name = std::str::from_utf8(&decoded[segment_start..])
            .map_err(|_| UriSearchError::InvalidUtf8)?;
        if name.is_empty() || name.contains('\0') {
            return Err(UriSearchError::InvalidEntry);
        }
        if !output.is_empty() {
            output.push('\n');
        }
        if output.len().saturating_add(name.len()) > URI_SEARCH_LIMIT {
            return Err(UriSearchError::TooLarge);
        }
        output.push_str(name);
    }
    Ok(output)
}

/// The path's bytes and where its last segment starts. Every escape is
/// validated, not just those of the last segment.
fn decode(path: &str, escapes: bool) -> Result<(Vec<u8>, usize), UriSearchError> {
    let mut decoded = Vec::with_capacity(path.len());
    let raw = path.as_bytes();
    let mut segment_start = 0;
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'/' | b'\\' => {
                decoded.push(raw[i]);
                segment_start = decoded.len();
                i += 1;
            }
            b'%' if escapes => {
                let hex = |b: u8| match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                };
                let h = raw
                    .get(i + 1)
                    .and_then(|b| hex(*b))
                    .ok_or(UriSearchError::InvalidEntry)?;
                let l = raw
                    .get(i + 2)
                    .and_then(|b| hex(*b))
                    .ok_or(UriSearchError::InvalidEntry)?;
                decoded.push((h << 4) | l);
                i += 3;
            }
            b => {
                decoded.push(b);
                i += 1;
            }
        }
    }
    if decoded.contains(&0) {
        return Err(UriSearchError::InvalidEntry);
    }
    std::str::from_utf8(&decoded).map_err(|_| UriSearchError::InvalidUtf8)?;
    Ok((decoded, segment_start))
}

/// What a list of files names.
#[derive(Debug, PartialEq, Eq)]
pub struct FileList {
    pub entries: u32,
    /// The path of a single entry on this computer: looking at any other
    /// could reach over the network and send credentials there.
    pub local: Option<String>,
}

/// Count the files a list names, `None` when it is empty or holds anything
/// else, such as a link. `windows` picks the form a local path takes.
#[must_use]
pub fn file_list(bytes: &[u8], windows: bool) -> Option<FileList> {
    if bytes.len() > URI_PAYLOAD_LIMIT {
        return None;
    }
    let mut entries = 0_u32;
    let mut local = None;
    for line in std::str::from_utf8(bytes)
        .ok()?
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        entries = entries.checked_add(1)?;
        local = match entry_place(line, windows)? {
            Place::Here(path) if entries == 1 => Some(path),
            _ => None,
        };
    }
    (entries > 0).then_some(FileList { entries, local })
}

/// Where a listed file is.
enum Place {
    Here(String),
    /// Not certainly on this computer.
    Elsewhere,
}

/// `None` when `line` names no file.
fn entry_place(line: &str, windows: bool) -> Option<Place> {
    let drive = |path: &str| {
        let b = path.as_bytes();
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
    };
    let uri = line
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"));
    let (host, path) = if uri {
        let rest = &line[5..];
        if !rest.starts_with('/') || rest.contains(['?', '#']) {
            return None;
        }
        match rest.strip_prefix("//") {
            Some(authority) => authority.split_at(authority.find('/')?),
            None => ("", rest),
        }
    } else if drive(line) || line.starts_with('/') || line.starts_with("\\\\") {
        ("", line)
    } else {
        return None;
    };
    let path = String::from_utf8(decode(path, uri).ok()?.0).ok()?;
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return Some(Place::Elsewhere);
    }
    let local = if windows {
        let path = match path.strip_prefix('/') {
            Some(rest) if uri => rest,
            _ => &path,
        };
        drive(path).then(|| path.to_string())
    } else {
        (path.starts_with('/') && !path.starts_with("//")).then_some(path)
    };
    Some(local.map_or(Place::Elsewhere, Place::Here))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_and_invalid_lists() {
        assert_eq!(basenames(b" # comment\r\nfile:///tmp/caf%C3%A9.txt\rfile://server/share/a%2Fb\nC:\\dir\\z.txt\n"), Ok("café.txt\na/b\nz.txt".into()));
        for invalid in [
            b"https://example/a".as_slice(),
            b"file:///bad%ZZ",
            b"file:///bad%FF",
            b"file:///dir/",
        ] {
            assert!(basenames(invalid).is_err());
        }
    }
    #[test]
    fn only_a_single_local_entry_has_a_path_to_look_at() {
        let local = |list: &str, windows| file_list(list.as_bytes(), windows).unwrap().local;
        for (list, path) in [
            ("file:///tmp/a%20b/", "/tmp/a b/"),
            ("FILE://LocalHost/tmp", "/tmp"),
            ("file:/tmp", "/tmp"),
            ("/tmp", "/tmp"),
        ] {
            assert_eq!(local(list, false).as_deref(), Some(path), "{list}");
        }
        for (list, path) in [
            ("file:///C:/dir", "C:/dir"),
            ("file://localhost/c:/", "c:/"),
            ("C:\\dir", "C:\\dir"),
        ] {
            assert_eq!(local(list, true).as_deref(), Some(path), "{list}");
        }
        for list in [
            "file://server/share",
            "file:////server/share",
            "file:///%2Fserver/share",
            "//server/share",
            "\\\\server\\share",
        ] {
            assert_eq!(local(list, false), None, "{list}");
            assert_eq!(local(list, true), None, "{list}");
        }
        for list in [
            "file://server/C:/dir",
            "file:///%5C%5Cserver%5Cshare",
            "file:///%5Cdir",
            "file:///dir",
        ] {
            assert_eq!(local(list, true), None, "{list}");
        }
        assert_eq!(
            file_list(b"#c\nfile:///a\r\nfile:///b\n", false),
            Some(FileList {
                entries: 2,
                local: None
            })
        );
        for list in [
            "",
            "# only",
            "https://example.org/",
            "file:///a\nmailto:x@y",
        ] {
            assert_eq!(file_list(list.as_bytes(), false), None, "{list}");
        }
    }

    #[test]
    fn basename_beyond_one_mebibyte() {
        let mut list = format!("#{}\nfile:///tmp/late%20name.txt", "a".repeat(1024 * 1024));
        assert_eq!(basenames(list.as_bytes()).unwrap(), "late name.txt");
        list.push_str("\nfile:///bad%ZZ");
        assert!(basenames(list.as_bytes()).is_err());
    }
}
