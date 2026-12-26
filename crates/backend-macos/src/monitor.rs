//! Clipboard monitor: a worker polls `NSPasteboard.changeCount` (`CopyQ`
//! pattern, seg-08 §1) and queues one event per change. Only type names are
//! read here; data stays with the lazy `MacTransfer::read`, so pasteboard
//! privacy (macOS 15.4+) never prompts from the monitor.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clipmonger_platform::denylist::SharedDenylist;
use clipmonger_platform::traits::ClipboardMonitor;
use clipmonger_platform::types::{
    Affinity, CaptureEvent, CaptureOrigin, Error, FormatOffer, Result, SubscribeKind,
};

use crate::caps::PasteboardAccess;
use crate::foreground::{MacForeground, RunningApp};
use crate::mime::{self, TypeNames};
use crate::os;
use crate::transfer::sequence_of;

/// Default poll interval (`CopyQ`: 500 ms).
pub const DEFAULT_POLL_MS: u64 = 500;
/// How often the privacy state is re-read.
const ACCESS_REFRESH: Duration = Duration::from_secs(5);
/// How long an empty pasteboard after a change takes to count as emptied.
const EMPTY_SETTLE: Duration = Duration::from_secs(2);
/// Minimum interval between type reads while waiting for a delayed writer.
const EMPTY_RETRY: Duration = Duration::from_millis(DEFAULT_POLL_MS);

/// Monitor options.
#[derive(Debug, Clone)]
pub struct MonitorOpts {
    /// `changeCount` poll interval (ms, 0 = default).
    pub poll_ms: u64,
    /// Frontmost apps never recorded (bundle id or name, case-insensitive;
    /// union of `monitor.ignores` + `privacy.denylist`), for
    /// [`MacMonitor::new`].
    pub denylist: Vec<String>,
    /// Largest single transfer accepted (bytes; enforced by the reads).
    pub max_bytes: u64,
}

impl Default for MonitorOpts {
    fn default() -> Self {
        Self {
            poll_ms: DEFAULT_POLL_MS,
            denylist: Vec::new(),
            max_bytes: 64 << 20,
        }
    }
}

/// `changeCount`-polling monitor.
pub struct MacMonitor {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Debug, Default)]
struct Shared {
    subscribed: bool,
    queue: Vec<CaptureEvent>,
}

/// Decide the event for one observed change (pure).
fn observe(
    count: isize,
    access: PasteboardAccess,
    types: &[String],
    front: Option<&RunningApp>,
    denylist: &[String],
    names: &TypeNames,
) -> Option<CaptureEvent> {
    // Denied: there is nothing we may read, so report nothing.
    if access == PasteboardAccess::Denied {
        return None;
    }
    // An emptied pasteboard is no copy, whatever app is in front.
    if types.is_empty() {
        return None;
    }
    let offers: Vec<FormatOffer> = mime::offers_for(types, names)
        .into_iter()
        .map(|mime| FormatOffer {
            mime,
            bytes_hint: None,
        })
        .collect();
    let marked = mime::is_sensitive(types);
    let ignored_app = !marked && front.is_some_and(|app| app.denylisted(denylist));
    let sensitive = marked || ignored_app;
    if offers.is_empty() && !sensitive {
        // Cleared pasteboard.
        return None;
    }
    Some(CaptureEvent {
        ignored_app,
        source_apps: front
            .into_iter()
            .flat_map(|app| [&app.bundle_id, &app.name])
            .flatten()
            .cloned()
            .collect(),
        native_sequence: Some(sequence_of(count)),
        initial: false,
        selection_indicator: None,
        offers,
        origin: CaptureOrigin::Clipboard,
        sensitive,
    })
}

/// A change that left the pasteboard without types. A writer clears it
/// (changeCount + 1) and then sets its data, which does not move the count
/// again, so types must still be checked after it counts as emptied.
#[derive(Debug, Default)]
struct EmptyWatch {
    since: Option<Instant>,
    read_at: Option<Instant>,
    reported: bool,
}

impl EmptyWatch {
    fn should_read(&mut self, changed: bool, now: Instant) -> bool {
        if changed {
            *self = Self::default();
        } else if self.since.is_none()
            || self
                .read_at
                .is_some_and(|at| now.duration_since(at) < EMPTY_RETRY)
        {
            return false;
        }
        self.read_at = Some(now);
        true
    }

