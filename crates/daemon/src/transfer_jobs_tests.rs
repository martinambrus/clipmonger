//! `transfer.*` jobs and `permanent.list` pages over the handler.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::test_dir::TestDir;
use super::tests::fresh_state;
use super::*;

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A daemon that runs jobs. Destructured in this order, the job is joined and
/// the store closed before the profile is removed.
fn daemon(name: &str, toml: &str) -> (TestDir, Arc<DaemonState>, TransferJobs) {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let (dir, state) = fresh_state(&format!("jobs-{name}-{n}"));
    let state = Arc::new(state);
    state.set_profile_dir(&dir.0);
    let start = dir.0.join("start.toml");
    std::fs::write(&start, toml).unwrap();
    let config = clipmonger_core::Config::load(&start).unwrap();
    assert_eq!(config.load_problems, []);
    state.set_config(config.without_env());
    let jobs = TransferJobs::start(&state);
    (dir, state, jobs)
}

/// A folder for export files, outside every profile.
fn outside(name: &str) -> TestDir {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("cm-jobs-out-{name}-{n}-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    TestDir(path)
}

fn call(state: &DaemonState, method: &str, params: &Value) -> Value {
    state.handle(method, params).unwrap()
}

fn refused(state: &DaemonState, method: &str, params: &Value) -> String {
    state.handle(method, params).unwrap_err().code
}

fn finish(state: &DaemonState, job: &Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = call(state, "transfer.status", &json!({"job": job["job"]}));
        if status["state"] != "running" {
            return status;
        }
        assert!(Instant::now() < deadline, "the job hangs: {status}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Run a job to its successful end and return its result.
fn run(state: &DaemonState, method: &str, params: &Value) -> Value {
    let job = call(state, method, params);
    let status = finish(state, &job);
    assert_eq!(status["state"], "done", "{status}");
    status["result"].clone()
}

/// Hold the next job at its first progress report until the sender is used
/// or dropped.
fn pause(state: &DaemonState) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached, waiting) = mpsc::channel();
    let (go, released) = mpsc::channel::<()>();
    let mut first = true;
    *state.transfer.hook.lock().unwrap() = Some(Box::new(move |_, _| {
        if std::mem::take(&mut first) {
            reached.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(60));
        }
    }));
    (waiting, go)
}

fn copy(state: &DaemonState, text: &str) {
    assert!(state.ingest_capture(
        "x11",
        false,
        &[("text/plain;charset=utf-8".into(), text.into())]
    ));
}

