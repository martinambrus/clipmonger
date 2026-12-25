//! Limits, positions, program queries and what may reach a log.

use std::time::Duration;

use clipmonger_macrolib::{
    parse, run, Action, Actions, ClipRef, Key, Limits, Mods, Needs, Recorder, RefusalCode,
    RunOutput, RunSpec, Stop, Window,
};
use jiff::ZonedDateTime;

fn recorder(history: &[&str], clipboard: &str) -> Recorder {
    let history = history.iter().map(ToString::to_string).collect();
    Recorder::new(history, Some(clipboard.to_string()), ZonedDateTime::now())
}

/// A recorder whose waits take real time.
struct Slow(Recorder);

impl Actions for Slow {
    fn run_declared(&mut self, spec: &RunSpec, input: Option<&str>) -> Result<String, Stop> {
        self.0.run_declared(spec, input)
    }
    fn alert(&mut self, text: &str) -> Result<(), Stop> {
        self.0.alert(text)
    }
    fn wait(&mut self, ms: u32) -> Result<(), Stop> {
        std::thread::sleep(Duration::from_millis(u64::from(ms)));
        self.0.wait(ms)
    }
    fn check(&mut self) -> Result<(), Stop> {
        self.0.check()
    }
    fn now(&mut self) -> ZonedDateTime {
        self.0.now()
    }
    fn has_clicked(&mut self) -> bool {
        self.0.has_clicked()
    }
    fn history_text(&mut self, clip: ClipRef) -> Result<Option<String>, Stop> {
        self.0.history_text(clip)
    }
    fn clipboard_at_start(&mut self) -> Result<Option<String>, Stop> {
        self.0.clipboard_at_start()
    }
    fn clipboard(&mut self) -> Result<Option<String>, Stop> {
        self.0.clipboard()
    }
    fn paste(&mut self, text: &str) -> Result<(), Stop> {
        self.0.paste(text)
    }
    fn key(&mut self, key: Key, mods: Mods, repeat: u32) -> Result<(), Stop> {
        self.0.key(key, mods, repeat)
    }
    fn select_all(&mut self) -> Result<(), Stop> {
        self.0.select_all()
    }
    fn cut(&mut self) -> Result<(), Stop> {
        self.0.cut()
    }
    fn copy(&mut self) -> Result<(), Stop> {
        self.0.copy()
    }
    fn select_word_left(&mut self, words: u32) -> Result<(), Stop> {
        self.0.select_word_left(words)
    }
    fn select_word_right(&mut self, words: u32) -> Result<(), Stop> {
        self.0.select_word_right(words)
    }
    fn copy_wait(&mut self, ms: u32) -> Result<(), Stop> {
        self.0.copy_wait(ms)
    }
    fn paste_default(&mut self) -> Result<(), Stop> {
        self.0.paste_default()
    }
    fn to_clipboard(&mut self, clip: ClipRef) -> Result<(), Stop> {
        self.0.to_clipboard(clip)
    }
    fn set_clipboard(&mut self, text: &str) -> Result<(), Stop> {
        self.0.set_clipboard(text)
    }
    fn clear_clipboard(&mut self) -> Result<(), Stop> {
        self.0.clear_clipboard()
    }
    fn delete_clip(&mut self, clip: ClipRef) -> Result<(), Stop> {
        self.0.delete_clip(clip)
    }
    fn move_clip_top(&mut self, clip: ClipRef) -> Result<(), Stop> {
        self.0.move_clip_top(clip)
    }
    fn window(&mut self, window: Window, search: Option<&str>) -> Result<(), Stop> {
        self.0.window(window, search)
    }
    fn stay_open(&mut self) -> Result<(), Stop> {
        self.0.stay_open()
    }
    fn run(&mut self, spec: &RunSpec) -> Result<String, Stop> {
        self.0.run(spec)
    }
    fn open(&mut self, spec: &RunSpec, address: &str) -> Result<(), Stop> {
        self.0.open(spec, address)
    }
}

#[test]
fn time_inside_actions_does_not_count() {
    let limits = Limits {
        max_work: Duration::from_millis(100),
        ..Limits::default()
    };
    let mut slow = Slow(recorder(&[], ""));
    assert_eq!(
        run(&parse("[WAIT=150][WAIT=150]x"), &mut slow, &limits),
        Ok(())
    );
}

#[test]
fn own_work_over_the_limit_stops() {
    let limits = Limits {
        max_work: Duration::ZERO,
        ..Limits::default()
    };
    let mut rec = recorder(&[], "");
    assert_eq!(run(&parse("a[TAB]"), &mut rec, &limits), Err(Stop::Time));
    assert_eq!(rec.actions(), []);
}

