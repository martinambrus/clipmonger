//! Keep one data-control offer alive for every format of a capture.
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use clipmonger_platform::traits::CaptureSnapshot;
use clipmonger_platform::types::PASSWORD_HINT;
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, Error, FormatOffer, Result};

struct Request {
    mime: String,
    limit: u64,
    deadline: std::time::Instant,
    reply: Sender<Result<Vec<u8>>>,
}

struct OfferReader {
    requests: Option<Sender<Request>>,
    worker: Option<JoinHandle<()>>,
}

impl OfferReader {
    fn read(&self, mime: &str, limit: u64, timeout: std::time::Duration) -> Result<Vec<u8>> {
        let deadline = std::time::Instant::now() + timeout;
        let (reply, result) = mpsc::channel();
        self.requests
            .as_ref()
            .ok_or_else(unavailable)?
            .send(Request {
                mime: mime.into(),
                limit,
                deadline,
                reply,
            })
            .map_err(|_| unavailable())?;
        crate::read_deadline::receive(&result, deadline)
    }
}

impl Drop for OfferReader {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            // Healthy workers need a moment to notice the closed request channel
            // and release their connection. A stalled protocol call must not
            // hold capture cleanup beyond this short grace period.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
            while !worker.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if worker.is_finished() {
                let _ = worker.join();
            } else {
                ABANDONED.park(worker);
            }
        }
    }
}

fn unavailable() -> Error {
    Error::Unavailable("wayland capture offer unavailable".into())
}

/// Offer workers still blocked when their reader was dropped.
static ABANDONED: crate::read_deadline::Abandoned = crate::read_deadline::Abandoned::new();

pub(crate) fn snapshot(event: &CaptureEvent) -> Result<CaptureSnapshot> {
    ABANDONED.admit()?;
    let deadline = std::time::Instant::now() + crate::read_deadline::READ_TIMEOUT;
    let (ready, mimes) = mpsc::channel();
    let (requests, receiver) = mpsc::channel();
    let primary = event.origin == CaptureOrigin::Primary;
    let worker = std::thread::Builder::new()
        .name("capture-offer".into())
        .spawn(move || {
            if serve(primary, &ready, receiver).is_err() {
                let _ = ready.send(Err(unavailable()));
            }
        })
        .map_err(|_| unavailable())?;
    let reader = OfferReader {
        requests: Some(requests),
        worker: Some(worker),
    };
    let mimes = crate::read_deadline::receive(&mimes, deadline)?;
    let mut event = event.clone();
    event.sensitive |= mimes.iter().any(|mime| mime == PASSWORD_HINT);
    event.selection_indicator = None;
    event.offers = mimes
        .into_iter()
        .map(|mime| FormatOffer {
            mime,
            bytes_hint: None,
        })
        .collect();
    Ok(CaptureSnapshot::new(event, move |mime, limit| {
        reader.read(mime, limit, crate::read_deadline::READ_TIMEOUT)
    }))
}

fn serve(
    primary: bool,
    ready: &Sender<Result<Vec<String>>>,
    requests: Receiver<Request>,
) -> Result<()> {
    use wl_clipboard_rs::watch::{ClipboardEvent, ClipboardType, Watcher};
    let selection = if primary {
        ClipboardType::Primary
    } else {
        ClipboardType::Regular
    };
    let mut watcher = Watcher::new(selection, wl_clipboard_rs::paste::Seat::Unspecified)
        .map_err(|_| unavailable())?;
    let Some(ClipboardEvent::Changed {
        mime_types,
        mut offer,
        ..
    }) = watcher.next_event().map_err(|_| unavailable())?
    else {
        return Err(Error::CaptureChanged);
    };
    ready.send(Ok(mime_types)).map_err(|_| unavailable())?;
    serve_reads(requests, |mime, limit, deadline| {
        let input = offer.receive(mime).map_err(|_| unavailable())?;
        crate::read_deadline::read_pipe(input, limit, deadline)
    });
    Ok(())
}