fn previews(state: &DaemonState) -> Vec<String> {
    let listed = call(state, "history.list", &json!({}));
    let mut previews: Vec<String> = listed["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|clip| clip["preview"].as_str().unwrap().to_string())
        .collect();
    previews.sort();
    previews
}

fn permanent(state: &DaemonState, name: &str, body: &str, hotkey: Option<&str>) -> Value {
    let mut params = json!({"group": "work", "name": name, "body": body});
    if let Some(hotkey) = hotkey {
        params["hotkey"] = Value::from(hotkey);
    }
    call(state, "permanent.create", &params)
}

fn lines(dir: &TestDir, records: &[Value]) -> PathBuf {
    let path = dir.0.join("in.jsonl");
    let mut text = String::new();
    for record in records {
        text += &record.to_string();
        text.push('\n');
    }
    std::fs::write(&path, text).unwrap();
    path
}

/// What a client sends to import what `plan` summed up.
fn apply_params(path: &Path, plan: &Value, settings: bool) -> Value {
    json!({
        "path": path,
        "digest": plan["digest"],
        "settings": settings,
        "settings_digest": plan["settings"]["digest"],
    })
}

fn plan_and_apply(state: &DaemonState, path: &Path, settings: bool) -> (Value, Value) {
    let plan = run(state, "transfer.plan", &json!({"path": path}));
    let applied = run(
        state,
        "transfer.apply",
        &apply_params(path, &plan, settings),
    );
    (plan, applied)
}

#[test]
fn export_plan_and_apply_move_clips_permanents_and_settings() {
    let out = outside("round");
    let file = out.0.join("all.zip");
    let (_from_dir, from, _from_jobs) = daemon("from", "[history]\nmax_items = 900\n");
    copy(&from, "first");
    copy(&from, "second");
    permanent(&from, "sig", "Regards", Some("ctrl+alt+s"));
    let job = call(
        &from,
        "transfer.export",
        &json!({"path": file, "history": true, "permanents": true, "settings": true}),
    );
    let status = finish(&from, &job);
    assert_eq!(status["state"], "done", "{status}");
    assert_eq!(status["total"], 3);
    assert_eq!(status["done"], 3);
    assert_eq!(status["error"], Value::Null);
    assert_eq!(status["result"]["history"], 2);
    assert_eq!(status["result"]["permanents"], 1);
    assert_eq!(status["result"]["settings"], true);

    let (_dir, to, _jobs) = daemon("to", "");
    let plan = run(&to, "transfer.plan", &json!({"path": file}));
    assert_eq!(plan["history"]["new"], 2, "{plan}");
    assert_eq!(plan["permanents"]["new"], 1);
    assert_eq!(plan["new_groups"]["items"], json!(["work"]));
    assert_eq!(plan["settings"]["changes"][0]["key"], "history.max_items");
    assert_eq!(previews(&to), [""; 0], "a plan writes nothing");

    let applied = run(
        &to,
        "transfer.apply",
        &json!({"path": file, "digest": plan["digest"]}),
    );
    assert_eq!(applied["history"]["new"], 2, "{applied}");
    assert_eq!(applied.get("settings"), None);
    assert_eq!(previews(&to), ["first", "second"]);
    let listed = call(&to, "permanent.list", &json!({}));
    assert_eq!(listed["permanents"][0]["hotkey"], "ctrl+alt+s", "{listed}");
    assert_ne!(to.config.lock().unwrap().history.max_items, 900);

    let applied = run(&to, "transfer.apply", &apply_params(&file, &plan, true));
    assert_eq!(applied["history"]["duplicate"], 2, "{applied}");
    assert_eq!(applied["settings"]["changes"][0]["new"], 900);
    assert_eq!(to.config.lock().unwrap().history.max_items, 900);
}

#[test]
fn a_file_changed_since_the_plan_and_other_files_are_named() {
    let out = outside("codes");
    let (_dir, state, _jobs) = daemon("codes", "");
    let file = lines(&out, &[json!({"text": "one"})]);
    let plan = run(&state, "transfer.plan", &json!({"path": file}));
    lines(&out, &[json!({"text": "two"})]);
    let job = call(
        &state,
        "transfer.apply",
        &json!({"path": file, "digest": plan["digest"]}),
    );
    let status = finish(&state, &job);
    assert_eq!(status["state"], "failed");
    assert_eq!(status["error"]["code"], "changed", "{status}");
    assert_eq!(previews(&state), [""; 0]);

    let other = out.0.join("other.txt");
    std::fs::write(&other, "hello").unwrap();
    let backup = out.0.join("backup.zip");
    call(&state, "backup.create", &json!({"dest": backup}));
    for (path, code) in [(&other, "not_an_export"), (&backup, "is_backup")] {
        let job = call(&state, "transfer.plan", &json!({"path": path}));
        assert_eq!(finish(&state, &job)["error"]["code"], code);
    }
    let job = call(
        &state,
        "transfer.export",
        &json!({"path": other, "history": true}),
    );
    assert_eq!(finish(&state, &job)["error"]["code"], "target_exists");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "hello");
    run(
        &state,
        "transfer.export",
        &json!({"path": other, "history": true, "overwrite": true}),
    );
    assert_eq!(
        refused(&state, "transfer.status", &json!({"job": 999})),
        "not_found"
    );
    assert_eq!(
        refused(&state, "transfer.plan", &json!({"path": "relative"})),
        "invalid_params"
    );
    assert_eq!(
        refused(&state, "transfer.export", &json!({"path": other})),
        "invalid_params"
    );
}

#[test]
fn an_export_target_inside_the_profile_is_refused() {
    let (dir, state, _jobs) = daemon("inside", "");
    for path in [dir.0.join("clipstore.sqlite3"), dir.0.join("out.zip")] {
        let params = json!({"path": path, "history": true, "overwrite": true});
        assert_eq!(
            refused(&state, "transfer.export", &params),
            "refused_path",
            "{}",
            path.display()
        );
    }
    assert!(!dir.0.join("out.zip").exists());
}

#[test]
fn one_job_runs_at_a_time_and_restore_waits_for_it() {
    let out = outside("busy");
    let file = out.0.join("a.zip");
    let (_dir, state, _jobs) = daemon("busy", "");
    copy(&state, "kept");
    let (reached, go) = pause(&state);
    let params = json!({"path": file, "history": true});
    let job = call(&state, "transfer.export", &params);
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(refused(&state, "transfer.export", &params), "busy");
    assert_eq!(
        refused(&state, "transfer.plan", &json!({"path": file})),
        "busy"
    );
    let restore = json!({"src": out.0.join("none.zip")});
    assert_eq!(refused(&state, "backup.restore", &restore), "busy");
    assert_eq!(previews(&state), ["kept"]);
    go.send(()).unwrap();
    assert_eq!(finish(&state, &job)["state"], "done");
    assert_ne!(refused(&state, "backup.restore", &restore), "busy");
}

