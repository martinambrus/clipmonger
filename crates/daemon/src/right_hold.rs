//! Holding the right mouse button opens the popup for the window under the
//! pointer (Windows only). The mouse hook exists only while the setting is on:
//! a thread of its own installs and removes it and acts on what it reports.

// Only Windows has a hook; the rest runs under the tests everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

use std::any::Any;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clipmonger_backend_windows::right_hold::{Event, Fronted};
use clipmonger_core::config::PopupConfig;

use crate::DaemonState;

/// Dropping the hook waits up to 500 ms for a replay, or five seconds for a
/// consumed release. Daemon quit also waits: `Control::stop` joins that thread.
pub(crate) type Guard = Box<dyn Any + Send>;

/// Installs the hook with a delay; the closure runs on the hook's thread. The
/// error is the class of the failure.
pub(crate) type Install =
    Box<dyn FnMut(Duration, Box<dyn Fn(Event) + Send>) -> Result<Guard, &'static str> + Send>;

/// Brings a window to the front; one already there stays.
pub(crate) type Front = Box<dyn FnMut(i64) -> Fronted + Send>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Settings {
    enabled: bool,
    delay: Duration,
}

impl Settings {
    fn from(popup: &PopupConfig) -> Self {
        Self {
            enabled: popup.right_hold,
            delay: Duration::from_millis(u64::from(popup.right_hold_delay_ms.clamp(200, 2000))),
        }
    }
}

enum Message {
    Settings(Settings),
    Hook(Event),
    Stop,
}

/// The way to the running thread; nothing to do while there is none.
#[derive(Default)]
pub(crate) struct Control(Mutex<Option<(Sender<Message>, JoinHandle<()>)>>);

impl Control {
    pub(crate) fn configure(&self, popup: &PopupConfig) {
        if let Ok(slot) = self.0.lock() {
            if let Some((thread, _)) = slot.as_ref() {
                let _ = thread.send(Message::Settings(Settings::from(popup)));
            }
        }
    }

    /// Remove the hook and wait until that is done.
    fn stop(&self) {
        let running = self.0.lock().ok().and_then(|mut slot| slot.take());
        if let Some((thread, handle)) = running {
            let _ = thread.send(Message::Stop);
            let _ = handle.join();
        }
    }
}

/// The thread holds a sender of its own, for the hook, so it has to be told.
/// No join: the last owner of the daemon state can be that thread.
impl Drop for Control {
    fn drop(&mut self) {
        if let Ok(slot) = self.0.get_mut() {
            if let Some((thread, _)) = slot.as_ref() {
                let _ = thread.send(Message::Stop);
            }
        }
    }
}

impl DaemonState {
    /// Start the right-button hold (call once, when the daemon serves).
    #[cfg_attr(not(windows), allow(clippy::unused_self))]
    pub fn start_right_hold(self: &Arc<Self>) {
        #[cfg(windows)]
        {
            use clipmonger_backend_windows::right_hold::{bring_to_front, install};
            self.start_right_hold_with(
                Box::new(|delay, events| {
                    install(delay, events).map(|hook| Box::new(hook) as Guard)
                }),
                Box::new(bring_to_front),
                |state, at, refused| {
                    state.trigger_hold_popup(at, refused);
                },
            );
        }
    }

    /// Remove the hook for good, handing back a held press first.
    pub fn stop_right_hold(&self) {
        self.right_hold.stop();
    }

    pub(crate) fn start_right_hold_with(
        self: &Arc<Self>,
        install: Install,
        front: Front,
        fire: impl Fn(&DaemonState, (i32, i32), Option<i64>) + Send + 'static,
    ) {
        let (messages, inbox) = std::sync::mpsc::channel();
        // Held while the config is read, so that a change cannot slip between
        // reading it and listening for the next one.
        let Ok(mut slot) = self.right_hold.0.lock() else {
            return;
        };
        if let Ok(config) = self.config.lock() {
            let _ = messages.send(Message::Settings(Settings::from(&config.popup)));
        }
        let state = Arc::downgrade(self);
        let events = messages.clone();
        let spawned = std::thread::Builder::new()
            .name("right-hold-control".into())
            .spawn(move || run(&inbox, &events, &state, install, front, fire));
        if let Ok(handle) = spawned {
            *slot = Some((messages, handle));
        }
    }
}

/// Keep missing-input diagnostics bounded even when another hook eats every replay.
#[derive(Default)]
struct ReplayWarnings {
    last: Option<Instant>,
    pending: usize,
}

impl ReplayWarnings {
    fn record(&mut self, count: usize, now: Instant) -> Option<usize> {
        self.pending = self.pending.saturating_add(count);
        if self.pending == 0
            || self
                .last
                .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(60))
        {
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.pending))
    }
}

