//! Runs one macro at a time on its own thread. Everything known to fail is
//! refused before the first step; nothing here logs or returns macro or clip
//! text.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clipmonger_core::config::FileFallback;
use clipmonger_core::model::{PermanentClip, PermanentKind};
use clipmonger_macrolib::jiff::ZonedDateTime;
use clipmonger_macrolib::{
    self as macrolib, clip_site, Action, Actions, ClipRef, Key, Limits, Mods, Program, Recorder,
    RefusalCode, RunOutput, RunSpec, ScriptError, Stop, Window,
};
use clipmonger_platform::keys::{self, KeyStroke};
use clipmonger_platform::paste_policy::PasteMethod;
use clipmonger_scripthost as scripthost;
use serde_json::{json, Value};

use super::live_clipboard::{is_cleared, OnClipboard};
use super::macro_approval as approval;
use super::macro_program::{self as program_run, BadCommand, Exit, Launch, Tree, Unfinished};
use super::macro_target::{self, Demands, Fail, MacroTarget, Payloads, StepError};
use super::{DaemonState, IpcError};

const TEXT_MIME: &str = "text/plain;charset=utf-8";
/// Most time a macro spends sending keys and waiting.
const KEY_TIME: Duration = Duration::from_secs(10);
/// Pause between a paste and the keys after it, for the text to arrive.
const AFTER_PASTE: Duration = Duration::from_millis(200);
/// Pause between a copy or cut key and our next clipboard write.
const AFTER_COPY: Duration = Duration::from_millis(200);
/// Longest the final restore waits for the last paste to be read.
const LAST_DWELL: Duration = Duration::from_secs(3);
/// Time for a capture of our last write to arrive before a copy is awaited.
const OWN_WRITE_SETTLE: Duration = Duration::from_millis(600);
/// Longest a shutdown or a restore waits for a macro to end.
const END_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
/// Most history rows, and bytes of their text, a test run looks at.
const TEST_ROWS: u64 = 1000;
const TEST_BYTES: usize = 16 << 20;
/// How long a question about a program waits for a window to show it, and
/// for its answer.
const UI_WAIT: Duration = Duration::from_secs(10);
const ANSWER_WAIT: Duration = Duration::from_secs(120);

#[cfg(test)]
pub(crate) type TargetFactory =
    dyn Fn(&DaemonState, Option<u64>) -> Result<Box<dyn MacroTarget>, Fail> + Send + Sync;

/// What a copy awaited by `[COPYWAIT]` came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copied {
    Stored(uuid::Uuid),
    Refused,
}

#[derive(Default)]
enum CopyWatch {
    #[default]
    Off,
    Waiting,
    Came(Copied),
}

/// The one question waiting for the user.
struct Question {
    id: String,
    answer: Option<bool>,
}

enum Answer {
    Run,
    Cancel,
    /// No window showed the question, or none answered it in time.
    Nobody,
    Stopped,
}

#[cfg(test)]
type PretendUi = dyn Fn(&DaemonState, Value) + Send + Sync;

/// What tests replace: the window that asks, the clocks and the computer.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Seams {
    pub(crate) asked: Option<Arc<PretendUi>>,
    pub(crate) ui_wait: Option<Duration>,
    pub(crate) answer_wait: Option<Duration>,
    pub(crate) run_limit: Option<Duration>,
    /// The computer's id, `Some("")` for one without.
    pub(crate) machine: Option<String>,
    pub(crate) opener: Option<std::ffi::OsString>,
}

struct Job {
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Slot {
    job: Option<Job>,
    closed: bool,
}

impl Slot {
    fn running(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| !job.done.load(Ordering::SeqCst))
    }
}

/// A paste whose run ended without putting anything back, so nothing has
/// waited for the window to read it.
struct LeftPaste {
    target: Box<dyn MacroTarget>,
    at: Instant,
}

/// The one macro of the daemon.
#[derive(Default)]
pub(super) struct Macros {
    owner: OnceLock<Weak<DaemonState>>,
    slot: Mutex<Slot>,
    copy: Mutex<CopyWatch>,
    question: Mutex<Option<Question>>,
    left: Mutex<Option<LeftPaste>>,
    /// Counts the times every approval was dropped, and guards their file.
    approvals: Mutex<u64>,
    /// Guards the file of the scripts that are on.
    pub(super) scripts: Mutex<()>,
    /// The program that serves as script host, where not this one.
    pub(super) host: Mutex<Option<PathBuf>>,
    /// The daemon is ending: so do the programs still running.
    closing: Arc<AtomicBool>,
    watchers: Mutex<Vec<JoinHandle<()>>>,
    #[cfg(test)]
    pub(crate) seams: Mutex<Seams>,
    #[cfg(test)]
    pub(crate) factory: Mutex<Option<Arc<TargetFactory>>>,
    #[cfg(test)]
    pub(crate) states: Mutex<Vec<Value>>,
    #[cfg(test)]
    pub(crate) windows: Mutex<Vec<Value>>,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Macros {
    /// A copy was stored.
    pub(super) fn copy_stored(&self, id: uuid::Uuid) {
        self.copy_came(Copied::Stored(id));
    }

    /// A copy was not kept.
    pub(super) fn copy_refused(&self) {
        self.copy_came(Copied::Refused);
    }

    fn copy_came(&self, outcome: Copied) {
        let mut watch = lock(&self.copy);
        // The first thing that happens to the copy is what counts.
        if matches!(*watch, CopyWatch::Waiting) {
            *watch = CopyWatch::Came(outcome);
        }
    }

    fn cancel(&self) -> Option<Arc<AtomicBool>> {
        let slot = lock(&self.slot);
        let job = slot.job.as_ref()?;
        if job.done.load(Ordering::SeqCst) {
            return None;
        }
        job.cancel.store(true, Ordering::SeqCst);
        Some(Arc::clone(&job.done))
    }

    /// Stop the running macro and wait for it, so that no key stays down and
    /// no step refers to data about to be replaced.
    pub(super) fn cancel_and_wait(&self) {
        let Some(done) = self.cancel() else {
            return;
        };
        let deadline = Instant::now() + END_WAIT;
        while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
    }
}

/// Lets the daemon run macros; dropping it stops the one that runs.
pub struct MacroRunner {
    state: Weak<DaemonState>,
}

impl MacroRunner {
    #[must_use]
    pub fn start(state: &Arc<DaemonState>) -> Self {
        let weak = Arc::downgrade(state);
        let _ = state.macros.owner.set(weak.clone());
        Self { state: weak }
    }
}

impl Drop for MacroRunner {
    fn drop(&mut self) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        lock(&state.macros.slot).closed = true;
        state.macros.cancel_and_wait();
        let worker = lock(&state.macros.slot)
            .job
            .as_mut()
            .filter(|job| job.done.load(Ordering::SeqCst))
            .and_then(|job| job.worker.take());
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        state.macros.closing.store(true, Ordering::SeqCst);
        let watchers = std::mem::take(&mut *lock(&state.macros.watchers));
        for watcher in watchers {
            let _ = watcher.join();
        }
    }
}

/// Marks the job finished on every way out of its thread.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn refusal(code: RefusalCode) -> Fail {
    let message = match code {
        RefusalCode::RunHasInsert => {
            "A command cannot be put inside [RUN]; use INPUT=CLIPBOARD to pass text to it."
        }
        RefusalCode::NeedsClip => "This macro runs from a history clip's menu.",
        RefusalCode::BadKey => "The macro names a key that cannot be sent.",
        RefusalCode::TooManyKeys => "The macro presses too many keys.",
        RefusalCode::MoveNotToTop => "A clip can only be moved to the top.",
        RefusalCode::BadNumber => "The macro has a number that is not a number.",
        RefusalCode::BadRun => "The macro has a [RUN] that cannot be read.",
        RefusalCode::RunNameTwice => "Two [RUN]s of the macro have the same name.",
    };
    Fail::new(code.as_str(), message)
}

const PROGRAMS_OFF: Fail = Fail::new(
    "programs_blocked",
    "This macro starts a program, which your privacy settings do not allow.",
);
const NOT_ALLOWED: Fail = Fail::new(
    "not_allowed",
    "The macro was not run: starting its program was not allowed.",
);
const NOT_STORED: Fail = Fail::new(
    "no_clipboard",
    "The clipboard cannot be used: the latest copy was not stored, or monitoring is paused.",
);
const NO_RUNNER: Fail = Fail::new("unavailable", "Macros cannot run now.");
const GONE: Fail = Fail::new("no_such_clip", "That clip is no longer in the history.");
const SCRIPT_OFF: Fail = Fail::new(
    "script_off",
    "This macro's script is off. Open the macro in Settings and turn it on.",
);
const UNANSWERED: Fail = Fail::new(
    "alert_unanswered",
    "The script's message was not answered, so the macro stopped.",
);