#[test]
fn a_cancelled_job_leaves_no_file_and_no_clip() {
    let out = outside("cancel");
    let file = out.0.join("a.zip");
    let (_dir, state, _jobs) = daemon("cancel", "");
    copy(&state, "kept");

    let (reached, go) = pause(&state);
    let job = call(
        &state,
        "transfer.export",
        &json!({"path": file, "history": true}),
    );
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    let cancel = json!({"job": job["job"]});
    assert_eq!(call(&state, "transfer.cancel", &cancel)["cancelled"], true);
    go.send(()).unwrap();
    let status = finish(&state, &job);
    assert_eq!(status["state"], "cancelled", "{status}");
    assert_eq!(status["error"]["code"], "cancelled");
    assert_eq!(std::fs::read_dir(&out.0).unwrap().count(), 0);
    assert_eq!(call(&state, "transfer.cancel", &cancel)["cancelled"], false);

    let input = lines(&out, &[json!({"text": "new"})]);
    let plan = run(&state, "transfer.plan", &json!({"path": input}));
    let (reached, go) = pause(&state);
    let job = call(
        &state,
        "transfer.apply",
        &json!({"path": input, "digest": plan["digest"]}),
    );
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    call(&state, "transfer.cancel", &json!({"job": job["job"]}));
    go.send(()).unwrap();
    assert_eq!(finish(&state, &job)["state"], "cancelled");
    assert_eq!(previews(&state), ["kept"]);
}

#[test]
fn stopping_the_daemon_cancels_and_joins_the_job() {
    let out = outside("stop");
    let file = out.0.join("a.zip");
    let (_dir, state, jobs) = daemon("stop", "");
    copy(&state, "kept");
    let (reached, go) = pause(&state);
    let params = json!({"path": file, "history": true});
    let job = call(&state, "transfer.export", &params);
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        go.send(()).unwrap();
    });
    drop(jobs);
    release.join().unwrap();
    let status = call(&state, "transfer.status", &json!({"job": job["job"]}));
    assert_eq!(status["state"], "cancelled", "joined before drop returned");
    assert_eq!(refused(&state, "transfer.export", &params), "unavailable");
}

#[test]
fn the_result_of_a_job_outlives_the_next_ones_until_it_is_read() {
    let out = outside("kept-results");
    let (_dir, state, _jobs) = daemon("kept-results", "");
    let input = lines(&out, &[json!({"text": "new"})]);
    // Ends the job without anyone asking for its result.
    let unread = || {
        let job = call(&state, "transfer.plan", &json!({"path": input}));
        let deadline = Instant::now() + Duration::from_secs(60);
        while state.transfer.running() {
            assert!(Instant::now() < deadline, "the job hangs");
            std::thread::sleep(Duration::from_millis(5));
        }
        json!({"job": job["job"]})
    };
    let jobs: Vec<Value> = (0..6).map(|_| unread()).collect();
    // Only the last few are kept.
    assert_eq!(refused(&state, "transfer.status", &jobs[0]), "not_found");
    for job in &jobs[1..] {
        assert_eq!(call(&state, "transfer.status", job)["state"], "done");
    }
    // Once read, a replaced result is gone; the latest one stays.
    assert_eq!(refused(&state, "transfer.status", &jobs[1]), "not_found");
    assert_eq!(call(&state, "transfer.status", &jobs[5])["state"], "done");
    unread();
    assert_eq!(refused(&state, "transfer.status", &jobs[5]), "not_found");
}

#[test]
fn history_and_paste_answer_while_a_plan_runs() {
    let out = outside("answer");
    let (_dir, state, _jobs) = daemon("answer", "");
    copy(&state, "kept");
    let input = lines(&out, &[json!({"text": "new"})]);
    let (reached, go) = pause(&state);
    let job = call(&state, "transfer.plan", &json!({"path": input}));
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(previews(&state), ["kept"]);
    let listed = call(&state, "history.list", &json!({}));
    // No backend pastes here; what matters is that the call returns.
    let _ = state.handle("paste.execute", &json!({"clip": listed["clips"][0]["id"]}));
    copy(&state, "copied meanwhile");
    assert_eq!(
        call(&state, "transfer.status", &json!({"job": job["job"]}))["state"],
        "running"
    );
    go.send(()).unwrap();
    assert_eq!(finish(&state, &job)["state"], "done");
}

