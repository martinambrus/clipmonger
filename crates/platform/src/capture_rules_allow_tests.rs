use super::*;

fn rule(app: &str, store: bool) -> ProgramRule {
    ProgramRule {
        app: app.into(),
        store,
        skip: Vec::new(),
        ignore_patterns: Vec::new(),
    }
}

#[test]
fn only_listed_programs_need_a_rule_of_their_own_in_every_window() {
    let rules = [rule("editor", true), rule("*", true)];
    assert_eq!(
        decide(&rules, true, &[vec!["Editor.desktop"]]).refusal,
        None
    );
    for windows in [
        vec![],
        vec![vec![]],
        vec![vec![""]],
        vec![vec!["other"]],
        vec![vec!["editor"], vec!["other"]],
        vec![vec!["editor"], vec![]],
    ] {
        let decision = decide(&rules, true, &windows);
        assert_eq!(decision.refusal, Some(Refusal::AllowList), "{windows:?}");
        assert!(!decision.named_refusal);
        assert_eq!(decide(&rules, false, &windows).refusal, None);
    }
    // A later rule of its own lists a program that "*" matches first.
    let star_first = [rule("*", true), rule("editor", true)];
    assert_eq!(decide(&star_first, true, &[vec!["editor"]]).refusal, None);
}
