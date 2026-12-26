//! `[RUN]` with real programs: what is asked, kept, passed on and ended.
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::methods::{MACRO_CONFIRM_TOPIC, MACRO_STATE_TOPIC};
use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};

use super::super::test_dir::TestDir;
use super::super::TransferJobs;
use super::*;

const CLIP: &str = "CLIP-SENTINEL-41c7";

/// The window that asks: records each question and answers as told.
#[derive(Clone, Default)]
struct Ui {
    questions: Arc<Mutex<Vec<Value>>>,
    /// Answers to give, first to last; nothing left means no answer.
    answers: Arc<Mutex<Vec<bool>>>,
}

impl Ui {
    fn say(&self, answers: &[bool]) {
        *self.answers.lock().unwrap() = answers.to_vec();
    }

    fn asked(&self) -> usize {
        self.questions.lock().unwrap().len()
    }
}

struct Bench {
    desk: Desk,
    ui: Ui,
}

impl Bench {
    fn new(tag: &str) -> Self {
        let desk = Desk::new(tag, &[CLIP]);
        desk.state.set_profile_dir(&desk.dir.0);
        let ui = Ui::default();
        let pretend = ui.clone();
        desk.state.macros.seams.lock().unwrap().asked =
            Some(Arc::new(move |state: &DaemonState, question: Value| {
                let id = question["id"].clone();
                pretend.questions.lock().unwrap().push(question);
                let mut answers = pretend.answers.lock().unwrap();
                if !answers.is_empty() {
                    let run = answers.remove(0);
                    state
                        .handle("macro.confirm_answer", &json!({"id": id, "run": run}))
                        .unwrap();
                }
            }));
        Self { desk, ui }
    }

    fn dir(&self) -> &Path {
        &self.desk.dir.0
    }

    fn path(&self, name: &str) -> String {
        self.dir().join(name).display().to_string()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir().join(name)).unwrap_or_default()
    }

    fn approvals(&self) -> String {
        self.read("run-approvals")
    }

    /// A program, written by another process so that no descriptor of ours
    /// keeps it from starting.
    fn script(&self, name: &str, body: &str) -> String {
        let path = self.path(name);
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\"", &path])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(
            &mut writer.stdin.take().unwrap(),
            format!("#!/bin/sh\n{body}\n").as_bytes(),
        )
        .unwrap();
        assert!(writer.wait().unwrap().success());
        path
    }

    fn set(&self, id: &str, field: &str, value: Value) {
        let listed = self
            .desk
            .state
            .handle("permanent.list", &json!({}))
            .unwrap();
        let mut clip = listed["permanents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|clip| clip["id"] == id)
            .unwrap()
            .clone();
        clip[field] = value;
        self.desk
            .state
            .handle("permanent.update", &json!({ "permanent": clip }))
            .unwrap();
    }

    /// A macro that runs in a shell.
    fn shell(&self, body: &str) -> String {
        let id = self.desk.create(body);
        self.set(&id, "run_in_shell", json!(true));
        id
    }

    fn start(&self, id: &str) {
        self.desk.state.macros.states.lock().unwrap().clear();
        let reply = self
            .desk
            .state
            .handle("permanent.exec", &json!({ "id": id }))
            .unwrap();
        assert_eq!(reply["started"], true, "{reply}");
    }

    fn exec(&self, id: &str) -> Vec<String> {
        self.start(id);
        self.desk.wait()
    }

    fn refused(&self, body: &str) -> String {
        self.desk.exec(body).expect_err(body).code
    }
}

const DONE: [&str; 2] = ["running", "done"];
const NOT_ALLOWED: [&str; 2] = ["running", "stopped not_allowed"];

fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pid_in(bench: &Bench, name: &str) -> String {
    eventually("no pid", || bench.read(name).ends_with('\n'));
    bench.read(name).trim().to_string()
}

fn alive(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with(['Z', 'X']))
    })
}

