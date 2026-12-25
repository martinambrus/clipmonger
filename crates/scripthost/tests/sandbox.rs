//! The sandbox and the driver, on a host thread.

use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use clipmonger_macrolib::{parse, Action, ClipRef, Program, Recorder, ScriptError, Stop};
use clipmonger_scripthost::{run, Connection, Limits};

fn recorder(history: &[&str], clipboard: Option<&str>) -> Recorder {
    Recorder::new(
        history.iter().map(ToString::to_string).collect(),
        clipboard.map(str::to_string),
        clipmonger_macrolib::jiff::ZonedDateTime::now(),
    )
}

fn drive(
    script: &str,
    program: &Program,
    actions: &mut Recorder,
    limits: &Limits,
) -> Result<(), Stop> {
    let connection = Connection::in_thread().expect("pipes");
    run(connection, script, program, actions, limits)
}

/// Runs `script` with one clip, `SECRET`, on the clipboard and in the history.
fn outcome(script: &str) -> (Result<(), Stop>, Recorder) {
    let mut actions = recorder(&["SECRET"], Some("SECRET"));
    let result = drive(script, &parse(""), &mut actions, &Limits::default());
    (result, actions)
}

fn pasted(script: &str) -> String {
    let (result, actions) = outcome(script);
    assert_eq!(result, Ok(()), "{script}");
    actions.pasted_text().to_string()
}

fn class(result: Result<(), Stop>) -> ScriptError {
    match result {
        Err(Stop::Script { class, .. }) => class,
        other => panic!("not a script error: {other:?}"),
    }
}

const GLOBALS: &str = "AggregateError Array ArrayBuffer AsyncDisposableStack Atomics BigInt \
    BigInt64Array BigUint64Array Boolean DOMException DataView Date DisposableStack Error \
    EvalError FinalizationRegistry Float16Array Float32Array Float64Array Infinity Int16Array \
    Int32Array Int8Array InternalError Iterator JSON Map Math NaN Number Object Promise Proxy \
    RangeError ReferenceError Reflect RegExp Set SharedArrayBuffer String SuppressedError Symbol \
    SyntaxError TypeError URIError Uint16Array Uint32Array Uint8Array Uint8ClampedArray WeakMap \
    WeakRef WeakSet alert atob btoa decodeURI decodeURIComponent deletePopupClip encodeURI \
    encodeURIComponent escape getClipboard getPopupClip globalThis isFinite isNaN parseFloat \
    parseInt paste performance queueMicrotask run setClipboard undefined unescape";

#[test]
fn the_global_names_are_exactly_these() {
    let names = pasted("paste(Object.getOwnPropertyNames(globalThis).sort().join(' '))");
    assert_eq!(names, GLOBALS);
}

/// Follows every property and prototype from the global object. No object may
/// hand out a constructor that makes code from text.
#[test]
fn nothing_reachable_builds_code_from_text() {
    let script = r"
        const seen = new Set(), queue = [globalThis], bad = [];
        const add = v => {
            if ((typeof v === 'object' && v !== null) || typeof v === 'function') {
                if (!seen.has(v)) { seen.add(v); queue.push(v); }
            }
        };
        for (const f of [function () {}, async function () {}, function* () {},
                         async function* () {}, async () => 1]) add(f);
        add((function* () {})()); add((async function* () {})()); add([][Symbol.iterator]());
        while (queue.length) {
            const o = queue.shift();
            add(Object.getPrototypeOf(o));
            for (const key of Reflect.ownKeys(o)) {
                const d = Object.getOwnPropertyDescriptor(o, key);
                add(d.value); add(d.get); add(d.set);
                if (key === 'constructor' && typeof d.value === 'function') {
                    for (const use of [c => c('return 1'), c => new c('return 1')]) {
                        try {
                            if (typeof use(d.value) === 'function') bad.push(d.value.name);
                        } catch (e) {}
                    }
                }
            }
        }
        paste(JSON.stringify([seen.size > 100, bad]));
    ";
    assert_eq!(pasted(script), "[true,[]]");
}