/// The sentence for a macro that stopped on its way.
fn sentence(stop: Stop) -> &'static str {
    match stop {
        Stop::Refused(code) => refusal(code).message,
        Stop::Cancelled => "The macro was stopped.",
        Stop::Time => "The macro took too long and was stopped.",
        Stop::TooLarge => "The macro's text grew too large.",
        Stop::NoSuchClip => "There is no such clip in the history.",
        Stop::NoClipboard => "There is no text on the clipboard to use.",
        Stop::CopyTimeout => "Nothing was copied in time.",
        Stop::CopyRefused => "The copy was not kept, so the macro stopped.",
        Stop::FocusChanged => "Another window came to the front, so the macro stopped.",
        Stop::RunFailed => "A program the macro started failed.",
        Stop::RunTimeout => "A program the macro started took too long.",
        Stop::AddressTooLong => "The web address with the copied text is too long.",
        Stop::Failed => "A step of the macro failed.",
        Stop::Script { class, .. } => match class {
            ScriptError::Syntax => "The script cannot be read.",
            ScriptError::Reference => "The script uses a name that does not exist.",
            ScriptError::Type => "The script uses a value of the wrong kind.",
            ScriptError::Range => "A number in the script is out of range.",
            ScriptError::Other => "The script reported an error.",
            ScriptError::Memory => "The script used too much memory.",
            ScriptError::Stack => "The script called itself too deeply.",
            ScriptError::Time => "The script took too long and was stopped.",
            ScriptError::Crashed => "The script engine stopped working.",
        },
        Stop::UnknownCommand => {
            "The script asked for a command the macro does not declare. Declare it in the \
             macro text with [RUN NAME=\"name\"]command[ENDRUN], then call run(\"name\")."
        }
        Stop::TooManyCalls => "The script did too many things and was stopped.",
    }
}

fn bad_command(bad: BadCommand) -> Fail {
    match bad {
        BadCommand::Empty => Fail::new("bad_command", "The macro has a [RUN] without a command."),
        BadCommand::Quote => Fail::new(
            "bad_command",
            "A command in [RUN] has a quote that is not closed.",
        ),
        BadCommand::Scheme => Fail::new(
            "bad_scheme",
            "Only http, https, mailto and file addresses can be opened.",
        ),
        BadCommand::Document => Fail::new(
            "bad_command",
            "A document in [RUN] cannot be given arguments.",
        ),
    }
}

fn error(fail: Fail) -> IpcError {
    IpcError::new(fail.code, fail.message.to_string())
}

fn key_name(key: Key) -> String {
    match key {
        Key::Tab => "Tab".into(),
        Key::Enter => "Enter".into(),
        Key::Space => "Space".into(),
        Key::Left => "ArrowLeft".into(),
        Key::Right => "ArrowRight".into(),
        Key::Up => "ArrowUp".into(),
        Key::Down => "ArrowDown".into(),
        Key::Home => "Home".into(),
        Key::End => "End".into(),
        Key::PageUp => "PageUp".into(),
        Key::PageDown => "PageDown".into(),
        Key::Backspace => "Backspace".into(),
        Key::Delete => "Delete".into(),
        Key::Insert => "Insert".into(),
        Key::Escape => "Escape".into(),
        Key::F(n) => format!("F{n}"),
        Key::Char(c) if c.is_ascii_digit() => format!("Digit{c}"),
        Key::Char(c) => c.to_ascii_lowercase().to_string(),
    }
}

fn stroke(key: Key, mods: Mods) -> KeyStroke {
    KeyStroke {
        key: key_name(key),
        mods: keys::Mods {
            ctrl: mods.ctrl,
            alt: mods.alt,
            shift: mods.shift,
            super_key: mods.meta,
        },
    }
}

/// The key commands that have their own names differ on macOS.
fn command_stroke(key: Key, words: bool) -> KeyStroke {
    stroke(key, Mods::command(words, cfg!(target_os = "macos")))
}

/// Every key the key commands of `program` send here.
fn strokes_of(program: &Program) -> Vec<KeyStroke> {
    program
        .keys(cfg!(target_os = "macos"))
        .map(|(key, mods)| stroke(key, mods))
        .collect()
}

fn text_payload(text: &str) -> Payloads {
    vec![(TEXT_MIME.to_string(), text.as_bytes().to_vec())]
}

fn plain(payloads: &[(String, Vec<u8>)]) -> String {
    clipmonger_core::plain_text::plain_text(payloads).unwrap_or_default()
}

/// The clipboard of the macro.
enum Clipboard {
    /// Still the one it started with.
    Start,
    Own(Option<uuid::Uuid>, Payloads),
    Empty,
}

/// What a macro changes and types, on its thread.
#[allow(clippy::struct_excessive_bools)] // What happened, one fact each.
struct Run {
    state: Arc<DaemonState>,
    target: Option<Box<dyn MacroTarget>>,
    cancel: Arc<AtomicBool>,
    clicked: Option<uuid::Uuid>,
    /// The clips the start value was made from.
    start_ids: Vec<uuid::Uuid>,
    start: Option<Payloads>,
    clipboard: Clipboard,
    /// Whether the system clipboard was last written with something else than
    /// the macro clipboard.
    other_written: bool,
    wrote: bool,
    keyed: Duration,
    pasted_at: Option<Instant>,
    written_at: Option<Instant>,
    /// When the window was last asked to copy or cut.
    copied_at: Option<Instant>,
    stay_open: bool,
    /// The macro's "run in a shell" tick.
    shell: bool,
    /// The programs this run may start.
    allowed: Vec<RunSpec>,
    name: String,
    /// The script, until it runs.
    script: Option<String>,
    in_script: bool,
    /// Why the window cannot be pasted into, told when the script tries.
    no_paste: Option<Fail>,
    /// The target may write the clipboard.
    writable: bool,
    /// The window was made ready, and nothing of ours has been in front since.
    ready: bool,
    /// A question of ours was in front since the window was last ready.
    away: bool,
    /// How making the window ready for the script failed, told when the
    /// script pastes.
    not_reached: Option<Stop>,
    /// What ended the script, in place of the code it stopped with.
    why: Option<Fail>,
}

impl Run {
    fn refuse_script(&mut self, fail: Fail) -> Stop {
        self.why = Some(fail);
        Stop::Failed
    }

    /// Before a paste of the script: the window can be typed into, and is
    /// there again after a question or an alert.
    fn reach_window(&mut self) -> Result<(), Stop> {
        if let Some(fail) = self.no_paste {
            return Err(self.refuse_script(fail));
        }
        if let Some(stop) = self.not_reached {
            return Err(stop);
        }
        if self.ready {
            return Ok(());
        }
        if self.away {
            let cancel = Arc::clone(&self.cancel);
            self.step(|target, state| {
                target.returned(state, &mut || !cancel.load(Ordering::SeqCst))
            })?;
            self.away = false;
        }
        self.cancelled()?;
        self.step(|target, state| target.ready(state))?;
        self.ready = true;
        Ok(())
    }

    /// Before the script writes the clipboard.
    fn reach_clipboard(&mut self) -> Result<(), Stop> {
        if self.writable {
            return Ok(());
        }
        let state = Arc::clone(&self.state);
        let demands = Demands {
            input: false,
            paste: false,
            keys: &[],
            copy: false,
        };
        let checked = match self.target.as_mut() {
            Some(target) => target.check(&state, &demands),
            None => Err(self.no_paste.unwrap_or(macro_target::UNSUPPORTED)),
        };
        if let Err(fail) = checked {
            return Err(self.refuse_script(fail));
        }
        self.writable = true;
        Ok(())
    }

    fn run_script(&mut self, program: &Program) -> Result<(), Stop> {
        let Some(script) = self.script.take() else {
            return Ok(());
        };
        self.cancelled()?;
        let host = self.state.script_host().map_err(|_| Stop::Script {
            class: ScriptError::Crashed,
            line: None,
            column: None,
        })?;
        self.in_script = true;
        // Now, as before the first step of a macro that types: at the first
        // paste the user may be elsewhere, and `ready` would fetch them back.
        if self.no_paste.is_none() && self.target.is_some() {
            self.not_reached = self.reach_window().err();
            self.cancelled()?;
        }
        let limits = scripthost::Limits::default();
        scripthost::run(host, &script, program, self, &limits)
    }

