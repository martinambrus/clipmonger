//! The audit log must never hold up whoever writes to it or reads it.

use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::json;

use crate::{append_audit, read_audit};

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cm-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("profile");
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pipe(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.expect("mkfifo").success());
}

/// On a thread of its own, so that a writer that waits fails the test.
fn append(profile: &Path) {
    let profile = profile.to_path_buf();
    let (done, end) = mpsc::channel();
    std::thread::spawn(move || {
        append_audit(&profile, json!({"action": "test"}));
        let _ = done.send(());
    });
    end.recv_timeout(Duration::from_secs(5))
        .expect("the writer waited");
}

#[test]
fn a_pipe_that_nobody_reads_is_not_waited_for() {
    let dir = TestDir::new("unread");
    pipe(&dir.0.join("audit.log"));
    append(&dir.0);
}

#[test]
fn a_pipe_that_is_read_gets_no_line() {
    let dir = TestDir::new("read");
    let log = dir.0.join("audit.log");
    pipe(&log);
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&log)
        .expect("reader");
    append(&dir.0);
    let mut got = Vec::new();
    reader.read_to_end(&mut got).expect("read");
    assert!(got.is_empty(), "{} bytes went into the pipe", got.len());
}

/// Pins what was so before.
#[test]
fn a_link_to_a_file_is_still_written_through() {
    let dir = TestDir::new("link");
    let target = dir.0.join("elsewhere");
    std::fs::write(&target, "").expect("target");
    std::os::unix::fs::symlink(&target, dir.0.join("audit.log")).expect("link");
    append(&dir.0);
    let written = std::fs::read_to_string(&target).expect("read");
    assert!(written.contains("\"action\":\"test\""), "{written}");
}

#[test]
fn a_pipe_in_its_place_is_refused_and_not_read() {
    let dir = TestDir::new("tail");
    let log = dir.0.join("audit.log");
    append(&dir.0);
    assert!(read_audit(&log).expect("a file").contains("\"test\""));
    std::fs::remove_file(&log).expect("remove");
    pipe(&log);
    let (done, end) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(read_audit(&log).is_err());
    });
    let refused = end.recv_timeout(Duration::from_secs(5));
    assert!(refused.expect("the reader waited"));
}