#[test]
fn growing_replacement_stops_at_the_size_limit() {
    let source = format!("[CLIPBOARDFIND=\"a\" REPLACE=\"{}\"]", "b".repeat(1000));
    let mut rec = recorder(&[], &"a".repeat(100_000));
    let result = run(&parse(&source), &mut rec, &Limits::default());
    assert_eq!(result, Err(Stop::TooLarge));
    assert_eq!(rec.actions(), []);
}

#[test]
fn many_inserts_of_a_large_clip_stop_at_the_size_limit() {
    let large = "x".repeat(600_000);
    let source = "[POPUPITEM=0]".repeat(10_000) + &"[CLIPBRD]".repeat(10_000);
    let mut rec = recorder(&[&large], &large);
    let result = run(&parse(&source), &mut rec, &Limits::default());
    assert_eq!(result, Err(Stop::TooLarge));
    assert_eq!(rec.pasted_text(), "");
}

#[test]
fn positions_are_lines_and_characters() {
    let program = parse("é\n  é[todo]\n[TOCLIPBOARD=x]");
    let warning = &program.warnings()[0];
    assert_eq!(
        (warning.pos.offset, warning.pos.line, warning.pos.column),
        (7, 2, 4)
    );
    let problem = program.refusal(false).unwrap();
    assert_eq!(problem.code, RefusalCode::BadNumber);
    assert_eq!(problem.command, "TOCLIPBOARD");
    assert_eq!((problem.pos.line, problem.pos.column), (3, 1));
}

#[test]
fn program_tells_what_it_needs_before_running() {
    let program = parse(
        "[COPYWAIT][TAB=2][INDEX=$i][TOCLIPBOARD=$i][WINDOWSEARCH=\"[CLIPBRD]\"]\
         [RUN OUTPUT=PASTE]one[ENDRUN][RUN INPUT=CLIPBOARD]two[ENDRUN]",
    );
    assert_eq!(
        program.needs(),
        Needs {
            keys: true,
            paste: true,
            copy_chord: true,
            clipboard_text: true,
            history: true,
            clicked: true,
            windows: true,
        }
    );
    assert_eq!(program.key_presses(), 3);
    let runs: Vec<_> = program
        .runs()
        .map(|r| (r.command.as_str(), r.input, r.output))
        .collect();
    assert_eq!(
        runs,
        [
            ("one", false, RunOutput::Paste),
            ("two", true, RunOutput::None)
        ]
    );
    assert_eq!(program.refusal(false).unwrap().code, RefusalCode::NeedsClip);
    assert!(program.refusal(true).is_none());
}

#[test]
fn injection_no_text_in_debug_output() {
    let secret = "SECRETMACROBODY";
    let source = format!("{secret}[{secret}][RUN]{secret}[ENDRUN][DATE=\"{secret}\"]");
    let program = parse(&source);
    let mut rec = recorder(&[], secret);
    run(&program, &mut rec, &Limits::default()).unwrap();
    let shown = format!(
        "{program:?} {:?} {:?} {:?}",
        program.warnings(),
        program.runs().collect::<Vec<_>>(),
        rec.actions()
    );
    assert!(!shown.to_uppercase().contains(secret), "{shown}");
}

#[test]
fn recorder_shows_the_pasted_text() {
    let mut rec = recorder(&["new"], "old");
    let program = parse("a[TAB]b[TOCLIPBOARD=0][PASTEDEFAULT]");
    run(&program, &mut rec, &Limits::default()).unwrap();
    assert_eq!(rec.pasted_text(), "abnew");
    assert_eq!(rec.actions().last(), Some(&Action::PasteDefault));
}

#[test]
fn injection_a_broken_run_tag_refuses_instead_of_running_its_line() {
    for source in [
        "[RUN OUTPUT = PASTE][TAB]x[ENDRUN]",
        "[RUN SPEED=2]x[ENDRUN]",
        "a[RUN \"x[TAB]",
        "[RUN[TAB]",
    ] {
        let program = parse(source);
        let problem = program.refusal(false).expect(source);
        assert_eq!(problem.code, RefusalCode::BadRun, "{source}");
        let mut rec = recorder(&[], "");
        assert!(run(&program, &mut rec, &Limits::default()).is_err());
        assert!(rec.actions().is_empty(), "{source}");
    }
}

#[test]
fn the_named_key_commands_hold_what_each_system_uses() {
    let program = parse("[SELECTALL][CUT][SELECTLEFT][SELECTRIGHT][KEY=\"010041\"]");
    let names = |mac| {
        program
            .keys(mac)
            .map(|(_, m)| (m.ctrl, m.alt, m.shift, m.meta))
            .collect::<Vec<_>>()
    };
    let ctrl = (true, false, false, false);
    let words = (true, false, true, false);
    assert_eq!(names(false), [ctrl, ctrl, words, words, ctrl]);
    let command = (false, false, false, true);
    let words = (false, true, true, false);
    assert_eq!(names(true), [command, command, words, words, ctrl]);
}
