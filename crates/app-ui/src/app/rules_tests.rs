//! Settings > Privacy > Rules per program, driven headlessly.
use serde_json::json;

use super::rules_test_rig::Window;

fn two_rules() -> Window {
    Window::privacy(json!({"rules": [
        {"app": "alpha", "store": false},
        {"app": "beta", "skip": ["html"]},
    ]}))
}

#[test]
fn move_up_and_down_swap_rows() {
    let window = two_rules();
    window.click("Move down", 0);
    assert_eq!(
        window.staged_rules(),
        Some(json!([
            {"app": "beta", "skip": ["html"]},
            {"app": "alpha", "store": false},
        ]))
    );
    window.click("Move up", 1);
    assert_eq!(window.dirty(), Vec::<String>::new());
}

#[test]
fn a_malformed_row_survives_apply_and_is_marked() {
    let broken = json!({"app": "bad", "store": "sometimes", "note": "mine", "skip": "video"});
    let nameless = json!({"store": false});
    let junk = json!("not a table");
    let window = Window::privacy(json!({"rules": [
        broken, nameless, junk, {"app": "beta", "color": "red"},
    ]}));
    assert!(window.shows("Broken rule, kept in the file as written. Check: .store, .skip"));
    assert!(window.shows("This rule has no program name, so it is ignored."));
    assert!(window.shows("This entry is not a rule, so it is ignored."));
    // Only the last rule is edited.
    window.click("RTF", 2);
    let edited = json!([
        broken, nameless, junk, {"app": "beta", "color": "red", "skip": ["rtf"]},
    ]);
    assert_eq!(window.apply(), vec![("privacy.rules".to_string(), edited)]);
}

#[test]
fn editing_a_broken_rule_keeps_what_was_not_touched() {
    let window = Window::privacy(json!({"rules": [{
        "app": "bad", "store": "sometimes", "note": "mine",
        "skip": ["video", "html"], "ignore_patterns": [7, "a"],
    }]}));
    window.click("HTML", 0);
    window.click("Pictures", 0);
    assert_eq!(
        window.staged_rules(),
        Some(json!([{
            "app": "bad", "store": "sometimes", "note": "mine",
            "skip": ["video", "image"], "ignore_patterns": [7, "a"],
        }]))
    );
}

#[test]
fn an_untouched_list_stages_nothing() {
    let window = Window::privacy(json!({"rules": [
        {"app": "bad", "store": 3, "skip": "video", "ignore_patterns": "("},
        {"nonsense": true},
    ]}));
    assert!(window.shows("Rules per program"));
    assert!(window.shows("Move down"));
    assert_eq!(window.dirty(), Vec::<String>::new());
    assert_eq!(window.state.lock().unwrap().field_errors.len(), 0);
}

#[test]
fn adding_and_removing_a_rule_without_saved_rules_leaves_nothing_to_apply() {
    let window = Window::privacy(json!({}));
    assert!(window.shows("Rules are checked from top to bottom"));
    window.click("Add rule", 0);
    assert!(window.shows("Enter a program name or * before saving."));
    assert_eq!(window.dirty(), Vec::<String>::new());
    window.click("Program name, or * for every program", 0);
    window.type_text("gedit");
    assert_eq!(window.staged_rules(), Some(json!([{"app": "gedit"}])));
    window.click("Store nothing", 0);
    assert_eq!(
        window.staged_rules(),
        Some(json!([{"app": "gedit", "store": false}]))
    );
    window.click("Remove", 0);
    assert_eq!(window.dirty(), Vec::<String>::new());
}

#[test]
fn an_invalid_pattern_is_refused_and_the_typed_text_stays() {
    let window = Window::privacy(json!({"rules": [{"app": "alpha", "ignore_patterns": ["ab"]}]}));
    window.click("ab", 0);
    window.type_text("(");
    assert_eq!(window.dirty(), Vec::<String>::new());
    assert!(window.shows(crate::strings::text("config.invalid_pattern")));
    assert!(window
        .texts()
        .iter()
        .any(|text| text.contains('(') && text.replace('(', "") == "ab"));
}

#[test]
fn revert_restores_the_saved_rules() {
    let window = two_rules();
    window.click("Remove", 0);
    assert!(!window.shows("alpha"));
    window.click("Revert", 0);
    assert!(window.shows("alpha"));
    assert_eq!(window.dirty(), Vec::<String>::new());
}

#[test]
fn the_only_listed_switch_writes_its_key() {
    let window = Window::privacy(json!({"only_listed_programs": false}));
    assert!(window.shows(
        "Programs without a rule of their own, and copies whose program is unknown, are not stored."
    ));
    window.click("Store copies only from listed programs", 0);
    assert_eq!(
        window.apply(),
        vec![("privacy.only_listed_programs".to_string(), json!(true))]
    );
}

const UNKNOWN: &str = "This desktop does not tell Clipmonger which program copied: rules for a program and the ignore list cannot apply. Rules for * still apply.";
const NOTHING: &str = "Only listed programs are stored, so no copy is stored here.";

/// The Privacy tab after the service answered `status`.
fn after_status(status: Option<serde_json::Value>, only_listed: bool) -> Window {
    let (cmds, _sent) = std::sync::mpsc::channel();
    let (_events_tx, events) = std::sync::mpsc::channel();
    let mut app = super::PopupApp::new(super::AppParts {
        profile: "status-rig".into(),
        cmds,
        events,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: false,
        status_period: super::STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    app.on_bridge(super::UiEvent::Config(
        json!({"config": {"privacy": {"only_listed_programs": only_listed}}}),
    ));
    if let Some(status) = status {
        app.on_bridge(super::UiEvent::Status(status));
    }
    app.config().lock().unwrap().tab = "Privacy".into();
    Window::over(std::sync::Arc::clone(app.config()))
}

#[test]
fn the_unknown_program_note_follows_the_status() {
    let unknown = after_status(Some(json!({"capture_program": false})), false);
    assert!(unknown.shows(UNKNOWN));
    assert!(!unknown.shows(NOTHING));
    let listed = after_status(Some(json!({"capture_program": false})), true);
    assert!(listed.shows(UNKNOWN));
    assert!(listed.shows(NOTHING));
    for status in [
        Some(json!({"capture_program": true})),
        Some(json!({})),
        None,
    ] {
        let window = after_status(status.clone(), true);
        assert!(window.shows("Rules per program"));
        assert!(!window.shows(UNKNOWN), "{status:?}");
        assert!(!window.shows(NOTHING), "{status:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_unlisted_types_checkbox_writes_its_key() {
    let window = Window::privacy(json!({"skip_unlisted_types": false}));
    assert!(window.shows(
        "GNOME sometimes does not say what kind of data was copied, so it could be a password marked as private. Skipping such copies is safer."
    ));
    window.click("Skip copies whose type GNOME doesn't report", 0);
    assert_eq!(
        window.apply(),
        vec![("privacy.skip_unlisted_types".to_string(), json!(true))]
    );
}

#[test]
fn a_yes_or_no_setting_is_named_once() {
    let window = Window::privacy(json!({}));
    let label = crate::strings::text("config.privacy_strict");
    let texts = window.texts();
    assert_eq!(
        texts.iter().filter(|text| *text == label).count(),
        1,
        "{texts:#?}"
    );
}