    fn observe(
        &self,
        count: isize,
        access: PasteboardAccess,
        types: &[String],
        front: impl FnOnce() -> Option<RunningApp>,
        denylist: &[String],
        names: &TypeNames,
    ) -> Option<CaptureEvent> {
        if types.is_empty() || access == PasteboardAccess::Denied {
            return None;
        }
        if self
            .since
            .is_some_and(|since| since.elapsed() >= EMPTY_SETTLE)
        {
            let mut copy = observe(count, access, types, None, denylist, names)?;
            // A late writer is unknown and might be excluded. Losing its name
            // must not let it bypass a configured denylist.
            copy.sensitive |= denylist.iter().any(|entry| !entry.trim().is_empty());
            return Some(copy);
        }
        let front = front();
        observe(count, access, types, front.as_ref(), denylist, names)
    }

    /// Note a look that reported no copy; `types` is `None` when they could
    /// not be read. `true`, once: the pasteboard has stayed empty.
    fn settled(
        &mut self,
        types: Option<&[String]>,
        access: PasteboardAccess,
        now: Instant,
    ) -> bool {
        if access == PasteboardAccess::Denied || types.is_some_and(|types| !types.is_empty()) {
            *self = Self::default();
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < EMPTY_SETTLE || self.reported || types.is_none() {
            return false;
        }
        self.reported = true;
        true
    }
}

impl MacMonitor {
    /// Start the poll worker. Changes before the start are not reported.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] off macOS or without a user session.
    pub fn new(opts: MonitorOpts) -> Result<Self> {
        let denylist = opts.denylist.clone().into();
        Self::with_denylist(opts, denylist)
    }

    /// [`Self::new`] with a list that stands for `opts.denylist` and is read
    /// for every copy.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] off macOS or without a user session.
    pub fn with_denylist(opts: MonitorOpts, denylist: SharedDenylist) -> Result<Self> {
        let names = os::type_names()?;
        let start = os::change_count()?;
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("clipmonger-pasteboard".to_string())
                .spawn(move || run_worker(&opts, &denylist, &names, start, &shared, &stop))
                .map_err(|e| Error::Io(format!("monitor thread failed: {e}")))?
        };
        Ok(Self {
            shared,
            stop,
            worker: Some(worker),
        })
    }
}

