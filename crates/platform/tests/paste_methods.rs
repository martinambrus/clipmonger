use clipmonger_core::config::PasteChord;
use clipmonger_platform::paste_policy::{resolve_paste_method, PasteMethod};

fn rules(entries: &[(&str, &str)]) -> Vec<PasteChord> {
    entries
        .iter()
        .map(|(app, chord)| PasteChord {
            app: (*app).into(),
            chord: (*chord).into(),
        })
        .collect()
}

#[test]
fn specific_rules_precede_terminals_and_wildcards_in_list_order() {
    let table = rules(&[("*", "none"), ("kitty", "shift+insert"), ("kitty", "type")]);
    assert_eq!(
        resolve_paste_method(&table, &["Kitty.desktop"]),
        PasteMethod::ShiftInsert
    );
    assert_eq!(
        resolve_paste_method(&table, &["konsole"]),
        PasteMethod::CtrlShiftV
    );
    assert_eq!(
        resolve_paste_method(&table, &["browser"]),
        PasteMethod::None
    );
    assert_eq!(resolve_paste_method(&[], &["browser"]), PasteMethod::CtrlV);
}

#[test]
fn every_identity_counts_and_exe_suffix_is_ignored() {
    let table = rules(&[("CMD", "none"), ("org.demo.Editor", "type")]);
    assert_eq!(
        resolve_paste_method(&table, &["cmd.EXE"]),
        PasteMethod::None
    );
    assert_eq!(
        resolve_paste_method(&table, &["binary", "ORG.DEMO.EDITOR.desktop"]),
        PasteMethod::Type
    );
    assert_eq!(
        resolve_paste_method(&rules(&[("editor.exe", "shift+insert")]), &["EDITOR"]),
        PasteMethod::ShiftInsert
    );
}

#[test]
fn unknown_method_is_rejected_and_resolver_uses_safe_entry_default() {
    assert!("ctrl+x".parse::<PasteMethod>().is_err());
    for value in ["ctrl+v", "ctrl+shift+v", "shift+insert", "type", "none"] {
        assert_eq!(value.parse::<PasteMethod>().unwrap().as_str(), value);
    }
    assert_eq!(
        resolve_paste_method(&rules(&[("kitty", "invalid")]), &["kitty"]),
        PasteMethod::CtrlV
    );
}

#[test]
fn empty_program_rows_do_not_match_missing_window_identities() {
    assert_eq!(
        resolve_paste_method(&rules(&[("", "none"), ("*", "shift+insert")]), &[""]),
        PasteMethod::ShiftInsert
    );
}

#[test]
fn rule_order_precedes_identity_order_and_first_wildcard_wins() {
    assert_eq!(
        resolve_paste_method(
            &rules(&[("class", "none"), ("binary", "type")]),
            &["binary", "class"]
        ),
        PasteMethod::None
    );
    assert_eq!(
        resolve_paste_method(&rules(&[("*", "none"), ("*", "type")]), &[]),
        PasteMethod::None
    );
}

#[test]
fn application_matching_handles_unicode_case() {
    assert_eq!(
        resolve_paste_method(&rules(&[("Éditeur", "none")]), &["éditeur.DESKTOP"]),
        PasteMethod::None
    );
}
