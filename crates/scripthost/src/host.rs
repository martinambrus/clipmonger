//! The process the script runs in. It holds no file, profile or socket of the
//! service: everything the script does is a line to the driver.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::function::Rest;
use rquickjs::promise::PromiseHookType;
use rquickjs::{Coerced, Context, Ctx, Exception, Function, Persistent, Runtime, Value};

use crate::protocol::{self, Call, Class, Done, Failed, Failure, Ready, Reply, Request};
use crate::{MAX_ALERT, MAX_TEXT, THREAD_STACK};

/// The name of the script in the engine's stack traces.
const FILE: &str = "macro";

/// How far past its time a script gets before the watchdog ends the process.
const GRACE: Duration = Duration::from_secs(1);

/// More than the engine can allocate when it is too full to make its own error.
const PROBE: usize = 16 << 10;

/// How many promises are made between two looks at the memory. Few enough that
/// they cannot fill [`PROBE`] unseen.
const PROMISES_PER_LOOK: u32 = 16;

/// Takes away every way to make code from text.
const PRELUDE: &str = "
(() => {
    const refuse = () => { throw new TypeError('code from text is not allowed'); };
    for (const f of [function () {}, async function () {}, function* () {}, async function* () {}]) {
        Object.defineProperty(Object.getPrototypeOf(f), 'constructor',
            { value: refuse, writable: false, enumerable: false, configurable: false });
    }
    delete globalThis.eval;
    delete globalThis.Function;
})();
";

/// Serves one script on stdin and stdout and returns the exit code.
#[must_use]
pub fn main() -> i32 {
    let served = std::thread::Builder::new()
        .stack_size(THREAD_STACK)
        .spawn(|| {
            let input = BufReader::new(std::io::stdin());
            serve(Box::new(input), Box::new(std::io::stdout()), true)
        })
        .map(std::thread::JoinHandle::join);
    match served {
        Ok(Ok(Ok(()))) => 0,
        _ => 1,
    }
}

/// The script's own running time: waiting for the driver does not count.
struct Clock {
    started: Instant,
    waited: Duration,
    waiting: Option<Instant>,
}

impl Clock {
    fn spent(&self) -> Duration {
        let now = self.waiting.map_or(Duration::ZERO, |since| since.elapsed());
        self.started.elapsed().saturating_sub(self.waited + now)
    }
}

fn lock(clock: &Mutex<Clock>) -> MutexGuard<'_, Clock> {
    clock.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Host {
    input: RefCell<Box<dyn BufRead>>,
    output: RefCell<Box<dyn Write>>,
    clock: Arc<Mutex<Clock>>,
    limit: Duration,
    /// Set for good: after it no call is sent.
    dead: Cell<bool>,
    too_large: Cell<bool>,
    timed_out: Cell<bool>,
    out_of_memory: Cell<bool>,
}

#[derive(Clone, Copy)]
enum Api {
    GetPopupClip,
    GetClipboard,
    SetClipboard,
    DeletePopupClip,
    Paste,
    Run,
    Alert,
}

const API: [(&str, Api); 7] = [
    ("getPopupClip", Api::GetPopupClip),
    ("getClipboard", Api::GetClipboard),
    ("setClipboard", Api::SetClipboard),
    ("deletePopupClip", Api::DeletePopupClip),
    ("paste", Api::Paste),
    ("run", Api::Run),
    ("alert", Api::Alert),
];

/// Ties the lifetime of a host function's result to its arguments.
fn host_function<F>(f: F) -> F
where
    F: for<'js> Fn(Ctx<'js>, Rest<Value<'js>>) -> rquickjs::Result<Value<'js>>,
{
    f
}

fn index(ctx: &Ctx<'_>, value: Option<&Value<'_>>) -> rquickjs::Result<u64> {
    let number = value.and_then(|v| v.as_int().map(f64::from).or_else(|| v.as_float()));
    match number {
        // Saturates, and a clip that far down does not exist.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(n) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 => Ok(n as u64),
        _ => Err(Exception::throw_type(ctx, "not a clip number")),
    }
}

/// The text of a string; half of a surrogate pair becomes a replacement mark.
fn string(value: &rquickjs::String<'_>) -> rquickjs::Result<String> {
    let text = value.clone().to_cstring()?;
    Ok(String::from_utf8_lossy(text.as_bytes()).into_owned())
}

impl Host {
    fn closed<T>(ctx: &Ctx<'_>) -> rquickjs::Result<T> {
        Err(Exception::throw_message(ctx, "the script has ended"))
    }