    /// Start an allowed program with `input` on its standard input. Returns
    /// its output when it is waited for.
    fn start_program(&mut self, spec: &RunSpec, input: Option<String>) -> Result<String, Stop> {
        if self.state.programs_blocked() || !self.allowed.contains(spec) {
            return Err(Stop::RunFailed);
        }
        let around = self.state.surroundings();
        let launch = program_run::plan(&spec.command, self.shell, &around.home)
            .map_err(|_| Stop::RunFailed)?;
        let machine = self.state.machine().unwrap_or_default();
        let audit = self
            .state
            .run_audit(approval::hash(&machine, self.shell, spec));
        audit("start", None);
        if let Launch::Open(target) = &launch {
            return hand_over(target, &around, &audit).map(|()| String::new());
        }
        if spec.output == RunOutput::None {
            // Only started: it stays open for as long as the user wants it.
            let Ok(child) = program_run::start_free(&launch, &around, input) else {
                audit("end", Some("failed to start".into()));
                return Err(Stop::RunFailed);
            };
            program_run::when_ended(child, move |exit| audit("end", Some(exit_name(exit))));
            return Ok(String::new());
        }
        let deadline = Instant::now() + self.state.run_limit();
        let Ok(mut tree) = program_run::start(&launch, &around, input) else {
            audit("end", Some("failed to start".into()));
            return Err(Stop::RunFailed);
        };
        let cancel = Arc::clone(&self.cancel);
        let finished = tree.wait(deadline, &|| cancel.load(Ordering::SeqCst));
        let (exit, output) = match finished {
            Ok(finished) => finished,
            Err(Unfinished::TimedOut) => {
                audit("end", Some("timeout".into()));
                return Err(Stop::RunTimeout);
            }
            Err(Unfinished::Stopped) => {
                audit("end", Some("killed".into()));
                return Err(Stop::Cancelled);
            }
        };
        audit("end", Some(exit_name(exit)));
        // What it left behind still has only until the limit.
        self.state
            .watch_program(tree, deadline, Arc::clone(&self.cancel));
        if exit != Exit::Code(0) {
            return Err(Stop::RunFailed);
        }
        Ok(program_run::text(output))
    }

    fn target(&mut self) -> Result<&mut Box<dyn MacroTarget>, Stop> {
        self.target.as_mut().ok_or(Stop::Failed)
    }

    fn step<T>(
        &mut self,
        step: impl FnOnce(&mut dyn MacroTarget, &DaemonState) -> Result<T, StepError>,
    ) -> Result<T, Stop> {
        let state = Arc::clone(&self.state);
        let target = self.target()?;
        step(target.as_mut(), &state).map_err(|e| match e {
            StepError::Focus => Stop::FocusChanged,
            StepError::Failed => Stop::Failed,
        })
    }

    fn cancelled(&self) -> Result<(), Stop> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        Ok(())
    }

    fn sleep(&self, time: Duration) -> Result<(), Stop> {
        let end = Instant::now() + time;
        loop {
            self.cancelled()?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(POLL));
        }
    }

    /// Wait until `time` has passed since the last paste.
    fn after_paste(&self, time: Duration) -> Result<(), Stop> {
        match self.pasted_at {
            Some(at) => self.sleep(time.saturating_sub(at.elapsed())),
            None => Ok(()),
        }
    }

    /// How much of `dwell` since the last paste is still to be waited for:
    /// none once the window has the text.
    fn unread_paste(&mut self, dwell: Duration) -> Option<Duration> {
        let left = dwell.checked_sub(self.pasted_at?.elapsed())?;
        let taken = self
            .target
            .as_mut()
            .is_some_and(|target| target.paste_taken(&self.state));
        (!left.is_zero() && !taken).then_some(left)
    }

    /// Before keys that follow a paste: a window that tells has read it, or
    /// they would reach it first.
    fn until_read(&mut self) -> Result<(), Stop> {
        if !self
            .target
            .as_ref()
            .is_some_and(|target| target.tells_reads())
        {
            return Ok(());
        }
        let dwell = Duration::from_millis(self.state.paste_budget().1);
        while let Some(left) = self.unread_paste(dwell) {
            self.sleep(left.min(POLL))?;
        }
        Ok(())
    }

    /// Before the clipboard is changed: the paste an earlier run left behind
    /// has been read.
    fn after_left_paste(&self) -> Result<(), Stop> {
        self.state
            .await_left_paste(&|| !self.cancel.load(Ordering::SeqCst));
        self.cancelled()
    }

    /// Before the clipboard is changed: the last paste has been read.
    fn before_write(&mut self) -> Result<(), Stop> {
        self.after_left_paste()?;
        // The window takes the clipboard for its copy a moment after the key.
        if let Some(at) = self.copied_at.take() {
            self.sleep(AFTER_COPY.saturating_sub(at.elapsed()))?;
        }
        if self.pasted_at.is_some() {
            let dwell = Duration::from_millis(self.state.paste_budget().1);
            while let Some(left) = self.unread_paste(dwell) {
                self.sleep(left.min(POLL))?;
            }
            self.step(|target, state| {
                target.settle(state);
                Ok(())
            })?;
        }
        self.cancelled()
    }

    fn write(&mut self, payloads: &[(String, Vec<u8>)]) -> Result<(), Stop> {
        self.before_write()?;
        self.step(|target, state| target.write(state, payloads))?;
        self.wrote = true;
        self.other_written = false;
        self.written_at = Some(Instant::now());
        Ok(())
    }

    fn paste_payloads(&mut self, payloads: &[(String, Vec<u8>)], own: bool) -> Result<(), Stop> {
        self.before_write()?;
        // Noted first: a paste that fails may have written.
        self.wrote = true;
        self.other_written = !own;
        let cancel = Arc::clone(&self.cancel);
        let keep = || !cancel.load(Ordering::SeqCst);
        let pasted = self.step(|target, state| target.paste(state, payloads, &keep));
        // A paste that failed may have pressed the chord already.
        self.pasted_at = Some(Instant::now());
        self.written_at = self.pasted_at;
        if pasted.is_err() {
            self.cancelled()?;
        }
        pasted
    }

    fn send(&mut self, strokes: &[KeyStroke]) -> Result<(), Stop> {
        if strokes.is_empty() {
            return Ok(());
        }
        self.after_paste(AFTER_PASTE)?;
        self.until_read()?;
        if !self.step(|target, state| Ok(target.focused(state)))? {
            return Err(Stop::FocusChanged);
        }
        let started = Instant::now();
        let left = KEY_TIME.saturating_sub(self.keyed);
        let cancel = Arc::clone(&self.cancel);
        let mut keep = || !cancel.load(Ordering::SeqCst) && started.elapsed() < left;
        let sent = self.step(|target, state| target.send(state, strokes, &mut keep));
        self.keyed += started.elapsed();
        if sent? < strokes.len() {
            self.cancelled()?;
            return Err(if started.elapsed() >= left {
                Stop::Time
            } else {
                Stop::FocusChanged
            });
        }
        Ok(())
    }

    fn repeat(&mut self, stroke: KeyStroke, times: u32) -> Result<(), Stop> {
        let times = usize::try_from(times).map_err(|_| Stop::Failed)?;
        if times > keys::MAX_STROKES {
            return Err(Stop::Failed);
        }
        self.send(&vec![stroke; times])
    }

    /// The clip a command means, as the list is now.
    fn resolve(&self, clip: ClipRef) -> Result<Option<uuid::Uuid>, Stop> {
        match clip {
            ClipRef::Clicked => Ok(self
                .clicked
                .filter(|id| !self.state.live_clips(&[*id]).is_empty())),
            ClipRef::Index(n) => {
                let n = u64::try_from(n).map_err(|_| Stop::Failed)?;
                row(&self.state, n).map_err(|_| Stop::Failed)
            }
        }
    }

    /// The macro clipboard as payloads; `None` when it cannot be used.
    fn value(&self) -> Option<Payloads> {
        match &self.clipboard {
            Clipboard::Start => self.start.clone(),
            Clipboard::Own(_, payloads) => Some(payloads.clone()),
            Clipboard::Empty => Some(clipmonger_platform::live::cleared_payloads()),
        }
    }

    /// Put the macro clipboard back where a paste replaced it; `false` where
    /// it stays as it is, and the last paste may not have been read.
    fn finish(&mut self) -> bool {
        let restore = self.state.paste_budget().3;
        let restores = self.target.as_ref().is_some_and(|target| target.restores());
        if !restore || !self.wrote || !restores {
            return false;
        }
        // Writing the start value's stored formats is not yet having the
        // clipboard as it was.
        let start = matches!(self.clipboard, Clipboard::Start);
        if !self.other_written && !start {
            return false;
        }
        let value = if start { None } else { self.value() };
        // Also after a stop: the last paste may not have been read.
        let dwell = Duration::from_millis(self.state.paste_budget().1).min(LAST_DWELL);
        while let Some(left) = self.unread_paste(dwell) {
            std::thread::sleep(left.min(POLL));
        }
        let state = Arc::clone(&self.state);
        if let Some(target) = self.target.as_mut() {
            target.restore(&state, value);
        }
        true
    }
}

