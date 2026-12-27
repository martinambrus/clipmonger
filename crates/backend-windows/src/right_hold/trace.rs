//! Opt-in diagnostic records. Producers never format on the heap or wait for disk.
use std::fmt::{self, Write as _};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const CAPACITY: usize = 1024;
// Two maximally escaped 255-unit window classes plus metadata fit in one record.
const LINE_BYTES: usize = 8192;
static TRACE: OnceLock<Option<Trace>> = OnceLock::new();

struct Line {
    bytes: [u8; LINE_BYTES],
    len: usize,
    truncated: bool,
}

impl Line {
    fn new() -> Self {
        Self {
            bytes: [0; LINE_BYTES],
            len: 0,
            truncated: false,
        }
    }
}

impl fmt::Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let remaining = LINE_BYTES - self.len;
        let mut count = text.len().min(remaining);
        while !text.is_char_boundary(count) {
            count -= 1;
        }
        self.bytes[self.len..self.len + count].copy_from_slice(&text.as_bytes()[..count]);
        self.len += count;
        self.truncated |= count != text.len();
        Ok(())
    }
}

// Inline storage keeps the hook producer allocation-free.
#[allow(clippy::large_enum_variant)]
enum Work {
    Line(Line),
    Flush(SyncSender<()>),
}

struct Buffer {
    sender: SyncSender<Work>,
    dropped: Arc<AtomicU64>,
}

impl Buffer {
    fn new(capacity: usize) -> (Self, Receiver<Work>) {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        (
            Self {
                sender,
                dropped: Arc::new(AtomicU64::new(0)),
            },
            receiver,
        )
    }

    fn push(&self, line: Line) {
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) =
            self.sender.try_send(Work::Line(line))
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Trace {
    start: Instant,
    buffer: Buffer,
}

fn enabled(value: Option<&std::ffi::OsStr>) -> bool {
    value == Some(std::ffi::OsStr::new("1"))
}

/// Initialize once from the daemon's environment and selected profile.
///
/// # Errors
/// Returns a file or thread creation error when tracing was requested.
pub fn init(profile: &Path) -> io::Result<()> {
    if TRACE.get().is_some() {
        return Ok(());
    }
    let trace = start(
        profile,
        std::env::var_os("CLIPMONGER_TRACE_RIGHT_HOLD").as_deref(),
    )?;
    let _ = TRACE.set(trace);
    Ok(())
}

fn start(profile: &Path, value: Option<&std::ffi::OsStr>) -> io::Result<Option<Trace>> {
    if !enabled(value) {
        return Ok(None);
    }
    let folder = profile.join("logs");
    std::fs::create_dir_all(&folder)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("right-hold-trace.log"))?;
    let start = Instant::now();
    writeln!(
        file,
        "0us event=trace_start pid={} capacity={CAPACITY} line_bytes={LINE_BYTES}",
        std::process::id()
    )?;
    let (buffer, receiver) = Buffer::new(CAPACITY);
    let dropped = Arc::clone(&buffer.dropped);
    std::thread::Builder::new()
        .name("right-hold-trace".into())
        .spawn(move || drain(file, &receiver, &dropped, start))?;
    Ok(Some(Trace { start, buffer }))
}

fn drain(mut file: impl Write, receiver: &Receiver<Work>, dropped: &AtomicU64, start: Instant) {
    let mut reported = 0;
    loop {
        let work = receiver.recv_timeout(Duration::from_millis(100));
        let total = dropped.load(Ordering::Relaxed);
        if total != reported {
            let _ = writeln!(
                file,
                "{}us event=dropped count={} total={total}",
                start.elapsed().as_micros(),
                total - reported
            );
            reported = total;
        }
        match work {
            Ok(Work::Line(line)) => {
                let _ = file.write_all(&line.bytes[..line.len]);
                if line.truncated {
                    let _ = file.write_all(b" truncated=true");
                }
                let _ = file.write_all(b"\n");
            }
            Ok(Work::Flush(done)) => {
                let _ = file.flush();
                let _ = done.send(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

pub(super) fn active() -> bool {
    TRACE.get().is_some_and(Option::is_some)
}

pub(super) fn record(args: fmt::Arguments<'_>) {
    if let Some(Some(trace)) = TRACE.get() {
        let mut line = Line::new();
        let _ = write!(line, "{}us ", trace.start.elapsed().as_micros());
        let _ = line.write_fmt(args);
        trace.buffer.push(line);
    }
}

/// Drain queued diagnostics after joining the hook; never called by its callback.
pub fn flush() {
    if let Some(Some(trace)) = TRACE.get() {
        let (done, wait) = mpsc::sync_channel(0);
        if trace.buffer.sender.send(Work::Flush(done)).is_ok() {
            let _ = wait.recv();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_is_off_without_the_environment_variable() {
        assert!(start(Path::new("unused-disabled-trace-profile"), None)
            .unwrap()
            .is_none());
        assert!(!enabled(None));
        for value in ["", "0", "true", "01", "1 "] {
            assert!(!enabled(Some(std::ffi::OsStr::new(value))));
        }
        assert!(enabled(Some(std::ffi::OsStr::new("1"))));
    }

    #[test]
    fn full_buffer_counts_drops_without_waiting() {
        let (buffer, receiver) = Buffer::new(1);
        buffer.push(Line::new());
        buffer.push(Line::new());
        buffer.push(Line::new());
        assert_eq!(buffer.dropped.load(Ordering::Relaxed), 2);
        assert!(matches!(receiver.try_recv(), Ok(Work::Line(_))));
        buffer.push(Line::new());
        assert_eq!(buffer.dropped.load(Ordering::Relaxed), 2);
        assert!(matches!(receiver.try_recv(), Ok(Work::Line(_))));
    }

    #[test]
    fn writer_logs_drops_even_without_another_record() {
        let (buffer, receiver) = Buffer::new(1);
        buffer.push(Line::new());
        buffer.push(Line::new());
        let dropped = Arc::clone(&buffer.dropped);
        drop(buffer);
        let mut output = Vec::new();
        drain(&mut output, &receiver, &dropped, Instant::now());
        let output = String::from_utf8(output).unwrap();
        assert!(
            output.contains("us event=dropped count=1 total=1\n"),
            "{output}"
        );
    }

    #[test]
    fn records_are_bounded_and_keep_utf8_boundaries() {
        let mut line = Line::new();
        let _ = write!(line, "{}é", "x".repeat(LINE_BYTES - 1));
        assert_eq!(line.len, LINE_BYTES - 1);
        assert!(line.truncated);
        assert!(std::str::from_utf8(&line.bytes[..line.len]).is_ok());
    }
}
