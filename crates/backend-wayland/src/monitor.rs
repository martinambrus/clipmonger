//! Wayland clipboard monitor via `wl-clipboard-rs` watchers.
//!
//! A worker thread owns each `watch::Watcher` (blocking `next_event`,
//! stopped via `CancelHandle`); `poll` only drains the shared queue, like
//! the `backend-x11` monitor. `Changed` becomes a [`CaptureEvent`];
//! a `Cleared` clipboard becomes [`CaptureEvent::emptied`]. Primary
//! selection is captured only when both `primary` and `capture_primary`
//! are set, and primary bursts coalesce through [`PrimaryDebouncer`]
//! (W-F6: 500 ms quiet, min length 3).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clipmonger_platform::traits::ClipboardMonitor;
use clipmonger_platform::types::{
    Affinity, CaptureEvent, CaptureOrigin, Error, FormatOffer, Result, SubscribeKind,
};

use crate::primary::PrimaryDebouncer;

/// Password-hint MIME marking a capture sensitive (never stored).
use clipmonger_platform::types::PASSWORD_HINT;
/// Preferred MIME probed to measure a primary offer's length.
const TEXT_MIME: &str = "text/plain";

/// How long teardown waits for the watcher workers before leaving them behind.
const JOIN_GRACE: Duration = Duration::from_secs(1);
/// Connects are refused while this many earlier workers are still stuck.
const MAX_STUCK: usize = 4;

/// Workers that outlived their monitor inside a compositor round trip, which
/// nothing can interrupt. Each sees its stop flag and exits if it ever wakes.
static STUCK: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

fn stuck_workers() -> std::sync::MutexGuard<'static, Vec<JoinHandle<()>>> {
    STUCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Join the workers that finish within [`JOIN_GRACE`] and keep the rest.
