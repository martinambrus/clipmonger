//! Deadlines shared by Wayland offer setup and clipboard pipe reads.
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clipmonger_platform::types::{Error, Result};

// Match X11's transfer deadline so an unresponsive source cannot stall capture.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// New workers are refused while this many are still blocked.
const MAX_ABANDONED: usize = 4;

/// Workers given up on inside a compositor round trip, which nothing can
/// interrupt, so their number is limited instead.
pub(crate) struct Abandoned(Mutex<Vec<JoinHandle<()>>>);

impl Abandoned {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn workers(&self) -> std::sync::MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether another worker may be started.
    pub(crate) fn admit(&self) -> Result<()> {
        let mut workers = self.workers();
        workers.retain(|worker| !worker.is_finished());
        if workers.len() < MAX_ABANDONED {
            Ok(())
        } else {
            Err(Error::Unavailable(
                "wayland compositor not answering: too many workers still waiting".into(),
            ))
        }
    }

    /// Count `worker`, which its caller no longer waits for, until it
    /// finishes.
    pub(crate) fn park(&self, worker: JoinHandle<()>) {
        self.workers().push(worker);
    }
}

static ABANDONED: Abandoned = Abandoned::new();

pub(crate) fn receive<T>(receiver: &Receiver<Result<T>>, deadline: Instant) -> Result<T> {
    receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => timeout(),
            std::sync::mpsc::RecvTimeoutError::Disconnected => {
                Error::Unavailable("wayland read worker unavailable".into())
            }
        })?
}

fn timeout() -> Error {
    Error::Timeout("wayland clipboard read deadline exceeded".into())
}

pub(crate) fn run<T: Send + 'static>(
    deadline_after: Duration,
    operation: impl FnOnce(Instant) -> Result<T> + Send + 'static,
) -> Result<T> {
    ABANDONED.admit()?;
    let deadline = Instant::now() + deadline_after;
    let (send, receive_result) = std::sync::mpsc::channel();
    // Setup can block inside the protocol library before a pipe is available.
    // Detaching here keeps that handshake within the caller's deadline too.
    let worker = std::thread::Builder::new()
        .name("wayland-read".into())
        .spawn(move || {
            let _ = send.send(operation(deadline));
        })
        .map_err(|error| Error::Unavailable(format!("wayland read worker: {error}")))?;
    let outcome = receive(&receive_result, deadline);
    if outcome.is_err() && !worker.is_finished() {
        ABANDONED.park(worker);
    }
    outcome
}

pub(crate) fn read_pipe(
    reader: impl Read + AsFd,
    max_bytes: u64,
    deadline: Instant,
) -> Result<Vec<u8>> {
    crate::transfer::read_bounded(
        DeadlineReader {
            reader,
            deadline,
            stop: None,
        },
        max_bytes,
    )
}

pub(crate) fn read_pipe_until_stopped(
    reader: impl Read + AsFd,
    max_bytes: u64,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<Vec<u8>> {
    crate::transfer::read_bounded(
        DeadlineReader {
            reader,
            deadline,
            stop: Some(stop),
        },
        max_bytes,
    )
}

struct DeadlineReader<'a, R> {
    reader: R,
    deadline: Instant,
    stop: Option<&'a AtomicBool>,
}

impl<R: Read + AsFd> Read for DeadlineReader<'_, R> {
    #[allow(unsafe_code)]
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            let remaining = self
                .deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::TimedOut))?;
            let millis = i32::try_from(remaining.as_millis().saturating_add(1)).unwrap_or(i32::MAX);
            // PRIMARY probes share the watcher thread, so shutdown must also
            // interrupt an idle source pipe before the full read deadline.
            let millis = if self.stop.is_some() {
                millis.min(20)
            } else {
                millis
            };
            let mut fd = libc::pollfd {
                fd: self.reader.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Safety: poll borrows one valid descriptor for this call. Only this
            // reader consumes the private receive pipe, so readiness cannot be
            // stolen by another reader before the subsequent read.
            let ready = unsafe { libc::poll(&raw mut fd, 1, millis) };
            if ready == 0 {
                continue;
            }
            if ready < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            match self.reader.read(out) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;

    #[test]
    fn run_detaches_a_blocked_operation_after_its_own_deadline() {
        let (release, blocked) = mpsc::channel::<()>();
        let (started, ready) = mpsc::channel();
        let (exited, exit) = mpsc::channel();
        let (done, result) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            let outcome = run(Duration::from_millis(30), move |deadline| {
                started.send(deadline).unwrap();
                blocked.recv().unwrap();
                exited.send(()).unwrap();
                Ok(b"late bytes".to_vec())
            });
            done.send(outcome).unwrap();
        });
        let deadline = ready.recv_timeout(Duration::from_millis(2500)).unwrap();
        let outcome = result.recv_timeout(Duration::from_millis(2500));
        let returned = Instant::now();
        let still_blocked = exit.try_recv().is_err();
        release.send(()).unwrap();
        caller.join().unwrap();
        exit.recv_timeout(Duration::from_millis(2500)).unwrap();
        assert!(
            still_blocked,
            "the operation must remain blocked until released"
        );
        assert!(matches!(outcome, Ok(Err(Error::Timeout(_)))), "{outcome:?}");
        assert!(returned >= deadline);
        assert_eq!(run(Duration::from_millis(2500), |_| Ok(42)).unwrap(), 42);
    }

    #[test]
    fn open_pipe_read_deadline_fails_even_after_partial_data() {
        for partial in [false, true] {
            let (reader, mut writer) = std::io::pipe().unwrap();
            if partial {
                writer.write_all(b"partial").unwrap();
            }
            let (done, result) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                done.send(read_pipe(
                    reader,
                    64,
                    Instant::now() + Duration::from_millis(30),
                ))
                .unwrap();
            });
            let outcome = result.recv_timeout(Duration::from_millis(2500));
            drop(writer);
            worker.join().unwrap();
            assert!(matches!(outcome, Ok(Err(Error::Timeout(_)))), "{outcome:?}");
        }
    }

    #[test]
    fn slow_drip_cannot_extend_the_pipe_deadline() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let deadline = Instant::now() + Duration::from_millis(40);
        let source = std::thread::spawn(move || {
            for _ in 0..100 {
                if writer.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let result = read_pipe(reader, 1000, deadline);
        assert!(matches!(result, Err(Error::Timeout(_))));
        assert!(deadline.elapsed() < Duration::from_millis(2500));
        source.join().unwrap();
    }

    #[test]
    fn handshake_deadline_does_not_wait_for_a_missing_reply() {
        let (ready, receiver) = mpsc::channel::<Result<()>>();
        let (done, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            done.send(receive(
                &receiver,
                Instant::now() + Duration::from_millis(30),
            ))
            .unwrap();
        });
        let outcome = result.recv_timeout(Duration::from_millis(2500));
        drop(ready);
        worker.join().unwrap();
        assert!(matches!(outcome, Ok(Err(Error::Timeout(_)))), "{outcome:?}");
    }

    #[test]
    fn pipe_deadline_keeps_eof_and_size_limit_results() {
        for (bytes, cap, too_large) in [
            (b"abcd".as_slice(), 4, false),
            (b"abcde".as_slice(), 4, true),
        ] {
            let (reader, mut writer) = std::io::pipe().unwrap();
            writer.write_all(bytes).unwrap();
            drop(writer);
            let result = read_pipe(reader, cap, Instant::now() + Duration::from_millis(2500));
            if too_large {
                assert!(matches!(result, Err(Error::ReadLimit(_))));
            } else {
                assert_eq!(result.unwrap(), bytes);
            }
        }
    }
}
