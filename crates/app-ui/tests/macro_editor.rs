//! The permanent editor's model: macros, hidden groups and reordering.

use clipmonger_app_ui::ipc_bridge::{method_for, params_for, UiCmd};
use clipmonger_app_ui::macro_editor::{self, EditorState};
use clipmonger_app_ui::permanents::PermanentsVm;
use clipmonger_app_ui::tray_logic::permanents_menu;
use clipmonger_app_ui::{macro_text, strings};
use clipmonger_core::model::PermanentKind;
use serde_json::{json, Value};
use uuid::Uuid;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn clip(n: u128, group: &str, name: &str, kind: &str) -> Value {
    json!({
        "id": id(n).to_string(), "group": group, "name": name, "hotkey": null,
        "kind": kind, "body": "needle", "js": null,
        "rev": { "wall_ms": 1, "dev": "d", "ctr": 0 },
        "run_in_shell": kind == "Macro"
    })
}

fn list() -> Value {
    json!({"permanents": [
        clip(1, "Work", "Plain", "Paste"),
        clip(2, "Work", "Robot", "Macro"),
        clip(3, "Hidden", "Secret", "Paste"),
    ]})
}

fn groups() -> Value {
    json!({"groups": [
        {"name": "Work", "system": false, "count": 2},
        {"name": "Hidden", "system": true, "count": 1}
    ]})
}

fn loaded() -> PermanentsVm {
    let mut vm = PermanentsVm::new();
    assert!(vm.apply_groups(&groups()));
    assert!(vm.apply_list(&list()));
    vm
}

#[test]
fn the_draft_keeps_kind_and_shell_through_save() {
    let mut vm = loaded();
    vm.begin_edit(id(2));
    let draft = vm.draft.as_ref().unwrap();
    assert_eq!(draft.kind, PermanentKind::Macro);
    assert!(draft.run_in_shell);
    let params = vm.validate_draft().unwrap();
    assert_eq!(params.kind, Some(PermanentKind::Macro));
    assert!(params.run_in_shell);
    let saved = vm.updated_clip(id(2), params).unwrap();
    assert_eq!(saved.kind, PermanentKind::Macro);
    assert!(saved.run_in_shell);

    // Turned into a paste clip it loses the shell tick.
    vm.draft.as_mut().unwrap().kind = PermanentKind::Paste;
    let params = vm.validate_draft().unwrap();
    assert_eq!((params.kind, params.run_in_shell), (None, false));
    let saved = vm.updated_clip(id(2), params).unwrap();
    assert_eq!(saved.kind, PermanentKind::Paste);
    assert!(!saved.run_in_shell);
}

#[test]
fn a_hidden_group_is_the_editors_alone() {
    let mut vm = loaded();
    assert_eq!(vm.group_names(), ["Work"]);
    vm.select_editor_group("Hidden");
    assert_eq!(vm.editor_group().unwrap().name, "Hidden");
    assert_eq!(vm.editor_selected(), Some(id(3)));
    vm.begin_new();
    assert_eq!(vm.draft.as_ref().unwrap().group, "Hidden");

    // The popup's selection and lists are untouched.
    assert_eq!(vm.active_group, 0);
    assert_eq!(vm.activate_selected(), Some(id(1)));
    assert!(vm.clip_groups().iter().all(|g| g.name != "Hidden"));
    assert_eq!(vm.search("secret").len(), 0);
    let menu = permanents_menu(vm.group_infos(), &vm.permanents, &vm.omitted_need_clip);
    assert!(menu.groups.iter().all(|g| g.label != "Hidden"));
}

#[test]
fn search_shows_nothing_of_a_group_not_known_to_be_visible() {
    let pattern = clipmonger_core::search_matcher::SearchPattern::new(
        "needle",
        clipmonger_core::search_matcher::SearchMode::default(),
    )
    .unwrap();
    let mut vm = PermanentsVm::new();
    assert!(vm.apply_list(&list()));
    assert_eq!(vm.search("needle").len(), 0, "before the groups arrive");
    assert_eq!(vm.search_pattern(&pattern).len(), 0);
    assert!(vm.apply_groups(&groups()));
    let found: Vec<Uuid> = vm.search("needle").iter().map(|c| c.id).collect();
    assert_eq!(found, [id(1), id(2)]);
    assert_eq!(vm.search_pattern(&pattern).len(), 2);
}

#[test]
fn moves_and_hidden_groups_go_to_the_service() {
    for (cmd, method, params) in [
        (
            UiCmd::PermMove(id(1), true),
            "permanent.move",
            json!({"id": id(1).to_string(), "up": true}),
        ),
        (
            UiCmd::PermGroupMove("Work".into(), false),
            "permanent.group_move",
            json!({"name": "Work", "up": false}),
        ),
        (
            UiCmd::PermGroupCreateHidden("H".into()),
            "permanent.group_create",
            json!({"name": "H", "system": true}),
        ),
        (
            UiCmd::MacroTest {
                tag: 1,
                body: "[TAB]".into(),
                js: None,
                run_in_shell: true,
            },
            "macro.test",
            json!({"body": "[TAB]", "run_in_shell": true}),
        ),
    ] {
        assert_eq!(method_for(&cmd), method);
        assert_eq!(params_for(&cmd), params);
    }
}

