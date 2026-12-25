//! The real `__script-host` process: what a script can do to it must not reach
//! whoever drives it.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use clipmonger_macrolib::{
    jiff::ZonedDateTime, parse, Actions, ClipRef, Key, Mods, Recorder, RunSpec, ScriptError, Stop,
    Window,
};
use clipmonger_scripthost::{host_command, run, Connection, Limits};

fn exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_clipmonger-daemon"))
}

fn recorder() -> Recorder {
    Recorder::new(Vec::new(), Some("clip".to_string()), ZonedDateTime::now())
}

fn drive(script: &str, limits: &Limits) -> (Result<(), Stop>, Recorder) {
    let mut actions = recorder();
    let connection = Connection::spawn(host_command(exe())).expect("host starts");
    let result = run(connection, script, &parse(""), &mut actions, limits);
    (result, actions)
}

fn short() -> Limits {
    Limits {
        time: Duration::from_secs(1),
        ..Limits::default()
    }
}

fn class(result: Result<(), Stop>) -> ScriptError {
    match result {
        Err(Stop::Script { class, .. }) => class,
        other => panic!("not a script error: {other:?}"),
    }
}

#[test]
fn a_script_runs_in_the_child() {
    let (result, actions) = drive("paste(getClipboard() + '!')", &Limits::default());
    assert_eq!(result, Ok(()));
    assert_eq!(actions.pasted_text(), "clip!");
}

#[test]
fn an_endless_script_is_stopped() {
    for script in [
        "for (;;) {}",
        "for (;;) { try { for (;;) {} } catch (e) {} }",
        "/^(a+)+$/.test('a'.repeat(40) + 'b')",
        "Array.prototype.reverse.call({ length: Number.MAX_SAFE_INTEGER })",
    ] {
        let started = Instant::now();
        assert_eq!(
            class(drive(script, &short()).0),
            ScriptError::Time,
            "{script}"
        );
        assert!(started.elapsed() < Duration::from_secs(8), "{script}");
    }
}

#[test]
fn a_memory_bomb_is_stopped() {
    let script = "const a = []; for (;;) a.push(new Array(10000).fill(1.5));";
    assert_eq!(
        class(drive(script, &Limits::default()).0),
        ScriptError::Memory
    );
}

#[test]
fn deep_recursion_is_stopped() {
    let script = "function f() { f(); } f();";
    assert_eq!(
        class(drive(script, &Limits::default()).0),
        ScriptError::Stack
    );
}

#[test]
fn deep_native_recursion_ends_in_the_child() {
    for script in [
        "let a = []; for (let i = 0; i < 1000000; i++) a = [a]; String(a);",
        "let a = []; for (let i = 0; i < 1000000; i++) a = [a]; JSON.stringify(a);",
        "JSON.parse('['.repeat(100000) + ']'.repeat(100000));",
        &format!("{}1{};", "(".repeat(100_000), ")".repeat(100_000)),
    ] {
        let (result, _) = drive(script, &Limits::default());
        assert!(
            matches!(result, Ok(()) | Err(Stop::Script { .. })),
            "{result:?}"
        );
    }
}

