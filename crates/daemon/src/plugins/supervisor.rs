//! One thread per enabled plugin: it starts the program, speaks the protocol
//! on its pipes, holds it to its limits and starts it again after a crash.

use std::io::{BufRead as _, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clipmonger_core::plugin::{self, Permission, Snapshot};
use clipmonger_ipc::proto::{Envelope, FrameKind, IpcError, IPC_VERSION};
use serde_json::{json, Value};

use super::approval::{self, Approval};
use super::views::{self, Item};
use super::{gate, PluginLimits};
use crate::macro_program as program;
use crate::macro_run::lock;
use crate::DaemonState;

#[cfg(test)]
#[path = "capture_tests.rs"]
mod capture_tests;

#[cfg(test)]
#[path = "lock_tests.rs"]
mod lock_tests;

pub(super) const POLL: Duration = Duration::from_millis(20);
const CRASHES: usize = 3;
const READ_QUEUE: usize = 8;
const WRITE_QUEUE: usize = 64;
const MAX_ID: usize = 128;
const MAX_ERROR_LOG: usize = 64 << 10;
const MAX_PENDING: usize = 4;
/// Longest wait for the threads of a program that was killed.
const END_WAIT: Duration = Duration::from_secs(1);
/// Where what the plugin `id` prints as errors is kept.
pub(super) fn log_path(profile: &Path, id: &str) -> PathBuf {
    profile.join("logs").join(format!("plugin-{id}.log"))
}

/// What the daemon sees of a supervised plugin. Nothing but its state outlives
/// the run of its program.
#[derive(Default)]
pub(super) struct Run {
    pub(super) state: &'static str,
    /// What was last wrong with it.
    pub(super) problem: Option<&'static str>,
    pub(super) items: Vec<Item>,
    writer: Option<Writer>,
    /// The folder as it was before the program was started from it.
    pub(super) baseline: Option<Snapshot>,
    /// Invocations not answered yet, and until when they may be.
    pending: Vec<(String, Instant)>,
    invoked: u64,
}

/// Why an invocation was not sent.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unsent {
    NotRunning,
    Busy,
}

impl Run {
    pub(super) fn starting() -> Self {
        Self {
            state: "starting",
            ..Self::default()
        }
    }

    /// Queue `ui.invoke` for the program without waiting for it. `grant` is
    /// told `true` before the program can see it, and `false` if it never
    /// will.
    pub(super) fn invoke(
        &mut self,
        params: Value,
        answer: Duration,
        mut grant: impl FnMut(bool),
    ) -> Result<(), Unsent> {
        let Some(writer) = self.writer.as_ref().filter(|_| self.state == "running") else {
            return Err(Unsent::NotRunning);
        };
        if self.pending.len() >= MAX_PENDING {
            return Err(Unsent::Busy);
        }
        self.invoked += 1;
        let id = format!("i{}", self.invoked);
        let mut frame = envelope(id.clone(), FrameKind::Req);
        frame.method = Some("ui.invoke".into());
        frame.params = Some(params);
        let Some(line) = line(&frame) else {
            return Err(Unsent::NotRunning);
        };
        grant(true);
        if !writer.send(line, false) {
            grant(false);
            return Err(Unsent::Busy);
        }
        self.pending.push((id, Instant::now() + answer));
        Ok(())
    }
}

