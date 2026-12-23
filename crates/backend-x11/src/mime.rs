//! X11 atom/MIME map (pure, no X connection).
//!
//! Canonical mapping is the seg-03 §2 X11 column; anything without a
//! canonical row passes through as `x-os/<atom-name>`.

use clipmonger_platform::types::{Error, Result};

/// Map a canonical MIME name to its X11 target atom name.
#[must_use]
pub fn canonical_to_x11(canonical: &str) -> Option<&'static str> {
    match canonical {
        "text/plain;charset=utf-8" => Some("UTF8_STRING"),
        "text/plain" => Some("STRING"),
        "text/html" => Some("text/html"),
        "text/rtf" => Some("text/rtf"),
        "image/png" => Some("image/png"),
        "text/uri-list" => Some("text/uri-list"),
        _ => None,
    }
}

/// Map an X11 target atom name to its canonical MIME name.
///
/// Known atoms map to their canonical row; `x-os/<name>` names map to
/// themselves; any other atom becomes the passthrough `x-os/<name>`.
#[must_use]
pub fn x11_to_canonical(name: &str) -> Option<String> {
    match name {
        "UTF8_STRING" => Some("text/plain;charset=utf-8".to_string()),
        "STRING" | "TEXT" => Some("text/plain".to_string()),
        "text/html" => Some("text/html".to_string()),
        "text/rtf" => Some("text/rtf".to_string()),
        "image/png" => Some("image/png".to_string()),
        "text/uri-list" => Some("text/uri-list".to_string()),
        _ if name.starts_with("x-os/") => Some(name.to_string()),
        _ => Some(format!("x-os/{name}")),
    }
}

/// Bytes read as `canonical`, with text made UTF-8. `STRING`, read as
/// `text/plain`, is Latin-1, though many programs send UTF-8 as `STRING`:
/// bytes that are already UTF-8 are kept.
///
/// # Errors
///
/// [`Error::ReadLimit`] when the UTF-8 form is longer than `max_bytes`.
pub fn text_from_x11(canonical: &str, bytes: Vec<u8>, max_bytes: u64) -> Result<Vec<u8>> {
    if canonical != "text/plain" || std::str::from_utf8(&bytes).is_ok() {
        return Ok(bytes);
    }
    let text: String = bytes.into_iter().map(char::from).collect();
    if text.len() as u64 > max_bytes {
        return Err(Error::ReadLimit("X11 selection over cap".to_string()));
    }
    Ok(text.into_bytes())
}

/// Canonical names of the formats behind an owner's target list, without
/// repeats. `TEXT` is an alias that owners (we included) offer next to a real
/// text target, so on its own it would add a second, plain-text format.
#[must_use]
pub fn offered_mimes(targets: &[String]) -> Vec<String> {
    let has_text = targets
        .iter()
        .any(|name| name == "UTF8_STRING" || name == "STRING");
    let mut out = Vec::new();
    for name in targets {
        if is_meta_target(name) || (name == "TEXT" && has_text) {
            continue;
        }
        if let Some(canonical) = x11_to_canonical(name) {
            if !out.contains(&canonical) {
                out.push(canonical);
            }
        }
    }
    out
}

/// Targets that describe or act on a selection instead of carrying its data.
/// Converting one for its bytes is wrong: `DELETE` makes the owner delete
/// the selected data.
#[must_use]
pub fn is_meta_target(name: &str) -> bool {
    matches!(
        name,
        "TARGETS"
            | "TIMESTAMP"
            | "MULTIPLE"
            | "SAVE_TARGETS"
            | "DELETE"
            | "INSERT_SELECTION"
            | "INSERT_PROPERTY"
    )
}

/// Resolve bytes served for a target, including the advertised text alias.
#[must_use]
pub fn served_target<'a>(
    name: &str,
    payloads: &'a [(String, Vec<u8>)],
) -> Option<(&'a str, &'a [u8])> {
    let canonical = x11_to_canonical(name)?;
    // A raw MIME without a canonical row is stored under its own name.
    let exact = payloads
        .iter()
        .find(|(mime, _)| *mime == canonical)
        .or_else(|| payloads.iter().find(|(mime, _)| mime == name));
    let entry = exact.or_else(|| {
        matches!(name, "STRING" | "TEXT")
            .then(|| {
                payloads
                    .iter()
                    .find(|(mime, _)| mime == "text/plain;charset=utf-8")
            })
            .flatten()
    })?;
    Some((entry.0.as_str(), entry.1.as_slice()))
}

/// Report whether `name` is a passthrough target (served/stored as
/// `x-os/*`, never mapped to a canonical row).
#[must_use]
pub fn is_passthrough_target(name: &str) -> bool {
    if name.starts_with("x-os/") {
        return true;
    }
    !matches!(
        name,
        "TARGETS"
            | "TIMESTAMP"
            | "UTF8_STRING"
            | "STRING"
            | "TEXT"
            | "text/html"
            | "text/rtf"
            | "image/png"
            | "text/uri-list"
    )
}

