//! The macro test vectors, written independently of the implementation.

use clipmonger_macrolib::{
    parse, run, Action, ClipRef, Key, Limits, Mods, Recorder, RunOutput, Stop, Window,
};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde_json::{json, Value};

fn cases() -> Vec<Value> {
    [
        include_str!("vectors.json"),
        include_str!("web_vectors.json"),
    ]
    .into_iter()
    .flat_map(|file| {
        let file: Value = serde_json::from_str(file).unwrap();
        file["cases"].as_array().unwrap().clone()
    })
    .collect()
}

fn key_name(key: Key) -> String {
    match key {
        Key::F(n) => format!("F{n}"),
        Key::Char(c) => c.to_string(),
        other => format!("{other:?}"),
    }
}

fn mods_name(mods: Mods) -> String {
    [
        (mods.ctrl, "ctrl"),
        (mods.alt, "alt"),
        (mods.shift, "shift"),
        (mods.meta, "meta"),
    ]
    .into_iter()
    .filter_map(|(held, name)| held.then_some(name))
    .collect::<Vec<_>>()
    .join("+")
}

fn clip(clip: ClipRef) -> Value {
    match clip {
        ClipRef::Index(n) => json!(n),
        ClipRef::Clicked => json!("clicked"),
    }
}

fn to_json(action: &Action) -> Value {
    match action {
        Action::Paste(text) => json!(["paste", text]),
        Action::Key(key, mods, n) => json!(["key", key_name(*key), mods_name(*mods), n]),
        Action::SelectAll => json!(["select_all"]),
        Action::Cut => json!(["cut"]),
        Action::Copy => json!(["copy"]),
        Action::SelectWordLeft(n) => json!(["select_word_left", n]),
        Action::SelectWordRight(n) => json!(["select_word_right", n]),
        Action::Wait(ms) => json!(["wait", ms]),
        Action::CopyWait(ms) => json!(["copy_wait", ms]),
        Action::PasteDefault => json!(["paste_default"]),
        Action::ToClipboard(c) => json!(["to_clipboard", clip(*c)]),
        Action::SetClipboard(text) => json!(["set_clipboard", text]),
        Action::ClearClipboard => json!(["clear_clipboard"]),
        Action::DeleteClip(c) => json!(["delete_clip", clip(*c)]),
        Action::MoveClipTop(c) => json!(["move_clip_top", clip(*c)]),
        Action::Window(window, text) => {
            let name = match window {
                Window::Search => "search",
                Window::Config => "config",
                Window::History => "history",
                Window::Clipboard => "clipboard",
                Window::Permanent => "permanent",
                Window::PasteSelected => "paste_selected",
            };
            json!(["window", name, text])
        }
        Action::StayOpen => json!(["stay_open"]),
        Action::Run(spec) => {
            let output = match spec.output {
                RunOutput::None => "none",
                RunOutput::Paste => "paste",
                RunOutput::Clipboard => "clipboard",
                RunOutput::Script => "script",
            };
            json!(["run", spec.command, {"input": spec.input, "output": output}])
        }
        Action::Open(spec, address) => json!(["open", spec.command, address]),
        Action::RunDeclared(spec, input) => json!(["run_declared", spec.command, input]),
        Action::Alert(text) => json!(["alert", text]),
    }
}

/// Runs one case and describes it the way the case's `expect` does.
fn outcome(case: &Value) -> Value {
    let history = case["history"].as_array().map_or_else(Vec::new, |items| {
        items
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    });
    let clipboard = match case.get("clipboard") {
        None => Some("clip".to_string()),
        Some(v) => v.as_str().map(str::to_string),
    };
    let now: DateTime = case["now"]
        .as_str()
        .unwrap_or("2026-03-05T14:07:09")
        .parse()
        .unwrap();
    let now = now.to_zoned_datetime(TimeZone::UTC).unwrap();
    let mut recorder = Recorder::new(history, clipboard, now)
        .with_run_output(case["run_output"].as_str().unwrap_or("out").to_string());
    if let Some(index) = case["clicked"].as_u64() {
        recorder = recorder.with_clicked(usize::try_from(index).unwrap());
    }
    let mut limits = Limits::default();
    if let Some(limit) = case["limit"].as_u64() {
        limits.max_bytes = usize::try_from(limit).unwrap();
    }

    let program = parse(case["source"].as_str().unwrap());
    let (refused, stopped) = match run(&program, &mut recorder, &limits) {
        Ok(()) => (None, None),
        Err(Stop::Refused(code)) => (Some(code.as_str()), None),
        Err(stop) => (None, Some(stop.code())),
    };
    let warnings: Vec<Value> = program
        .warnings()
        .iter()
        .map(|w| json!({"offset": w.pos.offset, "name": w.name}))
        .collect();
    json!({
        "actions": recorder.actions().iter().map(to_json).collect::<Vec<_>>(),
        "warnings": warnings,
        "refused": refused,
        "stopped": stopped,
    })
}

/// Runs the cases whose name starts with one of `prefixes`.
fn check(prefixes: &[&str]) {
    let mut ran = 0;
    let mut failed = Vec::new();
    for case in cases() {
        let name = case["name"].as_str().unwrap();
        if !prefixes.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        ran += 1;
        let got = outcome(&case);
        if got != case["expect"] {
            failed.push(format!("{name}\n  want {}\n  got  {got}", case["expect"]));
        }
    }
    assert!(ran > 0, "no case matches {prefixes:?}");
    assert!(
        failed.is_empty(),
        "{} of {ran} cases failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn all_vectors() {
    check(&[""]);
}

#[test]
fn injection_inserted_text_is_never_parsed() {
    check(&["inert_"]);
}

#[test]
fn injection_run_refuses_every_insert() {
    check(&["run_insert_refused", "web_refused_"]);
}

#[test]
fn clip_text_in_web_addresses() {
    check(&["web_"]);
}

#[test]
fn key_press_limit() {
    check(&["keys_201", "keys_total", "keys_huge", "keys_exactly"]);
}
