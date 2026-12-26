//! Macro scripts: what runs, when it is off, and what it may start. The host is
//! on a thread here; `tests/macro_script.rs` covers the process.
use std::path::Path;
use std::process::{Command, Stdio};

use super::super::test_dir::TestDir;
use super::super::TransferJobs;
use super::*;
use clipmonger_core::model::PermanentClip;

const CLIP: &str = "CLIP-SENTINEL-9a2e";

struct Rig {
    desk: Desk,
    /// Every question and alert, in order.
    asked: Arc<Mutex<Vec<Value>>>,
    /// Answers to give, first to last; nothing left means no answer.
    answers: Arc<Mutex<Vec<bool>>>,
}

impl Rig {
    fn new(tag: &str) -> Self {
        let desk = Desk::new(tag, &["older", CLIP]);
        desk.state.set_profile_dir(&desk.dir.0);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(Vec::<bool>::new()));
        let (seen, say) = (Arc::clone(&asked), Arc::clone(&answers));
        desk.state.macros.seams.lock().unwrap().asked =
            Some(Arc::new(move |state: &DaemonState, question: Value| {
                let id = question["id"].clone();
                seen.lock().unwrap().push(question);
                let mut say = say.lock().unwrap();
                if !say.is_empty() {
                    let run = say.remove(0);
                    state
                        .handle("macro.confirm_answer", &json!({"id": id, "run": run}))
                        .unwrap();
                }
            }));
        Self {
            desk,
            asked,
            answers,
        }
    }

    fn say(&self, answers: &[bool]) {
        *self.answers.lock().unwrap() = answers.to_vec();
    }

    fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }

    fn row(&self, id: &str) -> Value {
        let listed = self
            .desk
            .state
            .handle("permanent.list", &json!({}))
            .unwrap();
        listed["permanents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|clip| clip["id"] == id)
            .unwrap()
            .clone()
    }

    fn update(&self, id: &str, fields: &[(&str, Value)]) {
        let mut clip = self.row(id);
        for (key, value) in fields {
            clip[*key] = value.clone();
        }
        self.desk
            .state
            .handle("permanent.update", &json!({ "permanent": clip }))
            .unwrap();
    }

    fn make(&self, body: &str, js: &str, on: bool) -> String {
        let id = self.desk.create("x");
        self.update(
            &id,
            &[
                ("body", json!(body)),
                ("js", json!(js)),
                ("js_on", json!(on)),
            ],
        );
        id
    }

    fn exec(&self, id: &str) -> Vec<String> {
        self.desk.state.macros.states.lock().unwrap().clear();
        world(&self.desk.world).log.clear();
        let reply = self
            .desk
            .state
            .handle("permanent.exec", &json!({ "id": id }));
        // A refusal is read from the states.
        if let Ok(reply) = reply {
            assert_eq!(reply["started"], true, "{reply}");
        }
        self.desk.wait()
    }

    fn run(&self, body: &str, js: &str) -> Vec<String> {
        let id = self.make(body, js, true);
        self.exec(&id)
    }

    fn event(&self) -> Value {
        self.desk
            .state
            .macros
            .states
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap()
    }

    fn dir(&self) -> &Path {
        &self.desk.dir.0
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir().join(name)).unwrap_or_default()
    }

    /// A program, written by another process so that no descriptor of ours
    /// keeps it from starting.
    fn program(&self, name: &str, body: &str) -> String {
        let path = self.dir().join(name).display().to_string();
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\"", &path])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(
            &mut writer.stdin.take().unwrap(),
            format!("#!/bin/sh\ncd \"$(dirname \"$0\")\"\n{body}\n").as_bytes(),
        )
        .unwrap();
        assert!(writer.wait().unwrap().success());
        path
    }
}

const DONE: [&str; 2] = ["running", "done"];
const OFF: [&str; 1] = ["failed script_off"];

#[test]
fn a_script_pastes_reads_sets_and_deletes() {
    let rig = Rig::new("js-basic");
    let states = rig.run(
        "",
        "paste(getPopupClip(1)); setClipboard('set'); paste(getClipboard()); deletePopupClip(1)",
    );
    assert_eq!(states, DONE);
    assert_eq!(
        rig.desk.log(),
        ["paste older", "write set", "paste set", "restore set"]
    );
    assert_eq!(rig.desk.history(), [CLIP]);
}

#[test]
fn the_window_is_ready_before_the_script_and_not_at_its_first_paste() {
    let rig = Rig::new("js-ready");
    world(&rig.desk.world).note_ready = true;
    assert_eq!(rig.run("", "setClipboard('x'); paste('a')"), DONE);
    assert_eq!(
        rig.desk.log()[..3],
        ["ready", "write x", "paste a"],
        "{:?}",
        rig.desk.log()
    );
}

