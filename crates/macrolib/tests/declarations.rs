//! `[RUN NAME="x"]…[ENDRUN]`: a command declared for a script.

use clipmonger_macrolib::{
    parse, run, Action, Actions, Limits, Program, Recorder, RefusalCode, RunOutput, Stop,
};
use jiff::ZonedDateTime;

fn recorder() -> Recorder {
    Recorder::new(Vec::new(), Some("clip".to_string()), ZonedDateTime::now())
}

fn pasted(source: &str) -> String {
    let program = parse(source);
    let mut actions = recorder();
    run(&program, &mut actions, &Limits::default()).expect("runs");
    actions.pasted_text().to_string()
}

fn codes(program: &Program) -> Vec<RefusalCode> {
    program.problems().iter().map(|p| p.code).collect()
}

#[test]
fn a_declaration_is_found_by_its_exact_name() {
    let program =
        parse("[RUN NAME=\"Upper\"] tr a-z A-Z [ENDRUN][run name=two output=script]date[/endrun]");
    assert_eq!(codes(&program), []);
    let upper = program.declared("Upper").expect("declared");
    assert_eq!(upper.command, "tr a-z A-Z");
    assert!(upper.declared && !upper.input);
    assert_eq!(upper.output, RunOutput::None);
    assert_eq!(program.declared("two").unwrap().output, RunOutput::Script);
    assert!(program.declared("upper").is_none());
    assert!(program.declared("other").is_none());
}

#[test]
fn runs_lists_declarations_in_source_order() {
    let program = parse("[RUN]a[ENDRUN][RUN NAME=x]b[ENDRUN][RUN]c[ENDRUN]");
    let seen: Vec<(&str, bool)> = program
        .runs()
        .map(|spec| (spec.command.as_str(), spec.declared))
        .collect();
    assert_eq!(seen, [("a", false), ("b", true), ("c", false)]);
}

#[test]
fn a_declaration_never_runs_where_it_stands() {
    let program = parse("a[RUN NAME=x OUTPUT=SCRIPT]date[ENDRUN]b");
    let mut actions = recorder();
    run(&program, &mut actions, &Limits::default()).unwrap();
    // One paste: the declaration does not even split the text.
    assert_eq!(actions.actions(), [Action::Paste("ab".to_string())]);
    let needs = program.needs();
    assert!(!needs.keys && !needs.clipboard_text && !program.writes_clipboard());
}

#[test]
fn a_declaration_takes_its_own_line() {
    let decl = "[RUN NAME=x]date[ENDRUN]";
    assert_eq!(pasted(&format!("a\n{decl}\nb")), "a\nb");
    assert_eq!(pasted(&format!("a\n \t{decl} \t\r\nb")), "a\nb");
    assert_eq!(pasted(&format!("{decl}\n\nb")), "\nb");
    assert_eq!(pasted(&format!("a\n  {decl}  ")), "a\n");
    assert_eq!(pasted(&format!("a  {decl}  b")), "a    b");
    assert_eq!(pasted(&format!("a  {decl}\nb")), "a  \nb");
    assert_eq!(pasted(&format!("  {decl}  b\n")), "  b\n");
    let other = "[RUN NAME=y]date[ENDRUN]";
    assert_eq!(pasted(&format!("{decl}\n  {other}\nz")), "z");
    // Declarations side by side are one line of their own.
    assert_eq!(pasted(&format!("{decl} {other}\nz")), "z");
    assert_eq!(pasted(&format!("a\n  {decl}{other}  \nz")), "a\nz");
    assert_eq!(pasted(&format!("{decl} x {other}\nz")), " x \nz");
    // A [RUN] that runs keeps its surroundings.
    assert_eq!(pasted("a\n [RUN]date[ENDRUN] \nb"), "a\n  \nb");
}

#[test]
fn a_declaration_at_the_end_of_a_line_leaves_its_break() {
    assert_eq!(pasted("Dear [RUN NAME=x]c[ENDRUN]\nBob"), "Dear \nBob");
}