#[test]
fn nothing_happens_without_a_yes_and_a_yes_is_kept() {
    let bench = Bench::new("run-ask");
    let script = bench.script("p.sh", &format!("echo ran >> {}", bench.path("ran")));
    let id = bench
        .desk
        .create(&format!("before[TAB][RUN OUTPUT=PASTE]{script}[ENDRUN]"));

    bench.ui.say(&[false]);
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    bench.desk.assert_untouched();
    assert_eq!(bench.read("ran"), "");
    assert_eq!(bench.approvals(), "");

    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    assert_eq!(bench.read("ran"), "ran\n");
    let question = bench.ui.questions.lock().unwrap()[1].clone();
    assert_eq!(question["command"], script.as_str());
    assert_eq!(question["shell"], false);
    assert_eq!(question["input"], false);
    assert_eq!(question["output"], "paste");
    assert_eq!(question["id"].as_str().unwrap().len(), 32);
    assert_ne!(question["id"], bench.ui.questions.lock().unwrap()[0]["id"]);

    assert_eq!(bench.exec(&id), DONE);
    assert_eq!(bench.ui.asked(), 2, "asked again");
    assert_eq!(bench.read("ran"), "ran\nran\n");
    let approvals = bench.approvals();
    assert_eq!(approvals.lines().count(), 1);
    assert_eq!(approvals.trim().len(), 64);
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(bench.path("run-approvals"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn every_program_is_asked_about_before_the_first_step() {
    let bench = Bench::new("run-two");
    let one = bench.script("one.sh", &format!("echo one >> {}", bench.path("ran")));
    let two = bench.script("two.sh", &format!("echo two >> {}", bench.path("ran")));
    let id = bench
        .desk
        .create(&format!("a[TAB][RUN]{one}[ENDRUN][RUN]{two}[ENDRUN]"));
    bench.ui.say(&[true, false]);
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    assert_eq!(bench.ui.asked(), 2);
    bench.desk.assert_untouched();
    assert_eq!(bench.read("ran"), "");
    assert_eq!(bench.approvals(), "");
}

#[test]
fn any_change_of_what_was_approved_asks_again() {
    let bench = Bench::new("run-change");
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    for (body, shell) in [
        ("[RUN]true [ENDRUN]", false),
        ("[RUN]true x[ENDRUN]", false),
        ("[RUN]true[ENDRUN]", true),
        ("[RUN INPUT=CLIPBOARD]true[ENDRUN]", false),
        ("[RUN OUTPUT=PASTE]true[ENDRUN]", false),
        ("[RUN OUTPUT=CLIPBOARD]true[ENDRUN]", false),
    ] {
        bench.set(&id, "body", json!(body));
        bench.set(&id, "run_in_shell", json!(shell));
        let before = bench.ui.asked();
        bench.ui.say(&[false]);
        // A blank at the end is trimmed away: the same command.
        if body == "[RUN]true [ENDRUN]" {
            assert_eq!(bench.exec(&id), DONE);
            assert_eq!(bench.ui.asked(), before);
        } else {
            assert_eq!(bench.exec(&id), NOT_ALLOWED, "{body} {shell}");
            assert_eq!(bench.ui.asked(), before + 1, "{body} {shell}");
        }
    }
}

#[test]
fn a_hotkey_run_asks_the_same_way() {
    let bench = Bench::new("run-hotkey");
    let id = bench
        .desk
        .create(&format!("[RUN]touch {}[ENDRUN]", bench.path("ran")));
    bench.set(&id, "hotkey", json!("ctrl+alt+9"));
    let clip = bench.desk.state.macro_clip(id.parse().unwrap()).unwrap();
    bench.desk.state.macros.states.lock().unwrap().clear();
    bench.ui.say(&[false]);
    bench
        .desk
        .state
        .press_macro(&clip, clip.hotkey.as_deref().unwrap());
    assert_eq!(bench.desk.wait(), NOT_ALLOWED);
    assert_eq!(bench.ui.asked(), 1);
    assert!(!bench.dir().join("ran").exists());
}

#[test]
fn another_computer_is_asked_again_and_an_unknown_one_always() {
    let bench = Bench::new("run-machine");
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    let machine = |name: Option<&str>| {
        bench.desk.state.macros.seams.lock().unwrap().machine =
            Some(name.unwrap_or_default().into());
        let before = bench.ui.asked();
        bench.ui.say(&[true]);
        assert_eq!(bench.exec(&id), DONE);
        bench.ui.asked() - before
    };
    assert_eq!(machine(None), 1);
    assert_eq!(machine(None), 1);
    assert_eq!(bench.approvals(), "");
    assert_eq!(machine(Some("one")), 1);
    assert_eq!(machine(Some("one")), 0);
    assert_eq!(machine(Some("two")), 1);
}

#[test]
fn a_restore_drops_every_approval_or_is_refused() {
    let bench = Bench::new("run-restore");
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    let archive = bench.path("backup.zip");
    let restore = || {
        bench
            .desk
            .state
            .handle("backup.restore", &json!({"src": archive}))
    };
    bench
        .desk
        .state
        .handle("backup.create", &json!({"dest": archive}))
        .unwrap();
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    restore().unwrap();
    bench.ui.say(&[false]);
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    assert_eq!(bench.ui.asked(), 2);

    // A list that cannot be removed.
    std::fs::create_dir(bench.path("run-approvals")).unwrap();
    bench
        .desk
        .state
        .handle("history.delete", &json!({"clip": bench.desk.id_of(0)}))
        .unwrap();
    assert_eq!(restore().unwrap_err().code, "unavailable");
    assert_eq!(
        bench.desk.history(),
        Vec::<String>::new(),
        "restored anyway"
    );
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
fn an_import_drops_every_approval_or_is_refused() {
    let bench = Bench::new("run-import");
    let _jobs = TransferJobs::start(&bench.desk.state);
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    // An export file cannot be inside the profile.
    let out = TestDir(bench.dir().with_extension("out"));
    std::fs::create_dir_all(&out.0).unwrap();
    let file = out.0.join("export.zip").display().to_string();
    let state = &bench.desk.state;
    let status = job(
        state,
        "transfer.export",
        &json!({"path": file, "history": true, "permanents": true}),
    );
    assert_eq!(status["state"], "done", "{status}");
    let apply = || {
        let plan = job(state, "transfer.plan", &json!({"path": file}));
        job(
            state,
            "transfer.apply",
            &json!({"path": file, "digest": plan["result"]["digest"]}),
        )
    };
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    assert_eq!(apply()["state"], "done");
    bench.ui.say(&[false]);
    assert_eq!(bench.exec(&id), NOT_ALLOWED);

    state
        .handle("history.delete", &json!({"clip": bench.desk.id_of(0)}))
        .unwrap();
    std::fs::create_dir(bench.path("run-approvals")).unwrap();
    let status = apply();
    assert_eq!(status["error"]["code"], "unavailable", "{status}");
    assert_eq!(
        bench.desk.history(),
        Vec::<String>::new(),
        "imported anyway"
    );
}

#[test]
fn a_waiting_question_ends_with_the_macro() {
    for way in ["stop", "shutdown", "restore"] {
        let mut bench = Bench::new(&format!("run-waiting-{way}"));
        let id = bench.desk.create("a[RUN]true[ENDRUN]");
        let archive = bench.path("backup.zip");
        bench
            .desk
            .state
            .handle("backup.create", &json!({"dest": archive}))
            .unwrap();
        bench.start(&id);
        eventually("not asked", || bench.ui.asked() == 1);
        let began = Instant::now();
        match way {
            "stop" => {
                bench.desk.state.handle("macro.stop", &json!({})).unwrap();
            }
            "shutdown" => drop(bench.desk.runner.take()),
            _ => {
                bench
                    .desk
                    .state
                    .handle("backup.restore", &json!({"src": archive}))
                    .unwrap();
            }
        }
        assert_eq!(bench.desk.wait(), ["running", "stopped cancelled"], "{way}");
        assert!(began.elapsed() < Duration::from_secs(8), "{way}");
        bench.desk.assert_untouched();
        // The question is over, so its id is worth nothing.
        let late = json!({"id": bench.ui.questions.lock().unwrap()[0]["id"], "run": true});
        let error = bench
            .desk
            .state
            .handle("macro.confirm_answer", &late)
            .unwrap_err();
        assert_eq!(error.code, "unknown_confirm", "{way}");
    }
}

#[test]
fn only_the_right_id_answers_and_only_once() {
    let bench = Bench::new("run-id");
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    bench.start(&id);
    eventually("not asked", || bench.ui.asked() == 1);
    let right = bench.ui.questions.lock().unwrap()[0]["id"].clone();
    let answer = |id: &Value, run: Value| {
        bench
            .desk
            .state
            .handle("macro.confirm_answer", &json!({"id": id, "run": run}))
            .map_err(|e| e.code)
    };
    assert_eq!(
        answer(&json!("0".repeat(32)), json!(true)).unwrap_err(),
        "unknown_confirm"
    );
    assert_eq!(answer(&right, json!("yes")).unwrap_err(), "invalid_params");
    answer(&right, json!(false)).unwrap();
    assert!(answer(&right, json!(true)).is_err());
    assert_eq!(bench.desk.wait(), NOT_ALLOWED);
}

#[test]
fn no_window_or_no_answer_is_a_cancel() {
    let bench = Bench::new("run-silent");
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    bench.desk.state.macros.seams.lock().unwrap().answer_wait = Some(Duration::from_millis(200));
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    assert_eq!(bench.ui.asked(), 1);

    let spawned = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&spawned);
    bench
        .desk
        .state
        .attach_event_hub(EventHub::new(vec![TopicRule {
            topic: MACRO_CONFIRM_TOPIC.to_string(),
            exclusive: false,
        }]));
    bench.desk.state.set_ui_launcher(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        true
    }));
    {
        let mut seams = bench.desk.state.macros.seams.lock().unwrap();
        seams.asked = None;
        seams.answer_wait = None;
        seams.ui_wait = Some(Duration::from_millis(200));
    }
    let began = Instant::now();
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    assert!(began.elapsed() < Duration::from_secs(5));
    assert_eq!(spawned.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ui_that_starts_late_gets_the_question_and_its_answer_counts() {
    let bench = Bench::new("run-hub");
    bench.desk.state.macros.seams.lock().unwrap().asked = None;
    let hub = EventHub::new(vec![TopicRule {
        topic: MACRO_CONFIRM_TOPIC.to_string(),
        exclusive: false,
    }]);
    bench.desk.state.attach_event_hub(hub.clone());
    let sock = bench.dir().join("p.sock");
    let state = Arc::clone(&bench.desk.state);
    let handler: clipmonger_ipc::server::Handler =
        Arc::new(move |method, params| state.handle(&method, &params));
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, "token".to_string(), handler, options)
        .await
        .expect("bind");
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    bench.start(&id);
    let mut stream = Client::connect(&sock, "token")
        .unwrap()
        .subscribe(&[MACRO_CONFIRM_TOPIC], json!({"popup_hwnd": null}))
        .unwrap();
    let (sender, events) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(stream.next_event().unwrap().1));
    let question = events
        .recv_timeout(Duration::from_secs(10))
        .expect("no question");
    assert_eq!(question["command"], "true");
    Client::connect(&sock, "token")
        .unwrap()
        .call(
            "macro.confirm_answer",
            json!({"id": question["id"], "run": true}),
        )
        .unwrap();
    assert_eq!(bench.desk.wait(), DONE);
    std::mem::forget(server);
}

#[test]
fn the_privacy_switch_refuses_before_anything_is_asked() {
    let bench = Bench::new("run-blocked");
    let mut config = bench.desk.state.config.lock().unwrap().clone();
    config.privacy.block_programs = true;
    bench.desk.state.set_config(config);
    let error = bench
        .desk
        .exec("a[TAB][RUN]true[ENDRUN]")
        .expect_err("blocked");
    assert_eq!(error.code, "programs_blocked");
    assert!(error.message.ends_with('.'), "{}", error.message);
    assert_eq!(bench.ui.asked(), 0);
    bench.desk.assert_untouched();
    let test = bench
        .desk
        .state
        .handle("macro.test", &json!({"body": "[RUN]true[ENDRUN]"}))
        .unwrap();
    assert_eq!(test["refused"]["code"], "programs_blocked", "{test}");
}

#[test]
fn unknown_privacy_settings_refuse_programs() {
    let bench = Bench::new("run-unknown");
    let profile = std::path::PathBuf::from(bench.path("broken-profile"));
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join("config.toml"), "[privacy\n").unwrap();
    // No copy of a readable file beside it, so nothing says what was chosen.
    let config = DaemonState::load_profile_config(&profile);
    assert_eq!(
        config.file_fallback,
        Some(clipmonger_core::config::FileFallback::Nothing)
    );
    bench.desk.state.set_config(config);
    let error = bench
        .desk
        .exec("a[TAB][RUN]true[ENDRUN]")
        .expect_err("blocked");
    assert_eq!(error.code, "programs_blocked");
    assert_eq!(bench.ui.asked(), 0);
    bench.desk.assert_untouched();
}