/// Until told to stop. The thread only waits for messages: no timer, no
/// wake-ups.
fn run(
    inbox: &Receiver<Message>,
    events: &Sender<Message>,
    state: &Weak<DaemonState>,
    mut install: Install,
    mut front: Front,
    fire: impl Fn(&DaemonState, (i32, i32), Option<i64>),
) {
    let mut settings = Settings::default();
    let mut replay_warnings = ReplayWarnings::default();
    let mut hook: Option<Guard> = None;
    while let Ok(message) = inbox.recv() {
        match message {
            Message::Settings(next) => {
                // Every config change arrives here. A refused hook is not
                // tried again until one of these settings changes.
                if next == settings {
                    continue;
                }
                settings = next;
                // The old hook goes first: there are never two.
                hook = None;
                if !settings.enabled {
                    continue;
                }
                let events = events.clone();
                let report: Box<dyn Fn(Event) + Send> = Box::new(move |event| {
                    let _ = events.send(Message::Hook(event));
                });
                match install(settings.delay, report) {
                    Ok(installed) => hook = Some(installed),
                    Err(class) => warn("right_hold.unavailable", "install", class),
                }
            }
            // A hold reported just before the setting went off opens nothing.
            Message::Hook(Event::Held(held)) if hook.is_some() => {
                // In front, or nothing to paste into there: the popup takes
                // the window in front as its paste target.
                let refused = held
                    .window
                    .filter(|&window| front(window) == Fronted::Refused);
                let Some(state) = state.upgrade() else {
                    return;
                };
                fire(&state, (held.x, held.y), refused);
            }
            Message::Hook(Event::Held(_)) => {}
            Message::Hook(Event::ReplayUnseen { count }) => {
                if let Some(count) = replay_warnings.record(count, Instant::now()) {
                    warn_count("right_hold.replay_unseen", count);
                }
            }
            Message::Hook(Event::ReplayBlocked { count }) => {
                warn_count("right_hold.replay_blocked", count);
            }
            Message::Hook(Event::IntegrityUnknown { count }) => {
                warn_count("right_hold.integrity_unknown", count);
            }
            Message::Hook(Event::Failed { operation, class }) => {
                warn("right_hold.failed", operation, class);
            }
            Message::Stop => return,
        }
    }
}

/// Fixed words only: never a window or a place on the screen.
fn warn(event: &str, operation: &str, class: &str) {
    crate::daemon_runtime_emit(
        clipmonger_core::runtime_log::Severity::Warn,
        event,
        &[("operation", operation), ("class", class)],
    );
}

/// Replay diagnostics contain only the number of input events.
fn warn_count(event: &str, count: usize) {
    crate::daemon_runtime_emit(
        clipmonger_core::runtime_log::Severity::Warn,
        event,
        &[("count", &count.to_string())],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warning(test: &str, event: Event, name: &str, count: usize) {
        use clipmonger_core::runtime_log::{self, Role};
        if !crate::office_split_tests::runtime_log_child(test) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("right-hold-warning-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        runtime_log::init_global(&dir, Role::Daemon).unwrap();
        let (events, inbox) = std::sync::mpsc::channel();
        events.send(Message::Hook(event)).unwrap();
        if name == "right_hold.replay_unseen" {
            // Reconfiguring the hook must not reset the warning latch.
            for enabled in [true, false, true] {
                events
                    .send(Message::Settings(Settings {
                        enabled,
                        delay: Duration::from_millis(400),
                    }))
                    .unwrap();
                events
                    .send(Message::Hook(Event::ReplayUnseen { count: 11 }))
                    .unwrap();
            }
        }
        events.send(Message::Stop).unwrap();
        run(
            &inbox,
            &events,
            &Weak::new(),
            Box::new(|_, _| Ok(Box::new(()))),
            Box::new(|_| panic!("no window requested")),
            |_, _, _| panic!("no popup requested"),
        );
        let records = runtime_log::global_tail(&dir, Role::Daemon, 100).unwrap();
        let records: Vec<serde_json::Value> = records
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let matching: Vec<_> = records
            .iter()
            .filter(|record| record["event"] == name)
            .collect();
        assert_eq!(matching.len(), 1, "missing/duplicate warning: {records:?}");
        let record = matching[0];
        assert_eq!(record["sev"], "warn");
        assert_eq!(record["count"], count.to_string());
        assert_eq!(
            record.as_object().unwrap().len(),
            4,
            "count-only diagnostic: {record}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replay_unseen_warning_contains_only_the_count() {
        warning(
            concat!(
                module_path!(),
                "::replay_unseen_warning_contains_only_the_count"
            ),
            Event::ReplayUnseen { count: 7 },
            "right_hold.replay_unseen",
            7,
        );
    }

    #[test]
    fn replay_blocked_warning_contains_only_the_count() {
        warning(
            concat!(
                module_path!(),
                "::replay_blocked_warning_contains_only_the_count"
            ),
            Event::ReplayBlocked { count: 3 },
            "right_hold.replay_blocked",
            3,
        );
    }
    #[test]
    fn integrity_unknown_warning_contains_only_the_count() {
        warning(
            concat!(
                module_path!(),
                "::integrity_unknown_warning_contains_only_the_count"
            ),
            Event::IntegrityUnknown { count: 1 },
            "right_hold.integrity_unknown",
            1,
        );
    }
    #[test]
    fn replay_unseen_warnings_are_latched_for_a_minute_and_count_suppressed_input() {
        let now = Instant::now();
        let mut warnings = ReplayWarnings::default();
        assert_eq!(warnings.record(0, now), None);
        assert_eq!(warnings.record(2, now), Some(2));
        for (seconds, count) in [(0, 3), (10, 5), (59, 7)] {
            assert_eq!(
                warnings.record(count, now + Duration::from_secs(seconds)),
                None
            );
        }
        assert_eq!(warnings.record(1, now + Duration::from_secs(60)), Some(16));
        assert_eq!(warnings.record(4, now + Duration::from_secs(119)), None);
        assert_eq!(warnings.record(0, now + Duration::from_secs(120)), Some(4));
        assert_eq!(warnings.record(0, now + Duration::from_secs(180)), None);
        assert_eq!(warnings.record(1, now + Duration::from_secs(180)), Some(1));
    }

    #[test]
    fn suppressed_replay_warning_counts_saturate_without_overflow() {
        let now = Instant::now();
        let mut warnings = ReplayWarnings::default();
        assert_eq!(warnings.record(1, now), Some(1));
        assert_eq!(warnings.record(usize::MAX, now), None);
        assert_eq!(warnings.record(2, now), None);
        assert_eq!(
            warnings.record(1, now + Duration::from_secs(60)),
            Some(usize::MAX)
        );
    }
}
