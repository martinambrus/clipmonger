//! [`Actions`] that only writes down what would happen.

use std::fmt;

use jiff::ZonedDateTime;

use crate::actions::{Actions, ClipRef, Key, Mods, RunOutput, RunSpec, Stop, Window};

/// Most bytes of text a recording keeps.
const MAX_RECORDED: usize = 16 << 20;

/// One thing a macro would do. `Debug` shows no text and no keys.
#[derive(Clone, PartialEq, Eq)]
pub enum Action {
    Paste(String),
    Key(Key, Mods, u32),
    SelectAll,
    Cut,
    Copy,
    SelectWordLeft(u32),
    SelectWordRight(u32),
    Wait(u32),
    CopyWait(u32),
    PasteDefault,
    ToClipboard(ClipRef),
    SetClipboard(String),
    ClearClipboard,
    DeleteClip(ClipRef),
    MoveClipTop(ClipRef),
    Window(Window, Option<String>),
    StayOpen,
    Run(RunSpec),
    /// The address as written and as it would be opened.
    Open(RunSpec, String),
    /// A declared program a script started, and its input.
    RunDeclared(RunSpec, Option<String>),
    Alert(String),
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Action::Paste(text) => write!(f, "Paste({} bytes)", text.len()),
            Action::Key(..) => f.write_str("Key"),
            Action::SelectAll => f.write_str("SelectAll"),
            Action::Cut => f.write_str("Cut"),
            Action::Copy => f.write_str("Copy"),
            Action::SelectWordLeft(_) => f.write_str("SelectWordLeft"),
            Action::SelectWordRight(_) => f.write_str("SelectWordRight"),
            Action::Wait(_) => f.write_str("Wait"),
            Action::CopyWait(_) => f.write_str("CopyWait"),
            Action::PasteDefault => f.write_str("PasteDefault"),
            Action::ToClipboard(_) => f.write_str("ToClipboard"),
            Action::SetClipboard(text) => write!(f, "SetClipboard({} bytes)", text.len()),
            Action::ClearClipboard => f.write_str("ClearClipboard"),
            Action::DeleteClip(_) => f.write_str("DeleteClip"),
            Action::MoveClipTop(_) => f.write_str("MoveClipTop"),
            Action::Window(window, _) => write!(f, "Window({window:?})"),
            Action::StayOpen => f.write_str("StayOpen"),
            Action::Run(spec) => write!(f, "Run({spec:?})"),
            Action::Open(_, address) => write!(f, "Open({} bytes)", address.len()),
            Action::RunDeclared(spec, _) => write!(f, "RunDeclared({spec:?})"),
            Action::Alert(text) => write!(f, "Alert({} bytes)", text.len()),
        }
    }
}

/// A pretend world for a macro: given history, clipboard, time and program
/// output. It touches nothing.
pub struct Recorder {
    /// Newest first, each with an id that stays when positions change.
    history: Vec<(usize, String)>,
    clicked: Option<usize>,
    start: Option<String>,
    clipboard: Option<String>,
    now: ZonedDateTime,
    run_output: String,
    actions: Vec<Action>,
    pasted: String,
    recorded: usize,
}

impl Recorder {
    #[must_use]
    pub fn new(history: Vec<String>, clipboard: Option<String>, now: ZonedDateTime) -> Self {
        Recorder {
            history: history.into_iter().enumerate().collect(),
            clicked: None,
            start: clipboard.clone(),
            clipboard,
            now,
            run_output: String::new(),
            actions: Vec::new(),
            pasted: String::new(),
            recorded: 0,
        }
    }

    /// Runs the macro from the menu of the history clip at `index`.
    #[must_use]
    pub fn with_clicked(mut self, index: usize) -> Self {
        self.clicked = (index < self.history.len()).then_some(index);
        self
    }

    /// What every program appears to print.
    #[must_use]
    pub fn with_run_output(mut self, output: String) -> Self {
        self.run_output = output;
        self
    }

    #[must_use]
    pub fn actions(&self) -> &[Action] {
        &self.actions
    }

    /// Everything that would be pasted, `[PASTEDEFAULT]` included.
    #[must_use]
    pub fn pasted_text(&self) -> &str {
        &self.pasted
    }

    fn position(&self, clip: ClipRef) -> Option<usize> {
        match clip {
            ClipRef::Index(n) => (n < self.history.len()).then_some(n),
            ClipRef::Clicked => {
                let id = self.clicked?;
                self.history.iter().position(|(i, _)| *i == id)
            }
        }
    }

    #[allow(clippy::unnecessary_wraps)] // every action ends with it
    fn record(&mut self, action: Action) -> Result<(), Stop> {
        self.actions.push(action);
        Ok(())
    }

    fn keep(&mut self, bytes: usize) -> Result<(), Stop> {
        self.recorded = self.recorded.saturating_add(bytes);
        if self.recorded > MAX_RECORDED {
            return Err(Stop::TooLarge);
        }
        Ok(())
    }
}