#[test]
fn the_check_list_names_line_and_column() {
    let lines = macro_editor::check("ok [TAB]\n  [NOPE] [KEY=\"00001B\"]\n[MOVECLIP=1 TO=2]");
    let at: Vec<(usize, usize)> = lines.iter().map(|l| (l.line, l.column)).collect();
    assert_eq!(at, [(2, 3), (3, 1)], "{lines:?}");
    assert!(lines[0].message.contains("[NOPE"));
    assert!(lines[1]
        .message
        .contains(macro_text::reason("move_not_to_top")));
    assert!(lines[1].text().starts_with("Line 3, column 1: "));
    assert_eq!(macro_editor::check("plain text [TAB]").len(), 0);
    assert!(macro_editor::starts_programs("[RUN]x[ENDRUN]"));
    assert!(!macro_editor::starts_programs("[TAB]"));
}

#[test]
fn every_command_is_offered_and_parses_cleanly() {
    // The parser's own list, so that a new command cannot be forgotten.
    let source = include_str!("../../macrolib/src/parse.rs");
    let start = source.find("const SUPPORTED").unwrap();
    let block = &source[start..start + source[start..].find("];").unwrap()];
    let supported: Vec<&str> = block.split('"').skip(1).step_by(2).collect();
    assert!(supported.len() > 40, "{supported:?}");

    let offered: Vec<&str> = macro_editor::INSERTS
        .iter()
        .flat_map(|(_, commands)| commands.iter())
        .map(|(command, description)| {
            assert_ne!(strings::text(description), *description);
            assert!(macro_editor::check(command)
                .iter()
                .all(|l| l.message.contains("history clip's menu")));
            *command
        })
        .collect();
    for name in supported {
        assert!(
            offered.iter().any(|command| command[1..]
                .split(|c: char| !c.is_ascii_alphabetic())
                .next()
                == Some(name)),
            "[{name}] is not in the Insert menu"
        );
    }
    for (name, body) in macro_editor::EXAMPLES {
        assert_ne!(strings::text(name), *name);
        assert_ne!(strings::text(body), *body);
        assert!(
            macro_editor::check(strings::text(body)).is_empty(),
            "{body}"
        );
    }
}

#[test]
fn a_template_lands_at_the_cursor() {
    let mut body = "héllo".to_string();
    assert_eq!(macro_editor::insert_at(&mut body, Some((2, 2)), "[TAB]"), 7);
    assert_eq!(body, "hé[TAB]llo");
    assert_eq!(macro_editor::insert_at(&mut body, Some((7, 0)), "a"), 1);
    assert_eq!(body, "allo");
    assert_eq!(macro_editor::insert_at(&mut body, None, "!"), 5);
    assert_eq!(body, "allo!");
}

#[test]
fn every_refusal_of_the_service_has_words() {
    // The service's own codes, so that a new one cannot be forgotten.
    let sources = [
        include_str!("../../daemon/src/macro_run.rs"),
        include_str!("../../daemon/src/macro_target.rs"),
        include_str!("../../daemon/src/macro_target/native.rs"),
    ];
    let codes: Vec<&str> = sources
        .iter()
        .flat_map(|source| source.split("Fail::new(").skip(1))
        .filter_map(|call| call.trim_start().strip_prefix('"')?.split('"').next())
        .collect();
    assert!(codes.len() > 20, "{codes:?}");
    for code in codes {
        assert!(
            macro_text::CODES.iter().any(|(known, _)| *known == code),
            "{code}"
        );
    }
}

#[test]
fn every_code_has_its_own_words() {
    for (code, id) in macro_text::CODES {
        assert_ne!(strings::text(id), *id, "{code}");
    }
    assert_eq!(
        macro_text::reason("no_target"),
        "There is no window to type into."
    );
    assert_eq!(
        macro_text::reason("new_one"),
        strings::text("macro.code_other")
    );
}

