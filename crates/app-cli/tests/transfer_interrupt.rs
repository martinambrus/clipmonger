//! Ctrl+C during `export` and `import`, against a scripted daemon.

#![cfg(unix)]

#[path = "support/test_dir.rs"]
mod test_dir;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use test_dir::TestDir;

const PATIENCE: Duration = Duration::from_secs(20);

fn folder() -> TestDir {
    let path = std::env::temp_dir().join(format!(
        "ci-{:x}",
        clipmonger_core::entropy::random_u64().unwrap()
    ));
    std::fs::create_dir_all(path.join("tmp")).unwrap();
    TestDir(path)
}

/// What a job of the scripted daemon does when it is asked to stop. It runs
/// until then.
#[derive(Clone, Copy)]
enum OnCancel {
    Stops,
    /// Runs for ever.
    Hangs,
    /// Had already finished: the job of this method, any earlier one being
    /// done at once.
    Finished(&'static str),
}

/// A daemon with such a job. Returns the requests as they arrive.
fn daemon(profile: &Path, on_cancel: OnCancel) -> Receiver<Value> {
    let socket = profile.join("ipc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::fs::write(profile.join("token"), "test-token").unwrap();
    std::fs::write(
        profile.join("rendezvous.json"),
        json!({"socket": socket}).to_string(),
    )
    .unwrap();
    let (seen, requests) = channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut cancelled = false;
        let mut job = String::new();
        let done = |result: Value| json!({"state": "done", "result": result});
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "transfer.cancel" => {
                    cancelled = true;
                    json!({"cancelled": true})
                }
                "transfer.status" => match on_cancel {
                    OnCancel::Stops if cancelled => json!({
                        "state": "cancelled",
                        "error": {"code": "cancelled", "message": "cancelled"},
                    }),
                    OnCancel::Finished(method) if job != method => done(json!({"digest": "abc"})),
                    OnCancel::Finished(_) if cancelled => done(json!({
                        "history": {"new": 2}, "permanents": {"new": 0},
                    })),
                    _ => json!({"state": "running", "done": 1, "total": 2}),
                },
                "hello" => json!({}),
                method => {
                    job = method.to_string();
                    json!({"job": 7})
                }
            };
            let reply = json!({"v":"ipc/v1","id":request["id"],"kind":"res","result":result});
            let _ = writeln!(reader.get_mut(), "{reply}");
            let _ = seen.send(request);
        }
    });
    requests
}

struct Cli(Child);