fn row(state: &DaemonState, n: u64) -> Result<Option<uuid::Uuid>, IpcError> {
    state.with_store(|store| {
        store
            .list_history(1, n, false)
            .map(|clips| clips.first().map(|clip| clip.id))
            .map_err(|e| IpcError::new(e.code(), e.to_string()))
    })
}

/// Every format of a clip that is still in the history.
fn clip_payloads(state: &DaemonState, id: uuid::Uuid) -> Option<Payloads> {
    state
        .with_store(|store| {
            store
                .get_clip(id)
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })
        .ok()
        .flatten()
        .filter(|(clip, payloads)| !clip.removed && !payloads.is_empty())
        .map(|(_, payloads)| payloads)
}

fn clip_text(state: &DaemonState, id: uuid::Uuid) -> Option<String> {
    state
        .with_store(|store| {
            store
                .get_clip_text(id)
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })
        .ok()
        .flatten()
        .map(|(_, payloads)| plain(&payloads))
}

impl Actions for Run {
    fn check(&mut self) -> Result<(), Stop> {
        self.cancelled()?;
        if self.keyed >= KEY_TIME {
            return Err(Stop::Time);
        }
        Ok(())
    }

    fn now(&mut self) -> ZonedDateTime {
        ZonedDateTime::now()
    }

    fn has_clicked(&mut self) -> bool {
        self.clicked.is_some()
    }

    fn history_text(&mut self, clip: ClipRef) -> Result<Option<String>, Stop> {
        Ok(self
            .resolve(clip)?
            .and_then(|id| clip_text(&self.state, id)))
    }

    fn clipboard_at_start(&mut self) -> Result<Option<String>, Stop> {
        Ok(self.start.as_deref().map(plain))
    }

    fn clipboard(&mut self) -> Result<Option<String>, Stop> {
        Ok(match &self.clipboard {
            Clipboard::Start => self.start.as_deref().map(plain),
            Clipboard::Own(_, payloads) => Some(plain(payloads)),
            Clipboard::Empty => Some(String::new()),
        })
    }

    fn paste(&mut self, text: &str) -> Result<(), Stop> {
        if self.in_script {
            self.reach_window()?;
        }
        self.paste_payloads(&text_payload(text), false)
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: u32) -> Result<(), Stop> {
        self.repeat(stroke(key, mods), repeat)
    }

    fn select_all(&mut self) -> Result<(), Stop> {
        self.send(&[command_stroke(Key::Char('A'), false)])
    }

    fn cut(&mut self) -> Result<(), Stop> {
        self.after_left_paste()?;
        self.send(&[command_stroke(Key::Char('X'), false)])?;
        self.copied_at = Some(Instant::now());
        Ok(())
    }

    fn copy(&mut self) -> Result<(), Stop> {
        self.after_left_paste()?;
        let stroke = self.target()?.copy_stroke();
        self.send(&[stroke])?;
        self.copied_at = Some(Instant::now());
        Ok(())
    }

    fn select_word_left(&mut self, words: u32) -> Result<(), Stop> {
        self.repeat(command_stroke(Key::Left, true), words)
    }

    fn select_word_right(&mut self, words: u32) -> Result<(), Stop> {
        self.repeat(command_stroke(Key::Right, true), words)
    }

    fn wait(&mut self, ms: u32) -> Result<(), Stop> {
        let wanted = Duration::from_millis(u64::from(ms));
        let left = KEY_TIME.saturating_sub(self.keyed);
        self.sleep(wanted.min(left))?;
        self.keyed += wanted.min(left);
        if wanted > left {
            return Err(Stop::Time);
        }
        Ok(())
    }

    fn copy_wait(&mut self, ms: u32) -> Result<(), Stop> {
        self.after_left_paste()?;
        // Saved before the target replaces the clipboard.
        self.step(|target, state| target.save(state))?;
        // A capture of our own write must not pass for the copy.
        if let Some(at) = self.written_at {
            self.sleep(OWN_WRITE_SETTLE.saturating_sub(at.elapsed()))?;
        }
        // And a copy equal to it, or to a recent one, must not be dropped.
        self.state.expect_a_new_copy();
        *lock(&self.state.macros.copy) = CopyWatch::Waiting;
        let stroke = self.target()?.copy_stroke();
        let result = self.await_copy(&stroke, ms);
        *lock(&self.state.macros.copy) = CopyWatch::Off;
        let id = result?;
        let payloads = clip_payloads(&self.state, id).ok_or(Stop::CopyRefused)?;
        self.step(|target, state| {
            target.copied(state, &payloads);
            Ok(())
        })?;
        self.clipboard = Clipboard::Own(Some(id), payloads);
        self.wrote = true;
        self.other_written = false;
        Ok(())
    }

    fn paste_default(&mut self) -> Result<(), Stop> {
        // There is nothing to paste from a cleared clipboard.
        if matches!(self.clipboard, Clipboard::Empty) {
            return Ok(());
        }
        let payloads = self.value().ok_or(Stop::NoClipboard)?;
        self.paste_payloads(&payloads, true)
    }

    fn to_clipboard(&mut self, clip: ClipRef) -> Result<(), Stop> {
        let id = self.resolve(clip)?.ok_or(Stop::NoSuchClip)?;
        let payloads = clip_payloads(&self.state, id).ok_or(Stop::NoClipboard)?;
        // Before the write is noted: a capture may report it at once.
        self.before_write()?;
        self.state.remember_written(&[id], &payloads);
        self.write(&payloads)?;
        self.clipboard = Clipboard::Own(Some(id), payloads);
        Ok(())
    }

    fn set_clipboard(&mut self, text: &str) -> Result<(), Stop> {
        if self.in_script {
            self.reach_clipboard()?;
        }
        let payloads = text_payload(text);
        self.write(&payloads)?;
        self.clipboard = Clipboard::Own(None, payloads);
        Ok(())
    }

    fn clear_clipboard(&mut self) -> Result<(), Stop> {
        self.write(&clipmonger_platform::live::cleared_payloads())?;
        self.clipboard = Clipboard::Empty;
        Ok(())
    }

    fn delete_clip(&mut self, clip: ClipRef) -> Result<(), Stop> {
        let Some(id) = self.resolve(clip)? else {
            return Ok(());
        };
        // Deleting may empty the clipboard under a paste not yet read.
        if self.pasted_at.is_some() {
            self.before_write()?;
        }
        self.state
            .handle("history.delete", &json!({ "clip": id.to_string() }))
            .map_err(|_| Stop::Failed)?;
        let current = match &self.clipboard {
            Clipboard::Start => self.start_ids.contains(&id),
            Clipboard::Own(own, _) => *own == Some(id),
            Clipboard::Empty => false,
        };
        if current {
            self.clipboard = Clipboard::Empty;
            self.other_written = true;
        }
        Ok(())
    }

    fn move_clip_top(&mut self, clip: ClipRef) -> Result<(), Stop> {
        let Some(id) = self.resolve(clip)? else {
            return Ok(());
        };
        self.state
            .with_store(|store| {
                store
                    .bump_clip(id, super::recency_ms())
                    .map_err(|e| IpcError::new(e.code(), e.to_string()))
            })
            .map_err(|_| Stop::Failed)?;
        self.state.notify_history_changed();
        Ok(())
    }

    fn window(&mut self, window: Window, search: Option<&str>) -> Result<(), Stop> {
        let mut event = match window {
            Window::Search | Window::History => json!({"window": "popup"}),
            Window::Config => json!({"window": "settings"}),
            Window::Clipboard => {
                let Some(id) = self.resolve(ClipRef::Index(0))? else {
                    return Ok(());
                };
                json!({"window": "editor", "clip": id.to_string()})
            }
            Window::Permanent => json!({"window": "settings", "tab": "permanent"}),
            Window::PasteSelected => json!({"window": "popup", "tab": "paste_selected"}),
        };
        if let Some(search) = search {
            event["search"] = json!(search);
        }
        self.state.open_window(event);
        Ok(())
    }

