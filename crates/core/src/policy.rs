//! History policy: dedupe, retention, oversize stubs (D-F3/F9/F10).

use uuid::Uuid;

/// Inline threshold per payload: 256 KiB (D-F3, KiB = 1024).
pub const INLINE_THRESHOLD_BYTES: u64 = 256 * 1024;

/// Payload storage class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageClass {
    Inline,
    External,
}

/// Classify one payload by byte length.
#[must_use]
pub fn storage_class(len_bytes: u64) -> StorageClass {
    if len_bytes <= INLINE_THRESHOLD_BYTES {
        StorageClass::Inline
    } else {
        StorageClass::External
    }
}

/// True when a capture needs a metadata-only stub (user-visible
/// "too large" state, not silent loss) instead of stored payloads.
#[must_use]
pub fn needs_stub(largest_payload_bytes: u64, max_bytes: u64) -> bool {
    largest_payload_bytes > max_bytes
}

mod blank;

/// Whether a copy has blank plain text and only visually blank rich-text
/// alternatives. Unknown formats, malformed markup and undecodable text are
/// kept rather than risking the loss of content.
#[must_use]
pub fn should_drop_blank(enabled: bool, payloads: &[(String, Vec<u8>)]) -> bool {
    enabled && blank::capture(payloads)
}

/// Retention caps (mirrors `HistoryConfig`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Max live clips kept (pinned exempt).
    pub max_items: u64,
    /// Max logical bytes kept (pinned exempt from deletion).
    pub max_store_bytes: u64,
    /// Max clip age in days (0 = off).
    pub max_age_days: u64,
}

/// Minimal candidate view for the dedupe window scan.
pub struct DedupeCandidate {
    pub id: Uuid,
    pub content_hash: String,
    pub removed: bool,
    pub last_used_ms: i64,
}

/// Find the dedupe hit (D-F10): scan the last `window` non-removed clips
/// ordered by `last_used_ms` descending; the caller updates only
/// `last_used_ms` (move-to-top) on hit.
#[must_use]
pub fn find_dedupe(candidates: &[DedupeCandidate], hash: &str, window: usize) -> Option<Uuid> {
    let mut live: Vec<&DedupeCandidate> = candidates.iter().filter(|c| !c.removed).collect();
    live.sort_by_key(|a| std::cmp::Reverse(a.last_used_ms));
    live.into_iter()
        .take(window)
        .find(|c| c.content_hash == hash)
        .map(|c| c.id)
}

/// Effective retention caps after `privacy.strict` halving (D-F9):
/// floor division; `max_age_days == 0` (off) stays off.
#[must_use]
pub fn effective_limits(
    max_items: u64,
    max_store_bytes: u64,
    max_age_days: u64,
    strict: bool,
) -> (u64, u64, u64) {
    if !strict {
        return (max_items, max_store_bytes, max_age_days);
    }
    let age = if max_age_days == 0 {
        0
    } else {
        max_age_days / 2
    };
    (max_items / 2, max_store_bytes / 2, age)
}

/// Pinned clips and permanents are exempt from retention purges.
#[must_use]
pub fn retention_exempt(pinned: bool) -> bool {
    pinned
}