#[test]
fn clip_text_reaches_standard_input_and_nothing_else() {
    let bench = Bench::new("run-stdin");
    let out = |name: &str| bench.path(name);
    let body = format!(
        "[RUN INPUT=CLIPBOARD]cat /proc/$$/cmdline > {}; env > {}; cat > {}[ENDRUN][RUN]false[ENDRUN]",
        out("argv"),
        out("env"),
        out("stdin"),
    );
    let id = bench.shell(&body);
    bench.ui.say(&[true, true]);
    assert_eq!(bench.exec(&id), DONE);
    eventually("no input", || bench.read("stdin") == CLIP);
    assert!(
        bench.read("argv").starts_with("sh\0-c\0"),
        "{}",
        bench.read("argv")
    );
    assert!(!bench.read("argv").contains(CLIP));
    assert!(!bench.read("env").contains(CLIP));
    let asked = format!("{:?}", bench.ui.questions.lock().unwrap());
    assert!(!asked.contains(CLIP), "{asked}");
    let states = format!("{:?}", bench.desk.state.macros.states.lock().unwrap());
    assert!(!states.contains(CLIP), "{states}");
    eventually("no audit", || {
        bench.read("audit.log").matches("\"end\"").count() == 2
    });
    let audit = bench.read("audit.log");
    assert!(!audit.contains(CLIP), "{audit}");
    assert!(!audit.contains("cmdline"), "{audit}");
    assert!(
        audit.contains("exit 0") && audit.contains("exit 1"),
        "{audit}"
    );
    let hash = bench.approvals().lines().next().unwrap().to_string();
    assert_eq!(audit.matches(&hash).count(), 2, "{audit}");

    // A failure says nothing of the input either.
    let id = bench.shell("[RUN INPUT=CLIPBOARD OUTPUT=PASTE]cat >/dev/null; exit 3[ENDRUN]");
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), ["running", "failed run_failed"]);
    let states = format!("{:?}", bench.desk.state.macros.states.lock().unwrap());
    assert!(!states.contains(CLIP), "{states}");
}