    fn stay_open(&mut self) -> Result<(), Stop> {
        // Opened at the end: a popup now would take the focus.
        self.stay_open = true;
        Ok(())
    }

    fn run(&mut self, spec: &RunSpec) -> Result<String, Stop> {
        let input = if spec.input {
            Some(self.clipboard()?.ok_or(Stop::NoClipboard)?)
        } else {
            None
        };
        let output = self.start_program(spec, input)?;
        if spec.output == RunOutput::Clipboard {
            self.set_clipboard(&output)?;
        }
        Ok(output)
    }

    fn open(&mut self, spec: &RunSpec, address: &str) -> Result<(), Stop> {
        // Straight to the opener: neither a shell nor a program may get it.
        if self.shell || self.state.programs_blocked() || !self.allowed.contains(spec) {
            return Err(Stop::RunFailed);
        }
        let machine = self.state.machine().unwrap_or_default();
        let audit = self
            .state
            .run_audit(approval::hash(&machine, self.shell, spec));
        audit("start", None);
        hand_over(&address.into(), &self.state.surroundings(), &audit)
    }

    fn run_declared(&mut self, spec: &RunSpec, input: Option<&str>) -> Result<String, Stop> {
        self.start_program(spec, input.map(str::to_string))
    }

    fn alert(&mut self, text: &str) -> Result<(), Stop> {
        // Not over a paste the window has yet to read.
        self.after_paste(AFTER_PASTE)?;
        (self.ready, self.away) = (false, true);
        // The window is reached again after the alert.
        self.not_reached = None;
        let alert = json!({"name": self.name, "alert": text});
        match self.state.question(alert, &self.cancel) {
            Answer::Run => Ok(()),
            Answer::Cancel | Answer::Stopped => Err(Stop::Cancelled),
            Answer::Nobody => Err(self.refuse_script(UNANSWERED)),
        }
    }
}

/// Give an address or a document to the desktop.
fn hand_over(
    target: &std::ffi::OsString,
    around: &program_run::Surroundings,
    audit: &RunAudit,
) -> Result<(), Stop> {
    let opened = program_run::open(target, around);
    let result = if opened.is_ok() {
        "opened"
    } else {
        "failed to start"
    };
    audit("end", Some(result.into()));
    opened.map_err(|_| Stop::RunFailed)
}

impl Run {
    fn await_copy(&mut self, stroke: &KeyStroke, ms: u32) -> Result<uuid::Uuid, Stop> {
        self.send(std::slice::from_ref(stroke))?;
        let deadline = Instant::now() + Duration::from_millis(u64::from(ms));
        loop {
            let came = match *lock(&self.state.macros.copy) {
                CopyWatch::Came(outcome) => Some(outcome),
                _ => None,
            };
            match came {
                Some(Copied::Stored(id)) => return Ok(id),
                Some(Copied::Refused) => return Err(Stop::CopyRefused),
                None if Instant::now() >= deadline => return Err(Stop::CopyTimeout),
                None => self.sleep(POLL)?,
            }
        }
    }

    /// Ask about every program not approved before. Nothing of the macro has
    /// happened yet, and on a "no" nothing does.
    fn approve(&mut self, program: &Program, name: &str) -> Result<bool, Answer> {
        let machine = self.state.machine();
        let profile = self.state.profile_path();
        let generation = *lock(&self.state.macros.approvals);
        let mut asked = false;
        let mut fresh = Vec::new();
        for spec in commands(program, self.script.is_some()) {
            if self.allowed.contains(spec) {
                continue;
            }
            let hash = approval::hash(machine.as_deref().unwrap_or_default(), self.shell, spec);
            let known = machine.is_some() && {
                let _file = lock(&self.state.macros.approvals);
                approval::approved(&profile, &hash)
            };
            if !known {
                match self.state.ask(name, self.shell, spec, &self.cancel) {
                    Answer::Run => {}
                    no => return Err(no),
                }
                asked = true;
                fresh.push(hash);
            }
            self.allowed.push(spec.clone());
        }
        if machine.is_some() && !fresh.is_empty() {
            let now = lock(&self.state.macros.approvals);
            // A restore or import since the question drops this answer too.
            if *now == generation && approval::remember(&profile, &fresh).is_err() {
                eprintln!("daemon: the approval could not be kept");
            }
        }
        Ok(asked)
    }

    /// Approve the programs and bring the window back to the front.
    fn begin(&mut self, program: &Program, name: &str) -> Result<Result<(), Stop>, Fail> {
        let asked = match self.approve(program, name) {
            Ok(asked) => asked,
            Err(Answer::Stopped) => return Ok(Err(Stop::Cancelled)),
            Err(_) => return Err(NOT_ALLOWED),
        };
        let needs = program.needs();
        if self.target.is_none() || !(needs.keys || needs.paste || needs.copy_chord) {
            self.away = asked;
            return Ok(self.cancelled());
        }
        if asked {
            let cancel = Arc::clone(&self.cancel);
            let returned = self.step(|target, state| {
                target.returned(state, &mut || !cancel.load(Ordering::SeqCst))
            });
            if let Err(stop) = self.cancelled().and(returned) {
                return Ok(Err(stop));
            }
        }
        let ready = self.step(|target, state| target.ready(state));
        self.ready = ready.is_ok();
        Ok(ready)
    }

    fn drive(mut self, program: &Program, name: &str, running: Done, clip: uuid::Uuid) {
        let state = Arc::clone(&self.state);
        // The restore at the end may put a refused copy back.
        let (refused, result, restored) = state.keeping_refusal(|| {
            let begun = self.begin(program, name);
            let refused = begun.as_ref().err().copied();
            let reached = matches!(begun, Ok(Ok(())));
            let result = begun
                .unwrap_or(Err(Stop::Cancelled))
                .and_then(|()| macrolib::run(program, &mut self, &Limits::default()))
                .and_then(|()| self.run_script(program));
            // A later alert can still stop a run that already delivered text,
            // and a run that never reached its window pasted nothing.
            if reached && !matches!(result, Err(Stop::Cancelled)) {
                if let Some(exe) = self.target.as_ref().and_then(|target| target.program()) {
                    self.state.remember_group_paste(clip, exe);
                }
            }
            let restored = self.finish();
            (refused, result, restored)
        });
        if let Some(mut target) = self.target.take() {
            target.end(&state);
            // Before the next trigger is taken, whose writes have to wait.
            if let Some(at) = self.pasted_at.filter(|_| !restored) {
                *lock(&state.macros.left) = Some(LeftPaste { target, at });
            }
        }
        // Free before anyone is told, so that the next trigger is taken.
        drop(running);
        if let Some(fail) = refused {
            self.state
                .macro_state("stopped", Some((fail.code, fail.message)), name);
            return;
        }
        if let (Err(_), Some(fail)) = (&result, self.why) {
            self.state
                .macro_state("failed", Some((fail.code, fail.message)), name);
            return;
        }
        match result {
            Ok(()) => {
                self.state.macro_state("done", None, name);
                if self.stay_open {
                    let mut event = json!({"window": "popup", "stay_open": true});
                    if let Some(id) = self.clicked {
                        event["clip"] = json!(id.to_string());
                    }
                    self.state.open_window(event);
                }
            }
            Err(Stop::Cancelled) => {
                let why = (Stop::Cancelled.code(), sentence(Stop::Cancelled));
                self.state.macro_state("stopped", Some(why), name);
            }
            Err(stop) => {
                eprintln!("daemon: macro stopped: {}", stop.code());
                self.state.macro_failed(stop, name);
            }
        }
    }
}

/// The target, when there is one, and why a script cannot paste into it.
type Checked = (Option<Box<dyn MacroTarget>>, Option<Fail>);

/// A macro that passed every check.
struct Prepared {
    program: Program,
    run: Run,
}

impl DaemonState {
    /// Before the clipboard is written: what the last run pasted and left
    /// there has been read, or has had the dwell to be.
    pub(super) fn await_left_paste(&self, keep_going: &dyn Fn() -> bool) {
        let mut left = lock(&self.macros.left);
        let Some(paste) = left.as_mut() else {
            return;
        };
        let dwell = Duration::from_millis(self.paste_budget().1);
        while paste.at.elapsed() < dwell && !paste.target.paste_taken(self) {
            if !keep_going() {
                return;
            }
            std::thread::sleep(POLL);
        }
        paste.target.settle(self);
        *left = None;
    }

