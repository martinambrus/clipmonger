//! What a running macro can do. No parser types here, so that another engine
//! can call the same actions.

use std::fmt;

use jiff::ZonedDateTime;

use crate::parse::RefusalCode;

/// A history clip a command refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipRef {
    /// Position in the history list, 0 = newest.
    Index(usize),
    /// The clip whose menu started the macro, whatever its position is now.
    Clicked,
}

/// A key, without its modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Tab,
    Enter,
    Space,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Backspace,
    Delete,
    Insert,
    Escape,
    /// F1 to F12.
    F(u8),
    /// `A` to `Z` or `0` to `9`.
    Char(char),
}

/// Modifiers held while a key is pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl Mods {
    /// What the key commands with names of their own hold: `[SELECTALL]` and
    /// `[CUT]`, or with `words` those that select words.
    #[must_use]
    pub fn command(words: bool, mac: bool) -> Self {
        Self {
            ctrl: !mac,
            alt: words && mac,
            shift: words,
            meta: !words && mac,
        }
    }
}

/// A Clipmonger window a macro can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Search,
    Config,
    History,
    Clipboard,
    Permanent,
    PasteSelected,
}

/// Where the output of a program goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunOutput {
    /// Discarded; the macro does not wait.
    #[default]
    None,
    /// Added to the text being pasted.
    Paste,
    /// Becomes the macro clipboard.
    Clipboard,
    /// Returned to the script that asked for the program.
    Script,
}

/// A program a macro starts. This is what the user approves.
#[derive(Clone, PartialEq, Eq)]
pub struct RunSpec {
    /// Taken from the macro source only, never from inserted text.
    pub command: String,
    /// Send the macro clipboard's text to the program's standard input.
    pub input: bool,
    pub output: RunOutput,
    /// Declared for a script: started only when the script asks for it.
    pub declared: bool,
}

impl fmt::Debug for RunSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunSpec")
            .field("command_bytes", &self.command.len())
            .field("input", &self.input)
            .field("output", &self.output)
            .field("declared", &self.declared)
            .finish()
    }
}

/// Why a macro ended early. Carries no macro or clip text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// Refused before the first action.
    Refused(RefusalCode),
    Cancelled,
    /// The time limit passed.
    Time,
    /// The size limit would be passed.
    TooLarge,
    NoSuchClip,
    NoClipboard,
    CopyTimeout,
    CopyRefused,
    FocusChanged,
    RunFailed,
    RunTimeout,
    /// A web address with the clip text in it would pass the length limit.
    AddressTooLong,
    /// An action could not be carried out.
    Failed,
    /// The script did not run to its end. The position is in the script; the
    /// engine's message is left out, because it can quote clip text.
    Script {
        class: ScriptError,
        line: Option<u32>,
        column: Option<u32>,
    },
    /// The script asked for a command that is not declared.
    UnknownCommand,
    /// The script passed its limit of calls or of program starts.
    TooManyCalls,
}

/// What kind of failure ended a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptError {
    Syntax,
    Reference,
    Type,
    Range,
    Other,
    Memory,
    Stack,
    Time,
    /// The engine died or stopped making sense.
    Crashed,
}

impl Stop {
    /// Stable code for messages and logs.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Stop::Refused(code) => code.as_str(),
            Stop::Cancelled => "cancelled",
            Stop::Time => "timeout",
            Stop::TooLarge => "too_large",
            Stop::NoSuchClip => "no_such_clip",
            Stop::NoClipboard => "no_clipboard",
            Stop::CopyTimeout => "copy_timeout",
            Stop::CopyRefused => "copy_refused",
            Stop::FocusChanged => "focus_changed",
            Stop::RunFailed => "run_failed",
            Stop::RunTimeout => "run_timeout",
            Stop::AddressTooLong => "address_too_long",
            Stop::Failed => "failed",
            Stop::Script { class, .. } => match class {
                ScriptError::Syntax => "script_syntax",
                ScriptError::Reference => "script_reference",
                ScriptError::Type => "script_type",
                ScriptError::Range => "script_range",
                ScriptError::Other => "script_other",
                ScriptError::Memory => "script_memory",
                ScriptError::Stack => "script_stack",
                ScriptError::Time => "script_time",
                ScriptError::Crashed => "script_crashed",
            },
            Stop::UnknownCommand => "script_unknown_command",
            Stop::TooManyCalls => "script_too_many_calls",
        }
    }
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for Stop {}