#[test]
fn the_text_runs_before_the_script_and_a_failure_of_it_skips_the_script() {
    let rig = Rig::new("js-order");
    assert_eq!(rig.run("t[TAB]", "paste('s')"), DONE);
    assert_eq!(rig.desk.log()[..3], ["paste t", "key Tab", "paste s"]);
    assert_eq!(
        rig.run("[TOCLIPBOARD=9]", "paste('s')"),
        ["running", "failed no_such_clip"]
    );
    rig.desk.assert_untouched();
}

#[test]
fn text_that_is_only_declarations_and_blanks_is_not_pasted() {
    let rig = Rig::new("js-blank");
    let body = "[RUN NAME=a]true[ENDRUN]\n\n  [RUN NAME=b]true[ENDRUN]\n\n";
    rig.say(&[true]);
    assert_eq!(rig.run(body, "paste('z')"), DONE);
    assert_eq!(rig.desk.log()[0], "paste z");
}

#[test]
fn a_script_that_is_off_runs_nothing() {
    let rig = Rig::new("js-off");
    let id = rig.make("text", "paste('s')", false);
    assert_eq!(rig.row(&id)["js_on"].as_bool(), None);
    assert_eq!(rig.exec(&id), OFF);
    rig.desk.assert_untouched();
    rig.update(&id, &[("js_on", json!(true))]);
    assert_eq!(rig.row(&id)["js_on"], true);
    assert_eq!(rig.exec(&id), DONE);
    // Another script under the old approval.
    let mut clip: PermanentClip = serde_json::from_value(rig.row(&id)).unwrap();
    clip.js = Some("paste('other')".into());
    rig.desk
        .state
        .store_read()
        .unwrap()
        .as_ref()
        .unwrap()
        .update_permanent(&clip)
        .unwrap();
    assert_eq!(rig.row(&id)["js_on"].as_bool(), None);
    assert_eq!(rig.exec(&id), OFF);
    rig.desk.assert_untouched();
    // And one edited without the tick.
    rig.update(&id, &[("js_on", json!(true))]);
    rig.update(
        &id,
        &[("js", json!("paste('new')")), ("js_on", json!(false))],
    );
    assert_eq!(rig.exec(&id), OFF);
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(rig.dir().join("script-approvals"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_macro_of_a_script_alone_is_made_with_it_on() {
    let rig = Rig::new("js-create");
    let made = rig
        .desk
        .state
        .handle(
            "permanent.create",
            &json!({"group": "Work", "name": "s", "body": "", "kind": "Macro",
                    "js": "paste('made')", "js_on": true}),
        )
        .unwrap();
    assert_eq!(made["permanent"]["js_on"], true, "{made}");
    let id = made["permanent"]["id"].as_str().unwrap();
    assert_eq!(rig.exec(id), DONE);
    assert_eq!(rig.desk.log()[0], "paste made");
    // A blank script does not stand in for the text.
    let refused = rig.desk.state.handle(
        "permanent.create",
        &json!({"group": "Work", "name": "n", "body": "", "kind": "Macro", "js": " \n"}),
    );
    assert!(refused.is_err(), "{refused:?}");
}

fn job(state: &DaemonState, method: &str, params: &Value) -> Value {
    let job = state.handle(method, params).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = state
            .handle("transfer.status", &json!({"job": job["job"]}))
            .unwrap();
        if status["state"] != "running" {
            return status;
        }
        assert!(Instant::now() < deadline, "the job hangs: {status}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn an_import_turns_no_script_on() {
    let rig = Rig::new("js-import");
    let _jobs = TransferJobs::start(&rig.desk.state);
    let id = rig.make("", "paste('s')", true);
    let name = rig.row(&id)["name"].clone();
    let out = TestDir(rig.dir().with_extension("out"));
    std::fs::create_dir_all(&out.0).unwrap();
    let file = out.0.join("export.zip").display().to_string();
    let state = &rig.desk.state;
    let status = job(
        state,
        "transfer.export",
        &json!({"path": file, "history": false, "permanents": true}),
    );
    assert_eq!(status["state"], "done", "{status}");
    state
        .handle("permanent.delete", &json!({"id": id}))
        .unwrap();
    let plan = job(state, "transfer.plan", &json!({"path": file}));
    let status = job(
        state,
        "transfer.apply",
        &json!({"path": file, "digest": plan["result"]["digest"]}),
    );
    assert_eq!(status["state"], "done", "{status}");
    let listed = state.handle("permanent.list", &json!({})).unwrap();
    let imported = listed["permanents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clip| clip["name"] == name)
        .expect("imported")
        .clone();
    assert_eq!(imported["js"], "paste('s')");
    assert_eq!(imported["js_on"].as_bool(), None);
    assert_eq!(rig.exec(imported["id"].as_str().unwrap()), OFF);
}

#[test]
fn a_restore_turns_every_script_off_or_is_refused() {
    let rig = Rig::new("js-restore");
    let id = rig.make("", "paste('s')", true);
    let archive = rig.dir().join("backup.zip").display().to_string();
    let state = &rig.desk.state;
    state
        .handle("backup.create", &json!({"dest": archive}))
        .unwrap();
    let restore = || state.handle("backup.restore", &json!({"src": archive}));
    restore().unwrap();
    assert_eq!(rig.row(&id)["js_on"].as_bool(), None);
    assert_eq!(rig.exec(&id), OFF);

    let _ = std::fs::remove_file(rig.dir().join("script-approvals"));
    std::fs::create_dir(rig.dir().join("script-approvals")).unwrap();
    assert_eq!(restore().unwrap_err().code, "unavailable");
}

#[test]
fn a_declared_command_is_asked_about_on_its_own() {
    let rig = Rig::new("js-ask");
    let program = rig.program("p.sh", "echo ran >> ran");
    let id = rig.make(&format!("[RUN]{program}[ENDRUN]"), "", false);
    rig.say(&[true]);
    assert_eq!(rig.exec(&id), DONE);
    eventually("ran", || rig.read("ran") == "ran\n");
    std::fs::remove_file(rig.dir().join("ran")).unwrap();

    let both = format!("[RUN]{program}[ENDRUN][RUN NAME=p]{program}[ENDRUN]");
    rig.update(
        &id,
        &[
            ("body", json!(both)),
            ("js", json!("run('p')")),
            ("js_on", json!(true)),
        ],
    );
    rig.say(&[true]);
    assert_eq!(rig.exec(&id), DONE);
    let asked = rig.asked();
    assert_eq!(asked.len(), 2, "the inline yes covered the declared one");
    assert_eq!(asked[0]["declared"], false);
    assert_eq!(asked[1]["declared"], true);
    eventually("ran twice", || rig.read("ran") == "ran\nran\n");
    assert_eq!(rig.exec(&id), DONE);
    assert_eq!(rig.asked().len(), 2, "asked again");
    // The first program is not waited for: one still running would write to
    // the file after it is removed below.
    eventually("ran four times", || rig.read("ran") == "ran\n".repeat(4));

    let other = format!("[RUN NAME=p]{program} more[ENDRUN]");
    rig.update(&id, &[("body", json!(other))]);
    std::fs::remove_file(rig.dir().join("ran")).unwrap();
    rig.say(&[false]);
    assert_eq!(rig.exec(&id), ["running", "stopped not_allowed"]);
    assert_eq!(rig.asked().len(), 3);
    rig.desk.assert_untouched();
    assert_eq!(rig.read("ran"), "");
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_declared_address_is_not_said_to_take_input() {
    let rig = Rig::new("js-address");
    rig.say(&[false]);
    assert_eq!(
        rig.run("[RUN NAME=a]https://example.org/[ENDRUN]", "run('a', 'x')"),
        ["running", "stopped not_allowed"]
    );
    let asked = rig.asked();
    assert_eq!(asked[0]["declared"], false, "{asked:?}");
    assert_eq!(asked[0]["input"], false, "{asked:?}");
}

#[test]
fn a_macro_without_a_script_never_asks_about_its_declarations() {
    let rig = Rig::new("js-unused");
    let id = rig.desk.create("[RUN NAME=p]\"unclosed[ENDRUN]hi");
    assert_eq!(rig.exec(&id), DONE);
    assert_eq!(rig.asked(), [] as [Value; 0]);
}

#[test]
fn input_reaches_standard_input_and_output_comes_back() {
    let rig = Rig::new("js-input");
    let program = rig.program(
        "p.sh",
        "printf '%s\\n' \"$@\" > argv; cat > stdin; echo out",
    );
    let body = format!("[RUN NAME=p OUTPUT=SCRIPT]{program} fixed[ENDRUN]");
    rig.say(&[true]);
    assert_eq!(rig.run(&body, "paste(run('p', 'INPUT-7c1;$HOME'))"), DONE);
    assert_eq!(rig.read("argv"), "fixed\n");
    assert_eq!(rig.read("stdin"), "INPUT-7c1;$HOME");
    assert!(
        rig.desk.log()[0].starts_with("paste out"),
        "{:?}",
        rig.desk.log()
    );
}

#[test]
fn blocked_programs_refuse_a_declaring_script_macro() {
    let rig = Rig::new("js-blocked");
    let id = rig.make("[RUN NAME=p]true[ENDRUN]", "run('p')", true);
    let mut config = clipmonger_core::Config::default();
    config.privacy.block_programs = true;
    rig.desk.state.set_config(config);
    assert_eq!(rig.exec(&id), ["failed programs_blocked"]);
    assert_eq!(rig.asked(), [] as [Value; 0]);
}

#[test]
fn an_alert_waits_and_the_window_must_be_back_before_the_next_paste() {
    let rig = Rig::new("js-alert");
    world(&rig.desk.world).note_returns = true;
    let id = rig.make("", "paste('a'); alert('hello'); paste('b')", true);
    rig.say(&[true]);
    assert_eq!(rig.exec(&id), DONE);
    assert_eq!(
        rig.desk.log()[..3],
        ["paste a", "returned", "paste b"],
        "{:?}",
        rig.desk.log()
    );
    let asked = rig.asked();
    assert_eq!(asked[0]["alert"], "hello");
    assert_eq!(asked[0]["name"], rig.row(&id)["name"]);
    assert_eq!(asked[0]["id"].as_str().unwrap().len(), 32);

    rig.say(&[false]);
    assert_eq!(rig.exec(&id), ["running", "stopped cancelled"]);
    assert_eq!(rig.desk.log()[0], "paste a");
    assert!(!rig.desk.log().contains(&"paste b".to_string()));

    rig.desk.state.macros.seams.lock().unwrap().answer_wait = Some(Duration::from_millis(100));
    assert_eq!(rig.exec(&id), ["running", "failed alert_unanswered"]);
    assert!(!rig.desk.log().contains(&"paste b".to_string()));
}

#[test]
fn where_typing_is_unavailable_only_typing_scripts_fail() {
    const NOWHERE: Fail = Fail::new("no_target", "There is no window to type into.");
    let rig = Rig::new("js-notype");
    world(&rig.desk.world).refuse = Some(NOWHERE);
    assert_eq!(rig.run("", "setClipboard(getClipboard() + '!')"), DONE);
    assert_eq!(rig.desk.log(), [format!("write {CLIP}!")]);
    assert_eq!(rig.run("", "paste('a')"), ["running", "failed no_target"]);
    rig.desk.assert_untouched();
    assert_eq!(rig.event()["message"], NOWHERE.message);

    *rig.desk.state.macros.factory.lock().unwrap() = Some(Arc::new(|_, _| Err(NOWHERE)));
    assert_eq!(rig.run("", "getClipboard()"), DONE);
    assert_eq!(rig.run("", "paste('a')"), ["running", "failed no_target"]);
    assert_eq!(
        rig.run("", "setClipboard('a')"),
        ["running", "failed no_target"]
    );
}

#[test]
fn a_script_error_says_where_and_never_what() {
    let rig = Rig::new("js-error");
    assert_eq!(
        rig.run("", "const a = 1;\n  nope();"),
        ["running", "failed script_reference"]
    );
    let event = rig.event();
    assert_eq!(event["line"], 2, "{event}");
    assert!(event["column"].is_u64(), "{event}");
    assert_eq!(
        rig.run("", "run('zz-private')"),
        ["running", "failed script_unknown_command"]
    );
    let message = rig.event()["message"].as_str().unwrap().to_string();
    assert!(message.contains("[RUN NAME="), "{message}");
    assert!(!message.contains("zz-private"), "{message}");
}

#[test]
fn a_clip_reaches_no_log_question_or_state() {
    let rig = Rig::new("js-secret");
    let program = rig.program("p.sh", "cat >/dev/null");
    let body = format!("[RUN NAME=p OUTPUT=SCRIPT]{program}[ENDRUN]");
    rig.say(&[true, true]);
    let states = rig.run(
        &body,
        "const s = getClipboard(); run('p', s); paste(s); setClipboard(s); alert('ok'); \
         throw new Error(s)",
    );
    assert_eq!(states, ["running", "failed script_other"]);
    let events = format!(
        "{:?}{:?}{}",
        rig.desk.state.macros.states.lock().unwrap(),
        rig.asked(),
        rig.read("script-approvals") + &rig.read("run-approvals")
    );
    assert!(!events.contains(CLIP), "{events}");
    let mut audited = false;
    for entry in std::fs::read_dir(rig.dir()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.contains("audit") || name.contains("log") {
            audited = true;
            assert!(!rig.read(&name).contains(CLIP), "{name}");
        }
    }
    assert!(audited);
}

#[test]
fn a_test_run_goes_through_the_script_and_does_nothing() {
    let rig = Rig::new("js-test");
    let test = |body: &str, js: &str| {
        rig.desk
            .state
            .handle("macro.test", &json!({"body": body, "js": js}))
            .unwrap()
    };
    let reply = test(
        "t[RUN NAME=c]cmd[ENDRUN]",
        "alert('hi'); paste(getClipboard()); run('c', 'in')",
    );
    assert_eq!(
        reply["actions"],
        json!([
            {"action": "paste", "text": "t"},
            {"action": "alert", "text": "hi"},
            {"action": "paste", "text": CLIP},
            {"action": "run", "command": "cmd", "shell": false, "input": true,
             "output": "none", "declared": true},
        ]),
        "{reply}"
    );
    assert!(reply["stopped"].is_null(), "{reply}");
    rig.desk.assert_untouched();
    assert_eq!(rig.asked(), [] as [Value; 0]);

    let reply = test("", "\nnope()");
    assert_eq!(reply["stopped"]["code"], "script_reference", "{reply}");
    assert_eq!(reply["stopped"]["line"], 2, "{reply}");
    // A text that stopped runs no script.
    let reply = test("[TOCLIPBOARD=9]", "paste('s')");
    assert_eq!(reply["stopped"]["code"], "no_such_clip", "{reply}");
    assert_eq!(reply["actions"], json!([]), "{reply}");
}

#[test]
fn a_script_does_not_let_the_text_press_one_of_our_hotkeys() {
    let rig = Rig::new("js-own-hotkey");
    rig.desk
        .state
        .handle(
            "permanent.create",
            &json!({"group": "Work", "name": "bound", "body": "x", "hotkey": "ctrl+shift+s"}),
        )
        .unwrap();
    let body = r#"a[KEY="011053"]"#;
    assert_eq!(rig.run(body, "paste('s')"), ["failed own_hotkey"]);
    rig.desk.assert_untouched();
    let reply = rig
        .desk
        .state
        .handle("macro.test", &json!({"body": body, "js": "paste('s')"}))
        .unwrap();
    assert_eq!(reply["refused"]["code"], "own_hotkey", "{reply}");
}

#[test]
fn a_macro_that_never_reaches_its_window_records_no_auto_switch() {
    let rig = Rig::new("js-ready-switch");
    let mut config = rig.desk.state.config.lock().unwrap().clone();
    config.popup.auto_switch = true;
    rig.desk.state.set_config(config);
    {
        let mut world = world(&rig.desk.world);
        world.program = Some("editor".into());
        world.fail_ready = true;
    }
    let id = rig.make("text", "paste('later')", true);
    rig.say(&[true]);
    let said = rig.exec(&id);
    assert_ne!(said.last().map(String::as_str), Some("done"), "{said:?}");
    assert_eq!(rig.desk.state.auto_switch_group(Some("editor")), None);
}

#[test]
fn a_cancelled_script_alert_does_not_record_an_auto_switch() {
    for (n, body, accepted, script, expected, recorded) in [
        (
            0,
            "",
            false,
            "alert('hello'); paste('text')",
            vec!["running", "stopped cancelled"],
            false,
        ),
        (
            1,
            "",
            true,
            "alert('hello'); paste('text')",
            vec!["running", "done"],
            true,
        ),
        (
            2,
            "",
            true,
            "alert('hello'); nope()",
            vec!["running", "failed script_reference"],
            true,
        ),
        (
            3,
            "text",
            false,
            "alert('hello'); paste('later')",
            vec!["running", "stopped cancelled"],
            false,
        ),
    ] {
        let rig = Rig::new(&format!("js-alert-switch-{n}"));
        let mut config = rig.desk.state.config.lock().unwrap().clone();
        config.popup.auto_switch = true;
        rig.desk.state.set_config(config);
        world(&rig.desk.world).program = Some("editor".into());
        let id = rig.make(body, script, true);
        rig.say(&[accepted]);
        assert_eq!(rig.exec(&id), expected);
        assert_eq!(rig.asked().len(), 1);
        if body.is_empty() && !accepted {
            rig.desk.assert_untouched();
        }
        assert_eq!(
            rig.desk.state.auto_switch_group(Some("editor")),
            recorded.then(|| "Work".into())
        );
        let stored = rig.desk.state.store_read().unwrap();
        assert_eq!(stored.as_ref().unwrap().auto_switch().is_empty(), !recorded);
    }
}
