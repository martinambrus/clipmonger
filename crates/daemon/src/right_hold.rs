//! Holding the right mouse button opens the popup for the window under the
//! pointer (Windows only). A thread of its own installs and removes the hook
//! and acts on what it reports. A stopped hook may remain in pass-through
//! until a press whose replay timed out ends.

// Only Windows has a hook; the rest runs under the tests everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

use std::any::Any;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use clipmonger_backend_windows::right_hold::{Event, Fronted};
use clipmonger_core::config::PopupConfig;

use crate::DaemonState;

/// Dropping the hook waits up to 500 ms for replay acknowledgement, or five
/// seconds for a consumed release. An unseen press keeps its hook thread alive
/// after that wait. Daemon quit also waits for the guard to drop.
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
            let profile = self.profile_dir.lock().ok().map(|dir| dir.clone());
            if let Some(profile) = profile.filter(|dir| !dir.as_os_str().is_empty()) {
                if clipmonger_backend_windows::right_hold::trace::init(&profile).is_err() {
                    warn("right_hold.failed", "trace", "unavailable");
                }
            }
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
        #[cfg(windows)]
        clipmonger_backend_windows::right_hold::stop_notice("daemon.stop");
        self.right_hold.stop();
        clipmonger_backend_windows::right_hold::trace::flush();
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
    let mut hook: Option<Guard> = None;
    while let Ok(message) = inbox.recv() {
        match message {
            Message::Settings(next) => {
                // Every config change arrives here. A refused hook is not
                // tried again until one of these settings changes.
                if next == settings {
                    continue;
                }
                #[cfg(windows)]
                if settings.enabled && !next.enabled {
                    clipmonger_backend_windows::right_hold::stop_notice("settings.right_hold.off");
                }
                settings = next;
                // Stop accepting holds before installing a replacement. A timed-out
                // old hook may still pass the rest of its press through.
                hook = None;
                clipmonger_backend_windows::right_hold::trace::flush();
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
