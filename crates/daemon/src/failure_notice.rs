//! Telling the user that capture or saving keeps failing: the counting, the
//! hourly limit, and the `ui.native_notices` switch over every native notice
//! of the daemon.
//!
//! A notice is a fixed sentence: nothing about the clip, its program or any
//! path goes into it.

use std::time::{Duration, Instant};

use clipmonger_ipc::proto::methods::UI_NOTICE_TOPIC;
use clipmonger_platform::types::Level;

use crate::DaemonState;

/// Failed saves in a row that are worth a notice.
const STORE_FAILURES: u32 = 3;
/// Failed polls in a row that are worth a notice: about 13 s of backoff, so a
/// restarting display server is not reported.
const CAPTURE_FAILURES: u32 = 10;
/// Time between two notices of one kind.
const QUIET: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy)]
pub(crate) enum Kind {
    Capture,
    Store,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Store => "store",
        }
    }
}

/// What all of the daemon's captures share.
#[derive(Debug, Default)]
pub(crate) struct Limits {
    store_failures: u32,
    shown: [Option<Instant>; 2],
}

impl Limits {
    /// Count one save; whether saving keeps failing.
    fn store(&mut self, saved: bool) -> bool {
        self.store_failures = if saved {
            0
        } else {
            self.store_failures.saturating_add(1)
        };
        self.store_failures >= STORE_FAILURES
    }

    /// Whether a notice of `kind` may be shown at `now`, which then counts.
    fn allow(&mut self, kind: Kind, now: Instant) -> bool {
        let shown = &mut self.shown[kind as usize];
        if shown.is_some_and(|at| now.saturating_duration_since(at) < QUIET) {
            return false;
        }
        *shown = Some(now);
        true
    }

    /// Take back the last notice of `kind`, which nobody saw.
    fn forget(&mut self, kind: Kind) {
        self.shown[kind as usize] = None;
    }
}

/// The polls of one clipboard monitor.
#[derive(Debug, Default)]
pub(crate) struct MonitorStreak {
    worked: bool,
    failures: u32,
}

impl MonitorStreak {
    pub(crate) fn polled(&mut self) {
        self.worked = true;
        self.failures = 0;
    }

    /// Count a failure; whether a monitor that used to work keeps failing.
    /// One that never worked is missing from this desktop, not broken.
    pub(crate) fn failed(&mut self) -> bool {
        self.failures = self.failures.saturating_add(1);
        self.worked && self.failures >= CAPTURE_FAILURES
    }
}

impl DaemonState {
    fn native_notices(&self) -> bool {
        self.config.lock().map_or(true, |config| {
            let saved = config
                .extra
                .get("ui")
                .and_then(|ui| ui.get("native_notices"));
            saved != Some(&false.into())
        })
    }

    /// Ask for the clipboard-only delivery hint; `false` when notices are off.
    #[cfg(any(linux_wayland, linux_x11))]
    pub(crate) fn manual_paste_hint(&self) -> bool {
        let wanted = self.native_notices();
        if wanted {
            crate::notify::manual_paste(self.notification_runtime.as_ref());
        }
        wanted
    }

    /// Ask for the press-Ctrl+V hint; `false` when notices are off.
    #[cfg(linux_wayland)]
    pub(crate) fn press_ctrl_v_hint(&self) -> bool {
        let wanted = self.native_notices();
        if wanted {
            crate::notify::press_ctrl_v();
        }
        wanted
    }

    /// Count the outcome of saving a captured copy.
    pub(crate) fn note_store_result(&self, saved: bool) {
        let failing = self
            .failure_limits
            .lock()
            .is_ok_and(|mut limits| limits.store(saved));
        if failing {
            self.failure_notice(Kind::Store, Instant::now());
        }
    }

    /// A monitor keeps failing. In a Wayland session the X11 monitor only adds
    /// to the Wayland one, so nothing is lost while that one records.
    pub(crate) fn capture_failing(&self, backend: &str, now: Instant) {
        let covered = backend == "x11"
            && self
                .caps
                .backend("wayland")
                .is_some_and(|caps| caps.monitor == Level::Full);
        if !covered {
            self.failure_notice(Kind::Capture, now);
        }
    }

    /// Show and publish a notice of `kind`, unless it is not wanted now.
    pub(crate) fn failure_notice(&self, kind: Kind, now: Instant) {
        self.failure_notice_on(kind, now, cfg!(any(linux_wayland, linux_x11)));
    }

    /// [`Self::failure_notice`] where `native` says whether the daemon shows
    /// a notification of its own.
    pub(crate) fn failure_notice_on(&self, kind: Kind, now: Instant, native: bool) {
        // The GNOME extension captures where the daemon's monitor cannot.
        if !self.native_notices()
            || (matches!(kind, Kind::Capture) && self.extension_connected())
            || !self
                .failure_limits
                .lock()
                .is_ok_and(|mut limits| limits.allow(kind, now))
        {
            return;
        }
        let heard =
            self.publish_event_with(UI_NOTICE_TOPIC, serde_json::json!({"kind": kind.name()}));
        // Nobody was told, so the next failure may tell them.
        if heard == 0 && !native {
            if let Ok(mut limits) = self.failure_limits.lock() {
                limits.forget(kind);
            }
        }
        // Tests must not reach the desktop of whoever runs them.
        #[cfg(all(any(linux_wayland, linux_x11), not(test)))]
        crate::notify::failure(
            self.notification_runtime.as_ref(),
            crate::texts::failure_body(kind),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_third_failed_save_in_a_row_counts() {
        let mut limits = Limits::default();
        assert!(!limits.store(false));
        assert!(!limits.store(false));
        assert!(limits.store(false));
        assert!(!limits.store(true));
        assert!(!limits.store(false));
        assert!(!limits.store(false));
        assert!(limits.store(false));
    }

    #[test]
    fn each_kind_is_shown_once_an_hour() {
        let start = Instant::now();
        let mut limits = Limits::default();
        assert!(limits.allow(Kind::Store, start));
        assert!(!limits.allow(Kind::Store, start + Duration::from_secs(3599)));
        assert!(limits.allow(Kind::Capture, start));
        assert!(limits.allow(Kind::Store, start + QUIET));
        assert!(!limits.allow(Kind::Store, start + QUIET + Duration::from_secs(1)));
    }

    #[test]
    fn a_monitor_is_reported_after_ten_failures_once_it_has_worked() {
        let mut streak = MonitorStreak::default();
        assert!((0..30).all(|_| !streak.failed()), "it never worked");
        streak.polled();
        assert!((0..9).all(|_| !streak.failed()));
        assert!(streak.failed());
        streak.polled();
        assert!(!streak.failed());
    }
}
