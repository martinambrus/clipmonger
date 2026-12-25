//! The two pipes to a script host.

use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::{host, HOST_ARGUMENT, THREAD_STACK};

/// The command that starts `exe` as a script host, with none of the caller's
/// environment.
#[must_use]
pub fn host_command(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    command.arg(HOST_ARGUMENT).env_clear().stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        command.creation_flags(0x0800_0000);
    }
    command
}

/// A script host to drive. Dropping it ends the host's process.
pub struct Connection {
    pub(crate) from_host: Option<Box<dyn Read + Send>>,
    pub(crate) to_host: Option<Box<dyn Write + Send>>,
    child: Option<Child>,
}

impl Connection {
    /// A host behind any pair of streams.
    #[must_use]
    pub fn new(
        from_host: impl Read + Send + 'static,
        to_host: impl Write + Send + 'static,
    ) -> Self {
        Connection {
            from_host: Some(Box::new(from_host)),
            to_host: Some(Box::new(to_host)),
            child: None,
        }
    }

    /// Starts a host process; see [`host_command`].
    ///
    /// # Errors
    ///
    /// The process could not be started.
    pub fn spawn(mut command: Command) -> std::io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let from_host = child.stdout.take();
        let to_host = child.stdin.take();
        Ok(Connection {
            from_host: from_host.map(|pipe| Box::new(pipe) as _),
            to_host: to_host.map(|pipe| Box::new(pipe) as _),
            child: Some(child),
        })
    }

    /// A host on a thread of this process, for tests: nothing can end it from
    /// outside, so it has no protection from a crash or a native loop.
    ///
    /// # Errors
    ///
    /// The pipes or the thread could not be made.
    pub fn in_thread() -> std::io::Result<Self> {
        let (host_input, to_host) = std::io::pipe()?;
        let (from_host, host_output) = std::io::pipe()?;
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(move || {
                let input = BufReader::new(host_input);
                // The driver sees a failed host as a closed pipe.
                let _ = host::serve(Box::new(input), Box::new(host_output), false);
            })?;
        Ok(Connection::new(from_host, to_host))
    }

    /// The process id of a spawned host.
    #[must_use]
    pub fn process_id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            // Fails only when it has ended already.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