    /// Text a script hands over to be pasted, stored or piped to a program.
    fn sized(&self, ctx: &Ctx<'_>, value: &rquickjs::String<'_>) -> rquickjs::Result<String> {
        let text = string(value)?;
        if text.len() > MAX_TEXT {
            self.too_large.set(true);
            self.dead.set(true);
            return Self::closed(ctx);
        }
        Ok(text)
    }

    fn text(&self, ctx: &Ctx<'_>, value: Option<&Value<'_>>) -> rquickjs::Result<String> {
        match value {
            Some(v) if v.is_string() || v.is_number() || v.is_bool() => {
                let text = v.get::<Coerced<rquickjs::String<'_>>>()?;
                self.sized(ctx, &text.0)
            }
            _ => Err(Exception::throw_type(ctx, "not a text")),
        }
    }

    fn request<'js>(
        &self,
        ctx: &Ctx<'js>,
        api: Api,
        args: &[Value<'js>],
    ) -> rquickjs::Result<Call> {
        let first = args.first();
        Ok(match api {
            Api::GetPopupClip => Call::GetPopupClip {
                index: index(ctx, first)?,
            },
            Api::DeletePopupClip => Call::DeletePopupClip {
                index: index(ctx, first)?,
            },
            Api::GetClipboard => Call::GetClipboard {},
            Api::SetClipboard => Call::SetClipboard {
                text: self.text(ctx, first)?,
            },
            Api::Paste => Call::Paste {
                text: self.text(ctx, first)?,
            },
            Api::Run => {
                let Some(name) = first.and_then(Value::as_string) else {
                    return Err(Exception::throw_type(ctx, "not a command name"));
                };
                let input = match args.get(1) {
                    None => None,
                    Some(v) if v.is_undefined() || v.is_null() => None,
                    Some(v) => match v.as_string() {
                        Some(text) => Some(self.sized(ctx, text)?),
                        None => return Err(Exception::throw_type(ctx, "not a text")),
                    },
                };
                Call::Run {
                    name: string(name)?,
                    input,
                }
            }
            Api::Alert => {
                let value = first
                    .cloned()
                    .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
                let text = value.get::<Coerced<rquickjs::String<'js>>>()?;
                Call::Alert {
                    text: string(&text.0)?.chars().take(MAX_ALERT).collect(),
                }
            }
        })
    }

    /// Sends `call` and waits for the answer; `None` when the driver is gone.
    fn exchange(&self, call: &Call) -> Option<Reply> {
        lock(&self.clock).waiting = Some(Instant::now());
        let reply = self.send(call).ok().and_then(|()| {
            let mut line = String::new();
            self.input.borrow_mut().read_line(&mut line).ok()?;
            serde_json::from_str(&line).ok()
        });
        let mut clock = lock(&self.clock);
        if let Some(since) = clock.waiting.take() {
            clock.waited += since.elapsed();
        }
        reply
    }

    fn send(&self, message: &impl serde::Serialize) -> std::io::Result<()> {
        let mut output = self.output.borrow_mut();
        output.write_all(&protocol::line(message)?)?;
        output.flush()
    }

