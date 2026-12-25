//! Starting the program of a `[RUN]`: one a macro waits for is held with its
//! whole process tree, one it only starts is let go.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Longest a waited-for program and everything it started may run.
pub(super) const LIMIT: Duration = Duration::from_secs(30);
/// Most output a macro takes.
pub(super) const MAX_OUTPUT: usize = 1 << 20;
const POLL: Duration = Duration::from_millis(10);
/// Marks everything a waited-for program starts, so that it is still found
/// once it has left the group and its parent.
#[cfg(target_os = "linux")]
const RUN_TREE: &str = "CLIPMONGER_RUN_TREE";

#[cfg(windows)]
const OPENER: &str = "";
#[cfg(target_os = "macos")]
const OPENER: &str = "open";
#[cfg(all(unix, not(target_os = "macos")))]
const OPENER: &str = "xdg-open";

/// Where programs start, and what opens addresses and documents.
#[derive(Debug, Clone)]
pub(super) struct Surroundings {
    pub(super) home: PathBuf,
    #[cfg_attr(windows, allow(dead_code))] // Windows asks its shell.
    pub(super) opener: OsString,
}

impl Surroundings {
    pub(super) fn of_user() -> Self {
        Self {
            home: std::env::home_dir().unwrap_or_else(std::env::temp_dir),
            opener: OPENER.into(),
        }
    }
}

/// What a command comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Launch {
    Shell(String),
    Program(PathBuf, Vec<String>),
    /// An address, a document or a folder, for the desktop to open.
    Open(OsString),
}

/// Why a command cannot be started, known before anything runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BadCommand {
    Empty,
    Quote,
    Scheme,
    /// A document takes no arguments.
    Document,
}

/// The scheme `text` starts with. One letter is a Windows drive.
fn scheme(text: &str) -> Option<&str> {
    let (name, _) = text.split_once(':')?;
    let plain = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
    (name.len() > 1 && plain && name.as_bytes()[0].is_ascii_alphabetic()).then_some(name)
}

fn opened_scheme(name: &str) -> bool {
    ["http", "https", "mailto", "file"]
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

/// Words separated by blanks; quotes keep blanks. Nothing is escaped or
/// expanded.
fn words(command: &str) -> Result<Vec<String>, BadCommand> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in command.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            // An apostrophe is an ordinary character in a Windows path.
            None if c == '"' || (c == '\'' && cfg!(unix)) => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            // Quoted or not, everything else is part of the word.
            _ => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err(BadCommand::Quote);
    }
    words.extend(word);
    Ok(words)
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn executable(path: &Path) -> bool {
    path.is_file()
        && path.extension().is_some_and(|extension| {
            ["exe", "com", "bat", "cmd"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

fn separated(name: &str) -> bool {
    name.contains(std::path::is_separator)
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(name))))
}

/// The file or folder `name` stands for, when the desktop has to open it.
fn document(name: &str, home: &Path) -> Option<PathBuf> {
    let path = home.join(name);
    if !path.exists() || executable(&path) || (!separated(name) && on_path(name)) {
        return None;
    }
    Some(path)
}

pub(super) fn plan(command: &str, shell: bool, home: &Path) -> Result<Launch, BadCommand> {
    let command = command.trim();
    if command.is_empty() {
        return Err(BadCommand::Empty);
    }
    if shell {
        return Ok(Launch::Shell(command.to_string()));
    }
    if let Some(name) = scheme(command) {
        return if opened_scheme(name) {
            Ok(Launch::Open(command.into()))
        } else {
            Err(BadCommand::Scheme)
        };
    }
    // A path with blanks in it need not be quoted when it is all there is.
    if separated(command) && home.join(command).exists() {
        return Ok(match document(command, home) {
            Some(path) => Launch::Open(path.into()),
            None => Launch::Program(home.join(command), Vec::new()),
        });
    }
    let mut words = words(command)?.into_iter();
    let first = words.next().ok_or(BadCommand::Empty)?;
    let args: Vec<String> = words.collect();
    if first.is_empty() {
        return Err(BadCommand::Empty);
    }
    if let Some(name) = scheme(&first) {
        return if opened_scheme(name) && args.is_empty() {
            Ok(Launch::Open(first.into()))
        } else {
            Err(BadCommand::Scheme)
        };
    }
    if let Some(path) = document(&first, home) {
        return if args.is_empty() {
            Ok(Launch::Open(path.into()))
        } else {
            Err(BadCommand::Document)
        };
    }
    // A relative path means the same from the home folder on every system.
    let program = if separated(&first) {
        home.join(first)
    } else {
        first.into()
    };
    Ok(Launch::Program(program, args))
}

/// Our own variables are not for the programs of macros.
fn without_ours(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("CLIPMONGER_") || upper.starts_with("CM_") {
            command.env_remove(name);
        }
    }
}