#[test]
fn output_is_pasted_and_words_are_not_expanded() {
    let bench = Bench::new("run-output");
    let script = bench.script(
        "args.sh",
        "for a in \"$@\"; do printf '<%s>' \"$a\"; done; echo",
    );
    bench.ui.say(&[true]);
    let id = bench.desk.create(&format!(
        "a [RUN OUTPUT=PASTE]{script} $HOME * 'two  words' x\"y z\" \\n[ENDRUN] b"
    ));
    assert_eq!(bench.exec(&id), DONE);
    assert_eq!(
        bench.desk.log()[0],
        "paste a <$HOME><*><two  words><xy z><\\n> b"
    );
}

#[test]
fn output_to_the_clipboard_is_cut_at_a_character() {
    let bench = Bench::new("run-big");
    let id = bench
        .shell("[RUN OUTPUT=CLIPBOARD]printf x; yes é | tr -d '\\n' | head -c 2000000[ENDRUN]");
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    let clipboard = bench.desk.clipboard();
    assert_eq!(clipboard.len(), (1 << 20) - 1);
    assert!(clipboard.ends_with('é') && !clipboard.contains('\u{fffd}'));
}

#[test]
fn programs_start_at_home_without_our_variables() {
    let bench = Bench::new("run-env");
    std::env::set_var("CLIPMONGER_T5_TOKEN", "ours");
    std::env::set_var("CM_T5_TOKEN", "ours");
    std::env::set_var("T5_KEPT", "theirs");
    let id = bench.shell(&format!(
        "[RUN OUTPUT=CLIPBOARD]env > {}; pwd -P[ENDRUN]",
        bench.path("env")
    ));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    let env = bench.read("env");
    assert!(env.contains("T5_KEPT=theirs"), "{env}");
    // All that is ours is the mark that finds the run's processes again.
    let ours: Vec<&str> = env
        .lines()
        .filter(|line| line.starts_with("CLIPMONGER_") || line.starts_with("CM_"))
        .filter_map(|line| line.split('=').next())
        .collect();
    let mark: &[&str] = if cfg!(target_os = "linux") {
        &["CLIPMONGER_RUN_TREE"]
    } else {
        &[]
    };
    assert_eq!(ours, mark);
    let home = std::fs::canonicalize(std::env::home_dir().unwrap()).unwrap();
    assert_eq!(bench.desk.clipboard(), home.display().to_string());
}

#[test]
fn the_limit_ends_the_whole_tree() {
    let bench = Bench::new("run-limit");
    bench.desk.state.macros.seams.lock().unwrap().run_limit = Some(Duration::from_millis(1500));
    // Waited for, with a grandchild.
    let id = bench.shell(&format!(
        "[RUN OUTPUT=PASTE]sleep 60 & echo $! > {}; wait[ENDRUN]after",
        bench.path("waited")
    ));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), ["running", "failed run_timeout"]);
    let pid = pid_in(&bench, "waited");
    eventually("the grandchild lives", || !alive(&pid));
    bench.desk.assert_untouched();

    // Waited for, and it leaves something behind that holds no pipe.
    let id = bench.shell(&format!(
        "[RUN OUTPUT=CLIPBOARD]sleep 60 >/dev/null & echo $! > {}[ENDRUN]",
        bench.path("left")
    ));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    let pid = pid_in(&bench, "left");
    assert!(alive(&pid));
    eventually("the leftover lives", || !alive(&pid));
}

#[test]
fn stop_and_shutdown_end_waited_for_trees() {
    for way in ["stop", "shutdown"] {
        let mut bench = Bench::new(&format!("run-kill-{way}"));
        let id = bench.shell(&format!(
            "[RUN]sleep 2; echo ok > {}[ENDRUN]\
             [RUN OUTPUT=PASTE]sleep 60 & echo $! > {}; wait[ENDRUN]after",
            bench.path("started"),
            bench.path("waited")
        ));
        bench.ui.say(&[true, true]);
        bench.start(&id);
        let pid = pid_in(&bench, "waited");
        match way {
            "stop" => {
                bench.desk.state.handle("macro.stop", &json!({})).unwrap();
            }
            _ => drop(bench.desk.runner.take()),
        }
        assert_eq!(bench.desk.wait(), ["running", "stopped cancelled"], "{way}");
        eventually("the grandchild lives", || !alive(&pid));
        bench.desk.assert_untouched();
        // The program the same macro only started is left alone.
        eventually("the started program was ended", || {
            bench.read("started") == "ok\n"
        });
    }
}

#[test]
fn a_started_program_outlives_the_limit() {
    let bench = Bench::new("run-stays");
    bench.desk.state.macros.seams.lock().unwrap().run_limit = Some(Duration::from_millis(300));
    let id = bench.shell(&format!(
        "[RUN]sleep 2; echo ok > {}; exit 7[ENDRUN]",
        bench.path("marker")
    ));
    bench.ui.say(&[true]);
    let began = Instant::now();
    assert_eq!(bench.exec(&id), DONE);
    assert!(began.elapsed() < Duration::from_millis(1500), "waited");
    eventually("ended at the limit", || bench.read("marker") == "ok\n");
    eventually("no end line", || bench.read("audit.log").contains("exit 7"));
    let audit = bench.read("audit.log");
    assert!(
        !audit.contains("timeout") && !audit.contains("killed"),
        "{audit}"
    );
}

