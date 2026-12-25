//! Runs a parsed macro against [`Actions`].

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use jiff::ZonedDateTime;

use crate::actions::{Actions, ClipRef, RunOutput, Stop};
use crate::parse::{Program, SearchPart, Step, Transform};
use crate::transform;

/// Most bytes of a web address with clip text in it.
const MAX_ADDRESS: usize = 8000;

/// Limits of one run. The key press limit is checked when parsing.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Most bytes pasted in total; also the largest text a command may make.
    pub max_bytes: usize,
    /// Most time spent here; time inside [`Actions`] does not count.
    pub max_work: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_bytes: 1 << 20,
            max_work: Duration::from_secs(5),
        }
    }
}

/// Runs the steps in order. A refused macro calls no action.
///
/// # Errors
///
/// The reason the macro was refused or stopped. Text that was waiting to be
/// pasted when it stopped is not pasted.
pub fn run(program: &Program, actions: &mut dyn Actions, limits: &Limits) -> Result<(), Stop> {
    if let Some(problem) = program.refusal(actions.has_clicked()) {
        return Err(Stop::Refused(problem.code));
    }
    let mut runner = Runner {
        actions,
        limits,
        started: Instant::now(),
        outside: Duration::ZERO,
        text: String::new(),
        pasted: 0,
        now: None,
        start: None,
        items: HashMap::new(),
    };
    runner.fix_values(program)?;
    for step in &program.steps {
        runner.check()?;
        runner.step(step)?;
    }
    runner.flush()
}

struct Runner<'a> {
    actions: &'a mut dyn Actions,
    limits: &'a Limits,
    started: Instant,
    outside: Duration,
    /// Text that becomes the next paste.
    text: String,
    pasted: usize,
    now: Option<ZonedDateTime>,
    start: Option<String>,
    /// History texts read at start. A missing key did not fit the size limit.
    items: HashMap<Option<usize>, String>,
}

/// `Clicked` as `None`, so that a clip reference can be a map key.
fn item_key(clip: ClipRef) -> Option<usize> {
    match clip {
        ClipRef::Index(n) => Some(n),
        ClipRef::Clicked => None,
    }
}