/// The actions of a macro, called in the order they happen.
///
/// The implementation owns the "macro clipboard": it starts as the clipboard
/// at start and changes only through [`to_clipboard`](Self::to_clipboard),
/// [`copy_wait`](Self::copy_wait), [`set_clipboard`](Self::set_clipboard),
/// [`clear_clipboard`](Self::clear_clipboard) and a [`run`](Self::run) with
/// [`RunOutput::Clipboard`]. [`paste`](Self::paste) never changes it.
///
/// An `Err` ends the macro. Errors must not carry macro or clip text.
#[allow(clippy::missing_errors_doc)]
pub trait Actions {
    /// Fails when the macro was cancelled or ran out of time.
    fn check(&mut self) -> Result<(), Stop>;
    /// The local time.
    fn now(&mut self) -> ZonedDateTime;
    /// Whether a history clip's menu started the macro.
    fn has_clicked(&mut self) -> bool;
    /// Text of a history clip; `None` when there is no such clip.
    fn history_text(&mut self, clip: ClipRef) -> Result<Option<String>, Stop>;
    /// Text of the clipboard as it was when the macro started; `None` when
    /// there is no usable clipboard.
    fn clipboard_at_start(&mut self) -> Result<Option<String>, Stop>;
    /// Text of the macro clipboard; `None` when there is no usable clipboard,
    /// empty when it holds no text.
    fn clipboard(&mut self) -> Result<Option<String>, Stop>;

    fn paste(&mut self, text: &str) -> Result<(), Stop>;
    fn key(&mut self, key: Key, mods: Mods, repeat: u32) -> Result<(), Stop>;
    fn select_all(&mut self) -> Result<(), Stop>;
    fn cut(&mut self) -> Result<(), Stop>;
    fn copy(&mut self) -> Result<(), Stop>;
    fn select_word_left(&mut self, words: u32) -> Result<(), Stop>;
    fn select_word_right(&mut self, words: u32) -> Result<(), Stop>;
    fn wait(&mut self, ms: u32) -> Result<(), Stop>;
    /// Sends the copy chord and waits up to `ms` for the new copy, which
    /// becomes the macro clipboard.
    fn copy_wait(&mut self, ms: u32) -> Result<(), Stop>;
    /// Pastes the macro clipboard the way the target program takes a paste.
    fn paste_default(&mut self) -> Result<(), Stop>;
    /// Puts a history clip on the clipboard. Fails with
    /// [`Stop::NoSuchClip`] when there is none.
    fn to_clipboard(&mut self, clip: ClipRef) -> Result<(), Stop>;
    fn set_clipboard(&mut self, text: &str) -> Result<(), Stop>;
    fn clear_clipboard(&mut self) -> Result<(), Stop>;
    /// Does nothing when there is no such clip.
    fn delete_clip(&mut self, clip: ClipRef) -> Result<(), Stop>;
    /// Does nothing when there is no such clip.
    fn move_clip_top(&mut self, clip: ClipRef) -> Result<(), Stop>;
    fn window(&mut self, window: Window, search: Option<&str>) -> Result<(), Stop>;
    fn stay_open(&mut self) -> Result<(), Stop>;
    /// Starts a program. Returns its output for [`RunOutput::Paste`]; the
    /// value is ignored otherwise.
    fn run(&mut self, spec: &RunSpec) -> Result<String, Stop>;
    /// Opens a web address that has clip text in it, percent-encoded. `spec`
    /// is the address as written; `address` must reach no log or message, and
    /// no shell.
    fn open(&mut self, spec: &RunSpec, address: &str) -> Result<(), Stop>;
    /// Starts a declared program for a script, with `input` on its standard
    /// input. Returns its output for [`RunOutput::Script`]; the value is
    /// ignored otherwise.
    fn run_declared(&mut self, spec: &RunSpec, input: Option<&str>) -> Result<String, Stop>;
    /// Shows `text` to the user and returns when they let the script go on.
    /// `text` must reach no log.
    fn alert(&mut self, text: &str) -> Result<(), Stop>;
}