#[test]
fn an_import_refuses_what_capture_would() {
    let out = outside("policy");
    let (_dir, state, _jobs) = daemon(
        "policy",
        r#"
[monitor]
ignores = ["vault"]
max_bytes = 100
[popup]
hotkey = "ctrl+alt+k"
[privacy]
denylist = ["keeper"]
ignore_patterns = ['^secret']
only_listed_programs = true
rules = [{ app = "bank", store = false }, { app = "word", skip = ["html"] }, { app = "editor", ignore_patterns = ['^token'] }]
"#,
    );
    // "<b>x</b>"
    let html = "PGI+eDwvYj4=";
    let input = lines(
        &out,
        &[
            json!({"text": "plain ok"}),
            json!({"text": "from the bank", "source_app": "bank"}),
            json!({"text": "from a keeper", "source_app": "Keeper-App"}),
            json!({"text": "from the vault", "source_app": "vault"}),
            json!({"text": "secret 1"}),
            json!({"text": "token=1", "source_app": "editor"}),
            json!({"text": "token=2"}),
            json!({"text": "word text", "source_app": "word", "formats": {"text/html": html}}),
            json!({"formats": {"text/html": html}, "source_app": "word"}),
            json!({"formats": {"application/x-other": html}}),
            json!({"text": "x".repeat(101)}),
            json!({"type": "permanent", "group": "g", "name": "a", "text": "a", "hotkey": "alt+ctrl+k"}),
            json!({"type": "permanent", "group": "g", "name": "b", "text": "b", "hotkey": "nonsense"}),
            json!({"type": "permanent", "group": "g", "name": "c", "text": "c", "hotkey": "ctrl+shift+c"}),
            json!({"type": "permanent", "group": "g", "name": "d", "text": "d", "hotkey": "shift+ctrl+c"}),
        ],
    );
    let (plan, applied) = plan_and_apply(&state, &input, false);
    assert_eq!(plan["only_listed_programs_not_applied"], true);
    for summary in [&plan, &applied] {
        assert_eq!(summary["history"]["new"], 3, "{summary}");
        assert_eq!(
            summary["history"]["refused"],
            json!({
                "program_rule": 2,
                "excluded_app": 2,
                "ignore_pattern": 1,
                "rule_pattern": 1,
                "not_allowed": 2,
            })
        );
        let dropped: Vec<(&str, &str)> = summary["hotkeys_dropped"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d["name"].as_str().unwrap(), d["why"].as_str().unwrap()))
            .collect();
        assert_eq!(
            dropped,
            [("a", "in_use"), ("b", "invalid"), ("d", "in_use")]
        );
    }
    assert_eq!(previews(&state), ["plain ok", "token=2", "word text"]);
    let listed = call(&state, "history.list", &json!({}));
    let formats = listed.to_string();
    assert!(!formats.contains("text/html"), "{formats}");
}