#[cfg(test)]
mod drop_blank_tests {
    #[test]
    fn drop_blank_browser_and_office_wrappers() {
        for (mime, rich) in [
            ("text/html", "<meta charset=\"utf-8\"><span> </span>"),
            (
                "text/html;charset=utf-8",
                "&nbsp;&#160;&#xa0;&#xA0;&#32;&#9;&#10;",
            ),
            (
                "text/html",
                "<!-- img --><STYLE>body { color: red }</STYLE><script>alert(1)</script><p>\t</p>",
            ),
            ("text/html", "<span title=\"a > b\"> </span>"),
            ("text/rtf", r"{\rtf1\ansi \par}"),
            (
                "application/rtf",
                r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}{\colortbl;\red0\green0\blue0;}\f0\fs24 \par}",
            ),
        ] {
            for plain in [
                "text/plain",
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "STRING",
                "TEXT",
            ] {
                let payloads = [
                    (plain.into(), b" ".to_vec()),
                    (mime.into(), rich.as_bytes().to_vec()),
                ];
                assert!(
                    super::should_drop_blank(true, &payloads),
                    "{plain}: {mime}: {rich}"
                );
                assert!(!super::should_drop_blank(false, &payloads));
            }
        }
    }

    #[test]
    fn drop_blank_keeps_rich_content_and_uncertain_formats() {
        for (mime, rich) in [
            ("text/html", "<img src=\"x.png\">"),
            ("text/html", "<SVG></SVG>"),
            ("text/html", "<picture></picture>"),
            ("text/html", "<video></video>"),
            ("text/html", "<audio></audio>"),
            ("text/html", "<canvas></canvas>"),
            ("text/html", "<object></object>"),
            ("text/html", "<embed>"),
            ("text/html", "<iframe></iframe>"),
            ("text/html", "<input>"),
            ("text/html", "<HR>"),
            ("text/html", "<math></math>"),
            ("text/html", "<span>&amp;</span>"),
            ("text/html", "<span>&unknown;</span>"),
            ("text/html", "<span>visible</span>"),
            ("text/html", "<!-- unfinished"),
            ("text/html", "<script>unfinished"),
            ("text/rtf", r"{\rtf1{\pict 0011}}"),
            ("application/rtf", r"{\rtf1{\object }}"),
            ("text/rtf", r"{\rtf1{\shp }}"),
            ("text/rtf", r"{\rtf1\emdash}"),
            ("text/rtf", r"{\rtf1\'78}"),
            ("text/rtf", r"{\rtf1\u120?}"),
            ("text/rtf", r"{\rtf1\unknown}"),
            ("text/rtf", r"{\rtf1\par"),
            ("text/rtf", r"{\rtf1{\*\unknown visible}}"),
            ("text/x-unknown", " "),
            ("text/uri-list", " "),
            ("application/octet-stream", " "),
        ] {
            let payloads = [
                ("text/plain".into(), b" ".to_vec()),
                (mime.into(), rich.as_bytes().to_vec()),
            ];
            assert!(!super::should_drop_blank(true, &payloads), "{mime}: {rich}");
        }
        for mime in ["text/html", "text/rtf", "text/x-unknown"] {
            assert!(
                !super::should_drop_blank(true, &[(mime.into(), b" ".to_vec())]),
                "plain text required: {mime}"
            );
        }
        assert!(!super::should_drop_blank(
            true,
            &[
                ("text/plain".into(), b" ".to_vec()),
                ("text/plain;charset=utf-8".into(), b"x".to_vec()),
            ]
        ));
    }

    #[test]
    fn drop_blank_keeps_invalid_numeric_html_entities() {
        for html in ["&#+32;", "&#x+20;", "&#;", "&#x;", "&#-32;"] {
            assert!(
                !super::should_drop_blank(
                    true,
                    &[
                        ("text/plain".into(), b" ".to_vec()),
                        ("text/html".into(), html.as_bytes().to_vec()),
                    ]
                ),
                "{html}"
            );
        }
    }

    #[test]
    fn drop_blank_keeps_literal_html_angle_brackets() {
        for html in ["<32>", "<->", "<:>"] {
            assert!(
                !super::should_drop_blank(
                    true,
                    &[
                        ("text/plain".into(), b" ".to_vec()),
                        ("text/html".into(), html.as_bytes().to_vec()),
                    ]
                ),
                "{html}"
            );
        }
    }

    #[test]
    fn drop_blank_keeps_uncertain_rtf_encoding() {
        assert!(!super::should_drop_blank(
            true,
            &[
                ("text/plain".into(), b" ".to_vec()),
                (
                    "text/rtf".into(),
                    "{\\rtf1\\ansi \u{a0}}".as_bytes().to_vec()
                ),
            ]
        ));
    }

    #[test]
    fn drop_blank_payload_matrix() {
        assert!('\u{a0}'.is_whitespace());
        for text in [
            "   ",
            "\t\n",
            "\u{a0}",
            "",
            "\u{200b}",
            "\u{feff}",
            "\u{2003}\u{2028}",
        ] {
            let payloads = [("text/plain;charset=utf-8".into(), text.as_bytes().to_vec())];
            assert!(super::should_drop_blank(true, &payloads), "{text:?}");
            assert!(!super::should_drop_blank(false, &payloads), "{text:?}");
        }
        assert!(!super::should_drop_blank(
            true,
            &[("text/plain".into(), b" x ".to_vec())]
        ));
        assert!(!super::should_drop_blank(true, &[]));
        for mime in [
            "image/png",
            "text/uri-list",
            "text/uri-list;charset=utf-8",
            "application/octet-stream",
        ] {
            assert!(
                !super::should_drop_blank(
                    true,
                    &[
                        ("text/plain".into(), b" ".to_vec()),
                        (mime.into(), b" ".to_vec()),
                    ]
                ),
                "{mime}"
            );
        }
        assert!(super::should_drop_blank(
            true,
            &[
                ("text/plain".into(), b" ".to_vec()),
                ("text/html".into(), b"\t".to_vec()),
            ]
        ));
        assert!(!super::should_drop_blank(
            true,
            &[
                ("text/plain".into(), b" ".to_vec()),
                ("text/html".into(), b"<b>x</b>".to_vec()),
            ]
        ));
        assert!(!super::should_drop_blank(
            true,
            &[("text/plain".into(), vec![0xff])]
        ));
    }
}