/// Build the `TARGETS` reply for canonical MIME payloads: `TARGETS` and
/// `TIMESTAMP` first, then the mapped atoms in input order (deduped), plus
/// legacy `TEXT` whenever a text mapping is present.
#[must_use]
pub fn targets_for(canonical_mimes: &[String]) -> Vec<String> {
    let mut out = vec!["TARGETS".to_string(), "TIMESTAMP".to_string()];
    let mut has_text = false;
    for mime in canonical_mimes {
        let atom = canonical_to_x11(mime)
            .unwrap_or_else(|| mime.strip_prefix("x-os/").unwrap_or(mime))
            .to_string();
        if is_meta_target(&atom) {
            continue;
        }
        if atom == "UTF8_STRING" || atom == "STRING" || atom == "TEXT" {
            has_text = true;
        }
        if !out.contains(&atom) {
            out.push(atom);
        }
    }
    if has_text && !out.contains(&"TEXT".to_string()) {
        out.push("TEXT".to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_utf8_roundtrip() {
        assert_eq!(
            canonical_to_x11("text/plain;charset=utf-8"),
            Some("UTF8_STRING")
        );
        assert_eq!(
            x11_to_canonical("UTF8_STRING"),
            Some("text/plain;charset=utf-8".to_string())
        );
    }

    #[test]
    fn string_does_not_map_to_utf8() {
        assert_eq!(canonical_to_x11("text/plain"), Some("STRING"));
        assert_eq!(x11_to_canonical("STRING"), Some("text/plain".to_string()));
        assert_ne!(
            x11_to_canonical("STRING"),
            Some("text/plain;charset=utf-8".to_string())
        );
    }

    #[test]
    fn rich_and_files_roundtrip() {
        for (canonical, atom) in [
            ("text/html", "text/html"),
            ("text/rtf", "text/rtf"),
            ("image/png", "image/png"),
            ("text/uri-list", "text/uri-list"),
        ] {
            assert_eq!(canonical_to_x11(canonical), Some(atom));
            assert_eq!(x11_to_canonical(atom), Some(canonical.to_string()));
        }
    }

    #[test]
    fn unknown_canonical_has_no_mapping() {
        assert_eq!(canonical_to_x11("application/x-foo"), None);
    }

    #[test]
    fn unknown_atom_is_passthrough_both_ways() {
        assert_eq!(x11_to_canonical("FooBar"), Some("x-os/FooBar".to_string()));
        assert_eq!(
            x11_to_canonical("x-os/FooBar"),
            Some("x-os/FooBar".to_string())
        );
        assert!(is_passthrough_target("FooBar"));
        assert!(is_passthrough_target("x-os/FooBar"));
    }

    #[test]
    fn known_targets_are_not_passthrough() {
        for name in [
            "TARGETS",
            "TIMESTAMP",
            "UTF8_STRING",
            "STRING",
            "TEXT",
            "text/html",
            "text/rtf",
            "image/png",
            "text/uri-list",
        ] {
            assert!(!is_passthrough_target(name), "{name}");
        }
    }

    #[test]
    fn targets_list_shape() {
        let targets = targets_for(
            &["text/plain;charset=utf-8", "image/png", "text/uri-list"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            targets,
            vec![
                "TARGETS",
                "TIMESTAMP",
                "UTF8_STRING",
                "image/png",
                "text/uri-list",
                "TEXT"
            ]
        );
    }

    #[test]
    fn empty_payload_has_no_targets() {
        assert_eq!(targets_for(&[]), vec!["TARGETS", "TIMESTAMP"]);
    }

    #[test]
    fn the_text_alias_adds_no_format_next_to_a_real_text_target() {
        let names = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            offered_mimes(&names(&["TARGETS", "TIMESTAMP", "UTF8_STRING", "TEXT"])),
            ["text/plain;charset=utf-8"]
        );
        assert_eq!(
            offered_mimes(&names(&["TEXT", "STRING", "FooBar"])),
            ["text/plain", "x-os/FooBar"]
        );
        assert_eq!(offered_mimes(&names(&["TEXT"])), ["text/plain"]);
    }

    #[test]
    fn a_meta_target_is_not_a_format() {
        let targets = [
            "TARGETS",
            "TIMESTAMP",
            "MULTIPLE",
            "SAVE_TARGETS",
            "DELETE",
            "INSERT_SELECTION",
            "INSERT_PROPERTY",
            "UTF8_STRING",
        ]
        .map(String::from);
        assert_eq!(offered_mimes(&targets), ["text/plain;charset=utf-8"]);
    }

    #[test]
    fn targets_dedup_and_passthrough() {
        let targets = targets_for(
            &["text/plain", "text/plain", "application/x-foo"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            targets,
            vec![
                "TARGETS",
                "TIMESTAMP",
                "STRING",
                "application/x-foo",
                "TEXT"
            ]
        );
    }

    #[test]
    fn passthrough_payloads_are_offered_and_served_under_their_native_name() {
        let payloads: Vec<(String, Vec<u8>)> = vec![
            ("x-os/FooBar".into(), b"atom".to_vec()),
            ("application/x-foo".into(), b"raw".to_vec()),
        ];
        let mimes: Vec<String> = payloads.iter().map(|(mime, _)| mime.clone()).collect();
        let offered = targets_for(&mimes);
        assert_eq!(
            offered,
            ["TARGETS", "TIMESTAMP", "FooBar", "application/x-foo"]
        );
        for (name, bytes) in [("FooBar", &b"atom"[..]), ("application/x-foo", &b"raw"[..])] {
            assert_eq!(served_target(name, &payloads).map(|(_, b)| b), Some(bytes));
        }
    }

    #[test]
    fn a_payload_never_advertises_a_meta_target() {
        let mimes = [
            "x-os/SAVE_TARGETS",
            "x-os/DELETE",
            "MULTIPLE",
            "x-os/TARGETS",
        ]
        .map(String::from);
        assert_eq!(targets_for(&mimes), ["TARGETS", "TIMESTAMP"]);
    }
}