#[test]
fn a_started_program_outlives_clipmonger() {
    let mut bench = Bench::new("run-outlives");
    let id = bench.shell(&format!(
        "[RUN]sleep 2; echo ok > {}[ENDRUN]",
        bench.path("marker")
    ));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    let began = Instant::now();
    drop(bench.desk.runner.take());
    assert!(began.elapsed() < Duration::from_millis(1500), "waited");
    eventually("ended with Clipmonger", || bench.read("marker") == "ok\n");
    assert!(!bench.read("audit.log").contains("killed"));
}

/// A session of its own means no process group and no terminal of ours.
#[test]
#[allow(unsafe_code)]
fn a_started_program_gets_nothing_of_ours_but_its_three_streams() {
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    let bench = Bench::new("run-detached");
    let report = |name: &str| {
        format!(
            "echo $$ > {0}.pid; ps -o sid= -p $$ > {0}.sid",
            bench.path(name)
        )
    };
    let opener = bench.script(
        "opener",
        &format!("{}; echo ok > {}", report("opener"), bench.path("opened")),
    );
    bench.desk.state.macros.seams.lock().unwrap().opener = Some(opener.into());
    // A copy made by dup stays open in programs, as a careless library's may.
    let file = std::fs::File::create(bench.path("ours")).unwrap();
    // SAFETY: the copy is a new descriptor that only this test owns.
    let _inherited = unsafe { OwnedFd::from_raw_fd(libc::dup(file.as_raw_fd())) };
    // What the shell becomes holds what it was given and nothing of the
    // shell's own.
    let id = bench.shell(&format!("[RUN]{}; exec sleep 3[ENDRUN]", report("program")));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    let pid = pid_in(&bench, "program.pid");
    let proc = |entry: &str| Path::new("/proc").join(&pid).join(entry);
    eventually("no sleep", || {
        std::fs::read_to_string(proc("comm")).is_ok_and(|name| name == "sleep\n")
    });
    // For a moment after the exec it may hold a library open, or not be ours
    // to look into yet.
    let listed = || -> std::io::Result<Vec<std::ffi::OsString>> {
        let mut fds = std::fs::read_dir(proc("fd"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        fds.sort();
        Ok(fds)
    };
    let until = Instant::now() + Duration::from_secs(2);
    while !listed().is_ok_and(|fds| fds == ["0", "1", "2"]) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(listed().unwrap(), ["0", "1", "2"]);
    for stream in ["fd/0", "fd/1", "fd/2"] {
        assert_eq!(
            std::fs::read_link(proc(stream)).unwrap(),
            Path::new("/dev/null")
        );
    }
    let own_session = |name: &str| {
        let pid = bench.read(&format!("{name}.pid"));
        assert_eq!(
            bench.read(&format!("{name}.sid")).trim(),
            pid.trim(),
            "{name}"
        );
    };
    own_session("program");
    bench.ui.say(&[true]);
    let id = bench.desk.create("[RUN]https://example.org/[ENDRUN]");
    assert_eq!(bench.exec(&id), DONE);
    eventually("not opened", || bench.read("opened") == "ok\n");
    own_session("opener");
    // A program that is waited for gets nothing more of ours.
    let id = bench.shell(&format!(
        "[RUN OUTPUT=CLIPBOARD]ls -l /proc/$$/fd > {}; true[ENDRUN]",
        bench.path("waited.fds")
    ));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    let fds = bench.read("waited.fds");
    assert!(fds.contains(" -> "), "{fds}");
    assert!(!fds.contains("/ours"), "{fds}");
}

/// Pins today's behaviour: the whole clip, then the end of it, also when the
/// program starts to read after the macro is over.
#[test]
fn a_started_program_reads_the_whole_clip_and_its_end() {
    let bench = Bench::new("run-late-reader");
    // More than a pipe holds.
    let clip = "0123456789abcdef".repeat(20_000);
    report(&bench.desk.state, &clip, false);
    let id = bench.shell(&format!(
        "[RUN INPUT=CLIPBOARD]sleep 1; cat > {}; echo ok > {}[ENDRUN]",
        bench.path("stdin"),
        bench.path("eof")
    ));
    bench.ui.say(&[true]);
    let began = Instant::now();
    assert_eq!(bench.exec(&id), DONE);
    assert!(began.elapsed() < Duration::from_millis(900), "held up");
    eventually("no end of input", || bench.read("eof") == "ok\n");
    assert!(bench.read("stdin") == clip, "not the whole clip");
}

#[test]
fn addresses_and_documents_go_to_the_opener() {
    let bench = Bench::new("run-open");
    let opener = bench.script(
        "opener",
        &format!("printf '%s\\n' \"$@\" >> {}", bench.path("opened")),
    );
    bench.desk.state.macros.seams.lock().unwrap().opener = Some(opener.into());
    std::fs::write(bench.path("notes.txt"), "x").unwrap();
    std::fs::create_dir(bench.path("a folder")).unwrap();
    let mut listed = String::new();
    for target in [
        "https://example.org/a?b=1&c=$HOME".to_string(),
        "MAILTO:someone@example.org".to_string(),
        bench.path("notes.txt"),
        bench.path("a folder"),
    ] {
        bench.ui.say(&[true]);
        let id = bench.desk.create(&format!("[RUN]{target}[ENDRUN]"));
        assert_eq!(bench.exec(&id), DONE, "{target}");
        listed.push_str(&target);
        listed.push('\n');
        eventually(&target, || bench.read("opened") == listed);
    }
    let asked = bench.ui.asked();
    for (body, code) in [
        ("[RUN]ftp://example.org/[ENDRUN]", "bad_scheme"),
        ("[RUN]javascript:alert(1)[ENDRUN]", "bad_scheme"),
        ("[RUN]\"vbscript:x\"[ENDRUN]", "bad_scheme"),
        (
            "[RUN OUTPUT=PASTE]https://example.org/[ENDRUN]",
            "bad_command",
        ),
        ("[RUN]echo 'x[ENDRUN]", "bad_command"),
        ("[RUN] [ENDRUN]", "bad_run"),
    ] {
        assert_eq!(bench.refused(body), code, "{body}");
    }
    assert_eq!(bench.ui.asked(), asked);
}

#[test]
fn a_test_run_lists_the_program_and_starts_nothing() {
    let bench = Bench::new("run-test");
    let ran = bench.path("ran");
    let reply = bench
        .desk
        .state
        .handle(
            "macro.test",
            &json!({"body": format!("[RUN INPUT=CLIPBOARD OUTPUT=CLIPBOARD]touch {ran}[ENDRUN]"),
                    "run_in_shell": true}),
        )
        .unwrap();
    assert_eq!(reply["refused"], Value::Null, "{reply}");
    assert_eq!(
        reply["actions"][0],
        json!({"action": "run", "command": format!("touch {ran}"), "shell": true,
               "input": true, "output": "clipboard"}),
        "{reply}"
    );
    assert!(!bench.dir().join("ran").exists());
    assert_eq!(bench.ui.asked(), 0);
    assert!(!bench.dir().join("audit.log").exists());
}

/// Ways a program leaves the process group it was started in. Each writes
/// its own id to the file and stays.
#[cfg(target_os = "linux")]
#[test]
fn what_leaves_the_group_of_a_waited_for_program_ends_with_it() {
    let mut survivors = Vec::new();
    for way in ["limit", "stop", "shutdown"] {
        for form in ["setsid", "daemon", "timeout", "script"] {
            let tag = format!("{form}-{way}");
            let mut bench = Bench::new(&format!("run-escape-{tag}"));
            if way == "limit" {
                bench.desk.state.macros.seams.lock().unwrap().run_limit =
                    Some(Duration::from_millis(1500));
            }
            let stays = format!("sh -c 'echo $$ > {}; exec sleep 20'", bench.path("pid"));
            let line = match form {
                "setsid" => format!("setsid {stays} & sleep 20"),
                "daemon" => format!("(setsid {stays} >/dev/null 2>&1 &); sleep 20"),
                "timeout" => format!("timeout 60 {stays}; true"),
                _ => bench.script("script", &format!("timeout 60 {stays}\ntrue")),
            };
            let body = format!("[RUN OUTPUT=PASTE]{line}[ENDRUN]after");
            let id = if form == "script" {
                bench.desk.create(&body)
            } else {
                bench.shell(&body)
            };
            bench.ui.say(&[true]);
            bench.start(&id);
            let pid = pid_in(&bench, "pid");
            match way {
                "stop" => {
                    bench.desk.state.handle("macro.stop", &json!({})).unwrap();
                }
                "shutdown" => drop(bench.desk.runner.take()),
                _ => {}
            }
            let expected = if way == "limit" {
                "failed run_timeout"
            } else {
                "stopped cancelled"
            };
            assert_eq!(bench.desk.wait(), ["running", expected], "{tag}");
            let until = Instant::now() + Duration::from_secs(2);
            while alive(&pid) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            if alive(&pid) {
                let _ = Command::new("kill").args(["-KILL", &pid]).status();
                survivors.push(tag);
            }
        }
    }
    assert!(survivors.is_empty(), "still running: {survivors:?}");
}

#[test]
fn stop_ends_what_an_earlier_program_left_behind() {
    let bench = Bench::new("run-stop-left");
    let id = bench.shell(&format!(
        "[RUN OUTPUT=CLIPBOARD]sleep 60 >/dev/null & echo $! > {}[ENDRUN]\
         [RUN OUTPUT=PASTE]echo $$ > {}; exec sleep 60[ENDRUN]",
        bench.path("left"),
        bench.path("second")
    ));
    bench.ui.say(&[true, true]);
    bench.start(&id);
    pid_in(&bench, "second");
    let pid = pid_in(&bench, "left");
    assert!(alive(&pid));
    bench.desk.state.handle("macro.stop", &json!({})).unwrap();
    assert_eq!(bench.desk.wait(), ["running", "stopped cancelled"]);
    eventually("the leftover lives", || !alive(&pid));
}

/// A hub for `topic` with nobody subscribed yet, and its socket.
async fn unheard(bench: &Bench, topic: &str) -> (Server, std::path::PathBuf) {
    let hub = EventHub::new(vec![TopicRule {
        topic: topic.to_string(),
        exclusive: false,
    }]);
    bench.desk.state.attach_event_hub(hub.clone());
    let sock = bench.dir().join("u.sock");
    let state = Arc::clone(&bench.desk.state);
    let handler: clipmonger_ipc::server::Handler =
        Arc::new(move |method, params| state.handle(&method, &params));
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let server = Server::bind_with(&sock, "token".to_string(), handler, options)
        .await
        .expect("bind");
    (server, sock)
}

/// The events a subscriber of `topic` that arrives now gets.
fn late_events(sock: &Path, topic: &str) -> std::sync::mpsc::Receiver<Value> {
    let mut stream = Client::connect(sock, "token")
        .unwrap()
        .subscribe(&[topic], json!({}))
        .unwrap();
    let (sender, events) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((_, event)) = stream.next_event() {
            if sender.send(event).is_err() {
                break;
            }
        }
    });
    events
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_nobody_answered_in_time_is_not_kept_for_a_later_window() {
    let bench = Bench::new("run-expired");
    {
        let mut seams = bench.desk.state.macros.seams.lock().unwrap();
        seams.asked = None;
        seams.answer_wait = Some(Duration::from_millis(200));
    }
    let (server, sock) = unheard(&bench, MACRO_CONFIRM_TOPIC).await;
    let id = bench.desk.create("[RUN]true[ENDRUN]");
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    let events = late_events(&sock, MACRO_CONFIRM_TOPIC);
    let late = events.recv_timeout(Duration::from_secs(1));
    assert!(late.is_err(), "{late:?}");
    std::mem::forget(server);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_no_window_hears_starts_one_and_waits_for_it() {
    let bench = Bench::new("run-unheard");
    let (server, sock) = unheard(&bench, MACRO_STATE_TOPIC).await;
    let spawned = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&spawned);
    bench.desk.state.set_ui_launcher(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        true
    }));
    let good = bench.desk.create("[RUN OUTPUT=CLIPBOARD]true[ENDRUN]");
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&good), DONE);
    let bad = bench.desk.create("[RUN OUTPUT=CLIPBOARD]false[ENDRUN]");
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&bad), ["running", "failed run_failed"]);
    eventually("no window", || spawned.load(Ordering::SeqCst) > 0);
    assert_eq!(spawned.load(Ordering::SeqCst), 1);
    let events = late_events(&sock, MACRO_STATE_TOPIC);
    let event = events
        .recv_timeout(Duration::from_secs(5))
        .expect("the failure was lost");
    assert_eq!(event["state"], "failed", "{event}");
    assert_eq!(event["code"], "run_failed", "{event}");
    std::mem::forget(server);
}