#[test]
fn text_is_never_turned_into_code() {
    for script in ["eval('1')", "Function('return 1')()"] {
        assert_eq!(class(outcome(script).0), ScriptError::Reference, "{script}");
    }
    for script in [
        "(function () {}).constructor('return 1')",
        "(async function () {}).constructor('return 1')",
        "(function* () {}).constructor('yield 1')",
        "(async function* () {}).constructor('yield 1')",
    ] {
        assert_eq!(class(outcome(script).0), ScriptError::Type, "{script}");
    }
}

#[test]
fn nothing_can_be_imported() {
    for module in ["std", "os", "qjs:std", "./x.js", "/etc/hostname"] {
        let script = format!("paste('ran'); import('{module}').then(() => paste('LOADED'));");
        let (result, actions) = outcome(&script);
        assert!(
            matches!(result, Err(Stop::Script { .. })),
            "{module}: {result:?}"
        );
        assert_eq!(actions.pasted_text(), "ran");
    }
    assert!(outcome("import * as s from 'std';").0.is_err());
}

#[test]
fn the_functions_call_the_actions() {
    let program = parse("[RUN NAME=a]one[ENDRUN][RUN NAME=b OUTPUT=SCRIPT]two[ENDRUN]");
    let mut actions = recorder(&["first", "second"], Some("clip")).with_run_output("out".into());
    let script = r"
        paste(getPopupClip(1) + ' ' + getClipboard() + ' [' + getPopupClip(9) + ']');
        setClipboard(5);
        paste(typeof run('a') + ' ' + run('b', 'in') + ' ' + getClipboard());
        deletePopupClip(0);
        paste('');
        alert({});
    ";
    drive(script, &program, &mut actions, &Limits::default()).unwrap();
    let a = program.declared("a").unwrap().clone();
    let b = program.declared("b").unwrap().clone();
    assert_eq!(
        actions.actions(),
        [
            Action::Paste("second clip []".into()),
            Action::SetClipboard("5".into()),
            Action::RunDeclared(a, None),
            Action::RunDeclared(b, Some("in".into())),
            Action::Paste("undefined out 5".into()),
            Action::DeleteClip(ClipRef::Index(0)),
            Action::Alert("[object Object]".into()),
        ]
    );
}

#[test]
fn wrong_arguments_are_type_errors_and_send_nothing() {
    for script in [
        "getPopupClip(-1)",
        "getPopupClip(1.5)",
        "getPopupClip('1')",
        "deletePopupClip(NaN)",
        "deletePopupClip()",
        "paste()",
        "paste(null)",
        "setClipboard({})",
        "run(1)",
        "run('a', 1)",
    ] {
        let (result, actions) = outcome(script);
        assert_eq!(class(result), ScriptError::Type, "{script}");
        assert_eq!(actions.actions(), [], "{script}");
    }
}

#[test]
fn errors_have_a_class_and_a_position_and_no_text() {
    let cases = [
        ("const a = 1;\n  const = 3;\n", ScriptError::Syntax, Some(2)),
        ("\n\n  missing();\n", ScriptError::Reference, Some(3)),
        ("const b = null;\nb.x;\n", ScriptError::Type, Some(2)),
        ("new Array(-1);", ScriptError::Range, Some(1)),
        ("throw getClipboard();", ScriptError::Other, None),
        ("throw null;", ScriptError::Other, None),
        (
            "throw new Error(getClipboard());",
            ScriptError::Other,
            Some(1),
        ),
        ("undefined[getClipboard()];", ScriptError::Type, Some(1)),
        (
            "const e = new Error(); e.stack = getClipboard(); throw e;",
            ScriptError::Other,
            None,
        ),
        (
            "const e = new Error(); e.stack = 'macro:999999:999999'; throw e;",
            ScriptError::Other,
            None,
        ),
    ];
    for (script, expected, at) in cases {
        let (result, _) = outcome(script);
        let Err(Stop::Script {
            class,
            line,
            column,
        }) = result
        else {
            panic!("{script}: {result:?}");
        };
        assert_eq!((class, line), (expected, at), "{script}");
        assert_eq!(column.is_some(), at.is_some(), "{script}");
        let shown = format!("{result:?}");
        assert!(!shown.contains("SECRET"), "{shown}");
    }
}