fn base(program: impl AsRef<std::ffi::OsStr>, around: &Surroundings) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(&around.home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    without_ours(&mut command);
    command
}

/// Hand `target` to the desktop. What it opens is not ours to end.
#[cfg(not(windows))]
pub(super) fn open(target: &OsString, around: &Surroundings) -> std::io::Result<()> {
    let mut command = base(&around.opener, around);
    command.arg(target);
    detach(&mut command);
    when_ended(command.spawn()?, |_| {});
    Ok(())
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(super) fn open(target: &OsString, around: &Surroundings) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    let (verb, file, home) = (
        wide("open".as_ref()),
        wide(target),
        wide(around.home.as_os_str()),
    );
    // SAFETY: the three strings are NUL terminated and outlive the call;
    // COM is uninitialised only when this call initialised it.
    let code = unsafe {
        let com = CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let code = ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            home.as_ptr(),
            SW_SHOWNORMAL,
        ) as usize;
        if com >= 0 {
            CoUninitialize();
        }
        code
    };
    if code > 32 {
        Ok(())
    } else {
        Err(std::io::Error::other("the desktop could not open it"))
    }
}

/// A program gets no descriptor of ours but its three streams.
#[cfg(unix)]
#[allow(unsafe_code)]
fn close_ours(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: getdtablesize only reads a limit.
    let table = unsafe { libc::getdtablesize() }.min(1 << 16);
    // SAFETY: between fork and exec only close_range and fcntl are called,
    // which are async-signal-safe, and nothing is allocated.
    unsafe {
        command.pre_exec(move || {
            // Marked, not closed: the standard library still reports a failed
            // exec through one of them.
            #[cfg(target_os = "linux")]
            if libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) == 0
            {
                return Ok(());
            }
            // macOS, and Linux before 5.11.
            for descriptor in 3..table {
                libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
}

/// Nothing of ours goes with a program that is only started: a session of its
/// own has neither our process group nor our terminal.
#[cfg(unix)]
#[allow(unsafe_code)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: between fork and exec only setsid is called, which is
    // async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    close_ours(command);
}

/// A waited-for program adopts what its children leave behind, so that
/// leaving its process group takes nothing out of its reach while it lives.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn adopt_orphans(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: between fork and exec only prctl is called, which is
    // async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            let on: libc::c_ulong = 1;
            if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, on) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// The parent and the process group of every process.
#[cfg(target_os = "linux")]
fn processes() -> Vec<(libc::pid_t, libc::pid_t, libc::pid_t)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let pid = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
            let stat = String::from_utf8_lossy(&stat);
            // The name before may hold anything, also brackets.
            let mut fields = stat.rsplit_once(") ")?.1.split(' ').skip(1);
            let parent = fields.next()?.parse().ok()?;
            let group = fields.next()?.parse().ok()?;
            Some((pid, parent, group))
        })
        .collect()
}

/// Whether `pid` was started with exactly `entry` in its environment.
#[cfg(target_os = "linux")]
fn carries(pid: libc::pid_t, entry: &[u8]) -> bool {
    std::fs::read(format!("/proc/{pid}/environ"))
        .is_ok_and(|environ| environ.split(|b| *b == 0).any(|one| one == entry))
}