enum End {
    Stopped,
    Changed,
    Crashed(&'static str),
    /// Not to be started again.
    Refused(&'static str),
}

pub(super) struct Supervisor {
    pub(super) state: Weak<DaemonState>,
    pub(super) profile: PathBuf,
    pub(super) id: String,
    pub(super) limits: PluginLimits,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) run: Arc<Mutex<Run>>,
    /// When clips were added lately, over all runs of the program.
    pub(super) adds: Mutex<Vec<Instant>>,
}

impl Supervisor {
    pub(super) fn run(self) {
        let mut crashes: Vec<Instant> = Vec::new();
        while !self.stopping() {
            match self.session() {
                End::Stopped => break,
                End::Changed => {
                    approval::revoke(&self.profile, &self.id);
                    self.audit("changed");
                    self.set("changed", None);
                    break;
                }
                End::Crashed(problem) => {
                    crashes.retain(|at| at.elapsed() < self.limits.crash_window);
                    crashes.push(Instant::now());
                    if crashes.len() >= CRASHES {
                        self.give_up(problem);
                        break;
                    }
                    self.set("restarting", Some(problem));
                    let pause = self.limits.restart_pauses[crashes.len() - 1];
                    let until = Instant::now() + pause;
                    while !self.stopping() && Instant::now() < until {
                        std::thread::sleep(POLL);
                    }
                }
                End::Refused(problem) => {
                    self.give_up(problem);
                    break;
                }
            }
        }
    }

    fn give_up(&self, problem: &'static str) {
        self.audit("stopped");
        crate::daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Warn,
            "plugin.stopped",
            &[("plugin", &self.id), ("code", problem)],
        );
        self.set("stopped", Some(problem));
    }