impl Runner<'_> {
    fn call<T>(&mut self, action: impl FnOnce(&mut dyn Actions) -> T) -> T {
        let entered = Instant::now();
        let result = action(&mut *self.actions);
        self.outside += entered.elapsed();
        result
    }

    fn check(&mut self) -> Result<(), Stop> {
        self.call(|a| a.check())?;
        if self.started.elapsed().saturating_sub(self.outside) > self.limits.max_work {
            return Err(Stop::Time);
        }
        Ok(())
    }

    /// Reads what is fixed before the first action.
    fn fix_values(&mut self, program: &Program) -> Result<(), Stop> {
        let mut held = 0_usize;
        for step in &program.steps {
            match step {
                Step::Date(_) if self.now.is_none() => {
                    self.now = Some(self.call(|a| a.now()));
                }
                Step::Clipbrd => self.fix_start()?,
                Step::Window(_, Some(parts)) | Step::Open(_, parts)
                    if parts.iter().any(|p| matches!(p, SearchPart::Clipbrd)) =>
                {
                    self.fix_start()?;
                }
                // Every item is pasted, in this order: once those held are over
                // the limit, a later one can never be pasted.
                Step::PopupItem(Some(clip)) if held <= self.limits.max_bytes => {
                    let clip = *clip;
                    if !self.items.contains_key(&item_key(clip)) {
                        let text = self.call(|a| a.history_text(clip))?.unwrap_or_default();
                        held = held.saturating_add(text.len());
                        if held <= self.limits.max_bytes {
                            self.items.insert(item_key(clip), text);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn fix_start(&mut self) -> Result<(), Stop> {
        if self.start.is_none() {
            self.start = self.call(|a| a.clipboard_at_start())?;
        }
        Ok(())
    }

    fn append(&mut self, piece: &str) -> Result<(), Stop> {
        let total = self.pasted + self.text.len();
        if piece.len() > self.limits.max_bytes.saturating_sub(total) {
            return Err(Stop::TooLarge);
        }
        self.text.push_str(piece);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Stop> {
        if self.text.is_empty() {
            return Ok(());
        }
        let text = std::mem::take(&mut self.text);
        self.pasted += text.len();
        self.call(|a| a.paste(&text))
    }

    fn current(&mut self) -> Result<String, Stop> {
        self.call(|a| a.clipboard())?.ok_or(Stop::NoClipboard)
    }

    fn step(&mut self, step: &Step) -> Result<(), Stop> {
        match step {
            // Inserts join the waiting text; everything else is an action.
            Step::Text(text) => return self.append(text),
            Step::Date(format) => {
                let now = self.now.as_ref().ok_or(Stop::Failed)?;
                let date = transform::date(format, now);
                return self.append(&date);
            }
            Step::Clipbrd => {
                let start = self.start.take().ok_or(Stop::NoClipboard)?;
                let result = self.append(&start);
                self.start = Some(start);
                return result;
            }
            Step::Current => {
                let current = self.current()?;
                return self.append(&current);
            }
            // Not even a flush: a declaration must not split a paste.
            Step::PopupItem(None) | Step::Declare(..) => return Ok(()),
            Step::PopupItem(Some(clip)) => {
                let key = item_key(*clip);
                let item = self.items.remove(&key).ok_or(Stop::TooLarge)?;
                let result = self.append(&item);
                self.items.insert(key, item);
                return result;
            }
            Step::Run(spec) => {
                if spec.output != RunOutput::Paste {
                    self.flush()?;
                }
                if spec.input {
                    self.current()?;
                }
                let output = self.call(|a| a.run(spec))?;
                if spec.output == RunOutput::Paste {
                    self.append(&output)?;
                }
                return Ok(());
            }
            _ => {}
        }
        self.flush()?;
        self.action(step)
    }

    fn action(&mut self, step: &Step) -> Result<(), Stop> {
        match step {
            Step::Key(key, mods, repeat) => self.call(|a| a.key(*key, *mods, *repeat)),
            Step::SelectAll => self.call(|a| a.select_all()),
            Step::Cut => self.call(|a| a.cut()),
            Step::Copy => self.call(|a| a.copy()),
            Step::SelectWordLeft(n) => self.call(|a| a.select_word_left(*n)),
            Step::SelectWordRight(n) => self.call(|a| a.select_word_right(*n)),
            Step::Wait(ms) => self.call(|a| a.wait(*ms)),
            Step::CopyWait(ms) => self.call(|a| a.copy_wait(*ms)),
            Step::PasteDefault => {
                self.current()?;
                self.call(|a| a.paste_default())
            }
            Step::ToClipboard(clip) => self.call(|a| a.to_clipboard(*clip)),
            Step::DeleteClip(clip) => self.call(|a| a.delete_clip(*clip)),
            Step::MoveClipTop(clip) => self.call(|a| a.move_clip_top(*clip)),
            Step::Find {
                find,
                replace,
                match_case,
            } => {
                let current = self.current()?;
                let max = self.limits.max_bytes;
                let new = transform::find_replace(&current, find, replace, *match_case, max)
                    .ok_or(Stop::TooLarge)?;
                self.changed(&current, &new)
            }
            Step::Transform(kind) => {
                let current = self.current()?;
                let new = match kind {
                    Transform::Upper => transform::upper(&current),
                    Transform::Lower => transform::lower(&current),
                    Transform::CapWords => transform::capwords(&current),
                    Transform::Inverse => transform::inverse(&current),
                    Transform::Trim => transform::trim(&current).to_string(),
                };
                self.changed(&current, &new)
            }
            Step::Clear => self.call(|a| a.clear_clipboard()),
            Step::StayOpen => self.call(|a| a.stay_open()),
            Step::Open(spec, parts) => {
                let address = self.address(parts)?;
                self.call(|a| a.open(spec, &address))
            }
            Step::Window(window, parts) => {
                let search = match parts {
                    Some(parts) => Some(self.search_text(parts)?),
                    None => None,
                };
                self.call(|a| a.window(*window, search.as_deref()))
            }
            // Handled in `step`.
            Step::Text(_)
            | Step::Date(_)
            | Step::Clipbrd
            | Step::Current
            | Step::PopupItem(_)
            | Step::Run(_)
            | Step::Declare(..) => Ok(()),
        }
    }

    /// Writes a transformed clipboard, only if it differs.
    fn changed(&mut self, old: &str, new: &str) -> Result<(), Stop> {
        if old == new {
            return Ok(());
        }
        if new.len() > self.limits.max_bytes {
            return Err(Stop::TooLarge);
        }
        self.call(|a| a.set_clipboard(new))
    }

    /// The fixed text as written and the clip text percent-encoded, so that
    /// a clip can add nothing but data to the address.
    fn address(&mut self, parts: &[SearchPart]) -> Result<String, Stop> {
        let mut out = String::new();
        for part in parts {
            let current;
            let (piece, fixed) = match part {
                SearchPart::Text(text) => (text, true),
                SearchPart::Clipbrd => (self.start.as_ref().ok_or(Stop::NoClipboard)?, false),
                SearchPart::Current => {
                    current = self.current()?;
                    (&current, false)
                }
            };
            if fixed {
                out.push_str(piece);
            } else {
                for byte in piece.bytes() {
                    if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                        out.push(char::from(byte));
                    } else {
                        let _ = write!(out, "%{byte:02X}");
                    }
                    // A clip may be large: stop as soon as it is too long.
                    if out.len() > MAX_ADDRESS {
                        break;
                    }
                }
            }
            if out.len() > MAX_ADDRESS {
                return Err(Stop::AddressTooLong);
            }
        }
        Ok(out)
    }

    fn search_text(&mut self, parts: &[SearchPart]) -> Result<String, Stop> {
        let mut out = String::new();
        for part in parts {
            let current;
            let piece = match part {
                SearchPart::Text(text) => text,
                SearchPart::Clipbrd => self.start.as_ref().ok_or(Stop::NoClipboard)?,
                SearchPart::Current => {
                    current = self.current()?;
                    &current
                }
            };
            if piece.len() > self.limits.max_bytes.saturating_sub(out.len()) {
                return Err(Stop::TooLarge);
            }
            out.push_str(piece);
        }
        Ok(out)
    }
}