    /// The permanent `id` when it is a macro.
    pub(super) fn macro_clip(&self, id: uuid::Uuid) -> Option<PermanentClip> {
        self.with_store(|store| {
            store
                .get_permanent(id)
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })
        .ok()
        .flatten()
        .filter(|clip| clip.kind == PermanentKind::Macro)
    }

    /// Forget what would make the next capture pass for a write of ours or
    /// for the second monitor's report of an earlier copy.
    fn expect_a_new_copy(&self) {
        if let Ok(mut writes) = self.self_writes.lock() {
            writes.forget_expected();
        }
        #[cfg(linux_wayland)]
        self.forget_assist_echo();
        #[cfg(linux_wayland)]
        if let Ok(mut merger) = self.merger.lock() {
            *merger = clipmonger_backend_wayland::merge::Merger::new(2000);
        }
    }

    fn macro_state(&self, state: &str, why: Option<(&str, &str)>, name: &str) {
        self.send_state(state_event(state, why, name));
    }

    /// A macro stopped on its way; a script error says where.
    fn macro_failed(&self, stop: Stop, name: &str) {
        let mut event = state_event("failed", Some((stop.code(), sentence(stop))), name);
        add_position(&mut event, stop);
        self.send_state(event);
    }

    fn send_state(&self, event: Value) {
        #[cfg(test)]
        lock(&self.macros.states).push(event.clone());
        self.publish_macro_state(event);
    }

    fn open_window(&self, event: Value) {
        #[cfg(test)]
        lock(&self.macros.windows).push(event.clone());
        self.publish_ui_open(event);
    }

    /// `permanent.exec` of a macro: start it and answer at once.
    pub(super) fn exec_macro(
        &self,
        clip: &PermanentClip,
        params: &Value,
    ) -> Result<Value, IpcError> {
        match params.get("deliver") {
            None => {}
            Some(Value::String(mode)) if mode == "paste" => {}
            _ => {
                return Err(error(Fail::new(
                    "unsupported",
                    "A macro can only be run, not copied.",
                )))
            }
        }
        let window = super::requested_target(params)?;
        // A popup pick or the clip's own hotkey, and so a target taken then.
        let picked = params["picked"] == true || !params["picked_ms"].is_null();
        let clicked = match params.get("clip") {
            None | Some(Value::Null) => None,
            Some(_) => Some(self.requested_clip(params)?.ok_or_else(|| error(GONE))?),
        };
        self.start_macro(clip, window, picked, clicked)
            .map_err(error)
    }

    /// Whether the hotkey of `id` was one of a macro, and so is dealt with.
    pub(super) fn press_if_macro(
        &self,
        id: uuid::Uuid,
        chord: &str,
        pause: &mut dyn FnMut() -> bool,
    ) -> bool {
        let Some(clip) = self.macro_clip(id) else {
            return false;
        };
        // Ungrabbed first, as for a paste: the macro's keys are its own.
        if pause() {
            self.press_macro(&clip, chord);
        }
        true
    }

    /// A macro's hotkey was pressed; the window in front is its target.
    pub(super) fn press_macro(&self, clip: &PermanentClip, chord: &str) {
        if clip.hotkey.as_deref() != Some(chord) {
            return;
        }
        if let Err(fail) = self.start_macro(clip, None, false, None) {
            eprintln!("daemon: macro refused: {}", fail.code);
        }
    }