    /// Forget all that the program that ran was given and had added.
    fn forget_run(&self) {
        {
            let mut run = lock(&self.run);
            run.items.clear();
            run.pending.clear();
            run.writer = None;
            run.baseline = None;
        }
        if let Some(daemon) = self.state.upgrade() {
            daemon.plugins.grants.set(&self.id, None);
            daemon.plugins.listeners.remove(&self.id);
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn set(&self, state: &'static str, problem: Option<&'static str>) {
        {
            let mut run = lock(&self.run);
            run.state = state;
            run.problem = problem;
        }
        if let Some(daemon) = self.state.upgrade() {
            daemon.notify_plugins_changed();
        }
    }

    fn audit(&self, action: &str) {
        crate::append_audit(
            &self.profile,
            json!({"kind": "plugin", "action": action, "plugin": self.id}),
        );
    }

    /// One run of the program, from the check of its folder to its end.
    fn session(&self) -> End {
        let folder = self.profile.join("plugins").join(&self.id);
        // Before the files are read and the program runs, so that no change
        // made after either goes unseen.
        let Ok(baseline) = plugin::snapshot(&folder) else {
            return End::Changed;
        };
        let approved = match approval::get(&self.profile, &self.id) {
            Approval::Fingerprint(approved) => approved,
            Approval::Revoked => return End::Changed,
            Approval::No => return End::Stopped,
        };
        let Ok((found, package)) = approval::fingerprint(&folder) else {
            return End::Changed;
        };
        if found != approved {
            return End::Changed;
        }
        if self.stopping() {
            return End::Stopped;
        }
        self.set("starting", None);
        let Ok((mut tree, pipes)) = program::start_piped(
            &package.entrypoint,
            &folder,
            &[("PYTHONDONTWRITEBYTECODE", "1")],
        ) else {
            return End::Crashed("start_failed");
        };
        let failed = Arc::new(AtomicBool::new(false));
        let log = log_path(&self.profile, &self.id);
        let (Ok((lines, reader)), Ok((writer, writing)), Ok(logging)) = (
            read_lines(pipes.output, self.limits.line_bytes),
            write_lines(pipes.input, Arc::clone(&failed)),
            log_errors(pipes.errors, &log),
        ) else {
            return End::Crashed("start_failed");
        };
        let mut talk = Talk {
            writer,
            hello: false,
            window: Instant::now(),
            requests: 0,
            denials: 0,
            sent: 0,
            permissions: package.manifest.permissions.clone(),
            events: None,
            pending_capture: None,
        };
        {
            let mut run = lock(&self.run);
            run.writer = Some(talk.writer.clone());
            run.baseline = Some(baseline.clone());
        }
        let end = self.converse(&mut talk, &lines, &mut tree, &failed, (&folder, &baseline));
        // Everything it started goes before its pipes are waited for.
        drop(tree);
        self.forget_run();
        drop((talk, lines));
        finish([reader, writing, logging]);
        end
    }

    /// Speak with the program until it must end.
    fn converse(
        &self,
        talk: &mut Talk,
        lines: &Receiver<Option<Vec<u8>>>,
        tree: &mut program::Tree,
        failed: &AtomicBool,
        (folder, baseline): (&Path, &Snapshot),
    ) -> End {
        let started = Instant::now();
        let mut tick = started + self.limits.tick;
        loop {
            if self.stopping() {
                break End::Stopped;
            }
            if !talk.hello && started.elapsed() >= self.limits.hello {
                break End::Crashed("no_answer");
            }
            if failed.load(Ordering::SeqCst) {
                // A program that is ending closes its input first.
                std::thread::sleep(POLL);
                break End::Crashed(if tree.exited().is_some() {
                    "crashed"
                } else {
                    "stopped_reading"
                });
            }
            if Instant::now() >= tick {
                tick = Instant::now() + self.limits.tick;
                if plugin::snapshot(folder).as_ref() != Ok(baseline) {
                    break End::Changed;
                }
                talk.ping();
            }
            self.tell_captures(talk);
            let now = Instant::now();
            if lock(&self.run)
                .pending
                .iter()
                .any(|(_, until)| now >= *until)
            {
                break End::Crashed("no_answer");
            }
            match lines.recv_timeout(POLL) {
                Ok(Some(line)) => {
                    let was = talk.hello;
                    if let Err(problem) = self.frame(talk, &line) {
                        // Let the reply that says why go out.
                        std::thread::sleep(POLL);
                        break if problem == "version" {
                            End::Refused(problem)
                        } else {
                            End::Crashed(problem)
                        };
                    }
                    if talk.hello && !was {
                        self.set("running", None);
                    }
                }
                Ok(None) => break End::Crashed("too_much"),
                Err(RecvTimeoutError::Disconnected) => break End::Crashed("crashed"),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if tree.exited().is_some() {
                break End::Crashed("crashed");
            }
        }
    }

    /// One line from the program. The error is why it must be stopped.
    fn frame(&self, talk: &mut Talk, line: &[u8]) -> Result<(), &'static str> {
        if talk.window.elapsed() >= self.limits.request_window {
            talk.window = Instant::now();
            talk.requests = 0;
        }
        talk.requests = talk.requests.saturating_add(1);
        if talk.requests > self.limits.requests {
            return Err("too_much");
        }
        let frame: Envelope = serde_json::from_slice(line).map_err(|_| "bad_message")?;
        if frame.v != IPC_VERSION || frame.id.len() > MAX_ID {
            return Err("bad_message");
        }
        if frame.kind == FrameKind::Res {
            lock(&self.run).pending.retain(|(id, _)| *id != frame.id);
        }
        if frame.kind != FrameKind::Req {
            return Ok(());
        }
        let method = frame.method.as_deref().unwrap_or_default();
        if talk.hello {
            let params = frame.params.unwrap_or_else(|| json!({}));
            let outcome = self.request(talk, method, params);
            if outcome.as_ref().is_err_and(|error| error.code == "denied") {
                self.count_denial(talk, method)?;
            }
            return talk.reply(frame.id, outcome);
        }
        if method != "hello" {
            return talk.reply(
                frame.id,
                Err(IpcError::new("hello_required", "say hello first".into())),
            );
        }
        let version = |key| frame.params.as_ref()?.get(key)?.as_u64();
        let (Some(min), Some(max)) = (version("min"), version("max")) else {
            return Err("bad_message");
        };
        if !(min..=max).contains(&1) {
            talk.reply(
                frame.id,
                Err(IpcError::new(
                    "version_mismatch",
                    "only version 1 is spoken".into(),
                )),
            )?;
            return Err("version");
        }
        talk.hello = true;
        talk.reply(
            frame.id,
            Ok(json!({"chosen": 1, "daemon_version": crate::DAEMON_VERSION})),
        )
    }

    fn count_denial(&self, talk: &mut Talk, method: &str) -> Result<(), &'static str> {
        crate::append_audit(
            &self.profile,
            json!({"kind": "plugin", "action": "denied", "plugin": self.id,
                   "method": gate::known(method)}),
        );
        talk.denials = talk.denials.saturating_add(1);
        if talk.denials > self.limits.denials {
            return Err("denied_often");
        }
        Ok(())
    }

    fn tell_captures(&self, talk: &mut Talk) {
        let Some(daemon) = self.state.upgrade() else {
            return;
        };
        let reader = talk.permissions.contains(&Permission::ClipsRead);
        for _ in 0..READ_QUEUE {
            let Some(id) = talk
                .pending_capture
                .take()
                .or_else(|| talk.events.as_ref()?.try_recv().ok())
            else {
                break;
            };
            if !talk.writer.capture_room() {
                talk.pending_capture = Some(id);
                break;
            }
            let params = match views::captured(&daemon, id, reader) {
                Ok(Some(params)) => params,
                Ok(None) => continue,
                Err(error) if matches!(error.code.as_str(), "locked" | "unavailable") => {
                    talk.pending_capture = Some(id);
                    break;
                }
                Err(error) => {
                    crate::daemon_runtime_emit(
                        clipmonger_core::runtime_log::Severity::Warn,
                        "plugin.capture_failed",
                        &[("plugin", &self.id), ("code", &error.code)],
                    );
                    continue;
                }
            };
            if !talk.event("clip.captured", params) {
                talk.pending_capture = Some(id);
                break;
            }
        }
    }
}

/// The daemon's side of one run.
pub(super) struct Talk {
    writer: Writer,
    hello: bool,
    window: Instant,
    requests: u32,
    denials: u32,
    sent: u64,
    pub(super) permissions: Vec<Permission>,
    pub(super) events: Option<gate::CaptureEvents>,
    pending_capture: Option<uuid::Uuid>,
}

impl Talk {
    /// Queue `frame` without waiting; false when the program is far behind.
    fn send(&self, frame: &Envelope) -> bool {
        line(frame).is_some_and(|line| self.writer.send(line, false))
    }

