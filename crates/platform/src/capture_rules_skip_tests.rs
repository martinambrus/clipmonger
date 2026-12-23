use super::*;

fn rule(app: &str, skip: &[&'static str], patterns: &[&str]) -> ProgramRule {
    ProgramRule {
        app: app.into(),
        store: true,
        skip: skip.to_vec(),
        ignore_patterns: patterns.iter().map(|p| (*p).to_string()).collect(),
    }
}

#[test]
fn skipped_classes_and_patterns_add_up_over_the_windows() {
    let rules = [
        rule("a", &["html"], &["one"]),
        rule("b", &["image", "html"], &["two"]),
        rule("*", &["files"], &[]),
    ];
    let decision = decide(&rules, false, &[vec!["a"], vec!["b"]]);
    assert_eq!(decision.skip, ["html", "image"]);
    assert_eq!(decision.patterns, [["one"], ["two"]]);
    assert!(decision.named_skip);
    for (mime, skipped) in [
        ("text/html", true),
        ("text/html;charset=utf-8", true),
        ("image/png", true),
        ("text/plain", false),
        ("text/uri-list", false),
        ("x-os/CF_DIB", false),
    ] {
        assert_eq!(decision.skips(mime), skipped, "{mime}");
    }
    let unknown = decide(&rules, false, &[vec![]]);
    assert_eq!(unknown.skip, ["files"]);
    assert!(!unknown.named_skip);
}