impl Actions for Recorder {
    fn check(&mut self) -> Result<(), Stop> {
        Ok(())
    }

    fn now(&mut self) -> ZonedDateTime {
        self.now.clone()
    }

    fn has_clicked(&mut self) -> bool {
        self.clicked.is_some()
    }

    fn history_text(&mut self, clip: ClipRef) -> Result<Option<String>, Stop> {
        Ok(self.position(clip).map(|at| self.history[at].1.clone()))
    }

    fn clipboard_at_start(&mut self) -> Result<Option<String>, Stop> {
        Ok(self.start.clone())
    }

    fn clipboard(&mut self) -> Result<Option<String>, Stop> {
        Ok(self.clipboard.clone())
    }

    fn paste(&mut self, text: &str) -> Result<(), Stop> {
        self.keep(text.len())?;
        self.pasted.push_str(text);
        self.record(Action::Paste(text.to_string()))
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: u32) -> Result<(), Stop> {
        self.record(Action::Key(key, mods, repeat))
    }

    fn select_all(&mut self) -> Result<(), Stop> {
        self.record(Action::SelectAll)
    }

    fn cut(&mut self) -> Result<(), Stop> {
        self.record(Action::Cut)
    }

    fn copy(&mut self) -> Result<(), Stop> {
        self.record(Action::Copy)
    }

    fn select_word_left(&mut self, words: u32) -> Result<(), Stop> {
        self.record(Action::SelectWordLeft(words))
    }

    fn select_word_right(&mut self, words: u32) -> Result<(), Stop> {
        self.record(Action::SelectWordRight(words))
    }

    fn wait(&mut self, ms: u32) -> Result<(), Stop> {
        self.record(Action::Wait(ms))
    }

    fn copy_wait(&mut self, ms: u32) -> Result<(), Stop> {
        self.record(Action::CopyWait(ms))
    }

    fn paste_default(&mut self) -> Result<(), Stop> {
        let text = self.clipboard.clone().unwrap_or_default();
        self.keep(text.len())?;
        self.pasted.push_str(&text);
        self.record(Action::PasteDefault)
    }

    fn to_clipboard(&mut self, clip: ClipRef) -> Result<(), Stop> {
        let at = self.position(clip).ok_or(Stop::NoSuchClip)?;
        self.clipboard = Some(self.history[at].1.clone());
        self.record(Action::ToClipboard(clip))
    }

    fn set_clipboard(&mut self, text: &str) -> Result<(), Stop> {
        self.keep(text.len())?;
        self.clipboard = Some(text.to_string());
        self.record(Action::SetClipboard(text.to_string()))
    }

    fn clear_clipboard(&mut self) -> Result<(), Stop> {
        self.clipboard = Some(String::new());
        self.record(Action::ClearClipboard)
    }

    fn delete_clip(&mut self, clip: ClipRef) -> Result<(), Stop> {
        let Some(at) = self.position(clip) else {
            return Ok(());
        };
        self.history.remove(at);
        self.record(Action::DeleteClip(clip))
    }

    fn move_clip_top(&mut self, clip: ClipRef) -> Result<(), Stop> {
        let Some(at) = self.position(clip) else {
            return Ok(());
        };
        let moved = self.history.remove(at);
        self.history.insert(0, moved);
        self.record(Action::MoveClipTop(clip))
    }

    fn window(&mut self, window: Window, search: Option<&str>) -> Result<(), Stop> {
        self.keep(search.map_or(0, str::len))?;
        self.record(Action::Window(window, search.map(str::to_string)))
    }

    fn stay_open(&mut self) -> Result<(), Stop> {
        self.record(Action::StayOpen)
    }

    fn run(&mut self, spec: &RunSpec) -> Result<String, Stop> {
        self.keep(spec.command.len())?;
        if spec.output == RunOutput::Clipboard {
            self.keep(self.run_output.len())?;
            self.clipboard = Some(self.run_output.clone());
        }
        self.record(Action::Run(spec.clone()))?;
        Ok(self.run_output.clone())
    }

    fn open(&mut self, spec: &RunSpec, address: &str) -> Result<(), Stop> {
        self.keep(spec.command.len() + address.len())?;
        self.record(Action::Open(spec.clone(), address.to_string()))
    }

    fn run_declared(&mut self, spec: &RunSpec, input: Option<&str>) -> Result<String, Stop> {
        self.keep(spec.command.len() + input.map_or(0, str::len))?;
        self.record(Action::RunDeclared(spec.clone(), input.map(str::to_string)))?;
        Ok(match spec.output {
            RunOutput::Script => self.run_output.clone(),
            _ => String::new(),
        })
    }

    fn alert(&mut self, text: &str) -> Result<(), Stop> {
        self.keep(text.len())?;
        self.record(Action::Alert(text.to_string()))
    }
}