    fn reply(&self, id: String, outcome: Result<Value, IpcError>) -> Result<(), &'static str> {
        let (result, error) = match outcome {
            Ok(result) => (Some(result), None),
            Err(error) => (None, Some(error)),
        };
        let mut frame = envelope(id, FrameKind::Res);
        frame.result = result;
        frame.error = error;
        if self.send(&frame) {
            Ok(())
        } else {
            Err("stopped_reading")
        }
    }

    /// False when the writer is full, so a capture can be retried by id.
    fn event(&mut self, method: &str, params: Value) -> bool {
        self.sent += 1;
        let mut frame = envelope(format!("d{}", self.sent), FrameKind::Event);
        frame.method = Some(method.into());
        frame.params = Some(params);
        line(&frame).is_some_and(|line| self.writer.send(line, true))
    }

    /// Lets the daemon notice a program that no longer reads.
    fn ping(&mut self) {
        if self.hello {
            self.event("ping", json!({}));
        }
    }
}

fn line(frame: &Envelope) -> Option<Vec<u8>> {
    let mut line = serde_json::to_vec(frame).ok()?;
    line.push(b'\n');
    Some(line)
}

fn envelope(id: String, kind: FrameKind) -> Envelope {
    Envelope {
        v: IPC_VERSION.to_string(),
        id,
        kind,
        method: None,
        params: None,
        result: None,
        error: None,
        seq: None,
    }
}

type Reading = (Receiver<Option<Vec<u8>>>, JoinHandle<()>);

