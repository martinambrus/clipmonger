//! The service's side: it carries out what the script asks for, and trusts the
//! host with nothing.

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use clipmonger_macrolib::{Actions, ClipRef, Program, RunOutput, ScriptError, Stop};
use serde::de::DeserializeOwned;

use crate::protocol::{self, Call, Class, Done, Failed, Ready, Reply, Request};
use crate::{Connection, MAX_ALERT, MAX_TEXT};

const MAX_CALLS: u32 = 10_000;
const MAX_STARTS: u32 = 100;
/// As many as a macro may press keys: a paste types into the window and takes
/// real time, which the script's own time does not count.
const MAX_PASTES: u32 = 200;
/// Most bytes of a clip or a program's output handed to the script.
const MAX_GIVEN: usize = 4 << 20;
/// Most bytes of one line from the host.
const MAX_LINE: usize = 8 << 20;
/// How often a waiting driver asks whether the macro still goes on.
const POLL: Duration = Duration::from_millis(20);

/// Limits of one script.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Most bytes the engine may hold.
    pub memory: usize,
    /// Most bytes of stack the script may use. An unoptimised Windows build
    /// needs more than 2.5 KB for each call.
    pub stack: usize,
    /// Most running time; the time the actions take does not count.
    pub time: Duration,
    /// Most time the host takes to say it is ready.
    pub startup: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            memory: 32 << 20,
            stack: 1 << 20,
            time: Duration::from_secs(5),
            startup: Duration::from_secs(10),
        }
    }
}

const CRASHED: Stop = script_stop(ScriptError::Crashed);

const fn script_stop(class: ScriptError) -> Stop {
    Stop::Script {
        class,
        line: None,
        column: None,
    }
}

/// Runs `script` on the host and carries out its calls. `program` says which
/// commands the script may start. The host is ended before this returns.
///
/// # Errors
///
/// Why the script stopped before its end. Calls made until then stay done.
pub fn run(
    mut connection: Connection,
    script: &str,
    program: &Program,
    actions: &mut dyn Actions,
    limits: &Limits,
) -> Result<(), Stop> {
    let (Some(from_host), Some(to_host)) = (connection.from_host.take(), connection.to_host.take())
    else {
        return Err(CRASHED);
    };
    let mut driver = Driver {
        lines: read_lines(from_host)?,
        answers: write_lines(to_host)?,
        program,
        actions,
        calls: 0,
        starts: 0,
        pastes: 0,
        pasted: 0,
    };
    // Dropping the connection ends the process, however this went.
    driver.drive(script, limits)
}

/// Reads on a thread, so that the driver can stop waiting.
fn read_lines(from_host: Box<dyn Read + Send>) -> Result<Receiver<Vec<u8>>, Stop> {
    let (sender, lines) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let mut input = BufReader::new(from_host);
            loop {
                let mut line = Vec::new();
                let most = MAX_LINE as u64 + 1;
                let read = (&mut input).take(most).read_until(b'\n', &mut line);
                // The end, an error, a cut line or one that is too long.
                if read.is_err() || line.pop() != Some(b'\n') || sender.send(line).is_err() {
                    break;
                }
            }
        })
        .map_err(|_| Stop::Failed)?;
    Ok(lines)
}

/// Writes on a thread: a host that stops reading must not hold the driver.
fn write_lines(mut to_host: Box<dyn Write + Send>) -> Result<SyncSender<Vec<u8>>, Stop> {
    let (answers, receiver) = mpsc::sync_channel::<Vec<u8>>(1);
    std::thread::Builder::new()
        .spawn(move || {
            for line in receiver {
                if to_host
                    .write_all(&line)
                    .and_then(|()| to_host.flush())
                    .is_err()
                {
                    break;
                }
            }
        })
        .map_err(|_| Stop::Failed)?;
    Ok(answers)
}

fn parse<T: DeserializeOwned>(message: serde_json::Value) -> Result<T, Stop> {
    serde_json::from_value(message).map_err(|_| CRASHED)
}

struct Driver<'a> {
    lines: Receiver<Vec<u8>>,
    answers: SyncSender<Vec<u8>>,
    program: &'a Program,
    actions: &'a mut dyn Actions,
    calls: u32,
    starts: u32,
    pastes: u32,
    pasted: usize,
}

