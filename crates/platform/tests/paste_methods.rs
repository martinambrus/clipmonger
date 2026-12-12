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
        PasteMethod::None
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
fn unknown_method_is_rejected_and_resolver_keeps_native_default() {
    assert!("ctrl+x".parse::<PasteMethod>().is_err());
    for value in ["ctrl+v", "ctrl+shift+v", "shift+insert", "type", "none"] {
        assert_eq!(value.parse::<PasteMethod>().unwrap().as_str(), value);
    }
    assert_eq!(
        resolve_paste_method(&rules(&[("kitty", "invalid")]), &["kitty"]),
        if cfg!(target_os = "macos") {
            PasteMethod::CtrlV
        } else {
            PasteMethod::CtrlShiftV
        }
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

#[test]
fn global_delivery_and_native_terminal_policy_are_preserved() {
    use clipmonger_core::PasteDelivery::{ClipboardRestore, UnicodeInject};
    use clipmonger_platform::paste_policy::resolve_paste_delivery;
    let default = rules(&[("*", "ctrl+v")]);
    for macos in [false, true] {
        for table in [&default[..], &[][..]] {
            assert_eq!(
                resolve_paste_delivery(table, &["kitty"], UnicodeInject, macos).method,
                PasteMethod::Type
            );
            assert_eq!(
                resolve_paste_delivery(table, &["kitty"], ClipboardRestore, macos).method,
                if macos {
                    PasteMethod::CtrlV
                } else {
                    PasteMethod::CtrlShiftV
                }
            );
        }
        assert_eq!(
            resolve_paste_delivery(
                &rules(&[("kitty", "ctrl+v")]),
                &["kitty"],
                UnicodeInject,
                macos
            )
            .method,
            PasteMethod::CtrlV
        );
        assert_eq!(
            resolve_paste_delivery(&rules(&[("*", "none")]), &["kitty"], UnicodeInject, macos)
                .method,
            PasteMethod::None
        );
    }
}

#[test]
fn first_wildcard_and_canonical_methods_survive_extension_expansion() {
    use clipmonger_core::PasteDelivery::UnicodeInject;
    use clipmonger_platform::paste_policy::paste_delivery_rules;
    let table = rules(&[("*", "ctrl+v"), ("*", "none"), ("kitty", " Ctrl+Shift+V ")]);
    let expanded = paste_delivery_rules(&table, UnicodeInject, false);
    assert_eq!(expanded[0].chord, "ctrl+shift+v");
    assert_eq!(
        resolve_paste_method(&expanded, &["browser"]),
        PasteMethod::Type
    );
}