#[test]
fn a_test_reply_is_told_in_words_and_dies_with_the_source() {
    let mut state = EditorState::default();
    let UiCmd::MacroTest { tag: first, .. } = state.test("a", "", false) else {
        panic!("not a test");
    };
    let UiCmd::MacroTest { tag, .. } = state.test("b[TAB=2]", "", false) else {
        panic!("not a test");
    };
    let reply = json!({
        "text": "b",
        "actions": [
            {"action": "paste", "text": "b"},
            {"action": "key", "key": "Tab", "mods": ["ctrl"], "repeat": 2},
            {"action": "run", "command": "sort", "shell": true, "input": true, "output": "paste"}
        ],
        "warnings": [],
        "refused": null,
        "stopped": {"code": "no_such_clip", "message": "the service's English"}
    });
    state.tested(first, Ok(json!({})));
    assert!(
        state.testing("b[TAB=2]", "", false),
        "an old reply is dropped"
    );
    state.tested(tag, Ok(reply));
    let view = state
        .result_for("b[TAB=2]", "", false)
        .unwrap()
        .clone()
        .unwrap();
    assert_eq!(view.text, "b");
    assert!(!view.newest_clip);
    let newest = json!({"text": "", "actions": [], "newest_clip": true});
    assert!(macro_editor::TestView::from_reply(&newest).newest_clip);
    assert!(view.output_missing);
    assert_eq!(
        view.steps,
        [
            "Paste: b",
            "Press Ctrl+Tab, 2 times",
            "Start: sort; in a shell; gets the clipboard on its input; its output is pasted",
        ]
    );
    let outcome = view.outcome.unwrap();
    assert!(outcome.contains(macro_text::reason("no_such_clip")));
    assert!(!outcome.contains("service's English"));
    assert!(state.result_for("b[TAB=3]", "", false).is_none());
    assert!(state.result_for("b[TAB=2]", "", true).is_none());
}

#[test]
fn a_web_search_step_names_the_website() {
    let step = clipmonger_app_ui::macro_editor::step(&json!({
        "action": "open", "command": "https://example.org/?q=[CLIPBRD]", "site": "example.org"
    }));
    assert_eq!(
        step,
        "Open: https://example.org/?q=[CLIPBRD]; the copied text is sent to the website example.org"
    );
}

#[test]
fn every_script_refusal_has_words() {
    for code in [
        "script_off",
        "alert_unanswered",
        "script_syntax",
        "script_reference",
        "script_type",
        "script_range",
        "script_other",
        "script_memory",
        "script_stack",
        "script_time",
        "script_crashed",
        "script_unknown_command",
        "script_too_many_calls",
        "run_name_twice",
    ] {
        assert_ne!(
            macro_text::reason(code),
            strings::text("macro.code_other"),
            "{code}"
        );
    }
    assert!(macro_text::reason("script_unknown_command").contains("[RUN NAME="));
}

#[test]
fn the_steps_of_a_script_are_told_in_words() {
    let alert = macro_editor::step(&json!({"action": "alert", "text": "Sure?"}));
    assert_eq!(alert, "Show a message and wait: Sure?");
    let spoofed = macro_editor::step(&json!({"action": "alert", "text": "a\nb\u{202E}c"}));
    assert_eq!(spoofed, "Show a message and wait: a\nb<U+202E>c");
    let run = macro_editor::step(&json!({"action": "run", "command": "sort", "shell": false,
        "input": true, "output": "script", "declared": true}));
    assert_eq!(
        run,
        "Start for the script: sort; gets text from the script on its input; its output goes back to the script"
    );
}

#[test]
fn a_script_error_in_a_test_says_line_and_column() {
    let view = macro_editor::TestView::from_reply(&json!({
        "text": "", "actions": [], "refused": null,
        "stopped": {"code": "script_syntax", "message": "x", "line": 2, "column": 7}
    }));
    let outcome = view.outcome.unwrap();
    assert!(outcome.contains("Script line 2, column 7"), "{outcome}");
}

#[test]
fn a_test_sends_the_script_and_a_blank_one_is_none() {
    let mut state = EditorState::default();
    let sent = state.test("", "paste('x')", false);
    assert_eq!(
        params_for(&sent),
        json!({"body": "", "js": "paste('x')", "run_in_shell": false})
    );
    assert!(state.testing("", "paste('x')", false));
    assert!(!state.testing("", "paste('y')", false));
    let blank = state.test("a", " \n", false);
    assert_eq!(
        params_for(&blank),
        json!({"body": "a", "run_in_shell": false})
    );
    assert!(macro_editor::declares_commands(
        "[RUN NAME=\"s\"]sort[ENDRUN]"
    ));
    assert!(!macro_editor::declares_commands("[RUN]sort[ENDRUN]"));
}

#[test]
fn a_test_writes_out_characters_that_hide_or_turn_text() {
    let view = macro_editor::TestView::from_reply(&json!({
        "text": "a\u{202E}b\r\nc\u{200B}", "actions": [], "refused": null,
    }));
    assert_eq!(view.text, "a<U+202E>b\nc<U+200B>");
    let step = |action: Value| macro_editor::step(&action);
    assert_eq!(
        step(json!({"action": "paste", "text": "a\n\u{202E}b"})),
        "Paste: a\n<U+202E>b"
    );
    for action in [
        json!({"action": "set_clipboard", "text": "a\u{202E}b"}),
        json!({"action": "window", "window": "Search", "search": "a\u{202E}b"}),
        json!({"action": "open", "command": "a\u{202E}b", "site": "a\u{202E}b"}),
        json!({"action": "run", "command": "a\u{202E}b"}),
    ] {
        let words = step(action.clone());
        assert!(words.contains("a<U+202E>b"), "{action}: {words}");
        assert!(!words.contains('\u{202E}'), "{action}: {words}");
    }
}
