//! The "Send feedback" link: a prefilled GitHub issue form.
//!
//! The form carries only the Clipmonger version, the operating system and,
//! on Linux, the desktop and session type. Nothing is sent from here: the
//! browser opens the form and the user decides whether to submit it.

use std::fmt::Write as _;

const NEW_ISSUE: &str = "https://github.com/martinambrus/clipmonger/issues/new";

/// The prefilled new-issue URL for `version` on this system.
#[must_use]
pub fn feedback_url(version: &str) -> String {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    build_url(
        version,
        std::env::consts::OS,
        std::env::consts::ARCH,
        &desktop,
        &session,
    )
}

fn build_url(version: &str, os: &str, arch: &str, desktop: &str, session: &str) -> String {
    let version = if version.is_empty() {
        "unknown"
    } else {
        version
    };
    let mut system = format!("{os} {arch}");
    if !desktop.is_empty() || !session.is_empty() {
        let parts: Vec<&str> = [desktop, session]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        let _ = write!(system, " ({})", parts.join(", "));
    }
    let body = format!(
        "**What happened, or what would you like?**\n\n\n\
         **What did you expect instead?**\n\n\n\
         ---\n\
         Clipmonger {version}\n\
         System: {system}\n"
    );
    format!(
        "{NEW_ISSUE}?title={}&body={}",
        encode("Feedback: "),
        encode(&body)
    )
}

/// Percent-encode `text` for a URL query value (RFC 3986 unreserved kept).
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{build_url, encode};

    #[test]
    fn encodes_reserved_and_non_ascii_bytes() {
        assert_eq!(encode("a b&c=d\n"), "a%20b%26c%3Dd%0A");
        assert_eq!(encode("é"), "%C3%A9");
        assert_eq!(encode("0.6.0-rc_1~x"), "0.6.0-rc_1~x");
    }

    #[test]
    fn url_carries_version_and_system_only() {
        let url = build_url("0.6.0", "linux", "x86_64", "GNOME", "wayland");
        assert!(url.starts_with(
            "https://github.com/martinambrus/clipmonger/issues/new?title=Feedback%3A%20&body="
        ));
        assert!(url.contains("Clipmonger%200.6.0"));
        assert!(url.contains("System%3A%20linux%20x86_64%20%28GNOME%2C%20wayland%29"));
        assert!(!url.contains(' ') && !url.contains('\n'));
    }

    #[test]
    fn url_without_desktop_or_version() {
        let url = build_url("", "windows", "x86_64", "", "");
        assert!(url.contains("Clipmonger%20unknown"));
        assert!(url.contains("System%3A%20windows%20x86_64%0A"));
    }
}
