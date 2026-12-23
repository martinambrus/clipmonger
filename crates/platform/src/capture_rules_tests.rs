use super::*;

fn rule(app: &str, store: bool) -> ProgramRule {
    ProgramRule {
        app: app.into(),
        store,
        skip: Vec::new(),
        ignore_patterns: Vec::new(),
    }
}

fn one(rules: &[ProgramRule], id: &str) -> CaptureDecision {
    decide(rules, false, &[vec![id]])
}

#[test]
fn programs_match_like_the_paste_table() {
    let rules = [rule("keepass", false)];
    for id in [
        "KeePass.desktop",
        "KEEPASS.EXE",
        r"C:\Program Files\KeePass\KeePass.exe",
    ] {
        assert_eq!(one(&rules, id).refusal, Some(Refusal::Rule), "{id}");
    }
    for id in ["keepass2", "org.keepass", "/usr/bin/keepass", "", " "] {
        assert_eq!(one(&rules, id).refusal, None, "{id}");
    }
    let full = [rule(r"C:\tools\KeePass.exe", false)];
    assert_eq!(
        one(&full, r"c:\Tools\keepass.EXE").refusal,
        Some(Refusal::Rule)
    );
    assert_eq!(one(&full, r"D:\KeePass.exe").refusal, None);
    let unicode = [rule("Zámek", false)];
    assert_eq!(one(&unicode, "zámek.desktop").refusal, Some(Refusal::Rule));
}

#[test]
fn the_first_matching_rule_wins_and_star_keeps_its_place() {
    let allow_first = [rule("editor", true), rule("*", false)];
    assert_eq!(one(&allow_first, "editor").refusal, None);
    assert_eq!(one(&allow_first, "other").refusal, Some(Refusal::Rule));
    assert!(!one(&allow_first, "other").named_refusal);
    let star_first = [rule("*", false), rule("editor", true)];
    assert_eq!(one(&star_first, "editor").refusal, Some(Refusal::Rule));
    assert!(!one(&star_first, "editor").named_refusal);
    let named = [rule("editor", false), rule("editor", true)];
    assert_eq!(one(&named, "editor").refusal, Some(Refusal::Rule));
    assert!(one(&named, "editor").named_refusal);
}

#[test]
fn an_unknown_program_matches_only_star() {
    let named = [rule("editor", false)];
    for windows in [vec![], vec![vec![]]] {
        assert_eq!(decide(&named, false, &windows).refusal, None);
        assert_eq!(
            decide(&[rule("*", false)], false, &windows).refusal,
            Some(Refusal::Rule)
        );
    }
}

#[test]
fn any_of_two_windows_can_refuse() {
    // A rule that stores the first window's copies must not hide the second.
    let rules = [rule("editor", true), rule("vault", false)];
    let windows = [vec!["editor"], vec!["vault"]];
    let decision = decide(&rules, false, &windows);
    assert_eq!(decision.refusal, Some(Refusal::Rule));
    assert!(decision.named_refusal);
}