#[test]
fn strict_mode_and_history_limits_hold_for_an_import() {
    let out = outside("strict");
    let (_dir, state, _jobs) = daemon(
        "strict",
        "[privacy]\nstrict = true\n[history]\nmax_items = 4\n",
    );
    let input = lines(
        &out,
        &[
            json!({"text": "one", "source_app": "word", "formats": {"text/html": "PGI+eDwvYj4="}, "used_ms": 3}),
            json!({"text": "two", "used_ms": 2}),
            json!({"text": "three", "used_ms": 1}),
        ],
    );
    let (_, applied) = plan_and_apply(&state, &input, false);
    assert_eq!(applied["history"]["new"], 2, "halved: {applied}");
    assert_eq!(applied["history"]["refused"], json!({"history_limit": 1}));
    let listed = call(&state, "history.list", &json!({})).to_string();
    assert!(!listed.contains("text/html"), "{listed}");
    assert!(!listed.contains("\"word\""), "{listed}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_applied_import_tells_subscribers() {
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};

    let out = outside("notify");
    let (dir, state, _jobs) = daemon("notify", "");
    let topics = ["history.changed", "permanents.changed"];
    let hub = EventHub::new(
        topics
            .iter()
            .map(|topic| TopicRule {
                topic: (*topic).to_string(),
                exclusive: false,
            })
            .collect(),
    );
    state.attach_event_hub(hub.clone());
    let sock = dir.0.join("p.sock");
    let handler_state = Arc::clone(&state);
    let handler: clipmonger_ipc::server::Handler =
        Arc::new(move |method, params| handler_state.handle(&method, &params));
    let options = ServeOptions {
        hub: Some(hub),
        ..ServeOptions::default()
    };
    let _server = Server::bind_with(&sock, "token".to_string(), handler, options)
        .await
        .expect("bind");
    let mut stream = Client::connect(&sock, "token")
        .expect("connect")
        .subscribe(&topics, json!({}))
        .expect("subscribe");
    let (events, received) = mpsc::channel();
    std::thread::spawn(move || {
        while let Ok((topic, _)) = stream.next_event() {
            if events.send(topic).is_err() {
                return;
            }
        }
    });

    let input = lines(
        &out,
        &[
            json!({"text": "one"}),
            json!({"type": "permanent", "group": "g", "name": "a", "text": "a"}),
        ],
    );
    let plan = run(&state, "transfer.plan", &json!({"path": input}));
    assert!(received.recv_timeout(Duration::from_millis(200)).is_err());
    run(
        &state,
        "transfer.apply",
        &json!({"path": input, "digest": plan["digest"]}),
    );
    let mut told: Vec<String> = (0..2)
        .map(|_| received.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    told.sort();
    assert_eq!(told, topics);
}

#[test]
fn a_permanent_set_over_one_line_lists_completely_by_pages() {
    let (_dir, state, _jobs) = daemon("pages", "");
    let body = "x".repeat(100 * 1024);
    let mut hotkeys = Vec::new();
    for i in 0..16 {
        let chord = format!("ctrl+alt+f{}", i + 1);
        let hotkey = (i % 2 == 1).then_some(chord.as_str());
        let made = permanent(&state, &format!("clip {i:02}"), &body, hotkey);
        if hotkey.is_some() {
            hotkeys.push(made["permanent"]["id"].as_str().unwrap().to_string());
        }
    }
    let ids = |reply: &Value, list: &str| -> Vec<String> {
        reply[list]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect()
    };
    let mut offset = 0;
    let mut listed = Vec::new();
    let mut pages = 0;
    loop {
        let reply = call(&state, "permanent.list", &json!({"offset": offset}));
        assert!(reply.to_string().len() < 1024 * 1024, "page {pages}");
        if pages == 0 {
            let mut bound = ids(&reply, "permanents");
            bound.extend(ids(&reply, "extra_hotkeys"));
            for id in &hotkeys {
                assert_eq!(bound.iter().filter(|b| *b == id).count(), 1, "{id}");
            }
        }
        listed.extend(ids(&reply, "permanents"));
        pages += 1;
        if reply["truncated"] == false {
            assert_eq!(reply["next_offset"], Value::Null);
            break;
        }
        offset = reply["next_offset"].as_u64().unwrap();
    }
    assert!(pages > 1);
    listed.sort();
    listed.dedup();
    assert_eq!(listed.len(), 16);
}

/// An export of the settings in `toml` and one history clip per text.
fn exported(dir: &TestDir, toml: &str, texts: &[&str]) -> PathBuf {
    let (_dir, from, _jobs) = daemon("source", toml);
    for text in texts {
        copy(&from, text);
    }
    let file = dir.0.join("all.zip");
    run(
        &from,
        "transfer.export",
        &json!({"path": file, "history": true, "settings": true, "overwrite": true}),
    );
    file
}

/// Plan and apply, both with the file's settings.
fn plan_and_apply_settings(state: &DaemonState, path: &Path) -> (Value, Value) {
    let plan = run(
        state,
        "transfer.plan",
        &json!({"path": path, "settings": true}),
    );
    let applied = run(state, "transfer.apply", &apply_params(path, &plan, true));
    (plan, applied)
}

fn max_items(state: &DaemonState) -> u64 {
    state.config.lock().unwrap().history.max_items
}

#[test]
fn settings_that_raise_a_limit_apply_before_the_clips() {
    let out = outside("raise");
    let texts = ["a", "b", "c", "d", "e", "f"];
    let file = exported(&out, "[history]\nmax_items = 100\n", &texts);
    let (_dir, to, _jobs) = daemon("raise", "[history]\nmax_items = 3\n");
    let (plan, applied) = plan_and_apply_settings(&to, &file);
    assert_eq!(
        (&plan["history"]["new"], &applied["history"]["new"]),
        (&json!(6), &json!(6)),
        "{plan} {applied}"
    );
    assert_eq!(previews(&to), texts);
}

#[test]
fn settings_that_lower_a_limit_remove_what_the_plan_announced() {
    let out = outside("lower");
    let (_dir, to, _jobs) = daemon("lower", "");
    let own = ["own 1", "own 2", "own 3", "own 4", "own 5"];
    for text in own {
        copy(&to, text);
    }
    std::thread::sleep(Duration::from_millis(5));
    let file = exported(&out, "[history]\nmax_items = 3\n", &["x", "y"]);
    let (plan, applied) = plan_and_apply_settings(&to, &file);
    let left = previews(&to);
    let removed = own.iter().filter(|o| !left.iter().any(|l| l == *o)).count();
    assert_eq!(
        (
            &plan["settings"]["removes_clips"],
            &applied["settings"]["removes_clips"],
            removed
        ),
        (&json!(2), &json!(2), 2),
        "{plan} {applied} {left:?}"
    );
    assert_eq!(plan["history"], applied["history"], "{plan} {applied}");
}

#[test]
fn a_plan_counts_the_room_the_new_limits_free() {
    let out = outside("freed");
    let (_dir, to, _jobs) = daemon("freed", "[history]\nmax_items = 4\n");
    {
        let guard = to.store_read().unwrap();
        let store = guard.as_ref().unwrap();
        for n in 0..4 {
            let payloads = vec![(
                "text/plain;charset=utf-8".to_string(),
                format!("old {n}").into_bytes(),
            )];
            // Used in 1970.
            store_payloads(store, "test", false, &payloads, n + 1);
        }
    }
    let file = exported(
        &out,
        "[history]\nmax_items = 4\nmax_age_days = 1\n",
        &["x", "y"],
    );
    let (plan, applied) = plan_and_apply_settings(&to, &file);
    assert_eq!(applied["settings"]["removes_clips"], 4, "{applied}");
    assert_eq!(
        (&plan["history"]["new"], &applied["history"]["new"]),
        (&json!(2), &json!(2)),
        "{plan} {applied}"
    );
    assert_eq!(previews(&to), ["x", "y"]);
}

#[test]
fn settings_that_cannot_be_applied_import_nothing() {
    let out = outside("unsaved");
    let file = exported(&out, "[history]\nmax_items = 100\n", &["x"]);
    let (dir, to, _jobs) = daemon("unsaved", "");
    std::fs::create_dir(dir.0.join("config.toml")).unwrap();
    let plan = run(
        &to,
        "transfer.plan",
        &json!({"path": file, "settings": true}),
    );
    let job = call(&to, "transfer.apply", &apply_params(&file, &plan, true));
    let status = finish(&to, &job);
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(previews(&to), [""; 0]);
    assert_eq!(max_items(&to), 750);
}

/// Holds today's behaviour: the digest is checked before anything is written.
#[test]
fn a_changed_file_applies_neither_settings_nor_clips() {
    let out = outside("swapped");
    let file = exported(&out, "[history]\nmax_items = 100\n", &["x"]);
    let (_dir, to, _jobs) = daemon("swapped", "");
    let plan = run(
        &to,
        "transfer.plan",
        &json!({"path": file, "settings": true}),
    );
    exported(&out, "[history]\nmax_items = 200\n", &["y"]);
    let job = call(&to, "transfer.apply", &apply_params(&file, &plan, true));
    let status = finish(&to, &job);
    assert_eq!(status["error"]["code"], "changed", "{status}");
    assert_eq!(previews(&to), [""; 0]);
    assert_eq!(max_items(&to), 750);
}

/// Plan and apply `file` with its settings on a fresh daemon, so that the
/// apply is job 2. `before` runs between the two.
fn failed_apply(state: &Arc<DaemonState>, file: &Path, before: impl FnOnce()) -> Value {
    let plan = run(
        state,
        "transfer.plan",
        &json!({"path": file, "settings": true}),
    );
    before();
    let job = call(state, "transfer.apply", &apply_params(file, &plan, true));
    let status = finish(state, &job);
    assert_eq!(previews(state), [""; 0], "{status}");
    assert_eq!(max_items(state), 100, "{status}");
    status
}

const APPLIED_NOT_IMPORTED: &str = "the settings were applied, but no clips were imported";

#[test]
fn a_failure_after_the_settings_says_they_were_applied() {
    let out = outside("halfway");
    let file = exported(&out, "[history]\nmax_items = 100\n", &["x"]);
    let (dir, to, _jobs) = daemon("halfway", "");
    rusqlite::Connection::open(dir.0.join("clipstore.sqlite3"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_clips BEFORE INSERT ON clips \
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let status = failed_apply(&to, &file, || {});
    assert_eq!(status["state"], "failed", "{status}");
    let message = status["error"]["message"].as_str().unwrap();
    assert!(message.starts_with(APPLIED_NOT_IMPORTED), "{message}");
}

#[test]
fn a_cancel_after_the_settings_says_they_were_applied() {
    let out = outside("late");
    let file = exported(&out, "[history]\nmax_items = 100\n", &["x"]);
    let (_dir, to, _jobs) = daemon("late", "");
    let status = failed_apply(&to, &file, || {
        let state = Arc::downgrade(&to);
        *to.transfer.hook.lock().unwrap() = Some(Box::new(move |_, _| {
            let state = state.upgrade().unwrap();
            if max_items(&state) == 100 {
                call(&state, "transfer.cancel", &json!({"job": 2}));
            }
        }));
    });
    assert_eq!(status["state"], "cancelled", "{status}");
    let message = status["error"]["message"].as_str().unwrap();
    assert!(message.starts_with(APPLIED_NOT_IMPORTED), "{message}");
}

#[path = "../../core/tests/data/arsclip_sample.rs"]
mod arsclip_sample;

#[test]
fn an_arsclip_database_is_planned_and_applied() {
    let out = outside("arsclip");
    let file = out.0.join("clipsSAMPLEPC.dat");
    arsclip_sample::sample(&file);
    let (_dir, state, _jobs) = daemon("arsclip", "");
    let (plan, applied) = plan_and_apply(&state, &file, false);
    for summary in [&plan, &applied] {
        assert_eq!(summary["history"]["new"], 5, "{summary}");
        assert_eq!(summary["permanents"]["new"], 2, "{summary}");
        assert_eq!(summary["new_groups"]["count"], 3, "{summary}");
        assert_eq!(
            summary["messages"][0], "removed in ArsClip and not imported: 1",
            "{summary}"
        );
    }
    assert_eq!(previews(&state).len(), 5);
}

#[test]
fn an_import_binds_no_typing_or_clipboard_key_and_lists_what_it_binds() {
    let (_dir, state, _jobs) = daemon("unsafe-keys", "");
    let out = outside("unsafe-keys");
    let unsafe_keys = [
        "a",
        "5",
        "enter",
        "shift+b",
        "f25",
        "Shift+Insert",
        "ctrl+Insert",
        "ctrl+v",
        "ctrl+c",
        "ctrl+x",
        "win+v",
        "cmd+c",
        "super+x",
    ];
    let safe = [
        "F5",
        "shift+F24",
        "ctrl+shift+v",
        "ctrl+alt+c",
        "alt+v",
        "super+b",
        "ctrl+b",
    ];
    let records: Vec<Value> = unsafe_keys
        .iter()
        .chain(&safe)
        .map(|key| {
            json!({"type": "permanent", "group": "g", "name": key, "text": key, "hotkey": key})
        })
        .collect();
    let file = lines(&out, &records);
    let (plan, applied) = plan_and_apply(&state, &file, false);
    for reply in [&plan, &applied] {
        let dropped = reply["hotkeys_dropped"]["items"].as_array().unwrap();
        let dropped: Vec<(&str, &str)> = dropped
            .iter()
            .map(|d| (d["hotkey"].as_str().unwrap(), d["why"].as_str().unwrap()))
            .collect();
        let expected: Vec<(&str, &str)> = unsafe_keys.iter().map(|k| (*k, "unsafe")).collect();
        assert_eq!(dropped, expected, "{reply}");
        let added: Vec<Value> = safe
            .iter()
            .map(|k| json!({"group": "g", "name": k, "hotkey": k}))
            .collect();
        assert_eq!(
            reply["hotkeys_added"],
            json!({"items": added, "count": safe.len()})
        );
    }
    let listed = call(&state, "permanent.list", &json!({}));
    let mut bound: Vec<&str> = listed["permanents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["hotkey"].as_str())
        .collect();
    bound.sort_unstable();
    let mut expected = safe.to_vec();
    expected.sort_unstable();
    assert_eq!(bound, expected);
}

#[test]
fn every_added_hotkey_is_listed_and_the_reply_fits_one_line() {
    let (_dir, state, _jobs) = daemon("many-keys", "");
    let out = outside("many-keys");
    let long = "\u{1f600}".repeat(190);
    let mut records = Vec::new();
    for mods in ["ctrl+alt", "ctrl+super", "alt+super", "ctrl+alt+super"] {
        for n in 0..100 {
            for shift in ["", "shift+"] {
                records.push(json!({
                    "type": "permanent",
                    "group": long,
                    "name": format!("{long}{}", records.len()),
                    "text": "x",
                    "hotkey": format!("{shift}{mods}+F{n}"),
                }));
            }
        }
    }
    let file = lines(&out, &records);
    let plan = run(&state, "transfer.plan", &json!({"path": file}));
    assert_eq!(
        plan["hotkeys_added"]["count"], 800,
        "{}",
        plan["permanents"]
    );
    assert_eq!(
        plan["hotkeys_added"]["items"].as_array().unwrap().len(),
        800
    );
    let line = plan.to_string().len();
    assert!(line < 900 * 1024, "{line}");
}

#[test]
fn a_zips_settings_are_not_applied_over_a_change_made_since_the_plan() {
    let out = outside("stale");
    let file = exported(
        &out,
        "[history]\nmax_items = 100\n[privacy]\nstrict = false\n",
        &["x"],
    );
    let (_dir, to, _jobs) = daemon("stale", "");
    let plan = run(
        &to,
        "transfer.plan",
        &json!({"path": file, "settings": true}),
    );
    call(
        &to,
        "config.set",
        &json!({"key": "privacy.strict", "value": true}),
    );
    let job = call(&to, "transfer.apply", &apply_params(&file, &plan, true));
    let status = finish(&to, &job);
    assert_eq!(status["error"]["code"], "settings_changed", "{status}");
    assert!(to.config.lock().unwrap().privacy.strict, "{status}");
    assert_eq!(max_items(&to), 750);
    assert_eq!(previews(&to), [""; 0]);
}

/// Records are filtered while they are staged, so a commit under other
/// privacy settings would store what they now keep out.
#[test]
fn a_privacy_change_during_an_import_imports_nothing() {
    let changes = [
        ("privacy.ignore_patterns", json!(["secret"])),
        ("privacy.strict", json!(true)),
        ("privacy.denylist", json!(["vault"])),
        ("monitor.ignores", json!(["vault"])),
        ("privacy.rules", json!([{"app": "vault", "store": false}])),
        ("monitor.formats", json!(["text/html"])),
        ("monitor.max_bytes", json!(3)),
        ("monitor.format_limits", json!({"text": 3})),
    ];
    for (key, value) in changes {
        let (_dir, to, _jobs) = daemon("midway", "");
        let out = outside("midway");
        let file = lines(&out, &[json!({"text": "secret", "source_app": "vault"})]);
        let plan = run(&to, "transfer.plan", &json!({"path": file}));
        let (waiting, go) = pause(&to);
        let job = call(&to, "transfer.apply", &apply_params(&file, &plan, false));
        waiting.recv_timeout(Duration::from_secs(60)).unwrap();
        call(&to, "config.set", &json!({"key": key, "value": value}));
        go.send(()).unwrap();
        let status = finish(&to, &job);
        assert_eq!(
            status["error"]["code"], "privacy_changed",
            "{key}: {status}"
        );
        assert_eq!(previews(&to), [""; 0], "{key}");
    }
}

/// The commit writes for a while: a setting saved meanwhile would be
/// answered, and then clips it keeps out would still arrive.
#[test]
fn a_setting_changed_during_the_commit_waits_for_it() {
    let out = outside("commit");
    let settings = out.0.join("settings.toml");
    std::fs::write(&settings, "[privacy]\nignore_patterns = ['secret']\n").unwrap();
    for method in ["config.set", "config.import", "config.reset"] {
        let (_dir, to, _jobs) = daemon("commit", "[privacy]\nignore_patterns = ['other']\n");
        let file = lines(&out, &[json!({"text": "secret"})]);
        let plan = run(&to, "transfer.plan", &json!({"path": file}));
        let params = match method {
            "config.set" => json!({"key": "privacy.ignore_patterns", "value": ["secret"]}),
            "config.import" => {
                let checked = call(&to, method, &json!({"path": settings}));
                json!({"path": settings, "dry_run": false, "digest": checked["digest"]})
            }
            _ => {
                let mut params = json!({"keys": ["privacy.ignore_patterns"],
                    "privacy_lists": true});
                let checked = call(&to, method, &params);
                params["dry_run"] = Value::Bool(false);
                params["digest"] = checked["digest"].clone();
                params
            }
        };
        // Held at the first report made while captures are kept waiting,
        // which is the commit writing.
        let (reached, waiting) = mpsc::channel();
        let (go, released) = mpsc::channel::<()>();
        let weak = Arc::downgrade(&to);
        let mut first = true;
        *to.transfer.hook.lock().unwrap() = Some(Box::new(move |_, _| {
            let committing = weak
                .upgrade()
                .is_some_and(|state| state.capture_ingest.try_lock().is_err());
            if committing && std::mem::take(&mut first) {
                reached.send(()).unwrap();
                let _ = released.recv_timeout(Duration::from_secs(60));
            }
        }));
        let job = call(&to, "transfer.apply", &apply_params(&file, &plan, false));
        waiting.recv_timeout(Duration::from_secs(60)).unwrap();
        let state = Arc::clone(&to);
        let change = std::thread::spawn(move || call(&state, method, &params));
        std::thread::sleep(Duration::from_millis(500));
        let answered = change.is_finished();
        go.send(()).unwrap();
        change.join().unwrap();
        let status = finish(&to, &job);
        assert!(!answered, "{method} was answered during the commit");
        // Written under the settings from before the change.
        assert_eq!(status["state"], "done", "{method}: {status}");
        assert_eq!(previews(&to), ["secret"], "{method}");
    }
}

/// Holds today's behaviour: only what decides about content stops an import.
#[test]
fn another_change_during_an_import_does_not_stop_it() {
    let (_dir, to, _jobs) = daemon("unrelated", "");
    let out = outside("unrelated");
    let file = lines(&out, &[json!({"text": "kept"})]);
    let plan = run(&to, "transfer.plan", &json!({"path": file}));
    let (waiting, go) = pause(&to);
    let job = call(&to, "transfer.apply", &apply_params(&file, &plan, false));
    waiting.recv_timeout(Duration::from_secs(60)).unwrap();
    call(
        &to,
        "config.set",
        &json!({"key": "popup.preview_width", "value": 40}),
    );
    go.send(()).unwrap();
    assert_eq!(finish(&to, &job)["state"], "done");
    assert_eq!(previews(&to), ["kept"]);
}

/// The bodies of a whole set do not fit in memory for every page: a row that
/// cannot be read, far behind the first page, shows that it was not.
#[test]
fn a_page_of_permanent_clips_reads_no_other_rows() {
    let (dir, state, _jobs) = daemon("one-page", "");
    let body = "x".repeat(400 * 1024);
    let ids: Vec<Value> = (0..4)
        .map(|i| {
            let hotkey = format!("ctrl+alt+f{}", i + 1);
            permanent(&state, &format!("clip {i}"), &body, Some(&hotkey))["permanent"]["id"].clone()
        })
        .collect();
    rusqlite::Connection::open(dir.0.join("clipstore.sqlite3"))
        .unwrap()
        .execute_batch("UPDATE permanents SET kind = 'unreadable' WHERE name = 'clip 3';")
        .unwrap();
    let reply = call(&state, "permanent.list", &json!({}));
    assert_eq!(reply["permanents"].as_array().unwrap().len(), 1, "{ids:?}");
    assert_eq!(reply["permanents"][0]["id"], ids[0]);
    assert_eq!(reply["next_offset"], 1);
    // The first page names the hotkeys of the clips it does not carry.
    let extra: Vec<&Value> = reply["extra_hotkeys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["id"])
        .filter(|id| ids.contains(id))
        .collect();
    assert_eq!(extra, [&ids[1], &ids[2], &ids[3]]);
}