    fn start_macro(
        &self,
        clip: &PermanentClip,
        window: Option<u64>,
        picked: bool,
        clicked: Option<uuid::Uuid>,
    ) -> Result<Value, Fail> {
        let refuse = |fail: Fail| {
            self.macro_state("failed", Some((fail.code, fail.message)), &clip.name);
            fail
        };
        let ignored = || json!({"ok": true, "ignored": true});
        if lock(&self.macros.slot).running() {
            return Ok(ignored());
        }
        let script = clip.script().map(str::to_string);
        if script.is_some() && !self.script_is_on(clip) {
            return Err(refuse(SCRIPT_OFF));
        }
        let mut program = macrolib::parse(&clip.body);
        if script.is_some() {
            program.drop_blank_text();
        }
        if let Some(problem) = program.refusal(clicked.is_some()) {
            return Err(refuse(refusal(problem.code)));
        }
        if let Some(fail) = self.program_refusal(&program, clip.run_in_shell, script.is_some()) {
            return Err(refuse(fail));
        }
        let state = self
            .macros
            .owner
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| refuse(NO_RUNNER))?;
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        {
            // Taken before the checks, so that a second press cannot pass them.
            let mut slot = lock(&self.macros.slot);
            if slot.closed {
                return Err(NO_RUNNER);
            }
            if slot.running() {
                return Ok(ignored());
            }
            if let Some(worker) = slot.job.take().and_then(|job| job.worker) {
                let _ = worker.join();
            }
            slot.job = Some(Job {
                cancel: Arc::clone(&cancel),
                done: Arc::clone(&done),
                worker: None,
            });
        }
        let finished = Done(Arc::clone(&done));
        let trigger = (window, picked);
        let prepared = Self::prepare_macro(state, program, script, trigger, clicked, cancel).map(
            |mut prepared| {
                prepared.run.shell = clip.run_in_shell;
                prepared.run.name.clone_from(&clip.name);
                prepared
            },
        );
        let Prepared { program, run } = prepared.map_err(refuse)?;
        let name = clip.name.clone();
        self.macro_state("running", None, &name);
        let id = clip.id;
        let worker = std::thread::Builder::new()
            .name("macro".into())
            .spawn(move || run.drive(&program, &name, finished, id))
            .map_err(|_| refuse(NO_RUNNER))?;
        if let Some(job) = lock(&self.macros.slot)
            .job
            .as_mut()
            .filter(|job| Arc::ptr_eq(&job.done, &done))
        {
            job.worker = Some(worker);
        }
        Ok(json!({"ok": true, "started": true}))
    }

    /// The window the macro types into or writes the clipboard for, checked
    /// for what its text does, and why its script cannot paste there.
    fn checked_target(
        state: &DaemonState,
        program: &Program,
        script: bool,
        (window, picked): (Option<u64>, bool),
    ) -> Result<Checked, Fail> {
        let needs = program.needs();
        let input = needs.keys || needs.paste || needs.copy_chord;
        let text_needs_target = input || program.writes_clipboard();
        if !text_needs_target && !script {
            return Ok((None, None));
        }
        #[cfg(test)]
        let factory = lock(&state.macros.factory).clone();
        #[cfg(test)]
        let made = match factory {
            Some(factory) => factory(state, window),
            None => macro_target::platform_target(state, window, picked),
        };
        #[cfg(not(test))]
        let made = macro_target::platform_target(state, window, picked);
        let mut made = match made {
            Ok(made) => made,
            Err(fail) if text_needs_target => return Err(fail),
            Err(fail) => return Ok((None, Some(fail))),
        };
        let strokes = strokes_of(program);
        let demands = Demands {
            input,
            paste: needs.paste,
            keys: &strokes,
            copy: needs.copy_chord,
        };
        let mut no_paste = None;
        if script {
            // Checked now, while the window that started the macro is in
            // front; told only if the script pastes.
            let pasting = Demands {
                input: true,
                paste: true,
                ..demands
            };
            no_paste = made.check(state, &pasting).err();
        }
        if !script || (no_paste.is_some() && text_needs_target) {
            made.check(state, &demands)?;
        }
        state.refuse_own_hotkeys(&strokes)?;
        if needs.copy_chord {
            state.refuse_own_hotkeys(&[made.copy_stroke()])?;
        }
        Ok((Some(made), no_paste))
    }

    /// Everything that can be known to fail, before anything is typed or
    /// changed.
    fn prepare_macro(
        state: Arc<DaemonState>,
        program: Program,
        script: Option<String>,
        (window, picked): (Option<u64>, bool),
        clicked: Option<uuid::Uuid>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Prepared, Fail> {
        let (target, no_paste) =
            Self::checked_target(&state, &program, script.is_some(), (window, picked))?;
        if program.waits_for_copy() && (state.paused() || state.skip_next_armed()) {
            return Err(Fail::new(
                "not_capturing",
                "The macro waits for a copy, but the next one would not be stored.",
            ));
        }
        let reads = program.reads_start_clipboard() || script.is_some();
        let (value, start_ids) = match state.on_clipboard(reads) {
            Ok(OnClipboard::Holds { payloads, clips }) => (Some(payloads), clips),
            _ => (None, Vec::new()),
        };
        let cleared = value.as_deref().is_some_and(is_cleared);
        let mut start = None;
        if program.reads_start_clipboard() {
            start = value;
            if start.is_none() {
                return Err(NOT_STORED);
            }
        } else if script.is_some() {
            // For the script's getClipboard, which fails if it has none.
            start = value;
        }
        Ok(Prepared {
            program,
            run: Run {
                state,
                target,
                cancel,
                clicked,
                start_ids,
                start,
                clipboard: if cleared {
                    Clipboard::Empty
                } else {
                    Clipboard::Start
                },
                other_written: false,
                wrote: false,
                keyed: Duration::ZERO,
                pasted_at: None,
                written_at: None,
                copied_at: None,
                stay_open: false,
                shell: false,
                allowed: Vec::new(),
                name: String::new(),
                script,
                in_script: false,
                no_paste,
                writable: false,
                ready: false,
                away: false,
                not_reached: None,
                why: None,
            },
        })
    }

    /// Also while nothing says what the user chose.
    fn programs_blocked(&self) -> bool {
        self.config.lock().map_or(true, |config| {
            config.privacy.block_programs || config.file_fallback == Some(FileFallback::Nothing)
        })
    }

    /// Why the programs of `program` cannot be started at all.
    fn program_refusal(&self, program: &Program, shell: bool, script: bool) -> Option<Fail> {
        commands(program, script).next()?;
        if self.programs_blocked() {
            return Some(PROGRAMS_OFF);
        }
        // Clip text goes to the desktop's opener only, never to a shell.
        if shell && commands(program, script).any(|spec| clip_site(&spec.command).is_some()) {
            return Some(refusal(RefusalCode::RunHasInsert));
        }
        let around = self.surroundings();
        commands(program, script).find_map(|spec| {
            match program_run::plan(&spec.command, shell, &around.home) {
                Err(bad) => Some(bad_command(bad)),
                Ok(Launch::Open(_)) if spec.input || spec.output != RunOutput::None => {
                    Some(Fail::new(
                        "bad_command",
                        "An address or document cannot take input or give output.",
                    ))
                }
                Ok(_) => None,
            }
        })
    }

    #[cfg_attr(not(test), allow(clippy::unused_self))] // Tests replace it.
    fn surroundings(&self) -> program_run::Surroundings {
        #[allow(unused_mut)]
        let mut around = program_run::Surroundings::of_user();
        #[cfg(test)]
        if let Some(opener) = lock(&self.macros.seams).opener.clone() {
            around.opener = opener;
        }
        around
    }

    #[cfg_attr(not(test), allow(clippy::unused_self))] // Tests replace it.
    pub(super) fn machine(&self) -> Option<String> {
        #[cfg(test)]
        if let Some(machine) = lock(&self.macros.seams).machine.clone() {
            return Some(machine).filter(|id| !id.is_empty());
        }
        approval::machine_id()
    }

    #[cfg_attr(not(test), allow(clippy::unused_self))] // Tests replace it.
    fn run_limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(limit) = lock(&self.macros.seams).run_limit {
            return limit;
        }
        program_run::LIMIT
    }

    pub(super) fn profile_path(&self) -> PathBuf {
        self.profile_dir
            .lock()
            .map_or_else(|_| PathBuf::new(), |dir| dir.clone())
    }

    /// Writes the audit lines of one program: its hash and how it ended,
    /// never its command or any text.
    fn run_audit(&self, hash: String) -> RunAudit {
        let profile = self.profile_path();
        Box::new(move |action, result| {
            let mut event = json!({"kind": "macro_run", "action": action, "hash": hash});
            if let Some(result) = result {
                event["result"] = Value::from(result);
            }
            super::append_audit(&profile, event);
        })
    }

    /// Keep what a waited-for program left behind until the limit, a stop of
    /// its macro or the daemon's end, then end it.
    fn watch_program(&self, tree: Tree, deadline: Instant, cancel: Arc<AtomicBool>) {
        let closing = Arc::clone(&self.macros.closing);
        let watcher = std::thread::Builder::new()
            .name("macro-program".into())
            .spawn(move || {
                let stopped = || closing.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst);
                while !stopped() && Instant::now() < deadline {
                    std::thread::sleep(POLL);
                }
                drop(tree);
            });
        if let Ok(watcher) = watcher {
            let mut watchers = lock(&self.macros.watchers);
            watchers.retain(|watcher| !watcher.is_finished());
            watchers.push(watcher);
        }
    }

    /// Show the command to the user and wait for the answer. Only a window
    /// that may see `macro.confirm` learns the id an answer needs.
    fn ask(&self, name: &str, shell: bool, spec: &RunSpec, cancel: &AtomicBool) -> Answer {
        // An address or a document takes no input, whatever a script passes.
        let opens = matches!(
            program_run::plan(&spec.command, shell, &self.surroundings().home),
            Ok(Launch::Open(_))
        );
        let command = json!({
            "name": name,
            "command": spec.command,
            "site": clip_site(&spec.command),
            "shell": shell,
            "input": spec.input,
            "output": approval::output_name(spec.output),
            "declared": spec.declared && !opens,
        });
        self.question(command, cancel)
    }

    /// Show `event` on `macro.confirm`, under a new id, and wait for its
    /// answer.
    fn question(&self, mut event: Value, cancel: &AtomicBool) -> Answer {
        let random = clipmonger_core::entropy::random_u64;
        let (Ok(high), Ok(low)) = (random(), random()) else {
            return Answer::Cancel;
        };
        let id = format!("{high:016x}{low:016x}");
        *lock(&self.macros.question) = Some(Question {
            id: id.clone(),
            answer: None,
        });
        event["id"] = id.into();
        #[allow(unused_mut)]
        let (mut ui_wait, mut answer_wait) = (UI_WAIT, ANSWER_WAIT);
        #[cfg(test)]
        let pretend = {
            let seams = lock(&self.macros.seams);
            ui_wait = seams.ui_wait.unwrap_or(ui_wait);
            answer_wait = seams.answer_wait.unwrap_or(answer_wait);
            seams.asked.clone()
        };
        #[cfg(not(test))]
        let pretend: Option<fn(&Self, Value)> = None;
        let mut shown = if let Some(ui) = pretend {
            ui(self, event);
            true
        } else {
            self.publish_confirm(event)
        };
        let asked = Instant::now();
        let answer = loop {
            if cancel.load(Ordering::SeqCst) {
                break Answer::Stopped;
            }
            match lock(&self.macros.question).as_ref().and_then(|q| q.answer) {
                Some(true) => break Answer::Run,
                Some(false) => break Answer::Cancel,
                None => {}
            }
            shown = shown || self.confirm_listened();
            if (!shown && asked.elapsed() >= ui_wait) || asked.elapsed() >= answer_wait {
                break Answer::Nobody;
            }
            std::thread::sleep(POLL);
        };
        *lock(&self.macros.question) = None;
        self.drop_confirm();
        answer
    }

    /// `macro.confirm_answer`.
    pub(super) fn answer_macro(&self, params: &Value) -> Result<Value, IpcError> {
        let (Some(id), Some(run)) = (
            params.get("id").and_then(Value::as_str),
            params.get("run").and_then(Value::as_bool),
        ) else {
            return Err(IpcError::new(
                "invalid_params",
                "id and run required".to_string(),
            ));
        };
        match lock(&self.macros.question).as_mut() {
            Some(question) if question.id == id && question.answer.is_none() => {
                question.answer = Some(run);
                Ok(json!({"ok": true}))
            }
            _ => Err(IpcError::new(
                "unknown_confirm",
                "There is no such question.".to_string(),
            )),
        }
    }

    /// Drop every approval: what comes next is not what the user saw.
    pub(super) fn forget_approvals(&self) -> Result<(), IpcError> {
        let mut generation = lock(&self.macros.approvals);
        *generation += 1;
        approval::forget(&self.profile_path()).map_err(|_| {
            IpcError::new(
                "unavailable",
                "The list of approved programs could not be removed.".to_string(),
            )
        })
    }

    /// `macro.stop`.
    pub(super) fn stop_macro(&self) -> Value {
        json!({"stopped": self.macros.cancel().is_some()})
    }

    /// A key that is one of our own hotkeys would run that instead of
    /// reaching the window, wherever the desktop holds the hotkeys.
    fn refuse_own_hotkeys(&self, strokes: &[KeyStroke]) -> Result<(), Fail> {
        if strokes.is_empty() {
            return Ok(());
        }
        let bound = self.permanent_hotkeys().unwrap_or_default();
        let taken = bound
            .into_iter()
            .map(|(_, chord)| chord)
            .chain([self.popup_hotkey()])
            .filter_map(|chord| clipmonger_platform::chord::parse(&chord).ok())
            .any(|chord| strokes.contains(&KeyStroke::from(&chord)));
        if taken {
            return Err(Fail::new(
                "own_hotkey",
                "The macro presses a key that is one of Clipmonger's own hotkeys.",
            ));
        }
        Ok(())
    }

    /// Refuses the keys a run of `program` would press, with no window to ask.
    fn test_strokes(&self, program: &Program) -> Result<(), Fail> {
        let mut strokes = strokes_of(program);
        if program.needs().copy_chord {
            // A run asks its window; most programs copy with this.
            strokes.push(keys::copy_chord(PasteMethod::CtrlV));
        }
        self.refuse_own_hotkeys(&strokes)
    }

    /// The clip a test takes as the clicked one. The editor has none to
    /// give, so for a macro that needs one the newest stands in, which the
    /// second value says.
    fn tested_clip(
        &self,
        params: &Value,
        needed: bool,
    ) -> Result<(Option<uuid::Uuid>, bool), IpcError> {
        if params.get("clip").is_some_and(|clip| !clip.is_null()) {
            let clip = self.requested_clip(params)?.ok_or_else(|| error(GONE))?;
            return Ok((Some(clip), false));
        }
        if !needed {
            return Ok((None, false));
        }
        let newest = self.with_store(|store| {
            store
                .list_history(1, 0, false)
                .map(|clips| clips.first().map(|clip| clip.id))
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })?;
        Ok((newest, newest.is_some()))
    }

    /// `macro.test`: what `body` would do to the history as it is, without
    /// doing any of it.
    pub(super) fn test_macro(&self, params: &Value) -> Result<Value, IpcError> {
        let body = params
            .get("body")
            .and_then(Value::as_str)
            .ok_or_else(|| IpcError::new("invalid_params", "body required".to_string()))?;
        let script = params
            .get("js")
            .and_then(Value::as_str)
            .filter(|js| !js.trim().is_empty());
        let mut program = macrolib::parse(body);
        if script.is_some() {
            program.drop_blank_text();
        }
        let (clicked, newest_clip) = self.tested_clip(params, program.needs().clicked)?;
        let warnings: Vec<Value> = program
            .warnings()
            .iter()
            .map(|w| json!({"line": w.pos.line, "column": w.pos.column, "name": w.name}))
            .collect();
        let shell = params["run_in_shell"] == true;
        let refused = program
            .refusal(clicked.is_some())
            .map(|problem| refusal(problem.code))
            .or_else(|| self.program_refusal(&program, shell, script.is_some()))
            .or_else(|| self.test_strokes(&program).err());
        let reply = |actions: Vec<Value>, text: &str, refused: Option<Fail>, stop: Option<Stop>| {
            let stopped = stop.map(|stop| {
                let mut value = json!({"code": stop.code(), "message": sentence(stop)});
                add_position(&mut value, stop);
                value
            });
            json!({
                "actions": actions,
                "text": text,
                "warnings": warnings,
                "refused": refused.map(|f| json!({"code": f.code, "message": f.message})),
                "stopped": stopped,
                "newest_clip": newest_clip,
            })
        };
        if refused.is_some() {
            return Ok(reply(Vec::new(), "", refused, None));
        }
        let ids: Vec<uuid::Uuid> = self.with_store(|store| {
            store
                .list_history(TEST_ROWS, 0, false)
                .map(|clips| clips.iter().map(|clip| clip.id).collect())
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })?;
        let mut left = TEST_BYTES;
        let history: Vec<String> = ids
            .iter()
            .map(|id| {
                let text = if left > 0 {
                    clip_text(self, *id).unwrap_or_default()
                } else {
                    String::new()
                };
                left = left.saturating_sub(text.len());
                text
            })
            .collect();
        let start = match self.on_clipboard(true)? {
            OnClipboard::Holds { payloads, .. } if is_cleared(&payloads) => Some(String::new()),
            OnClipboard::Holds { payloads, .. } => {
                clipmonger_core::plain_text::plain_text(&payloads)
            }
            _ => None,
        };
        let mut recorder = Recorder::new(history, start, ZonedDateTime::now());
        if let Some(at) = clicked.and_then(|id| ids.iter().position(|other| *other == id)) {
            recorder = recorder.with_clicked(at);
        }
        let stopped = macrolib::run(&program, &mut recorder, &Limits::default())
            .and_then(|()| {
                let Some(script) = script else {
                    return Ok(());
                };
                let host = self.script_host().map_err(|_| Stop::Script {
                    class: ScriptError::Crashed,
                    line: None,
                    column: None,
                })?;
                let limits = scripthost::Limits::default();
                scripthost::run(host, script, &program, &mut recorder, &limits)
            })
            .err();
        let actions = recorder
            .actions()
            .iter()
            .map(|action| action_value(action, shell))
            .collect();
        Ok(reply(actions, recorder.pasted_text(), None, stopped))
    }
}