impl Drop for Cli {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Cli {
    fn start(folder: &TestDir, args: &[&str]) -> Self {
        Self(
            Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
                .arg("--profile-dir")
                .arg(&**folder)
                .args(args)
                .env("TMPDIR", folder.join("tmp"))
                .env("LC_ALL", "C")
                .env_remove("LANGUAGE")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    fn interrupt(&self) {
        let sent = Command::new("kill")
            .args(["-INT", &self.0.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
    }

    /// What the ended command wrote to stdout and stderr.
    fn output(&mut self) -> (String, String) {
        let (mut out, mut err) = (String::new(), String::new());
        let stdout = self.0.stdout.as_mut().unwrap();
        stdout.read_to_string(&mut out).unwrap();
        let stderr = self.0.stderr.as_mut().unwrap();
        stderr.read_to_string(&mut err).unwrap();
        (out, err)
    }

    fn end(&mut self) -> ExitStatus {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "the CLI did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn wait_for(requests: &Receiver<Value>, method: &str) -> Value {
    loop {
        let request = requests.recv_timeout(PATIENCE).expect(method);
        if request["method"] == method {
            return request;
        }
    }
}

fn temporary(folder: &TestDir) -> usize {
    std::fs::read_dir(folder.join("tmp")).unwrap().count()
}

#[test]
fn ctrl_c_cancels_the_job_and_removes_the_temporary_folder() {
    for (args, nothing) in [
        (&["export", "-"][..], "nothing was exported"),
        (&["import", "-"][..], "nothing was imported"),
    ] {
        let folder = folder();
        let requests = daemon(&folder, OnCancel::Stops);
        let mut cli = Cli::start(&folder, args);
        drop(cli.0.stdin.take());
        wait_for(&requests, "transfer.status");
        assert_eq!(temporary(&folder), 1, "{args:?}");
        cli.interrupt();
        assert_eq!(cli.end().code(), Some(130), "{args:?}");
        assert_eq!(
            wait_for(&requests, "transfer.cancel")["params"]["job"],
            7,
            "{args:?}"
        );
        assert_eq!(temporary(&folder), 0, "{args:?}");
        let (_, stderr) = cli.output();
        assert!(stderr.contains("interrupted"), "{args:?}: {stderr}");
        assert!(stderr.contains(nothing), "{args:?}: {stderr}");
    }
}

#[test]
fn ctrl_c_while_stdin_is_read_removes_the_temporary_folder() {
    let folder = folder();
    let _requests = daemon(&folder, OnCancel::Stops);
    // The pipe stays open, so the CLI waits for more input.
    let mut cli = Cli::start(&folder, &["import", "-"]);
    let deadline = Instant::now() + PATIENCE;
    while temporary(&folder) == 0 {
        assert!(Instant::now() < deadline, "no temporary folder");
        std::thread::sleep(Duration::from_millis(10));
    }
    cli.interrupt();
    assert_eq!(cli.end().code(), Some(130));
    assert_eq!(temporary(&folder), 0);
}

#[test]
fn a_second_ctrl_c_does_not_wait_for_the_daemon() {
    let folder = folder();
    let requests = daemon(&folder, OnCancel::Hangs);
    let mut cli = Cli::start(&folder, &["export", "/tmp/never-written.zip"]);
    wait_for(&requests, "transfer.status");
    cli.interrupt();
    wait_for(&requests, "transfer.cancel");
    cli.interrupt();
    assert_eq!(cli.end().code(), Some(130));
}

/// An import may wait on its pipe for longer than the service's sweep of
/// leftover folders lets an unused one be.
#[test]
fn a_waiting_import_holds_the_lock_of_its_folder() {
    let folder = folder();
    let _requests = daemon(&folder, OnCancel::Stops);
    let mut cli = Cli::start(&folder, &["import", "-"]);
    let held = || {
        std::fs::read_dir(folder.join("tmp")).unwrap().any(|entry| {
            std::fs::File::open(entry.unwrap().path().join("lock"))
                .is_ok_and(|lock| lock.try_lock().is_err())
        })
    };
    let deadline = Instant::now() + PATIENCE;
    while !held() {
        assert!(Instant::now() < deadline, "no folder is held");
        std::thread::sleep(Duration::from_millis(10));
    }
    cli.interrupt();
    assert_eq!(cli.end().code(), Some(130));
    assert_eq!(temporary(&folder), 0);
}

#[test]
fn a_ctrl_c_after_the_job_finished_reports_it_as_finished() {
    for (args, method, result, late) in [
        (
            &["export", "/tmp/never-written.zip"][..],
            "transfer.export",
            "exported 0 history clips",
            "the export had already finished",
        ),
        (
            &["import", "/tmp/never-read.zip", "--yes"][..],
            "transfer.apply",
            "imported 2 history clips",
            "the import had already finished",
        ),
    ] {
        let folder = folder();
        let requests = daemon(&folder, OnCancel::Finished(method));
        let mut cli = Cli::start(&folder, args);
        wait_for(&requests, method);
        wait_for(&requests, "transfer.status");
        cli.interrupt();
        let code = cli.end().code();
        let (stdout, stderr) = cli.output();
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
        assert!(
            format!("{stdout}{stderr}").contains(result),
            "{stdout}{stderr}"
        );
        assert!(stderr.contains(late), "{args:?}: {stderr}");
        assert!(!stderr.contains("interrupted"), "{args:?}: {stderr}");
    }
}