/// Stop `child`, its group, everything they started, wherever it went, and
/// what carries the run's `entry`, until nothing new is found; then kill it
/// all. `child` leads its group and is not reaped. Stopped first, so that none can start another or lose one to
/// a new parent meanwhile.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn end_descendants(child: libc::pid_t, entry: &[u8]) {
    // SAFETY: both are the caller's own until the child is reaped.
    unsafe {
        libc::kill(-child, libc::SIGSTOP);
        libc::kill(child, libc::SIGSTOP);
    }
    let mut found = vec![child];
    loop {
        let before = found.len();
        for (pid, parent, its_group) in processes() {
            if !found.contains(&pid)
                && (its_group == child || found.contains(&parent) || carries(pid, entry))
            {
                // SAFETY: it is in the group, a child of one that is stopped
                // or marked as started by this run.
                unsafe { libc::kill(pid, libc::SIGSTOP) };
                found.push(pid);
            }
        }
        if found.len() == before {
            break;
        }
    }
    // The youngest first: a parent holds its children's ids while it is there.
    for pid in found.into_iter().rev() {
        // SAFETY: stopped above, so it is still the same process.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// How a program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Exit {
    Code(i32),
    Signal,
}

/// A started program with everything it starts. Dropping it ends them all.
pub(super) struct Tree {
    child: Child,
    #[cfg(windows)]
    job: job::Job,
    /// The environment entry only this run's processes have.
    #[cfg(target_os = "linux")]
    entry: String,
    output: Option<mpsc::Receiver<Vec<u8>>>,
}

