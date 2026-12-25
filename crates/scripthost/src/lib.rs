//! Runs the JavaScript of a macro.
//!
//! The script is untrusted. It runs in [`host`], a short-lived process that has
//! a memory, stack and time limit and nothing to reach but seven functions.
//! [`run`] drives it from the service and carries out what it asks for.
//!
//! The two sides talk in one JSON object per line.

mod connection;
mod driver;
pub mod host;
mod protocol;

pub use connection::{host_command, Connection};
pub use driver::{run, Limits};

/// The argument that makes a program serve as the script host.
pub const HOST_ARGUMENT: &str = "__script-host";

/// Stack of the thread the engine runs on; the engine's own limit is far lower.
const THREAD_STACK: usize = 4 << 20;

/// Most bytes a script may paste in total, or hand over at once.
const MAX_TEXT: usize = 1 << 20;

/// Most characters of an alert.
const MAX_ALERT: usize = 2000;
