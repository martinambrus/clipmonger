//! Macro parser and interpreter for permanent clips.
//!
//! Pure: no file, network, process, thread or clipboard access. Everything a
//! macro does goes through [`Actions`], which the daemon implements for real
//! and [`Recorder`] implements for the editor's Test view.
//!
//! The source of a macro is parsed once. Text taken from a clip, the clipboard
//! or a program is data: it is never parsed.

mod actions;
mod parse;
mod record;
mod run;
pub mod transform;

/// The time type of [`Actions::now`].
pub use jiff;

pub use actions::{Actions, ClipRef, Key, Mods, RunOutput, RunSpec, ScriptError, Stop, Window};
pub use parse::{
    clip_site, parse, Needs, Pos, Problem, Program, RefusalCode, Warning, WarningKind,
    MAX_KEY_PRESSES,
};
pub use record::{Action, Recorder};
pub use run::{run, Limits};