fn run_worker(
    opts: &MonitorOpts,
    denylist: &SharedDenylist,
    names: &TypeNames,
    start: isize,
    shared: &Mutex<Shared>,
    stop: &AtomicBool,
) {
    let poll = Duration::from_millis(if opts.poll_ms == 0 {
        DEFAULT_POLL_MS
    } else {
        opts.poll_ms
    });
    let mut last = start;
    let mut access = os::access();
    let mut access_at = Instant::now();
    let mut empty = EmptyWatch::default();
    while !stop.load(Ordering::Relaxed) {
        sleep_unless_stopped(poll, stop);
        let Ok(count) = os::change_count() else {
            // Pasteboard gone (session ending): stop; poll reports it.
            return;
        };
        let changed = count != last;
        last = count;
        if !empty.should_read(changed, Instant::now()) {
            continue;
        }
        if access_at.elapsed() >= ACCESS_REFRESH {
            access = os::access();
            access_at = Instant::now();
        }
        let types = os::types().ok();
        let copy = empty.observe(
            count,
            access,
            types.as_deref().unwrap_or_default(),
            MacForeground::frontmost_app,
            &denylist.get(),
            names,
        );
        let event = if let Some(copy) = copy {
            empty = EmptyWatch::default();
            copy
        } else if empty.settled(types.as_deref(), access, Instant::now()) {
            CaptureEvent::emptied()
        } else {
            continue;
        };
        let mut guard = match shared.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.subscribed {
            guard.queue.push(event);
        }
    }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + total;
    while !stop.load(Ordering::Relaxed) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

impl Drop for MacMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl ClipboardMonitor for MacMonitor {
    const AFFINITY: Affinity = Affinity::Worker;

    fn subscribe(&mut self, kinds: &[SubscribeKind]) -> Result<()> {
        if kinds.contains(&SubscribeKind::Primary) {
            return Err(Error::Unsupported(
                "macOS has no primary selection".to_string(),
            ));
        }
        let mut shared = self
            .shared
            .lock()
            .map_err(|e| Error::Io(format!("monitor state lock failed: {e}")))?;
        shared.subscribed = kinds.contains(&SubscribeKind::Clipboard);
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
                if !shared.queue.is_empty() {
                    return Ok(std::mem::take(&mut shared.queue));
                }
                let dead = self.worker.as_ref().is_none_or(JoinHandle::is_finished);
                if poisoned || dead {
                    return Err(Error::Unavailable(
                        "macOS monitor worker exited".to_string(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime::test_names;

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn empty_retries_never_look_up_the_front_program() {
        let mut watch = EmptyWatch::default();
        let now = Instant::now();
        watch.settled(Some(&[]), PasteboardAccess::Unrestricted, now);
        for _ in 0..4 {
            assert!(watch
                .observe(
                    1,
                    PasteboardAccess::Unrestricted,
                    &[],
                    || panic!("empty pasteboard must cost no foreground query"),
                    &[],
                    &test_names()
                )
                .is_none());
        }
    }

    #[test]
    fn denied_pasteboard_never_looks_up_the_front_program() {
        assert!(EmptyWatch::default()
            .observe(
                1,
                PasteboardAccess::Denied,
                &types(&["public.utf8-plain-text"]),
                || panic!("denied pasteboard needs no foreground query"),
                &[],
                &test_names()
            )
            .is_none());
    }

    #[test]
    fn late_data_has_unknown_source_and_keeps_private_markers() {
        let mut watch = EmptyWatch::default();
        watch.settled(
            Some(&[]),
            PasteboardAccess::Unrestricted,
            Instant::now().checked_sub(EMPTY_SETTLE).unwrap(),
        );
        for marker in [None, Some(mime::CONCEALED)] {
            let mut types = types(&["public.utf8-plain-text"]);
            types.extend(marker.map(str::to_string));
            let copy = watch
                .observe(
                    7,
                    PasteboardAccess::Unrestricted,
                    &types,
                    || panic!("a late writer cannot be identified by the foreground"),
                    &[],
                    &test_names(),
                )
                .unwrap();
            assert_eq!(copy.source_apps, Vec::<String>::new());
            assert_eq!(copy.sensitive, marker.is_some());
        }
    }

    #[test]
    fn late_unknown_data_cannot_bypass_a_configured_denylist() {
        let mut watch = EmptyWatch::default();
        watch.settled(
            Some(&[]),
            PasteboardAccess::Unrestricted,
            Instant::now().checked_sub(EMPTY_SETTLE).unwrap(),
        );
        let copy = watch
            .observe(
                7,
                PasteboardAccess::Unrestricted,
                &types(&["public.utf8-plain-text"]),
                || None,
                &["private.app".into()],
                &test_names(),
            )
            .unwrap();
        assert_eq!(copy.source_apps, Vec::<String>::new());
        assert!(copy.sensitive, "the unknown writer might be denylisted");
    }

    // Pins today's ordinary unknown-source handling; late writes keep at least this protection.
    #[test]
    fn ordinary_unknown_source_matches_no_named_denylist_entry() {
        let copy = observe(
            7,
            PasteboardAccess::Unrestricted,
            &types(&["public.utf8-plain-text"]),
            None,
            &["private.app".into()],
            &test_names(),
        )
        .unwrap();
        assert_eq!(copy.source_apps, Vec::<String>::new());
        assert!(!copy.sensitive);
        assert!(!copy.ignored_app);
    }

    #[test]
    fn change_produces_lazy_offers_with_sequence() {
        let names = test_names();
        let event = observe(
            42,
            PasteboardAccess::Unrestricted,
            &types(&["public.utf8-plain-text", "public.html"]),
            None,
            &[],
            &names,
        )
        .unwrap();
        assert_eq!(event.native_sequence, Some(42));
        assert_eq!(event.origin, CaptureOrigin::Clipboard);
        assert!(!event.sensitive);
        let mimes: Vec<&str> = event.offers.iter().map(|o| o.mime.as_str()).collect();
        assert_eq!(mimes, [mime::TEXT, mime::HTML]);
    }

    #[test]
    fn an_emptied_pasteboard_is_nothing_even_with_a_denylisted_app_in_front() {
        let opts = MonitorOpts {
            denylist: vec!["1password".into()],
            ..MonitorOpts::default()
        };
        let app = RunningApp {
            pid: 9,
            executable: None,
            bundle_id: None,
            name: Some("1Password".into()),
        };
        let event = observe(
            4,
            PasteboardAccess::Unrestricted,
            &[],
            Some(&app),
            &opts.denylist,
            &test_names(),
        );
        assert!(event.is_none(), "{event:?}");
    }

    #[test]
    fn markers_and_denylist_are_sensitive() {
        let names = test_names();
        let opts = MonitorOpts {
            denylist: vec!["1password".into()],
            ..MonitorOpts::default()
        };
        for marker in [mime::CONCEALED, mime::TRANSIENT, mime::AUTO_GENERATED] {
            let event = observe(
                1,
                PasteboardAccess::Ask,
                &types(&["public.utf8-plain-text", marker]),
                None,
                &opts.denylist,
                &names,
            )
            .unwrap();
            assert!(event.sensitive, "{marker}");
            assert!(!event.ignored_app, "{marker}");
        }
        let app = RunningApp {
            pid: 9,
            executable: None,
            bundle_id: Some("com.1password.1password".into()),
            name: Some("1Password".into()),
        };
        let event = observe(
            2,
            PasteboardAccess::Unrestricted,
            &types(&["public.utf8-plain-text"]),
            Some(&app),
            &opts.denylist,
            &names,
        )
        .unwrap();
        assert!(event.sensitive);
        assert!(event.ignored_app);
        let event = observe(
            3,
            PasteboardAccess::Unrestricted,
            &types(&["public.utf8-plain-text", mime::CONCEALED]),
            Some(&app),
            &opts.denylist,
            &names,
        )
        .unwrap();
        assert!(
            event.sensitive && !event.ignored_app,
            "a marker stays private"
        );
    }

    #[test]
    fn denied_or_empty_reports_nothing() {
        let names = test_names();
        let opts = MonitorOpts::default();
        let text = types(&["public.utf8-plain-text"]);
        assert!(observe(
            1,
            PasteboardAccess::Denied,
            &text,
            None,
            &opts.denylist,
            &names
        )
        .is_none());
        assert!(observe(
            1,
            PasteboardAccess::Unrestricted,
            &[],
            None,
            &opts.denylist,
            &names
        )
        .is_none());
    }

    #[test]
    fn a_pasteboard_that_stays_empty_is_reported_once() {
        let mut watch = EmptyWatch::default();
        let start = Instant::now();
        let access = PasteboardAccess::Unrestricted;
        assert!(!watch.settled(Some(&[]), access, start));
        assert!(!watch.settled(Some(&[]), access, start + EMPTY_SETTLE / 2));
        assert!(watch.since.is_some());
        assert!(watch.settled(Some(&[]), access, start + EMPTY_SETTLE));
        assert!(
            watch.since.is_some(),
            "a late write may keep the same count"
        );
        assert!(!watch.settled(Some(&[]), access, start + EMPTY_SETTLE * 2));
    }

    #[test]
    fn an_empty_change_remains_watched_for_a_delayed_write() {
        let mut watch = EmptyWatch::default();
        let start = Instant::now();
        let access = PasteboardAccess::Unrestricted;
        assert!(!watch.settled(Some(&[]), access, start));
        assert!(watch.settled(Some(&[]), access, start + EMPTY_SETTLE));
        assert!(watch.since.is_some(), "late data must still be looked for");
        assert!(!watch.settled(Some(&[]), access, start + EMPTY_SETTLE * 3));
        let text = types(&["public.utf8-plain-text"]);
        assert!(observe(42, access, &text, None, &[], &test_names()).is_some());
        assert!(!watch.settled(Some(&text), access, start + EMPTY_SETTLE * 4));
        assert!(watch.since.is_none(), "data ends the empty watch");
    }

    #[test]
    fn empty_retries_are_bounded_and_a_new_count_replaces_the_watch() {
        let mut watch = EmptyWatch::default();
        let start = Instant::now();
        let access = PasteboardAccess::Unrestricted;
        assert!(!watch.should_read(false, start));
        assert!(watch.should_read(true, start));
        assert!(!watch.settled(Some(&[]), access, start));
        for ms in 1..DEFAULT_POLL_MS {
            assert!(!watch.should_read(false, start + Duration::from_millis(ms)));
        }
        assert!(watch.should_read(false, start + EMPTY_RETRY));
        assert!(watch.settled(Some(&[]), access, start + EMPTY_SETTLE));
        assert!(watch.should_read(true, start + EMPTY_SETTLE));
        assert!(watch.since.is_none());
        assert!(!watch.should_read(false, start + EMPTY_SETTLE * 2));
        assert!(!watch.settled(Some(&[]), access, start + EMPTY_SETTLE * 2));
        assert!(watch.settled(Some(&[]), access, start + EMPTY_SETTLE * 3));
    }

    #[test]
    fn a_failed_read_or_denied_access_is_no_emptied_pasteboard() {
        let start = Instant::now();
        let text = types(&["public.utf8-plain-text"]);
        for (last, access) in [
            (None, PasteboardAccess::Unrestricted),
            (Some(&text[..]), PasteboardAccess::Unrestricted),
            (Some(&[][..]), PasteboardAccess::Denied),
        ] {
            let mut watch = EmptyWatch::default();
            assert!(!watch.settled(Some(&[]), PasteboardAccess::Ask, start));
            assert!(!watch.settled(last, access, start + EMPTY_SETTLE));
            assert_eq!(watch.since.is_none(), last.is_some());
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unavailable_off_macos() {
        assert!(matches!(
            MacMonitor::new(MonitorOpts::default()),
            Err(Error::Unavailable(_))
        ));
    }
}