impl Driver<'_> {
    /// The next message of the host. `spent` grows by the time it took.
    fn receive(
        &mut self,
        limit: Duration,
        spent: &mut Duration,
        late: Stop,
    ) -> Result<serde_json::Value, Stop> {
        loop {
            self.actions.check()?;
            let left = limit.saturating_sub(*spent);
            if left.is_zero() {
                return Err(late);
            }
            let waited = Instant::now();
            let received = self.lines.recv_timeout(left.min(POLL));
            *spent += waited.elapsed();
            match received {
                Ok(line) => return serde_json::from_slice(&line).map_err(|_| CRASHED),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(CRASHED),
            }
        }
    }

    fn send(&mut self, message: &impl serde::Serialize) -> Result<(), Stop> {
        let line = protocol::line(message).map_err(|_| Stop::Failed)?;
        // Full only if the host asks again without reading its answers.
        self.answers.try_send(line).map_err(|_| CRASHED)
    }

    fn drive(&mut self, script: &str, limits: &Limits) -> Result<(), Stop> {
        let mut starting = Duration::ZERO;
        let greeting = self.receive(limits.startup, &mut starting, CRASHED)?;
        if parse::<Ready>(greeting)?.ready != 1 {
            return Err(CRASHED);
        }
        self.send(&Request {
            script: script.to_string(),
            memory: limits.memory,
            stack: limits.stack,
            time_ms: u64::try_from(limits.time.as_millis()).unwrap_or(u64::MAX),
        })?;
        let mut spent = Duration::ZERO;
        loop {
            let late = script_stop(ScriptError::Time);
            let message = self.receive(limits.time, &mut spent, late)?;
            if message.get("call").is_some() {
                let call = parse(message)?;
                self.calls += 1;
                if self.calls > MAX_CALLS {
                    return Err(Stop::TooManyCalls);
                }
                self.actions.check()?;
                let value = self.answer(call)?;
                self.send(&Reply { value })?;
            } else if message.get("done").is_some() {
                return if parse::<Done>(message)?.done {
                    Ok(())
                } else {
                    Err(CRASHED)
                };
            } else {
                let error = parse::<Failed>(message)?.error;
                let class = match error.class {
                    Class::Syntax => ScriptError::Syntax,
                    Class::Reference => ScriptError::Reference,
                    Class::Type => ScriptError::Type,
                    Class::Range => ScriptError::Range,
                    Class::Other => ScriptError::Other,
                    Class::Memory => ScriptError::Memory,
                    Class::Stack => ScriptError::Stack,
                    Class::Time => ScriptError::Time,
                    Class::TooLarge => return Err(Stop::TooLarge),
                };
                return Err(Stop::Script {
                    class,
                    line: error.line,
                    column: error.column,
                });
            }
        }
    }

    /// Carries out one call and returns the text the script gets back.
    fn answer(&mut self, call: Call) -> Result<Option<String>, Stop> {
        let clip = |index: u64| ClipRef::Index(usize::try_from(index).unwrap_or(usize::MAX));
        let sized = |text: &str, most: usize| {
            if text.len() > most {
                Err(Stop::TooLarge)
            } else {
                Ok(())
            }
        };
        match call {
            Call::GetPopupClip { index } => {
                let text = self.actions.history_text(clip(index))?.unwrap_or_default();
                sized(&text, MAX_GIVEN)?;
                return Ok(Some(text));
            }
            Call::GetClipboard {} => {
                let text = self.actions.clipboard()?.ok_or(Stop::NoClipboard)?;
                sized(&text, MAX_GIVEN)?;
                return Ok(Some(text));
            }
            Call::SetClipboard { text } => {
                sized(&text, MAX_TEXT)?;
                self.actions.set_clipboard(&text)?;
            }
            Call::DeletePopupClip { index } => self.actions.delete_clip(clip(index))?,
            Call::Paste { text } => {
                sized(&text, MAX_TEXT - self.pasted)?;
                self.pasted += text.len();
                if !text.is_empty() {
                    self.pastes += 1;
                    if self.pastes > MAX_PASTES {
                        return Err(Stop::TooManyCalls);
                    }
                    self.actions.paste(&text)?;
                }
            }
            Call::Run { name, input } => {
                let spec = self.program.declared(&name).ok_or(Stop::UnknownCommand)?;
                sized(input.as_deref().unwrap_or_default(), MAX_TEXT)?;
                self.starts += 1;
                if self.starts > MAX_STARTS {
                    return Err(Stop::TooManyCalls);
                }
                let output = self.actions.run_declared(spec, input.as_deref())?;
                if spec.output == RunOutput::Script {
                    sized(&output, MAX_GIVEN)?;
                    return Ok(Some(output));
                }
            }
            Call::Alert { text } => {
                let shown: String = text.chars().take(MAX_ALERT).collect();
                self.actions.alert(&shown)?;
            }
        }
        Ok(None)
    }
}