#[test]
fn nothing_is_sent_after_an_error() {
    for script in [
        "Promise.resolve().then(() => paste('late')); throw new Error('x');",
        "throw { get name() { paste('late'); return 'x'; } };",
        "const e = new Error(); Object.defineProperty(e, 'name', \
         { get() { paste('late'); return 'x'; } }); throw e;",
        "Object.defineProperty(Error.prototype, 'stack', \
         { get() { paste('late'); return ''; }, configurable: true }); null.x;",
    ] {
        let (result, actions) = outcome(script);
        assert!(result.is_err(), "{script}");
        assert_eq!(
            actions.actions(),
            [],
            "{script}: {:?}",
            actions.pasted_text()
        );
    }
}

#[test]
fn promise_jobs_run_and_an_unhandled_rejection_is_an_error() {
    assert_eq!(
        pasted("(async () => { await null; paste('later'); })(); paste('now ');"),
        "now later"
    );
    assert_eq!(
        pasted("const p = Promise.reject(1); p.catch(() => paste('caught'));"),
        "caught"
    );
    assert_eq!(
        class(outcome("(async () => { missing(); })();").0),
        ScriptError::Reference
    );
}

#[test]
fn an_unknown_command_stops_the_script() {
    let program = parse("[RUN NAME=a]one[ENDRUN]");
    let mut actions = recorder(&[], Some(""));
    let result = drive("run('A')", &program, &mut actions, &Limits::default());
    assert_eq!(result, Err(Stop::UnknownCommand));
    assert_eq!(actions.actions(), []);
}

#[test]
fn no_clipboard_stops_the_script() {
    let mut actions = recorder(&[], None);
    let result = drive(
        "getClipboard()",
        &parse(""),
        &mut actions,
        &Limits::default(),
    );
    assert_eq!(result, Err(Stop::NoClipboard));
}

#[test]
fn calls_program_starts_and_sizes_are_capped() {
    assert_eq!(
        outcome("for (;;) getPopupClip(0);").0,
        Err(Stop::TooManyCalls)
    );

    let program = parse("[RUN NAME=a]one[ENDRUN]");
    let mut actions = recorder(&[], Some(""));
    let result = drive(
        "for (;;) run('a');",
        &program,
        &mut actions,
        &Limits::default(),
    );
    assert_eq!(result, Err(Stop::TooManyCalls));
    assert_eq!(actions.actions().len(), 100);

    // Each paste types into the window: as many as a macro may press keys.
    let (result, actions) = outcome("for (;;) paste('a');");
    assert_eq!(result, Err(Stop::TooManyCalls));
    assert_eq!(actions.actions().len(), 200);

    for script in [
        "paste('a'.repeat(1048577))",
        "setClipboard('é'.repeat(524289))",
        "run('a', 'a'.repeat(1048577))",
        "try { paste('a'.repeat(1048577)); } catch (e) {} paste('after');",
    ] {
        let (result, actions) = outcome(script);
        assert_eq!(result, Err(Stop::TooLarge), "{script}");
        assert_eq!(actions.actions(), [], "{script}");
    }
    let (result, actions) = outcome("paste('a'.repeat(1048576)); paste('b');");
    assert_eq!(result, Err(Stop::TooLarge));
    assert_eq!(actions.actions().len(), 1);

    let big = "x".repeat((4 << 20) + 1);
    let mut actions = recorder(&[&big], Some(&big));
    for script in ["getPopupClip(0)", "getClipboard()"] {
        let result = drive(script, &parse(""), &mut actions, &Limits::default());
        assert_eq!(result, Err(Stop::TooLarge), "{script}");
    }
}

#[test]
fn an_alert_is_cut() {
    let (result, actions) = outcome("alert('é'.repeat(5000))");
    assert_eq!(result, Ok(()));
    assert_eq!(actions.actions(), [Action::Alert("é".repeat(2000))]);
}

fn short() -> Limits {
    Limits {
        time: Duration::from_millis(500),
        ..Limits::default()
    }
}