const SEARCH: &str = "https://example.org:8443/s?q=[CLIPBRD]";

/// The addresses handed to the opener, one a line.
fn pretend_opener(bench: &Bench) {
    let opener = bench.script(
        "opener",
        &format!("printf '%s\\n' \"$@\" >> {}", bench.path("opened")),
    );
    bench.desk.state.macros.seams.lock().unwrap().opener = Some(opener.into());
}

fn web(tag: &str) -> Bench {
    let bench = Bench::new(tag);
    pretend_opener(&bench);
    bench
}

#[test]
fn a_web_search_asks_once_and_sends_the_clip_encoded() {
    let bench = web("web-asks");
    let id = bench.desk.create(&format!("[RUN]{SEARCH}[ENDRUN]"));
    let base = "https://example.org:8443/s?q=";
    report(&bench.desk.state, "two words&a#b\nc", false);
    bench.ui.say(&[false]);
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    assert_eq!(bench.read("opened"), "");
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    let mut listed = format!("{base}two%20words%26a%23b%0Ac\n");
    eventually("not opened", || bench.read("opened") == listed);
    let question = bench.ui.questions.lock().unwrap()[1].clone();
    assert_eq!(question["command"], SEARCH);
    assert_eq!(question["site"], "example.org:8443");

    report(&bench.desk.state, "second", false);
    assert_eq!(bench.exec(&id), DONE);
    listed = format!("{listed}{base}second\n");
    eventually("not opened again", || bench.read("opened") == listed);
    assert_eq!(bench.ui.asked(), 2, "asked again");
    assert_eq!(bench.approvals().lines().count(), 1);

    bench.set(&id, "body", json!(format!("[RUN]{SEARCH}&l=en[ENDRUN]")));
    bench.ui.say(&[false]);
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    assert_eq!(bench.ui.asked(), 3, "a changed address is asked about");
}