/// Speaks to the host with no driver and so no deadline: returns what it said
/// after the request, and whether it ended by itself.
fn alone(script: &str) -> (String, bool) {
    let mut child = host_command(exe())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("host starts");
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    output.read_line(&mut String::new()).unwrap();
    writeln!(
        input,
        r#"{{"script":"{script}","memory":33554432,"stack":262144,"time_ms":500}}"#
    )
    .unwrap();
    let started = Instant::now();
    let ended = loop {
        if child.try_wait().unwrap().is_some() {
            break true;
        }
        if started.elapsed() > Duration::from_secs(8) {
            child.kill().unwrap();
            child.wait().unwrap();
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut said = String::new();
    std::io::Read::read_to_string(&mut output, &mut said).unwrap();
    (said, ended)
}

#[test]
fn the_host_reports_an_endless_loop_itself() {
    let (said, ended) = alone("for (;;) {}");
    assert!(ended, "the host did not end by itself");
    assert!(said.starts_with(r#"{"error":{"class":"time","#), "{said}");
}

#[test]
fn an_error_line_has_no_text_of_the_script() {
    let (said, _) = alone("throw new Error('SECRET')");
    assert_eq!(
        said,
        "{\"error\":{\"class\":\"other\",\"line\":1,\"column\":11}}\n"
    );
}

/// Only the watchdog ends a loop that never reaches the interrupt handler.
#[test]
fn the_host_ends_itself_in_a_native_loop() {
    let (_, ended) = alone("Array.prototype.reverse.call({ length: Number.MAX_SAFE_INTEGER })");
    assert!(ended, "the host did not end by itself");
}

/// Ends the host from outside while it waits for the answer to its alert.
struct KillsTheHost {
    recorder: Recorder,
    host: u32,
}

impl Actions for KillsTheHost {
    fn alert(&mut self, _: &str) -> Result<(), Stop> {
        #[cfg(unix)]
        let mut kill = {
            let mut kill = Command::new("kill");
            kill.args(["-9", &self.host.to_string()]);
            kill
        };
        #[cfg(windows)]
        let mut kill = {
            let mut kill = Command::new("taskkill");
            kill.args(["/F", "/PID", &self.host.to_string()]);
            kill
        };
        assert!(kill.status().expect("kill").success());
        Ok(())
    }
    fn check(&mut self) -> Result<(), Stop> {
        self.recorder.check()
    }
    fn now(&mut self) -> ZonedDateTime {
        self.recorder.now()
    }
    fn has_clicked(&mut self) -> bool {
        self.recorder.has_clicked()
    }
    fn history_text(&mut self, clip: ClipRef) -> Result<Option<String>, Stop> {
        self.recorder.history_text(clip)
    }
    fn clipboard_at_start(&mut self) -> Result<Option<String>, Stop> {
        self.recorder.clipboard_at_start()
    }
    fn clipboard(&mut self) -> Result<Option<String>, Stop> {
        self.recorder.clipboard()
    }
    fn paste(&mut self, text: &str) -> Result<(), Stop> {
        self.recorder.paste(text)
    }
    fn key(&mut self, key: Key, mods: Mods, repeat: u32) -> Result<(), Stop> {
        self.recorder.key(key, mods, repeat)
    }
    fn select_all(&mut self) -> Result<(), Stop> {
        self.recorder.select_all()
    }
    fn cut(&mut self) -> Result<(), Stop> {
        self.recorder.cut()
    }
    fn copy(&mut self) -> Result<(), Stop> {
        self.recorder.copy()
    }
    fn select_word_left(&mut self, words: u32) -> Result<(), Stop> {
        self.recorder.select_word_left(words)
    }
    fn select_word_right(&mut self, words: u32) -> Result<(), Stop> {
        self.recorder.select_word_right(words)
    }
    fn wait(&mut self, ms: u32) -> Result<(), Stop> {
        self.recorder.wait(ms)
    }
    fn copy_wait(&mut self, ms: u32) -> Result<(), Stop> {
        self.recorder.copy_wait(ms)
    }
    fn paste_default(&mut self) -> Result<(), Stop> {
        self.recorder.paste_default()
    }
    fn to_clipboard(&mut self, clip: ClipRef) -> Result<(), Stop> {
        self.recorder.to_clipboard(clip)
    }
    fn set_clipboard(&mut self, text: &str) -> Result<(), Stop> {
        self.recorder.set_clipboard(text)
    }
    fn clear_clipboard(&mut self) -> Result<(), Stop> {
        self.recorder.clear_clipboard()
    }
    fn delete_clip(&mut self, clip: ClipRef) -> Result<(), Stop> {
        self.recorder.delete_clip(clip)
    }
    fn move_clip_top(&mut self, clip: ClipRef) -> Result<(), Stop> {
        self.recorder.move_clip_top(clip)
    }
    fn window(&mut self, window: Window, search: Option<&str>) -> Result<(), Stop> {
        self.recorder.window(window, search)
    }
    fn stay_open(&mut self) -> Result<(), Stop> {
        self.recorder.stay_open()
    }
    fn run(&mut self, spec: &RunSpec) -> Result<String, Stop> {
        self.recorder.run(spec)
    }
    fn open(&mut self, spec: &RunSpec, address: &str) -> Result<(), Stop> {
        self.recorder.open(spec, address)
    }
    fn run_declared(&mut self, spec: &RunSpec, input: Option<&str>) -> Result<String, Stop> {
        self.recorder.run_declared(spec, input)
    }
}

#[test]
fn a_host_that_dies_counts_as_crashed() {
    let connection = Connection::spawn(host_command(exe())).expect("host starts");
    let mut actions = KillsTheHost {
        recorder: recorder(),
        host: connection.process_id().expect("a process"),
    };
    let result = run(
        connection,
        "alert('x'); paste('after')",
        &parse(""),
        &mut actions,
        &Limits::default(),
    );
    assert_eq!(class(result), ScriptError::Crashed);
    assert_eq!(actions.recorder.actions(), []);
}

#[test]
fn the_host_creates_no_profile() {
    let home = std::env::temp_dir().join(format!("clipmonger-script-host-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut command = host_command(exe());
    for name in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
    ] {
        command.env(name, &home);
    }
    command.current_dir(&home);
    let connection = Connection::spawn(command).expect("host starts");
    let mut actions = recorder();
    let result = run(
        connection,
        "paste('x')",
        &parse(""),
        &mut actions,
        &Limits::default(),
    );
    assert_eq!(result, Ok(()));
    let made: Vec<_> = std::fs::read_dir(&home).unwrap().collect();
    std::fs::remove_dir_all(&home).unwrap();
    assert!(made.is_empty(), "{made:?}");
}