fn join_or_park(workers: Vec<JoinHandle<()>>) {
    let deadline = Instant::now() + JOIN_GRACE;
    while workers.iter().any(|worker| !worker.is_finished()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    for worker in workers {
        if worker.is_finished() {
            let _ = worker.join();
        } else {
            stuck_workers().push(worker);
        }
    }
}

/// Monitor subscription options (frozen API: exactly these fields).
#[derive(Debug, Clone, Copy)]
pub struct WlMonitorOpts {
    /// Subscribe to the primary selection (paired with `capture_primary`).
    pub primary: bool,
    /// Quiet period before one coalesced primary event (ms).
    pub debounce_ms: u64,
    /// Minimum primary byte length accepted.
    pub min_len: u64,
    /// Emit primary-selection events (default off).
    pub capture_primary: bool,
}

/// Pending primary offer coalesced poll-side until the quiet period ends.
#[derive(Debug, Clone)]
struct PendingPrimary {
    initial: bool,
    mimes: Vec<String>,
    sensitive: bool,
}

#[derive(Default)]
struct MonitorShared {
    kinds: Vec<SubscribeKind>,
    queue: Vec<CaptureEvent>,
    pending_primary: Option<PendingPrimary>,
    debouncer: PrimaryDebouncer,
    min_len: u64,
    cancels: Vec<wl_clipboard_rs::watch::CancelHandle>,
}

/// Wayland clipboard monitor.
pub struct WlMonitor {
    shared: Arc<Mutex<MonitorShared>>,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl WlMonitor {
    /// Connect to the compositor (`$WAYLAND_DISPLAY`) and start the watcher
    /// worker(s). The regular watcher must come up within 5 s or this
    /// returns [`Error::Unavailable`]; a failed primary watcher only
    /// disables primary events.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] without a Wayland session or a
    /// data-control protocol, or while too many earlier watchers are still
    /// stuck on a silent compositor.
    pub fn connect(opts: WlMonitorOpts) -> Result<Self> {
        let WlMonitorOpts {
            primary,
            debounce_ms,
            min_len,
            capture_primary,
        } = opts;
        {
            let mut stuck = stuck_workers();
            stuck.retain(|worker| !worker.is_finished());
            if stuck.len() >= MAX_STUCK {
                return Err(Error::Unavailable(
                    "wayland monitor unavailable: compositor not answering".to_string(),
                ));
            }
        }
        let shared = Arc::new(Mutex::new(MonitorShared {
            debouncer: PrimaryDebouncer::new(debounce_ms, min_len),
            min_len,
            ..MonitorShared::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(Mutex::new(None::<Result<()>>));

        let worker_shared = Arc::clone(&shared);
        let worker_stop = Arc::clone(&stop);
        let worker_ready = Arc::clone(&ready);
        let regular = std::thread::spawn(move || {
            run_regular_watcher(&worker_shared, &worker_stop, &worker_ready);
        });

        // Bounded readiness wait: the worker reports its `Watcher::new`
        // outcome; 5 s without a compositor answer is Unavailable.
        let deadline = Instant::now() + Duration::from_secs(5);
        let outcome = loop {
            let done = ready
                .lock()
                .is_ok_and(|slot| slot.as_ref().is_some_and(Result::is_ok));
            if done {
                break true;
            }
            let failed = ready.lock().is_ok_and(|slot| slot.is_some());
            if failed || Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if !outcome {
            stop.store(true, Ordering::Relaxed);
            cancel_all(&shared);
            join_or_park(vec![regular]);
            return Err(Error::Unavailable(
                "wayland monitor unavailable: no data-control session".to_string(),
            ));
        }

        let mut monitor = Self {
            shared,
            stop,
            workers: vec![regular],
        };

        if primary && capture_primary {
            let worker_shared = Arc::clone(&monitor.shared);
            let worker_stop = Arc::clone(&monitor.stop);
            monitor.workers.push(std::thread::spawn(move || {
                run_primary_watcher(&worker_shared, &worker_stop);
            }));
        }
        Ok(monitor)
    }
}

impl Drop for WlMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        cancel_all(&self.shared);
        join_or_park(std::mem::take(&mut self.workers));
    }
}

/// Unblock every watcher loop via its cancel handle (best-effort).
fn cancel_all(shared: &Arc<Mutex<MonitorShared>>) {
    let guard = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for cancel in &guard.cancels {
        cancel.cancel();
    }
}

impl ClipboardMonitor for WlMonitor {
    const AFFINITY: Affinity = Affinity::Worker;

    fn subscribe(&mut self, kinds: &[SubscribeKind]) -> Result<()> {
        let mut shared = self
            .shared
            .lock()
            .map_err(|e| Error::Io(format!("monitor state lock failed: {e}")))?;
        shared.kinds = kinds.to_vec();
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<CaptureEvent>> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let (mut shared, poisoned) = match self.shared.lock() {
                    Ok(shared) => (shared, false),
                    Err(error) => (error.into_inner(), true),
                };
                let mut out = std::mem::take(&mut shared.queue);
                let fire = !poisoned
                    && shared.pending_primary.is_some()
                    && shared.debouncer.poll(now_ms()).is_some();
                if fire {
                    if let Some(pending) = shared.pending_primary.take() {
                        out.push(CaptureEvent {
                            ignored_app: false,
                            source_apps: Vec::new(),
                            native_sequence: None,
                            initial: pending.initial,
                            selection_indicator: None,
                            offers: pending
                                .mimes
                                .iter()
                                .map(|mime| FormatOffer {
                                    mime: mime.clone(),
                                    bytes_hint: None,
                                })
                                .collect(),
                            origin: CaptureOrigin::Primary,
                            sensitive: pending.sensitive,
                        });
                    }
                }
                if !out.is_empty() {
                    return Ok(out);
                }
                let regular_dead = self.workers.first().is_none_or(JoinHandle::is_finished);
                if poisoned || regular_dead {
                    return Err(Error::Unavailable(
                        "wayland monitor worker exited".to_string(),
                    ));
                }
            }
            if Instant::now() >= deadline {
                return Ok(Vec::new());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn is_sensitive(mimes: &[String]) -> bool {
    mimes.iter().any(|mime| mime == PASSWORD_HINT)
}

fn wants(shared: &Arc<Mutex<MonitorShared>>, kind: SubscribeKind) -> bool {
    // No subscription yet means "everything" (matches the harness, which
    // polls without subscribing); an explicit list gates the kinds.
    shared.lock().map_or(true, |guard| {
        guard.kinds.is_empty() || guard.kinds.contains(&kind)
    })
}

/// Regular-clipboard watcher loop: `Changed` pushes an event, `Cleared`
/// pushes nothing.
fn run_regular_watcher(
    shared: &Arc<Mutex<MonitorShared>>,
    stop: &Arc<AtomicBool>,
    ready: &Arc<Mutex<Option<Result<()>>>>,
) {
    let mut watcher = match wl_clipboard_rs::watch::Watcher::new(
        wl_clipboard_rs::watch::ClipboardType::Regular,
        wl_clipboard_rs::paste::Seat::Unspecified,
    ) {
        Ok(watcher) => {
            if let Ok(mut guard) = shared.lock() {
                guard.cancels.push(watcher.cancel_handle());
            }
            if let Ok(mut slot) = ready.lock() {
                *slot = Some(Ok(()));
            }
            watcher
        }
        Err(e) => {
            if let Ok(mut slot) = ready.lock() {
                *slot = Some(Err(Error::Unavailable(format!("watcher: {e}"))));
            }
            return;
        }
    };
    watch_selection_events(stop, |initial| {
        let Ok(Some(event)) = watcher.next_event() else {
            return false;
        };
        match event {
            wl_clipboard_rs::watch::ClipboardEvent::Changed {
                clipboard,
                mime_types,
                ..
            } => {
                if clipboard == wl_clipboard_rs::paste::ClipboardType::Regular {
                    regular_selection(shared, initial, Some(mime_types));
                }
            }
            wl_clipboard_rs::watch::ClipboardEvent::Cleared { .. } => {
                regular_selection(shared, initial, None);
            }
        }
        true
    });
}

fn watch_selection_events(stop: &AtomicBool, mut observe_next: impl FnMut(&mut bool) -> bool) {
    let mut initial = true;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if !observe_next(&mut initial) {
            break;
        }
    }
}

fn regular_selection(
    shared: &Arc<Mutex<MonitorShared>>,
    initial: &mut bool,
    mimes: Option<Vec<String>>,
) {
    // An empty startup selection also consumes the snapshot marker.
    let initial = std::mem::replace(initial, false);
    if !wants(shared, SubscribeKind::Clipboard) {
        return;
    }
    let Some(mimes) = mimes else {
        if let (false, Ok(mut guard)) = (initial, shared.lock()) {
            guard.queue.push(CaptureEvent::emptied());
        }
        return;
    };
    let event = CaptureEvent {
        ignored_app: false,
        source_apps: Vec::new(),
        native_sequence: None,
        initial,
        selection_indicator: None,
        sensitive: is_sensitive(&mimes),
        offers: mimes
            .into_iter()
            .map(|mime| FormatOffer {
                mime,
                bytes_hint: None,
            })
            .collect(),
        origin: CaptureOrigin::Clipboard,
    };
    if let Ok(mut guard) = shared.lock() {
        guard.queue.push(event);
    }
}

/// Primary-selection watcher loop: measures each offer, drops short ones,
/// and coalesces bursts poll-side through the shared debouncer. A missing
/// primary protocol only disables primary events.
fn run_primary_watcher(shared: &Arc<Mutex<MonitorShared>>, stop: &Arc<AtomicBool>) {
    let mut watcher = match wl_clipboard_rs::watch::Watcher::new(
        wl_clipboard_rs::watch::ClipboardType::Primary,
        wl_clipboard_rs::paste::Seat::Unspecified,
    ) {
        Ok(watcher) => {
            if let Ok(mut guard) = shared.lock() {
                guard.cancels.push(watcher.cancel_handle());
            }
            watcher
        }
        Err(_) => return,
    };
    watch_selection_events(stop, |initial| {
        let Ok(Some(event)) = watcher.next_event() else {
            return false;
        };
        let offer = match event {
            wl_clipboard_rs::watch::ClipboardEvent::Changed {
                clipboard,
                mime_types,
                mut offer,
            } => Some(PrimaryOffer {
                clipboard,
                mime_types,
                receive: move |mime: &str| offer.receive(mime).ok(),
            }),
            wl_clipboard_rs::watch::ClipboardEvent::Cleared { .. } => None,
        };
        primary_watcher_offer(
            shared,
            initial,
            offer,
            stop,
            crate::read_deadline::READ_TIMEOUT,
            |message| eprintln!("{message}"),
        );
        true
    });
}

struct PrimaryOffer<F> {
    clipboard: wl_clipboard_rs::paste::ClipboardType,
    mime_types: Vec<String>,
    receive: F,
}

fn primary_watcher_offer<R: std::io::Read + std::os::fd::AsFd>(
    shared: &Arc<Mutex<MonitorShared>>,
    initial: &mut bool,
    offer: Option<PrimaryOffer<impl FnMut(&str) -> Option<R>>>,
    stop: &AtomicBool,
    deadline_after: Duration,
    log: impl FnMut(&str),
) {
    primary_selection(shared, initial, || {
        let mut offer = offer?;
        if offer.clipboard != wl_clipboard_rs::paste::ClipboardType::Primary
            || !wants(shared, SubscribeKind::Primary)
        {
            return None;
        }
        // Keep the retained offer alive until its pipe has been probed.
        primary_offer(
            offer.mime_types,
            deadline_after,
            stop,
            |mime| (offer.receive)(mime),
            log,
        )
    });
}

fn primary_offer<R: std::io::Read + std::os::fd::AsFd>(
    mime_types: Vec<String>,
    timeout: Duration,
    stop: &AtomicBool,
    receive: impl FnOnce(&str) -> Option<R>,
    log: impl FnMut(&str),
) -> Option<(Vec<String>, u64)> {
    let probe_mime = mime_types
        .iter()
        .find(|mime| mime.as_str() == TEXT_MIME)
        .or_else(|| mime_types.iter().find(|mime| mime.contains("text/plain")))
        .or_else(|| mime_types.first())?;
    let deadline = Instant::now() + timeout;
    let reader = receive(probe_mime)?;
    let len = probe_primary(reader, deadline, stop, log)?;
    Some((mime_types, len))
}

fn primary_selection(
    shared: &Arc<Mutex<MonitorShared>>,
    initial: &mut bool,
    observation: impl FnOnce() -> Option<(Vec<String>, u64)>,
) {
    let initial_observation = std::mem::replace(initial, false);
    // A new selection replaces the pending one even when it yields nothing,
    // and the pending one must not fire while this one is being probed.
    if let Ok(mut guard) = shared.lock() {
        guard.pending_primary = None;
    }
    let Some((mime_types, len)) = observation() else {
        return;
    };
    let sensitive = is_sensitive(&mime_types);
    if let Ok(mut guard) = shared.lock() {
        if len < guard.min_len {
            return;
        }
        if guard.debouncer.offer(len, now_ms()) {
            guard.queue.push(CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: initial_observation,
                selection_indicator: None,
                offers: mime_types
                    .iter()
                    .map(|mime| FormatOffer {
                        mime: mime.clone(),
                        bytes_hint: None,
                    })
                    .collect(),
                origin: CaptureOrigin::Primary,
                sensitive,
            });
        } else {
            guard.pending_primary = Some(PendingPrimary {
                initial: initial_observation,
                mimes: mime_types,
                sensitive,
            });
        }
    }
}

fn probe_primary(
    reader: impl std::io::Read + std::os::fd::AsFd,
    deadline: Instant,
    stop: &AtomicBool,
    mut log: impl FnMut(&str),
) -> Option<u64> {
    const CAP: u64 = 64 << 10;
    match crate::read_deadline::read_pipe_until_stopped(reader, CAP, deadline, stop) {
        Ok(bytes) => Some(bytes.len() as u64),
        // The probe only measures length; reaching its cap still proves the
        // selection is long enough without retaining the rest of the payload.
        Err(Error::ReadLimit(_)) => Some(CAP + 1),
        Err(Error::Timeout(_)) => {
            if !stop.load(Ordering::Relaxed) {
                log("wayland PRIMARY selection read deadline exceeded");
            }
            None
        }
        Err(_) => None,
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn primary_probe_open_pipe_expires_once_without_emitting_a_selection() {
        use std::io::Write;
        for partial in [false, true] {
            let (reader, mut writer) = std::io::pipe().unwrap();
            if partial {
                writer.write_all(b"partial selection").unwrap();
            }
            let (done, result) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let shared = Arc::new(Mutex::new(MonitorShared::default()));
                let mut logs = Vec::new();
                primary_selection(&shared, &mut true, || {
                    let len = probe_primary(
                        reader,
                        Instant::now() + Duration::from_millis(30),
                        &AtomicBool::new(false),
                        |message| logs.push(message.to_string()),
                    )?;
                    Some((vec![TEXT_MIME.into()], len))
                });
                let guard = shared.lock().unwrap();
                done.send((guard.queue.len(), guard.pending_primary.is_some(), logs))
                    .unwrap();
            });
            let outcome = result.recv_timeout(Duration::from_millis(2500));
            drop(writer);
            worker.join().unwrap();
            let (queued, pending, logs) = outcome.expect("PRIMARY probe must respect its deadline");
            assert_eq!(queued, 0);
            assert!(!pending);
            assert_eq!(logs.len(), 1);
            assert!(logs[0].contains("deadline"));
        }
    }

    #[test]
    fn primary_watcher_offer_never_receives_an_unwanted_selection() {
        use wl_clipboard_rs::paste::ClipboardType;
        for (kinds, clipboard) in [
            (vec![SubscribeKind::Clipboard], ClipboardType::Primary),
            (Vec::new(), ClipboardType::Regular),
        ] {
            let shared = Arc::new(Mutex::new(MonitorShared {
                kinds,
                ..MonitorShared::default()
            }));
            let mut initial = true;
            primary_watcher_offer(
                &shared,
                &mut initial,
                Some(PrimaryOffer {
                    clipboard,
                    mime_types: vec![TEXT_MIME.into()],
                    receive: |_: &str| -> Option<std::io::PipeReader> {
                        panic!("an unwanted selection must not be received")
                    },
                }),
                &AtomicBool::new(false),
                crate::read_deadline::READ_TIMEOUT,
                |message| panic!("unexpected log: {message}"),
            );
            assert!(!initial);
            let guard = shared.lock().unwrap();
            assert!(guard.pending_primary.is_none());
            assert_eq!(guard.queue.len(), 0);
        }
    }

    #[test]
    fn primary_watcher_offer_uses_read_timeout_then_accepts_the_next_selection() {
        use std::io::Write;
        for partial in [false, true] {
            let (reader, mut writer) = std::io::pipe().unwrap();
            if partial {
                writer.write_all(b"partial selection").unwrap();
            }
            let (next_reader, mut next_writer) = std::io::pipe().unwrap();
            next_writer.write_all(b"next selection").unwrap();
            drop(next_writer);
            let (done, result) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let shared = Arc::new(Mutex::new(MonitorShared {
                    min_len: 3,
                    debouncer: PrimaryDebouncer::new(0, 3),
                    ..MonitorShared::default()
                }));
                let stop = AtomicBool::new(false);
                let mut sources = [reader, next_reader].into_iter();
                let mut logs = Vec::new();
                watch_selection_events(&stop, |initial| {
                    let Some(reader) = sources.next() else {
                        return false;
                    };
                    let started = Instant::now();
                    let mut reader = Some(reader);
                    primary_watcher_offer(
                        &shared,
                        initial,
                        Some(PrimaryOffer {
                            clipboard: wl_clipboard_rs::paste::ClipboardType::Primary,
                            mime_types: vec!["application/unused".into(), TEXT_MIME.into()],
                            receive: |mime: &str| {
                                assert_eq!(mime, TEXT_MIME);
                                reader.take()
                            },
                        }),
                        &stop,
                        crate::read_deadline::READ_TIMEOUT,
                        |message| logs.push(message.to_string()),
                    );
                    if sources.len() == 1 {
                        assert!(
                            started.elapsed() >= crate::read_deadline::READ_TIMEOUT,
                            "the watcher must use the production read deadline"
                        );
                    }
                    let guard = shared.lock().unwrap();
                    assert!(guard.pending_primary.is_none());
                    if sources.len() == 1 {
                        assert!(guard.queue.is_empty(), "timed out offers must be discarded");
                    }
                    true
                });
                let events = shared.lock().unwrap().queue.clone();
                done.send((events, logs)).unwrap();
            });
            let outcome = result
                .recv_timeout(crate::read_deadline::READ_TIMEOUT + Duration::from_millis(2500));
            drop(writer);
            worker.join().unwrap();
            let (events, logs) = outcome.expect("watcher must move past an open-pipe source");
            assert_eq!(logs.len(), 1);
            assert!(logs[0].contains("deadline"));
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].origin, CaptureOrigin::Primary);
            assert!(!events[0].initial, "the timed out offer consumed startup");
            assert_eq!(events[0].offers[1].mime, TEXT_MIME);
        }
    }

    #[test]
    fn monitor_drop_interrupts_an_open_primary_probe() {
        let (reader, writer) = std::io::pipe().unwrap();
        let shared = Arc::new(Mutex::new(MonitorShared::default()));
        let worker_shared = Arc::clone(&shared);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let (started, ready) = mpsc::channel();
        let (probe_done, probe_result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut reader = Some(reader);
            let mut logs = Vec::new();
            watch_selection_events(&worker_stop, |initial| {
                let Some(reader) = reader.take() else {
                    return false;
                };
                let mut probe_reader = Some(reader);
                primary_watcher_offer(
                    &worker_shared,
                    initial,
                    Some(PrimaryOffer {
                        clipboard: wl_clipboard_rs::paste::ClipboardType::Primary,
                        mime_types: vec![TEXT_MIME.into()],
                        receive: |_: &str| {
                            started.send(()).unwrap();
                            probe_reader.take()
                        },
                    }),
                    &worker_stop,
                    crate::read_deadline::READ_TIMEOUT,
                    |message| logs.push(message.to_string()),
                );
                true
            });
            probe_done.send(logs).unwrap();
        });
        let monitor = WlMonitor {
            shared: Arc::clone(&shared),
            stop,
            workers: vec![worker],
        };
        ready.recv_timeout(Duration::from_millis(2500)).unwrap();
        let (done, result) = mpsc::channel();
        let dropping = std::thread::spawn(move || {
            drop(monitor);
            done.send(()).unwrap();
        });
        let finished = result.recv_timeout(Duration::from_millis(2500)).is_ok();
        drop(writer);
        dropping.join().unwrap();
        assert!(finished, "monitor cleanup must interrupt the PRIMARY probe");
        let logs = probe_result
            .recv_timeout(Duration::from_millis(2500))
            .unwrap();
        assert_eq!(logs.len(), 0, "shutdown must not log a source timeout");
        let guard = shared.lock().unwrap();
        assert_eq!(guard.queue.len(), 0);
        assert!(guard.pending_primary.is_none());
    }

    #[test]
    fn monitor_drop_leaves_a_stuck_worker_behind() {
        let (release, blocked) = mpsc::channel::<()>();
        let monitor = WlMonitor {
            shared: Arc::new(Mutex::new(MonitorShared::default())),
            stop: Arc::new(AtomicBool::new(false)),
            workers: vec![std::thread::spawn(move || {
                let _ = blocked.recv();
            })],
        };
        let (done, result) = mpsc::channel();
        let dropping = std::thread::spawn(move || {
            drop(monitor);
            done.send(()).unwrap();
        });
        let finished = result.recv_timeout(Duration::from_millis(2500)).is_ok();
        release.send(()).unwrap();
        dropping.join().unwrap();
        assert!(finished, "monitor cleanup must not wait for a stuck worker");
    }

    #[test]
    fn primary_probe_accepts_eof_and_large_selections() {
        use std::io::Write;
        for size in [3, 64 << 10, (64 << 10) + 1] {
            let (reader, mut writer) = std::io::pipe().unwrap();
            let source = std::thread::spawn(move || {
                writer.write_all(&vec![b'x'; size]).unwrap();
            });
            assert_eq!(
                probe_primary(
                    reader,
                    Instant::now() + Duration::from_millis(2500),
                    &AtomicBool::new(false),
                    |_| panic!("complete selection must not log a timeout"),
                ),
                Some(size as u64)
            );
            source.join().unwrap();
        }
    }

    #[test]
    fn startup_selection_is_initial_and_later_changes_are_not() {
        let shared = Arc::new(Mutex::new(MonitorShared {
            kinds: vec![SubscribeKind::Clipboard],
            ..MonitorShared::default()
        }));
        for empty in [false, true] {
            let mut initial = true;
            shared.lock().unwrap().queue.clear();
            regular_selection(
                &shared,
                &mut initial,
                (!empty).then(|| vec!["text/plain".into()]),
            );
            regular_selection(&shared, &mut initial, Some(vec!["text/html".into()]));
            let guard = shared.lock().unwrap();
            assert_eq!(guard.queue.len(), if empty { 1 } else { 2 });
            if !empty {
                assert!(guard.queue[0].initial);
            }
            let later = guard.queue.last().unwrap();
            assert!(!later.initial, "even an empty snapshot consumes startup");
            assert_eq!(later.origin, CaptureOrigin::Clipboard);
            assert_eq!(later.offers[0].mime, "text/html");
        }
    }

    #[test]
    fn a_cleared_selection_is_reported_except_at_startup() {
        let shared = Arc::new(Mutex::new(MonitorShared {
            kinds: vec![SubscribeKind::Clipboard],
            ..MonitorShared::default()
        }));
        let mut initial = true;
        regular_selection(&shared, &mut initial, None);
        assert_eq!(shared.lock().unwrap().queue, []);
        regular_selection(&shared, &mut initial, None);
        assert_eq!(shared.lock().unwrap().queue, [CaptureEvent::emptied()]);
        shared.lock().unwrap().queue.clear();
        shared.lock().unwrap().kinds = vec![SubscribeKind::Primary];
        regular_selection(&shared, &mut initial, None);
        assert_eq!(shared.lock().unwrap().queue, []);
    }

    #[test]
    fn regular_watcher_glue_marks_only_the_first_observation_initial() {
        for empty in [false, true] {
            let shared = Arc::new(Mutex::new(MonitorShared::default()));
            let mut observations = [
                (!empty).then(|| vec!["text/plain".into()]),
                Some(vec!["text/html".into()]),
            ]
            .into_iter();
            watch_selection_events(&AtomicBool::new(false), |initial| {
                let Some(mimes) = observations.next() else {
                    return false;
                };
                regular_selection(&shared, initial, mimes);
                true
            });
            let queue = &shared.lock().unwrap().queue;
            assert_eq!(queue.len(), if empty { 1 } else { 2 });
            if !empty {
                assert!(queue[0].initial, "watcher starts with a snapshot");
            }
            assert!(!queue.last().unwrap().initial, "later changes are copies");
        }
    }

    fn poll_primary(shared: &Arc<Mutex<MonitorShared>>) -> CaptureEvent {
        {
            let mut guard = shared.lock().unwrap();
            if guard.pending_primary.is_some() {
                // Expire the quiet period without depending on wall-clock timing.
                assert!(!guard.debouncer.offer(10, 0));
            }
        }
        let mut monitor = WlMonitor {
            shared: Arc::clone(shared),
            stop: Arc::new(AtomicBool::new(false)),
            workers: Vec::new(),
        };
        let events = monitor.poll(Duration::ZERO).unwrap();
        assert_eq!(events.len(), 1);
        let event = events.into_iter().next().unwrap();
        assert_eq!(event.origin, CaptureOrigin::Primary);
        assert_eq!(event.offers[0].mime, TEXT_MIME);
        event
    }

    #[test]
    fn primary_watcher_glue_preserves_initial_through_immediate_and_pending_events() {
        for debounce in [0, 500] {
            let shared = Arc::new(Mutex::new(MonitorShared {
                min_len: 3,
                debouncer: PrimaryDebouncer::new(debounce, 3),
                ..MonitorShared::default()
            }));
            let mut observations = [true, false].into_iter();
            watch_selection_events(&AtomicBool::new(false), |initial| {
                let Some(expected_initial) = observations.next() else {
                    return false;
                };
                primary_selection(&shared, initial, || Some((vec![TEXT_MIME.into()], 10)));
                if debounce != 0 {
                    assert_eq!(
                        shared
                            .lock()
                            .unwrap()
                            .pending_primary
                            .as_ref()
                            .unwrap()
                            .initial,
                        expected_initial,
                        "pending primary retains the observation marker"
                    );
                }
                assert_eq!(poll_primary(&shared).initial, expected_initial);
                true
            });
        }
    }

    #[test]
    fn an_unusable_primary_selection_replaces_the_pending_one() {
        for next in [None, Some((vec![TEXT_MIME.into()], 2))] {
            let shared = Arc::new(Mutex::new(MonitorShared {
                min_len: 3,
                debouncer: PrimaryDebouncer::new(1, 3),
                ..MonitorShared::default()
            }));
            primary_selection(&shared, &mut false, || Some((vec![TEXT_MIME.into()], 10)));
            primary_selection(&shared, &mut false, || next);
            std::thread::sleep(Duration::from_millis(5));
            let mut monitor = WlMonitor {
                shared,
                stop: Arc::new(AtomicBool::new(false)),
                workers: Vec::new(),
            };
            // Without workers an empty poll reports them gone.
            let polled = monitor.poll(Duration::ZERO);
            assert!(polled.is_err(), "stale PRIMARY emitted: {polled:?}");
        }
    }

    #[test]
    fn primary_watcher_consumes_initial_on_empty_and_short_observations() {
        for first in [None, Some((vec![TEXT_MIME.into()], 2))] {
            let shared = Arc::new(Mutex::new(MonitorShared {
                min_len: 3,
                debouncer: PrimaryDebouncer::new(500, 3),
                ..MonitorShared::default()
            }));
            let mut observations = [first, Some((vec![TEXT_MIME.into()], 10))].into_iter();
            watch_selection_events(&AtomicBool::new(false), |initial| {
                let Some(observation) = observations.next() else {
                    return false;
                };
                primary_selection(&shared, initial, || observation);
                true
            });
            assert!(!poll_primary(&shared).initial);
        }
    }

    fn finished(panic: bool) -> JoinHandle<()> {
        finish_worker(move || {
            assert!(!panic, "worker panic fixture");
        })
    }

    fn finish_worker(work: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
        let handle = std::thread::spawn(work);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !handle.is_finished() {
            assert!(Instant::now() < deadline, "finite worker gate timed out");
            std::thread::yield_now();
        }
        handle
    }

    #[test]
    fn exited_or_panicked_worker_delivers_queue_then_unavailable() {
        for panic in [false, true] {
            let shared = Arc::new(Mutex::new(MonitorShared {
                queue: vec![CaptureEvent {
                    ignored_app: false,
                    source_apps: Vec::new(),
                    native_sequence: None,
                    initial: false,
                    selection_indicator: None,
                    offers: Vec::new(),
                    origin: CaptureOrigin::Clipboard,
                    sensitive: true,
                }],
                ..MonitorShared::default()
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let handle = finished(panic);
            let mut monitor = WlMonitor {
                shared,
                stop,
                workers: vec![handle],
            };
            let events = monitor.poll(Duration::ZERO).unwrap();
            assert_eq!(events.len(), 1);
            assert!(events[0].sensitive);
            assert!(matches!(
                monitor.poll(Duration::ZERO),
                Err(Error::Unavailable(_))
            ));
        }
    }

    #[test]
    fn panicked_producer_preserves_poisoned_queue_before_terminal_error() {
        let shared = Arc::new(Mutex::new(MonitorShared::default()));
        let producer = Arc::clone(&shared);
        let handle = finish_worker(move || {
            let mut queue = producer.lock().unwrap();
            queue.queue.push(CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: Vec::new(),
                origin: CaptureOrigin::Clipboard,
                sensitive: true,
            });
            panic!("producer failed while owning the queue");
        });
        let mut monitor = WlMonitor {
            shared,
            stop: Arc::new(AtomicBool::new(false)),
            workers: vec![handle],
        };
        assert_eq!(monitor.poll(Duration::ZERO).unwrap().len(), 1);
        assert!(matches!(
            monitor.poll(Duration::ZERO),
            Err(Error::Unavailable(_))
        ));
    }

    #[test]
    fn alive_idle_is_empty_and_stopped_worker_is_unavailable() {
        let shared = Arc::new(Mutex::new(MonitorShared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (release_tx, release_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        });
        let mut monitor = WlMonitor {
            shared,
            stop: Arc::clone(&stop),
            workers: vec![handle],
        };
        assert_eq!(monitor.poll(Duration::ZERO).unwrap(), []);
        stop.store(true, Ordering::Relaxed);
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !monitor.workers[0].is_finished() {
            assert!(Instant::now() < deadline, "finite shutdown gate timed out");
            std::thread::yield_now();
        }
        assert!(matches!(
            monitor.poll(Duration::ZERO),
            Err(Error::Unavailable(_))
        ));
    }
    #[test]
    fn primary_only_exit_does_not_invalidate_regular_watcher() {
        let (release_tx, release_rx) = mpsc::channel();
        let regular = std::thread::spawn(move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        });
        let mut monitor = WlMonitor {
            shared: Arc::new(Mutex::new(MonitorShared::default())),
            stop: Arc::new(AtomicBool::new(false)),
            workers: vec![regular, finished(false)],
        };
        assert_eq!(monitor.poll(Duration::ZERO).unwrap(), []);
        release_tx.send(()).unwrap();
    }
}