#[test]
fn a_question_about_a_program_names_no_site() {
    let bench = web("web-nosite");
    let id = bench.desk.create("[RUN]https://example.org/[ENDRUN]");
    bench.ui.say(&[false]);
    assert_eq!(bench.exec(&id), NOT_ALLOWED);
    assert_eq!(bench.ui.questions.lock().unwrap()[0]["site"], Value::Null);
}

#[test]
fn the_privacy_switch_refuses_a_web_search() {
    let bench = web("web-blocked");
    let mut config = bench.desk.state.config.lock().unwrap().clone();
    config.privacy.block_programs = true;
    bench.desk.state.set_config(config);
    assert_eq!(
        bench.refused(&format!("[RUN]{SEARCH}[ENDRUN]")),
        "programs_blocked"
    );
    assert_eq!(bench.ui.asked(), 0);
    assert_eq!(bench.read("opened"), "");
}

#[test]
fn the_shell_tick_refuses_a_web_search_up_front() {
    let bench = web("web-shell");
    let id = bench.shell(&format!("a[TAB][RUN]{SEARCH}[ENDRUN]"));
    bench.ui.say(&[true]);
    let refused = bench
        .desk
        .state
        .handle("permanent.exec", &json!({ "id": id }))
        .expect_err("refused");
    assert_eq!(refused.code, "run_has_insert");
    assert_eq!(bench.ui.asked(), 0);
    bench.desk.assert_untouched();
    let test = bench
        .desk
        .state
        .handle(
            "macro.test",
            &json!({"body": format!("[RUN]{SEARCH}[ENDRUN]"), "run_in_shell": true}),
        )
        .unwrap();
    assert_eq!(test["refused"]["code"], "run_has_insert", "{test}");
    assert_eq!(bench.read("opened"), "");
}

#[test]
fn an_address_over_the_limit_opens_nothing() {
    let bench = web("web-long");
    let base = "https://example.org/?q=";
    report(&bench.desk.state, &"a".repeat(8001 - base.len()), false);
    let id = bench.desk.create(&format!("[RUN]{base}[CLIPBRD][ENDRUN]"));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), ["running", "failed address_too_long"]);
    assert_eq!(bench.read("opened"), "");
    assert_eq!(bench.read("audit.log"), "");
}

#[test]
fn a_test_run_names_the_site_and_never_the_built_address() {
    let bench = web("web-test");
    let reply = bench
        .desk
        .state
        .handle(
            "macro.test",
            &json!({"body": format!("[RUN]{SEARCH}[ENDRUN]")}),
        )
        .unwrap();
    assert_eq!(reply["refused"], Value::Null, "{reply}");
    assert_eq!(
        reply["actions"],
        json!([{"action": "open", "command": SEARCH, "site": "example.org:8443"}]),
        "{reply}"
    );
    assert!(!reply.to_string().contains(CLIP), "{reply}");
    assert_eq!(bench.ui.asked(), 0);
    assert_eq!(bench.read("opened"), "");
}

/// Run again as a child, so that what the service prints can be read.
#[test]
fn the_clip_of_a_web_search_is_in_no_log() {
    const CHILD: &str = "CLIPMONGER_TEST_WEB_LOG";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_string();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let printed = [child.stdout, child.stderr].concat();
        let printed = String::from_utf8_lossy(&printed);
        assert!(child.status.success(), "{printed}");
        assert!(printed.contains("run_failed"), "{printed}");
        assert!(!printed.contains(CLIP), "{printed}");
        return;
    }
    let bench = web("web-log");
    let id = bench.desk.create(&format!("[RUN]{SEARCH}[ENDRUN]"));
    bench.ui.say(&[true]);
    assert_eq!(bench.exec(&id), DONE);
    eventually("not opened", || bench.read("opened").contains(CLIP));
    let mut told = bench.ui.questions.lock().unwrap()[0].to_string();
    let states = |bench: &Bench| {
        let states = bench.desk.state.macros.states.lock().unwrap();
        states.iter().map(Value::to_string).collect::<String>()
    };
    told += &states(&bench);
    // Also when nothing can open it.
    bench.desk.state.macros.seams.lock().unwrap().opener = Some(bench.path("missing").into());
    assert_eq!(bench.exec(&id), ["running", "failed run_failed"]);
    told += &states(&bench);
    for name in ["audit.log", "run-approvals"] {
        let kept = bench.read(name);
        assert!(!kept.is_empty(), "{name}");
        told += &kept;
    }
    for entry in std::fs::read_dir(bench.dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "log") {
            told += &std::fs::read_to_string(path).unwrap();
        }
    }
    assert!(!told.contains(CLIP), "{told}");
    assert!(!told.contains("?q=CLIP"), "{told}");
}