fn serve_reads(
    requests: Receiver<Request>,
    mut read: impl FnMut(&str, u64, std::time::Instant) -> Result<Vec<u8>>,
) {
    for request in requests {
        let _ = request
            .reply
            .send(read(&request.mime, request.limit, request.deadline));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_deadline::READ_TIMEOUT;

    #[test]
    fn dropping_a_healthy_offer_worker_waits_for_connection_cleanup() {
        let (requests, receiver) = mpsc::channel::<Request>();
        let cleaned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cleaned = std::sync::Arc::clone(&cleaned);
        let worker = std::thread::spawn(move || {
            assert!(receiver.recv().is_err());
            // Model a watcher releasing its connection after the request loop exits.
            std::thread::sleep(std::time::Duration::from_millis(1));
            worker_cleaned.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let reader = OfferReader {
            requests: Some(requests),
            worker: Some(worker),
        };
        drop(reader);
        assert!(cleaned.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn dropping_a_stuck_offer_worker_does_not_wait_for_it() {
        let (release, blocked) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let _ = blocked.recv();
        });
        let reader = OfferReader {
            requests: None,
            worker: Some(worker),
        };
        let (done, result) = mpsc::channel();
        let dropping = std::thread::spawn(move || {
            drop(reader);
            done.send(()).unwrap();
        });
        let finished = result
            .recv_timeout(std::time::Duration::from_millis(2500))
            .is_ok();
        drop(release);
        dropping.join().unwrap();
        assert!(
            finished,
            "dropping a snapshot must not join an unresponsive worker"
        );
    }

    #[test]
    fn offer_read_uses_its_own_deadline_when_the_worker_is_blocked() {
        use std::time::{Duration, Instant};

        let (requests, receiver) = mpsc::channel::<Request>();
        let (release, blocked) = mpsc::channel::<()>();
        let (started, ready) = mpsc::channel();
        let (exited, exit) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let request = receiver.recv().unwrap();
            started.send(request.deadline).unwrap();
            blocked.recv().unwrap();
            exited
                .send(request.reply.send(Ok(b"late bytes".to_vec())).is_err())
                .unwrap();
        });
        let reader = OfferReader {
            requests: Some(requests),
            worker: Some(worker),
        };
        let (done, result) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            let outcome = reader.read("text/plain", 64, Duration::from_millis(30));
            drop(reader);
            done.send(outcome).unwrap();
        });
        let deadline = ready.recv_timeout(Duration::from_millis(2500)).unwrap();
        let outcome = result.recv_timeout(Duration::from_millis(2500));
        let returned = Instant::now();
        let still_blocked = exit.try_recv().is_err();
        release.send(()).unwrap();
        caller.join().unwrap();
        assert!(
            exit.recv_timeout(Duration::from_millis(2500)).unwrap(),
            "late reply must be discarded"
        );
        assert!(
            still_blocked,
            "snapshot cleanup must detach the blocked worker"
        );
        assert!(matches!(outcome, Ok(Err(Error::Timeout(_)))), "{outcome:?}");
        assert!(returned >= deadline);
    }

    #[test]
    fn retained_offer_requests_preserve_each_format_and_its_limit() {
        let (requests, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            serve_reads(receiver, |mime, limit, _| {
                let bytes: &[u8] = match mime {
                    "text/plain" => b"copy A",
                    "text/html" => b"<b>copy A</b>",
                    _ => return Err(unavailable()),
                };
                crate::transfer::read_bounded(bytes, limit)
            });
        });
        let reader = OfferReader {
            requests: Some(requests),
            worker: Some(worker),
        };
        assert_eq!(
            reader.read("text/plain", 64, READ_TIMEOUT).unwrap(),
            b"copy A"
        );
        assert_eq!(
            reader.read("text/html", 64, READ_TIMEOUT).unwrap(),
            b"<b>copy A</b>"
        );
        assert!(matches!(
            reader.read("text/html", 6, READ_TIMEOUT),
            Err(Error::ReadLimit(_))
        ));
        assert!(matches!(
            reader.read("application/missing", 64, READ_TIMEOUT),
            Err(Error::Unavailable(_))
        ));
    }

    #[test]
    fn snapshots_are_refused_while_too_many_offer_workers_are_blocked() {
        use std::time::{Duration, Instant};

        let (release, blocked) = mpsc::channel::<()>();
        let blocked = std::sync::Arc::new(std::sync::Mutex::new(blocked));
        for _ in 0..4 {
            let blocked = std::sync::Arc::clone(&blocked);
            let worker = std::thread::spawn(move || {
                let _ = blocked.lock().unwrap().recv();
            });
            drop(OfferReader {
                requests: None,
                worker: Some(worker),
            });
        }
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: Vec::new(),
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let attempt = || {
            snapshot(&event)
                .map(drop)
                .map_err(|error| error.to_string())
        };
        let refused = attempt();
        drop(release);
        assert!(
            matches!(&refused, Err(why) if why.contains("too many")),
            "{refused:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(&attempt(), Err(why) if why.contains("too many")) {
            assert!(Instant::now() < deadline, "no place was freed");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