#[test]
fn endless_scripts_run_out_of_time() {
    for script in [
        "for (;;) {}",
        "for (;;) { try { for (;;) {} } catch (e) {} }",
        "Promise.resolve().then(function f() { Promise.resolve().then(f); });",
    ] {
        let started = Instant::now();
        let mut actions = recorder(&[], Some(""));
        let result = drive(script, &parse(""), &mut actions, &short());
        assert_eq!(class(result), ScriptError::Time, "{script}");
        assert!(started.elapsed() < Duration::from_secs(5), "{script}");
    }
}

#[test]
fn memory_is_limited() {
    for script in [
        "const a = []; for (;;) a.push(new Array(10000).fill(1.5));",
        "let s = 'x'; for (;;) s += s;",
        "new ArrayBuffer(2 ** 30)",
        "Promise.resolve().then(function f() { return Promise.resolve().then(f); });",
        // The engine drops this chain without any error when it is full.
        "function f() { return Promise.resolve().then(f); } f();",
        "(async function f() { await null; return f(); })();",
        "let head = null; for (;;) head = { next: head };",
    ] {
        assert_eq!(class(outcome(script).0), ScriptError::Memory, "{script}");
    }
}

#[test]
fn recursion_is_limited() {
    for script in [
        "function f() { f(); } f();",
        "const o = { get x() { return o.x; } }; o.x;",
        "function f(n) { return n ? f(n - 1) : 0; } f(100000);",
    ] {
        assert_eq!(class(outcome(script).0), ScriptError::Stack, "{script}");
    }
    assert_eq!(
        pasted("function f(n) { return n ? f(n - 1) : 0; } paste(f(100));"),
        "0"
    );
}

/// A host made of fixed lines, then silence with the pipe left open.
fn fake(lines: Vec<String>) -> Connection {
    let (host_input, to_host) = std::io::pipe().unwrap();
    let (from_host, mut host_output) = std::io::pipe().unwrap();
    std::thread::spawn(move || {
        let mut input = BufReader::new(host_input);
        for line in lines {
            if writeln!(host_output, "{line}").is_err() {
                return;
            }
            let mut answer = String::new();
            let _ = input.read_line(&mut answer);
        }
        // Until the driver lets go.
        let mut rest = String::new();
        while input.read_line(&mut rest).is_ok_and(|n| n > 0) {}
    });
    Connection::new(from_host, to_host)
}

fn against(lines: &[&str], limits: &Limits) -> (Result<(), Stop>, Recorder) {
    let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
    let limits = *limits;
    let (done, outcome) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut actions = recorder(&[], Some(""));
        let result = run(fake(lines), "", &parse(""), &mut actions, &limits);
        let _ = done.send((result, actions));
    });
    // A driver without a deadline must fail the test, not hang it.
    outcome
        .recv_timeout(Duration::from_secs(20))
        .expect("the driver came back")
}

#[test]
fn a_silent_host_is_not_waited_for() {
    let (result, _) = against(&[r#"{"ready":1}"#], &short());
    assert_eq!(class(result), ScriptError::Time);
    let limits = Limits {
        startup: Duration::from_millis(200),
        ..Limits::default()
    };
    assert_eq!(class(against(&[], &limits).0), ScriptError::Crashed);
}

#[test]
fn a_garbled_host_counts_as_crashed() {
    let ready = r#"{"ready":1}"#;
    let long = format!(r#"{{"call":"paste","text":"{}"}}"#, "a".repeat(8 << 20));
    for line in [
        "nonsense",
        "{}",
        r#"{"call":"reboot"}"#,
        r#"{"call":"getClipboard","extra":1}"#,
        r#"{"call":"paste","text":"x","extra":1}"#,
        r#"{"done":false}"#,
        r#"{"done":true,"extra":1}"#,
        r#"{"error":{"class":"crashed","line":null,"column":null}}"#,
        long.as_str(),
    ] {
        let (result, actions) = against(&[ready, line], &Limits::default());
        assert_eq!(class(result), ScriptError::Crashed, "{line:.80}");
        assert_eq!(actions.actions(), []);
    }
    let (result, _) = against(&[r#"{"ready":2}"#], &Limits::default());
    assert_eq!(class(result), ScriptError::Crashed);
}