/// Ends what a test's `sleep` marks left behind, also when the test fails.
#[cfg(target_os = "linux")]
struct Sleeps(Vec<String>);

#[cfg(target_os = "linux")]
impl Sleeps {
    /// A sleep length no other test and no other test process uses.
    fn mark(&mut self) -> String {
        let mark = format!("31.{}{:02}", std::process::id(), self.0.len());
        self.0.push(mark.clone());
        mark
    }

    fn running(mark: &str) -> Vec<String> {
        std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|pid| {
                std::fs::read(format!("/proc/{pid}/cmdline"))
                    .is_ok_and(|line| line.split(|b| *b == 0).any(|a| a == mark.as_bytes()))
            })
            .filter(|pid| alive(pid))
            .collect()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Sleeps {
    fn drop(&mut self) {
        for pid in self.0.iter().flat_map(|mark| Self::running(mark)) {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
    }
}

/// Once the program has ended, what left its group is no child of it any more.
#[cfg(target_os = "linux")]
#[test]
fn what_outlives_a_waited_for_program_outside_its_group_ends_too() {
    use crate::macro_program::{start, start_free, Launch, Surroundings};

    let around = Surroundings::of_user();
    let mut sleeps = Sleeps(Vec::new());
    let free = sleeps.mark();
    let started = start_free(&Launch::Shell(format!("exec sleep {free}")), &around, None).unwrap();
    crate::macro_program::when_ended(started, |_| {});
    let mut survivors = Vec::new();
    for (form, line) in [
        ("setsid", "setsid sleep MARK >/dev/null 2>&1 &"),
        ("double fork", "(setsid sleep MARK >/dev/null 2>&1 &);"),
        ("timeout", "timeout 40 sleep MARK >/dev/null 2>&1 &"),
        ("holds the output", "setsid sleep MARK &"),
    ] {
        let mark = sleeps.mark();
        let script = format!("{} sleep 0.3; echo ok", line.replace("MARK", &mark));
        let mut tree = start(&Launch::Shell(script), &around, None).unwrap();
        let _ = tree.wait(Instant::now() + Duration::from_secs(2), &|| false);
        drop(tree);
        let until = Instant::now() + Duration::from_secs(2);
        while !Sleeps::running(&mark).is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !Sleeps::running(&mark).is_empty() {
            survivors.push(form);
        }
    }
    assert!(survivors.is_empty(), "still running: {survivors:?}");
    assert_eq!(
        Sleeps::running(&free).len(),
        1,
        "a started program was ended"
    );
}

#[test]
fn a_cancelled_macro_question_does_not_record_an_auto_switch() {
    for accepted in [false, true] {
        let bench = Bench::new(if accepted { "switch-yes" } else { "switch-no" });
        let mut config = bench.desk.state.config.lock().unwrap().clone();
        config.popup.auto_switch = true;
        bench.desk.state.set_config(config);
        world(&bench.desk.world).program = Some("editor".into());
        let id = bench.desk.create("[RUN]true[ENDRUN]text");
        bench.ui.say(&[accepted]);
        assert_eq!(bench.exec(&id), if accepted { DONE } else { NOT_ALLOWED });
        assert_eq!(
            bench.desk.state.auto_switch_group(Some("editor")),
            accepted.then(|| "Work".into())
        );
        let stored = bench.desk.state.store_read().unwrap();
        assert_eq!(stored.as_ref().unwrap().auto_switch().is_empty(), !accepted);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_question_capable_subscribers_count_as_a_ui() {
    for (n, topic, extra, capable) in [
        (0, MACRO_STATE_TOPIC, json!({}), false),
        (1, MACRO_CONFIRM_TOPIC, json!({}), false),
        (
            2,
            MACRO_CONFIRM_TOPIC,
            json!({"macro_questions": true}),
            true,
        ),
        (3, MACRO_CONFIRM_TOPIC, json!({"popup_hwnd": null}), true),
        (
            4,
            MACRO_CONFIRM_TOPIC,
            json!({"popup_x11_window": null}),
            true,
        ),
        (
            5,
            MACRO_CONFIRM_TOPIC,
            json!({"popup_hwnd": null, "macro_questions": false}),
            false,
        ),
    ] {
        let bench = Bench::new(&format!("question-listener-{n}"));
        let (server, sock) = unheard(&bench, topic).await;
        let _stream = Client::connect(&sock, "token")
            .unwrap()
            .subscribe(&[topic], extra)
            .unwrap();
        assert_eq!(bench.desk.state.confirm_listened(), capable, "case {n}");
        std::mem::forget(server);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn question_observers_do_not_consume_a_question_held_for_the_ui() {
    let bench = Bench::new("question-observers");
    let (server, sock) = unheard(&bench, MACRO_CONFIRM_TOPIC).await;
    let _observer = Client::connect(&sock, "token")
        .unwrap()
        .subscribe(&[MACRO_CONFIRM_TOPIC], json!({}))
        .unwrap();
    assert!(!bench.desk.state.publish_confirm(json!({"command": "held"})));
    let _later_observer = Client::connect(&sock, "token")
        .unwrap()
        .subscribe(&[MACRO_CONFIRM_TOPIC], json!({}))
        .unwrap();
    let mut ui = Client::connect(&sock, "token")
        .unwrap()
        .subscribe(&[MACRO_CONFIRM_TOPIC], json!({"macro_questions": true}))
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ui.next_event());
    });
    let (_, question) = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the UI lost its question")
        .unwrap();
    assert_eq!(question["command"], "held");
    std::mem::forget(server);
}
