//! `unlock`: the passphrase is one line of stdin, never an argument or an
//! environment variable, which other programs can read.

use std::io::{BufRead, IsTerminal, Read};
use std::path::Path;
use std::process::ExitCode;

use clipmonger_core::i18n::messages;
use clipmonger_ipc::secret::wipe_string;
use serde_json::{json, Value};

/// Far above the longest passphrase the service takes, which says so itself.
const LINE_LIMIT: u64 = 8192;

pub(super) fn run(profile: &Path) -> ExitCode {
    // Before the prompt: nothing is asked for that nothing can use.
    let client = super::connect(profile);
    let mut passphrase = match read_passphrase() {
        Ok(line) if !line.is_empty() => line,
        Ok(_) => {
            eprintln!("{}", messages::text("cli.no_passphrase"));
            return ExitCode::from(2);
        }
        Err(code) => return code,
    };
    let params = json!({ "passphrase": std::mem::take(&mut passphrase) });
    // The client overwrites the passphrase once it is sent.
    let reply = client.call("encryption.unlock", params);
    match reply {
        Ok(body) if body["unlocked"] == false => {
            let id = if body["error"] == "wrong_passphrase" {
                "cli.wrong_passphrase"
            } else {
                "cli.try_later"
            };
            let seconds = body
                .get("retry_after_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .div_ceil(1000);
            let values = [("seconds", &seconds as &dyn std::fmt::Display)];
            eprintln!("{}", messages::filled(id, &values));
            ExitCode::from(1)
        }
        reply => super::print_result(reply, false),
    }
}

/// The first line of stdin without its line ending; on a terminal it is not
/// shown while typed.
fn read_passphrase() -> Result<String, ExitCode> {
    let terminal = std::io::stdin().is_terminal();
    let line = if terminal {
        eprint!("{}", messages::text("cli.passphrase_prompt"));
        // Ctrl+C must not leave the terminal without echo.
        super::interrupt::watch();
        let hidden = echo::Hidden::new();
        let line = super::interrupt::unless_asked(read_line);
        drop(hidden);
        eprintln!();
        line.ok_or_else(|| ExitCode::from(super::interrupt::EXIT_CODE))?
    } else {
        read_line()
    };
    line.map_err(|error| {
        let error = [("error", &error as &dyn std::fmt::Display)];
        eprintln!("{}", messages::filled("cli.stdin_unreadable", &error));
        ExitCode::from(1)
    })
}

fn read_line() -> std::io::Result<String> {
    // Room for all of it: a growing buffer would leave copies behind.
    let mut line = String::with_capacity(usize::try_from(LINE_LIMIT).unwrap_or_default());
    let read = std::io::stdin()
        .lock()
        .take(LINE_LIMIT)
        .read_line(&mut line);
    if let Err(error) = read {
        wipe_string(&mut line);
        return Err(error);
    }
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(line)
}

#[cfg(unix)]
mod echo {
    /// Typed characters are not shown until this is dropped.
    pub(super) struct Hidden(Option<libc::termios>);

    impl Hidden {
        #[allow(unsafe_code)]
        pub(super) fn new() -> Self {
            // SAFETY: termios is plain data, filled by tcgetattr before use.
            let mut now: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: a valid descriptor and a pointer to a live termios.
            if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &raw mut now) } != 0 {
                return Self(None);
            }
            let mut quiet = now;
            quiet.c_lflag &= !libc::ECHO;
            // SAFETY: as above.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw const quiet) };
            Self(Some(now))
        }
    }

    impl Drop for Hidden {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if let Some(before) = &self.0 {
                // SAFETY: what tcgetattr filled in.
                unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, before) };
            }
        }
    }
}

#[cfg(windows)]
mod echo {
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE, ENABLE_ECHO_INPUT,
        STD_INPUT_HANDLE,
    };

    /// Typed characters are not shown until this is dropped.
    pub(super) struct Hidden(Option<CONSOLE_MODE>);

    impl Hidden {
        #[allow(unsafe_code)]
        pub(super) fn new() -> Self {
            let mut mode = 0;
            // SAFETY: the process's own input handle and a live u32.
            unsafe {
                let input = GetStdHandle(STD_INPUT_HANDLE);
                if GetConsoleMode(input, &raw mut mode) == 0 {
                    return Self(None);
                }
                SetConsoleMode(input, mode & !ENABLE_ECHO_INPUT);
            }
            Self(Some(mode))
        }
    }

    impl Drop for Hidden {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if let Some(mode) = self.0 {
                // SAFETY: as in `new`.
                unsafe {
                    SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), mode);
                }
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod echo {
    pub(super) struct Hidden;

    impl Hidden {
        pub(super) fn new() -> Self {
            Self
        }
    }
}