type RunAudit = Box<dyn Fn(&str, Option<String>) + Send>;

fn state_event(state: &str, why: Option<(&str, &str)>, name: &str) -> Value {
    json!({
        "state": state,
        "code": why.map(|(code, _)| code),
        "message": why.map(|(_, message)| message),
        "name": name,
    })
}

/// `line` and `column` of the script, where `stop` knows them.
fn add_position(event: &mut Value, stop: Stop) {
    if let Stop::Script { line, column, .. } = stop {
        if let Some(line) = line {
            event["line"] = line.into();
        }
        if let Some(column) = column {
            event["column"] = column.into();
        }
    }
}

/// The commands of `program` that can start: what it declares only when it
/// has a script to ask for it.
fn commands(program: &Program, script: bool) -> impl Iterator<Item = &RunSpec> {
    program.runs().filter(move |spec| script || !spec.declared)
}

fn exit_name(exit: Exit) -> String {
    match exit {
        Exit::Code(code) => format!("exit {code}"),
        Exit::Signal => "killed".into(),
    }
}

fn action_value(action: &Action, shell: bool) -> Value {
    let clip = |clip: &ClipRef| match clip {
        ClipRef::Index(n) => json!(n),
        ClipRef::Clicked => json!("clicked"),
    };
    match action {
        Action::Paste(text) => json!({"action": "paste", "text": text}),
        Action::Key(key, mods, repeat) => {
            let stroke = stroke(*key, *mods);
            let held = [
                (mods.ctrl, "ctrl"),
                (mods.alt, "alt"),
                (mods.shift, "shift"),
                (mods.meta, "super"),
            ];
            let held: Vec<_> = held.iter().filter(|(on, _)| *on).map(|(_, m)| *m).collect();
            json!({"action": "key", "key": stroke.key, "mods": held, "repeat": repeat})
        }
        Action::SelectAll => json!({"action": "select_all"}),
        Action::Cut => json!({"action": "cut"}),
        Action::Copy => json!({"action": "copy"}),
        Action::SelectWordLeft(n) => json!({"action": "select_word_left", "repeat": n}),
        Action::SelectWordRight(n) => json!({"action": "select_word_right", "repeat": n}),
        Action::Wait(ms) => json!({"action": "wait", "ms": ms}),
        Action::CopyWait(ms) => json!({"action": "copy_wait", "ms": ms}),
        Action::PasteDefault => json!({"action": "paste_clipboard"}),
        Action::ToClipboard(c) => json!({"action": "to_clipboard", "clip": clip(c)}),
        Action::SetClipboard(text) => json!({"action": "set_clipboard", "text": text}),
        Action::ClearClipboard => json!({"action": "clear_clipboard"}),
        Action::DeleteClip(c) => json!({"action": "delete_clip", "clip": clip(c)}),
        Action::MoveClipTop(c) => json!({"action": "move_clip_top", "clip": clip(c)}),
        Action::Window(window, search) => json!({
            "action": "window",
            "window": format!("{window:?}"),
            "search": search,
        }),
        Action::StayOpen => json!({"action": "stay_open"}),
        Action::Run(spec) => json!({
            "action": "run",
            "command": spec.command,
            "shell": shell,
            "input": spec.input,
            "output": approval::output_name(spec.output),
        }),
        // Without the address: it has clip text in it.
        Action::Open(spec, _) => json!({
            "action": "open",
            "command": spec.command,
            "site": clip_site(&spec.command),
        }),
        Action::RunDeclared(spec, input) => json!({
            "action": "run",
            "command": spec.command,
            "shell": shell,
            "input": input.is_some(),
            "output": approval::output_name(spec.output),
            "declared": true,
        }),
        Action::Alert(text) => json!({"action": "alert", "text": text}),
    }
}
