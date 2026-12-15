//! Keep one data-control offer alive for every format of a capture.
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use clipmonger_platform::traits::CaptureSnapshot;
use clipmonger_platform::types::PASSWORD_HINT;
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, Error, FormatOffer, Result};

struct Request {
    mime: String,
    limit: u64,
    reply: Sender<Result<Vec<u8>>>,
}

struct OfferReader {
    requests: Option<Sender<Request>>,
    worker: Option<JoinHandle<()>>,
}

impl OfferReader {
    fn read(&self, mime: &str, limit: u64) -> Result<Vec<u8>> {
        let (reply, result) = mpsc::channel();
        self.requests
            .as_ref()
            .ok_or_else(unavailable)?
            .send(Request {
                mime: mime.into(),
                limit,
                reply,
            })
            .map_err(|_| unavailable())?;
        result.recv().map_err(|_| unavailable())?
    }
}

impl Drop for OfferReader {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn unavailable() -> Error {
    Error::Unavailable("wayland capture offer unavailable".into())
}

pub(crate) fn snapshot(event: &CaptureEvent) -> Result<CaptureSnapshot> {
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
    let mimes = mimes.recv().map_err(|_| unavailable())??;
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
        reader.read(mime, limit)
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
    serve_reads(requests, |mime, limit| {
        let input = offer.receive(mime).map_err(|_| unavailable())?;
        crate::transfer::read_bounded(input, limit)
    });
    Ok(())
}

fn serve_reads(requests: Receiver<Request>, mut read: impl FnMut(&str, u64) -> Result<Vec<u8>>) {
    for request in requests {
        let _ = request.reply.send(read(&request.mime, request.limit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_use_the_retained_offer_even_after_the_selection_changes() {
        let (requests, receiver) = mpsc::channel();
        let current = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let changed = current.clone();
        let worker = std::thread::spawn(move || {
            let offer = b"copy A".to_vec();
            serve_reads(receiver, |_, limit| {
                changed.store(true, std::sync::atomic::Ordering::SeqCst);
                crate::transfer::read_bounded(offer.as_slice(), limit)
            });
        });
        let reader = OfferReader {
            requests: Some(requests),
            worker: Some(worker),
        };
        assert_eq!(reader.read("text/plain", 64).unwrap(), b"copy A");
        assert!(current.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(reader.read("text/html", 64).unwrap(), b"copy A");
        assert!(matches!(
            reader.read("text/plain", 2),
            Err(Error::ReadLimit(_))
        ));
    }
}