    fn call<'js>(
        &self,
        ctx: &Ctx<'js>,
        api: Api,
        args: &[Value<'js>],
    ) -> rquickjs::Result<Value<'js>> {
        if self.dead.get() {
            return Self::closed(ctx);
        }
        let call = self.request(ctx, api, args)?;
        // Turning an argument into text can run script code.
        if self.dead.get() {
            return Self::closed(ctx);
        }
        let Some(reply) = self.exchange(&call) else {
            self.dead.set(true);
            return Self::closed(ctx);
        };
        Ok(match (api, reply.value) {
            (Api::GetPopupClip | Api::GetClipboard | Api::Run, Some(text)) => {
                rquickjs::String::from_str(ctx.clone(), &text)?.into_value()
            }
            (Api::GetPopupClip | Api::GetClipboard, None) => Value::new_null(ctx.clone()),
            _ => Value::new_undefined(ctx.clone()),
        })
    }

    /// Whether the engine has to stop now.
    fn interrupted(&self) -> bool {
        if lock(&self.clock).spent() > self.limit {
            self.timed_out.set(true);
            self.dead.set(true);
        }
        self.dead.get()
    }

    /// Notes that the engine is full: there is not even room for a text of
    /// [`PROBE`] bytes. Two failures are silent otherwise. The engine throws
    /// `null` when it cannot allocate its out-of-memory error, which only this
    /// tells from a script's own `throw null`; and a chain of promises that
    /// runs out of memory is dropped without any error.
    fn look_at_memory(&self, ctx: &Ctx<'_>) {
        if rquickjs::String::from_str(ctx.clone(), &" ".repeat(PROBE)).is_err() {
            ctx.catch();
            self.out_of_memory.set(true);
            self.dead.set(true);
        }
    }

    /// Class and position of what the script threw. Its text stays here.
    fn failure(&self, ctx: &Ctx<'_>, thrown: &Value<'_>, script: &str) -> Failure {
        // Reading the error can run getters of the script.
        self.dead.set(true);
        if thrown.is_null() {
            self.look_at_memory(ctx);
            if self.out_of_memory.get() {
                return Class::Memory.into();
            }
        }
        let Some(error) = thrown.as_object().filter(|_| thrown.is_error()) else {
            return Class::Other.into();
        };
        let read = |key: &str| {
            let text = error
                .get::<_, Value<'_>>(key)
                .ok()
                .and_then(|v| v.as_string().and_then(|s| string(s).ok()));
            if ctx.has_exception() {
                ctx.catch();
            }
            text.unwrap_or_default()
        };
        let class = match (read("name").as_str(), read("message").as_str()) {
            (_, "out of memory" | "string too long" | "invalid string length") => Class::Memory,
            (_, "stack overflow" | "Maximum call stack size exceeded") => Class::Stack,
            ("InternalError", "interrupted") => Class::Time,
            ("SyntaxError", _) => Class::Syntax,
            ("ReferenceError", _) => Class::Reference,
            ("TypeError", _) => Class::Type,
            ("RangeError", _) => Class::Range,
            _ => Class::Other,
        };
        let (line, column) = position(&read("stack"), script);
        Failure {
            class,
            line,
            column,
        }
    }
}

/// The first place in the script a stack trace names. A script can write its
/// own trace, so only numbers that fit the script are taken.
fn position(stack: &str, script: &str) -> (Option<u32>, Option<u32>) {
    let found = stack.match_indices(FILE).find_map(|(at, _)| {
        let rest = stack[at + FILE.len()..].strip_prefix(':')?;
        let mut numbers = rest.split(|c: char| !c.is_ascii_digit());
        let line: u32 = numbers.next()?.parse().ok()?;
        let column: Option<u32> = numbers.next().and_then(|n| n.parse().ok());
        Some((line, column))
    });
    let Some((line, column)) = found else {
        return (None, None);
    };
    // The engine counts a last, empty line too.
    let lines = script.split('\n').count();
    let fits = |n: u32, most: usize| n > 0 && usize::try_from(n).is_ok_and(|n| n <= most);
    (
        Some(line).filter(|n| fits(*n, lines)),
        column.filter(|n| fits(*n, script.len() + 1)),
    )
}

type Rejections = Rc<RefCell<Vec<(Persistent<Value<'static>>, Persistent<Value<'static>>)>>>;

/// The kept values must be let go before the engine is, on every way out.
struct Release(Rejections);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.borrow_mut().clear();
    }
}

/// Keeps the rejected promises that nothing has taken care of yet.
fn track(runtime: &Runtime, host: Rc<Host>) -> Rejections {
    let rejections = Rejections::default();
    let kept = Rc::clone(&rejections);
    runtime.set_host_promise_rejection_tracker(Some(Box::new(
        move |ctx, promise, reason, handled| {
            let mut kept = kept.borrow_mut();
            if handled {
                kept.retain(|(known, _)| {
                    known.clone().restore(&ctx).map_or(true, |p| p != promise)
                });
            } else {
                if reason.is_null() {
                    host.look_at_memory(&ctx);
                }
                kept.push((
                    Persistent::save(&ctx, promise),
                    Persistent::save(&ctx, reason),
                ));
            }
        },
    )));
    rejections
}

fn watch_promises(runtime: &Runtime, host: Rc<Host>) {
    let made = Cell::new(0_u32);
    runtime.set_promise_hook(Some(Box::new(move |ctx, kind, _, _| {
        if matches!(kind, PromiseHookType::Init) {
            made.set(made.get().wrapping_add(1));
            if made.get().is_multiple_of(PROMISES_PER_LOOK) {
                host.look_at_memory(&ctx);
            }
        }
    })));
}