/// Lines of at most `most` bytes; `None` for a longer one, after which nothing
/// is read.
fn read_lines(from: ChildStdout, most: usize) -> std::io::Result<Reading> {
    let (sender, lines) = mpsc::sync_channel(READ_QUEUE);
    let thread = std::thread::Builder::new()
        .name("plugin-output".into())
        .spawn(move || {
            let mut input = BufReader::new(from);
            loop {
                let mut line = Vec::new();
                let limit = most as u64 + 1;
                if (&mut input)
                    .take(limit)
                    .read_until(b'\n', &mut line)
                    .is_err()
                {
                    break;
                }
                let line = if line.pop_if(|last| *last == b'\n').is_some() {
                    Some(line)
                } else if line.len() > most {
                    None
                } else {
                    // The end, perhaps within a line.
                    break;
                };
                let over = line.is_none();
                if sender.send(line).is_err() || over {
                    break;
                }
            }
        })?;
    Ok((lines, thread))
}

/// Captures use at most half the writer's slots, including the line blocked
/// on the pipe, so replay cannot crowd out replies or user invocations.
#[derive(Clone)]
struct Writer {
    sender: SyncSender<QueuedLine>,
    queued: Arc<AtomicUsize>,
    capacity: usize,
}

struct QueuedLine {
    bytes: Vec<u8>,
    queued: Arc<AtomicUsize>,
}

impl Drop for QueuedLine {
    fn drop(&mut self) {
        self.queued.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Writer {
    fn channel(capacity: usize) -> (Self, Receiver<QueuedLine>) {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        (
            Self {
                sender,
                queued: Arc::new(AtomicUsize::new(0)),
                capacity,
            },
            receiver,
        )
    }

    fn capture_room(&self) -> bool {
        self.queued.load(Ordering::SeqCst) < self.capacity.min(WRITE_QUEUE / 2)
    }

    fn send(&self, bytes: Vec<u8>, capture: bool) -> bool {
        let count = self.queued.fetch_add(1, Ordering::SeqCst);
        let line = QueuedLine {
            bytes,
            queued: Arc::clone(&self.queued),
        };
        if capture && count >= self.capacity.min(WRITE_QUEUE / 2) {
            return false;
        }
        self.sender.try_send(line).is_ok()
    }
}

/// Writes on a thread: a program that stops reading must hold nothing else.
fn write_lines(
    mut to: ChildStdin,
    failed: Arc<AtomicBool>,
) -> std::io::Result<(Writer, JoinHandle<()>)> {
    let (sender, receiver) = Writer::channel(WRITE_QUEUE);
    let thread = std::thread::Builder::new()
        .name("plugin-input".into())
        .spawn(move || {
            for line in receiver {
                if to.write_all(&line.bytes).and_then(|()| to.flush()).is_err() {
                    failed.store(true, Ordering::SeqCst);
                    break;
                }
            }
        })?;
    Ok((sender, thread))
}

/// Keeps the start of what the program writes to its error output and reads
/// the rest away.
fn log_errors(mut from: ChildStderr, path: &Path) -> std::io::Result<JoinHandle<()>> {
    // A plugin can put a link or a pipe here: nothing that exists is opened.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut log = path
        .parent()
        .and_then(|folder| std::fs::create_dir_all(folder).ok())
        .and_then(|()| {
            let _ = std::fs::remove_file(path);
            options.open(path).ok()
        });
    std::thread::Builder::new()
        .name("plugin-errors".into())
        .spawn(move || {
            let mut buffer = [0; 4096];
            let mut room = MAX_ERROR_LOG;
            loop {
                match from.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        let kept = read.min(room);
                        if let Some(log) = log.as_mut() {
                            let _ = log.write_all(&buffer[..kept]);
                        }
                        room -= kept;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })
}

/// Join what has ended in time. A process that got away may hold a pipe open;
/// its thread is then left to end with it.
fn finish<const N: usize>(threads: [JoinHandle<()>; N]) {
    let deadline = Instant::now() + END_WAIT;
    for thread in threads {
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}