#[cfg(unix)]
impl Tree {
    /// How the program ended, without reaping it: until then its process
    /// group cannot be anyone else's.
    #[allow(unsafe_code)]
    pub(super) fn exited(&mut self) -> Option<Exit> {
        // SAFETY: an all-zero siginfo_t is valid, and waitid only writes it.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let found = libc::waitid(
                libc::P_PID,
                self.child.id(),
                &raw mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            );
            if found != 0 || info.si_pid() == 0 {
                return None;
            }
            Some(if info.si_code == libc::CLD_EXITED {
                Exit::Code(info.si_status())
            } else {
                Exit::Signal
            })
        }
    }

    #[allow(unsafe_code)]
    fn end(&mut self) {
        if let Ok(group) = libc::pid_t::try_from(self.child.id()) {
            #[cfg(target_os = "linux")]
            end_descendants(group, self.entry.as_bytes());
            // SAFETY: the child is not reaped, so the group is still its own.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    }
}

#[cfg(windows)]
impl Tree {
    pub(super) fn exited(&mut self) -> Option<Exit> {
        let status = self.child.try_wait().ok().flatten()?;
        Some(status.code().map_or(Exit::Signal, Exit::Code))
    }

    fn end(&mut self) {
        self.job.terminate();
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.end();
        let _ = self.child.wait();
    }
}

/// Keeps the first [`MAX_OUTPUT`] bytes and reads the rest away, so that the
/// program is never stuck on a full pipe.
fn collect(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (done, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    // One byte more than is kept shows that something was cut.
                    let room = (MAX_OUTPUT + 1).saturating_sub(kept.len());
                    kept.extend_from_slice(&buffer[..read.min(room)]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = done.send(kept);
    });
    output
}

/// The text of a program's output: cut at a character, without the line
/// breaks at its end.
pub(super) fn text(mut bytes: Vec<u8>) -> String {
    if bytes.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        // A UTF-8 character has at most three continuation bytes.
        while end > MAX_OUTPUT - 3 && bytes[end] & 0xC0 == 0x80 {
            end -= 1;
        }
        bytes.truncate(end);
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // A lossy byte takes more room than the one it replaces.
    let mut end = text.len().min(MAX_OUTPUT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.truncate(text.trim_end_matches(['\n', '\r']).len());
    text
}

fn command_of(launch: &Launch, around: &Surroundings) -> std::io::Result<Command> {
    let command = match launch {
        Launch::Program(program, args) => {
            let mut command = base(program, around);
            command.args(args);
            command
        }
        #[cfg(unix)]
        Launch::Shell(line) => {
            let mut command = base("sh", around);
            command.arg("-c").arg(line);
            command
        }
        #[cfg(windows)]
        Launch::Shell(line) => {
            use std::os::windows::process::CommandExt as _;
            let mut command = base("cmd.exe", around);
            // With /S, cmd takes off the outer quotes and nothing else.
            command.raw_arg(format!("/D /S /C \"{line}\""));
            command
        }
        Launch::Open(_) => return Err(std::io::ErrorKind::InvalidInput.into()),
    };
    Ok(command)
}

/// Writes `input` to the program and closes the pipe.
fn feed(child: &mut Child, input: Option<String>) {
    if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
        // A program that does not read must not hold up the macro.
        std::thread::spawn(move || pipe.write_all(input.as_bytes()));
    }
}

/// Start a program or a shell line that nothing waits for and nothing of ours
/// ends. `input` goes to its standard input and nowhere else.
pub(super) fn start_free(
    launch: &Launch,
    around: &Surroundings,
    input: Option<String>,
) -> std::io::Result<Child> {
    let mut command = command_of(launch, around)?;
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    #[cfg(unix)]
    detach(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = command.spawn()?;
    feed(&mut child, input);
    Ok(child)
}

/// Reap `child` whenever it ends and tell `ended` how. Nobody joins the
/// thread: the program may run for as long as the user likes.
pub(super) fn when_ended(mut child: Child, ended: impl FnOnce(Exit) + Send + 'static) {
    let waiter = std::thread::Builder::new().name("macro-started".into());
    // Without a thread the program runs on; only its end goes unrecorded.
    let _ = waiter.spawn(move || {
        if let Ok(status) = child.wait() {
            ended(status.code().map_or(Exit::Signal, Exit::Code));
        }
    });
}

/// Start a program or a shell line whose output is waited for. `input` goes to
/// its standard input and nowhere else.
pub(super) fn start(
    launch: &Launch,
    around: &Surroundings,
    input: Option<String>,
) -> std::io::Result<Tree> {
    let mut command = command_of(launch, around)?;
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped());
    let mut tree = hold(command)?;
    feed(&mut tree.child, input);
    tree.output = tree.child.stdout.take().map(collect);
    Ok(tree)
}

/// The three pipes of a program that is spoken to.
pub(super) struct Pipes {
    pub(super) input: ChildStdin,
    pub(super) output: ChildStdout,
    pub(super) errors: ChildStderr,
}

/// Start `program` in `folder` to be talked with, `vars` added to the
/// environment. On Linux it also ends with the thread that calls this.
pub(super) fn start_piped(
    program: &Path,
    folder: &Path,
    vars: &[(&str, &str)],
) -> std::io::Result<(Tree, Pipes)> {
    let mut command = Command::new(program);
    command
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    without_ours(&mut command);
    command.envs(vars.iter().copied());
    #[cfg(target_os = "linux")]
    die_with_parent(&mut command);
    let mut tree = hold(command)?;
    let child = &mut tree.child;
    let (Some(input), Some(output), Some(errors)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(std::io::ErrorKind::BrokenPipe.into());
    };
    let pipes = Pipes {
        input,
        output,
        errors,
    };
    Ok((tree, pipes))
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn die_with_parent(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: between fork and exec only prctl is called, which is
    // async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            let signal = libc::SIGKILL as libc::c_ulong;
            if libc::prctl(libc::PR_SET_PDEATHSIG, signal) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Spawn `command` so that dropping the result ends all it starts.
fn hold(mut command: Command) -> std::io::Result<Tree> {
    #[cfg(target_os = "linux")]
    let run = uuid::Uuid::now_v7().simple().to_string();
    #[cfg(target_os = "linux")]
    {
        command.env(RUN_TREE, &run);
        adopt_orphans(&mut command);
    }
    #[cfg(unix)]
    close_ours(&mut command);
    #[cfg(unix)]
    let tree = {
        use std::os::unix::process::CommandExt as _;
        Tree {
            child: command.process_group(0).spawn()?,
            #[cfg(target_os = "linux")]
            entry: format!("{RUN_TREE}={run}"),
            output: None,
        }
    };
    #[cfg(windows)]
    let tree = {
        let (child, job) = job::spawn(&mut command)?;
        Tree {
            child,
            job,
            output: None,
        }
    };
    Ok(tree)
}

/// Why a waited-for program gave no output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unfinished {
    TimedOut,
    Stopped,
}

impl Tree {
    /// Wait until the program has ended and closed its output.
    pub(super) fn wait(
        &mut self,
        deadline: Instant,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(Exit, Vec<u8>), Unfinished> {
        let mut output = None;
        let mut exit = None;
        loop {
            if stopped() {
                self.end();
                return Err(Unfinished::Stopped);
            }
            if output.is_none() {
                output = match &self.output {
                    Some(receiver) => receiver.try_recv().ok(),
                    None => Some(Vec::new()),
                };
            }
            exit = exit.or_else(|| self.exited());
            if let (Some(exit), Some(_)) = (exit, &output) {
                return Ok((exit, output.unwrap_or_default()));
            }
            if Instant::now() >= deadline {
                self.end();
                return Err(Unfinished::TimedOut);
            }
            std::thread::sleep(POLL);
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod job {
    //! A job object holds the program and all it starts.

    use std::io;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::os::windows::process::CommandExt as _;
    use std::process::{Child, Command};

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
    };

    pub(super) struct Job(OwnedHandle);

    impl Job {
        fn new() -> io::Result<Self> {
            // SAFETY: a fresh unnamed job; the handle is owned from here on
            // and `limits` is what the information class names.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let job = Self(OwnedHandle::from_raw_handle(handle.cast()));
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let set = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    u32::try_from(std::mem::size_of_val(&limits)).unwrap_or(0),
                );
                if set == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(job)
            }
        }

        pub(super) fn terminate(&self) {
            // SAFETY: the handle is a job object we own.
            unsafe { TerminateJobObject(self.0.as_raw_handle().cast(), 1) };
        }
    }

    /// Resume the one thread of a process created suspended.
    fn resume(process: u32) -> io::Result<()> {
        // SAFETY: every handle is checked and closed here.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = u32::try_from(std::mem::size_of::<THREADENTRY32>()).unwrap_or(0);
            let mut resumed = false;
            let mut more = Thread32First(snapshot, &raw mut entry);
            while more != 0 {
                if entry.th32OwnerProcessID == process {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        resumed |= ResumeThread(thread) != u32::MAX;
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &raw mut entry);
            }
            CloseHandle(snapshot);
            if resumed {
                Ok(())
            } else {
                Err(io::Error::other("the program could not be resumed"))
            }
        }
    }

    /// Spawn suspended, so that nothing is started outside the job.
    pub(super) fn spawn(command: &mut Command) -> io::Result<(Child, Job)> {
        let job = Job::new()?;
        let mut child = command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()?;
        // SAFETY: both handles are alive.
        let assigned = unsafe {
            AssignProcessToJobObject(job.0.as_raw_handle().cast(), child.as_raw_handle().cast())
        };
        let started = if assigned == 0 {
            Err(io::Error::last_os_error())
        } else {
            resume(child.id())
        };
        if let Err(error) = started {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, job))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(command: &str) -> Result<Launch, BadCommand> {
        plan(command, false, Path::new("/nonexistent-home"))
    }

    fn program(name: &str, args: &[&str]) -> Launch {
        let args = args.iter().map(ToString::to_string).collect();
        Launch::Program(name.into(), args)
    }

    #[test]
    fn a_command_is_split_without_escapes_or_expansion() {
        assert_eq!(
            planned(r#" tool a\ b "" "c d"e $X ~ "#),
            Ok(program("tool", &["a\\", "b", "", "c de", "$X", "~"]))
        );
        assert_eq!(planned("tool \"a"), Err(BadCommand::Quote));
        assert_eq!(planned("  "), Err(BadCommand::Empty));
        assert_eq!(planned("\"\""), Err(BadCommand::Empty));
        assert_eq!(
            plan("a 'b' | c", true, Path::new("/")),
            Ok(Launch::Shell("a 'b' | c".into()))
        );
    }

    #[test]
    fn only_four_schemes_are_opened_and_a_drive_is_none() {
        for url in ["http://x y", "HTTPS://x", "mailto:a@b", "file:///etc"] {
            assert_eq!(planned(url), Ok(Launch::Open(url.into())), "{url}");
        }
        for url in ["ftp://x", "ms-msdt:/id", "data:text/html,x", "\"ssh://x\""] {
            assert_eq!(planned(url), Err(BadCommand::Scheme), "{url}");
        }
        assert_eq!(planned("\"http://x\" y"), Err(BadCommand::Scheme));
        assert!(matches!(planned(r"C:\tool.exe"), Ok(Launch::Program(..))));
    }

    #[test]
    fn output_loses_its_last_line_breaks() {
        assert_eq!(text(b"a\nb\r\n\n".to_vec()), "a\nb");
        assert_eq!(text(vec![b'a', 0xff]), "a\u{fffd}");
        assert_eq!(text(vec![0xff; MAX_OUTPUT]).len(), MAX_OUTPUT - 1);
    }
}