/// Runs the script and the promise jobs it leaves behind.
fn execute(host: &Rc<Host>, request: &Request) -> Result<Option<Failure>, rquickjs::Error> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(request.memory);
    runtime.set_max_stack_size(request.stack);
    let interrupt = Rc::clone(host);
    runtime.set_interrupt_handler(Some(Box::new(move || interrupt.interrupted())));
    let rejections = track(&runtime, Rc::clone(host));
    watch_promises(&runtime, Rc::clone(host));
    let context = Context::full(&runtime)?;
    let _release = Release(Rc::clone(&rejections));
    let script = request.script.as_str();

    let mut failure = context.with(|ctx| -> rquickjs::Result<Option<Failure>> {
        for (name, api) in API {
            let host = Rc::clone(host);
            let function = host_function(move |ctx, args| host.call(&ctx, api, &args.0));
            ctx.globals()
                .set(name, Function::new(ctx.clone(), function)?.with_name(name)?)?;
        }
        ctx.eval::<(), _>(PRELUDE)?;
        lock(&host.clock).started = Instant::now();
        let mut options = EvalOptions::default();
        options.strict = false;
        options.filename = Some(FILE.to_string());
        Ok(
            match ctx.eval_with_options::<Value<'_>, _>(script, options) {
                Ok(_) => None,
                Err(rquickjs::Error::Exception) => Some(host.failure(&ctx, &ctx.catch(), script)),
                Err(rquickjs::Error::Allocation) => Some(Class::Memory.into()),
                // A NUL character, which the engine cannot be given.
                Err(rquickjs::Error::InvalidString(_)) => Some(Class::Syntax.into()),
                Err(_) => Some(Class::Other.into()),
            },
        )
    })?;

    if failure.is_none() && !host.interrupted() {
        // Stops at the first job that throws; a script that queues jobs for
        // ever is left to the interrupt handler and the watchdog.
        failure = context.with(|ctx| {
            ctx.drain_jobs().err().map(|job| {
                job.into_value(&ctx).map_or_else(
                    |_| Class::Other.into(),
                    |thrown| host.failure(&ctx, &thrown, script),
                )
            })
        });
    }

    let unhandled = std::mem::take(&mut *rejections.borrow_mut());
    if failure.is_none() {
        if let Some((_, reason)) = unhandled.into_iter().next() {
            failure = Some(context.with(|ctx| match reason.restore(&ctx) {
                Ok(reason) => host.failure(&ctx, &reason, script),
                Err(_) => Class::Other.into(),
            }));
        }
    }
    Ok(failure)
}

/// Greets the driver, runs its script and reports how that went.
pub(crate) fn serve(
    input: Box<dyn BufRead>,
    output: Box<dyn Write>,
    watchdog: bool,
) -> std::io::Result<()> {
    let clock = Arc::new(Mutex::new(Clock {
        started: Instant::now(),
        waited: Duration::ZERO,
        waiting: None,
    }));
    let mut host = Host {
        input: RefCell::new(input),
        output: RefCell::new(output),
        clock: Arc::clone(&clock),
        limit: Duration::MAX,
        dead: Cell::new(false),
        too_large: Cell::new(false),
        timed_out: Cell::new(false),
        out_of_memory: Cell::new(false),
    };
    host.send(&Ready { ready: 1 })?;
    let mut line = String::new();
    host.input.borrow_mut().read_line(&mut line)?;
    let request: Request = serde_json::from_str(&line)?;
    host.limit = Duration::from_millis(request.time_ms);
    lock(&clock).started = Instant::now();
    if watchdog {
        watch(clock, host.limit.saturating_add(GRACE))?;
    }
    let host = Rc::new(host);
    let failure = execute(&host, &request).unwrap_or_else(|error| {
        Some(match error {
            rquickjs::Error::Allocation => Class::Memory.into(),
            _ => Class::Other.into(),
        })
    });
    // These hold whatever the script did with the exception it saw.
    let failure = if host.too_large.get() {
        Some(Class::TooLarge.into())
    } else if host.out_of_memory.get() {
        Some(match failure {
            Some(found) if matches!(found.class, Class::Memory) => found,
            _ => Class::Memory.into(),
        })
    } else if host.timed_out.get() {
        Some(match failure {
            Some(found) if matches!(found.class, Class::Time) => found,
            _ => Class::Time.into(),
        })
    } else {
        failure
    };
    match failure {
        None => host.send(&Done { done: true }),
        Some(error) => host.send(&Failed { error }),
    }
}

/// Ends the process when the script's time is over: a long native function of
/// the engine never asks the interrupt handler.
fn watch(clock: Arc<Mutex<Clock>>, limit: Duration) -> std::io::Result<()> {
    std::thread::Builder::new().spawn(move || loop {
        std::thread::sleep(Duration::from_millis(50));
        if lock(&clock).spent() > limit {
            std::process::exit(3);
        }
    })?;
    Ok(())
}