#[test]
fn a_command_with_an_insert_is_refused() {
    for source in [
        "[RUN NAME=x]echo [CLIPBRD][ENDRUN]",
        "[RUN NAME=x]echo [DATE][ENDRUN]",
        "[RUN NAME=x]https://example.com/?q=[CLIPBRD][ENDRUN]",
    ] {
        let program = parse(source);
        assert_eq!(codes(&program), [RefusalCode::RunHasInsert], "{source}");
        assert!(program.declared("x").is_none());
        assert_eq!(program.runs().count(), 0);
    }
}

#[test]
fn a_broken_declaration_is_refused() {
    let long = "n".repeat(65);
    for source in [
        "[RUN NAME=x INPUT=CLIPBOARD]a[ENDRUN]".to_string(),
        "[RUN NAME=x OUTPUT=PASTE]a[ENDRUN]".to_string(),
        "[RUN NAME=x OUTPUT=CLIPBOARD]a[ENDRUN]".to_string(),
        "[RUN OUTPUT=SCRIPT]a[ENDRUN]".to_string(),
        "[RUN=1 NAME=x]a[ENDRUN]".to_string(),
        "[RUN NAME=x]  [ENDRUN]".to_string(),
        "[RUN NAME=\"\"]a[ENDRUN]".to_string(),
        "[RUN NAME=\"a\tb\"]a[ENDRUN]".to_string(),
        "[RUN NAME=\"a\nb\"]a[ENDRUN]".to_string(),
        format!("[RUN NAME={long}]a[ENDRUN]"),
    ] {
        let program = parse(&source);
        assert_eq!(codes(&program), [RefusalCode::BadRun], "{source}");
        assert_eq!(program.runs().count(), 0);
    }
    let longest = "é".repeat(64);
    let program = parse(&format!("[RUN NAME={longest}]a[ENDRUN]"));
    assert!(program.declared(&longest).is_some());
}

#[test]
fn one_name_is_declared_once() {
    let program = parse("[RUN NAME=x]a[ENDRUN][RUN NAME=x]b[ENDRUN][RUN NAME=X]c[ENDRUN]");
    assert_eq!(codes(&program), [RefusalCode::RunNameTwice]);
    assert_eq!(RefusalCode::RunNameTwice.as_str(), "run_name_twice");
    let mut actions = recorder();
    assert_eq!(
        run(&program, &mut actions, &Limits::default()),
        Err(Stop::Refused(RefusalCode::RunNameTwice))
    );
    assert_eq!(actions.actions(), []);
}

#[test]
fn the_recorder_records_declared_runs_and_alerts() {
    let program = parse("[RUN NAME=a]one[ENDRUN][RUN NAME=b OUTPUT=SCRIPT]two[ENDRUN]");
    let a = program.declared("a").unwrap().clone();
    let b = program.declared("b").unwrap().clone();
    let mut actions = recorder().with_run_output("out".to_string());
    assert_eq!(actions.run_declared(&a, None).unwrap(), "");
    assert_eq!(actions.run_declared(&b, Some("secret")).unwrap(), "out");
    actions.alert("secret").unwrap();
    assert_eq!(
        actions.actions(),
        [
            Action::RunDeclared(a, None),
            Action::RunDeclared(b, Some("secret".to_string())),
            Action::Alert("secret".to_string()),
        ]
    );
    let shown = format!("{:?}", actions.actions());
    assert!(!shown.contains("secret"), "{shown}");
}

#[test]
fn script_stops_have_codes() {
    use clipmonger_macrolib::ScriptError as E;
    let classes = [
        (E::Syntax, "script_syntax"),
        (E::Reference, "script_reference"),
        (E::Type, "script_type"),
        (E::Range, "script_range"),
        (E::Other, "script_other"),
        (E::Memory, "script_memory"),
        (E::Stack, "script_stack"),
        (E::Time, "script_time"),
        (E::Crashed, "script_crashed"),
    ];
    for (class, code) in classes {
        let stop = Stop::Script {
            class,
            line: Some(3),
            column: None,
        };
        assert_eq!(stop.code(), code);
    }
    assert_eq!(Stop::UnknownCommand.code(), "script_unknown_command");
    assert_eq!(Stop::TooManyCalls.code(), "script_too_many_calls");
}
