//! Keep the additional selection connection only while capture policy needs it.
use std::time::{Duration, Instant};

pub(crate) struct WatchPolicy<W> {
    pub(crate) watch: Option<W>,
    pub(crate) generation: u64,
    retry_after: Option<Instant>,
    failure_logged: bool,
    /// Consecutive failed connects and short-lived watches.
    failures: u32,
    connected_at: Option<Instant>,
}

/// A watch that lasted this long was working: its failure starts over.
const STABLE_AFTER: Duration = Duration::from_secs(60);
const MAX_DELAY_SECS: u64 = 60;

/// 1, 2, 4 ... seconds, at most [`MAX_DELAY_SECS`].
fn delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(6);
    Duration::from_secs((1 << doublings).min(MAX_DELAY_SECS))
}

impl<W> Default for WatchPolicy<W> {
    fn default() -> Self {
        Self {
            watch: None,
            generation: 0,
            retry_after: None,
            failure_logged: false,
            failures: 0,
            connected_at: None,
        }
    }
}

impl<W> WatchPolicy<W> {
    pub(crate) fn invalidate(&mut self) {
        self.invalidate_at(Instant::now());
    }

    fn invalidate_at(&mut self, now: Instant) {
        self.watch = None;
        if self
            .connected_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) >= STABLE_AFTER)
        {
            self.failures = 0;
        }
        self.failures = self.failures.saturating_add(1);
        // The first short-lived watch is replaced at once.
        self.retry_after = (self.failures > 1).then(|| now + delay(self.failures - 1));
    }

    pub(crate) fn update<E>(
        &mut self,
        enabled: bool,
        connect: impl FnOnce() -> Result<W, E>,
        report: impl FnOnce(),
    ) {
        self.update_at(Instant::now(), enabled, connect, report);
    }

    fn update_at<E>(
        &mut self,
        now: Instant,
        enabled: bool,
        connect: impl FnOnce() -> Result<W, E>,
        report: impl FnOnce(),
    ) {
        if !enabled {
            self.watch = None;
            self.retry_after = None;
            self.failures = 0;
            self.connected_at = None;
            return;
        }
        if self.watch.is_some() || self.retry_after.is_some_and(|at| now < at) {
            return;
        }
        let started = Instant::now();
        let outcome = connect();
        // The wait starts when a slow attempt ends, not when it began.
        let now = now + started.elapsed();
        if let Ok(watch) = outcome {
            self.retry_after = None;
            self.connected_at = Some(now);
            self.generation = self.generation.wrapping_add(1);
            self.watch = Some(watch);
        } else {
            self.failures = self.failures.saturating_add(1);
            self.retry_after = Some(now + delay(self.failures));
            if !self.failure_logged {
                self.failure_logged = true;
                report();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn failed_watch_connection_can_retry() {
        let mut policy = WatchPolicy::<u8>::default();
        policy.update(true, || Err(()), || {});
        std::thread::sleep(std::time::Duration::from_millis(1100));
        policy.update(true, || Ok::<_, ()>(1), || {});
        assert_eq!(policy.watch, Some(1));
    }

    /// Whether the policy tries to connect `after` the start of the test.
    fn attempts(
        policy: &mut WatchPolicy<u8>,
        start: Instant,
        after: u64,
        result: Result<u8, ()>,
    ) -> bool {
        let mut tried = false;
        policy.update_at(
            start + Duration::from_millis(after),
            true,
            || {
                tried = true;
                result
            },
            || {},
        );
        tried
    }

    #[test]
    fn consecutive_connect_failures_back_off_up_to_a_minute() {
        let mut policy = WatchPolicy::<u8>::default();
        let start = Instant::now();
        let mut at = 0;
        assert!(attempts(&mut policy, start, at, Err(())));
        for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
            let early = at + seconds * 1000 - 100;
            assert!(
                !attempts(&mut policy, start, early, Err(())),
                "retried before {seconds} s"
            );
            at += seconds * 1000 + 100;
            assert!(
                attempts(&mut policy, start, at, Err(())),
                "no retry after {seconds} s"
            );
        }
    }

    #[test]
    fn a_watch_that_keeps_dying_backs_off_after_one_immediate_retry() {
        let mut policy = WatchPolicy::<u8>::default();
        let start = Instant::now();
        assert!(attempts(&mut policy, start, 0, Ok(1)));
        policy.invalidate_at(start);
        assert!(attempts(&mut policy, start, 0, Ok(1)));
        policy.invalidate_at(start);
        assert!(!attempts(&mut policy, start, 900, Ok(1)));
        assert!(attempts(&mut policy, start, 1100, Ok(1)));
        policy.invalidate_at(start + Duration::from_millis(1100));
        assert!(!attempts(&mut policy, start, 3000, Ok(1)));
        assert!(attempts(&mut policy, start, 3200, Ok(1)));
    }

    #[test]
    fn a_long_lived_watch_or_disabling_resets_the_backoff() {
        for disable in [false, true] {
            let mut policy = WatchPolicy::<u8>::default();
            let start = Instant::now();
            for at in [0, 1100, 3200] {
                assert!(attempts(&mut policy, start, at, Err(())));
            }
            assert!(attempts(&mut policy, start, 7300, Ok(1)));
            let at = if disable {
                policy.update_at(start, false, || Ok::<_, ()>(1), || {});
                assert!(attempts(&mut policy, start, 7400, Ok(1)));
                7500
            } else {
                68_000
            };
            policy.invalidate_at(start + Duration::from_millis(at));
            assert!(
                attempts(&mut policy, start, at, Err(())),
                "no immediate retry, disable: {disable}"
            );
        }
    }

    #[test]
    fn office_watch_reconnect_has_a_new_generation() {
        let mut policy = WatchPolicy::<u8>::default();
        policy.update(true, || Ok::<_, ()>(1), || panic!("connect failed"));
        let before = policy.generation;
        policy.invalidate();
        policy.update(true, || Ok::<_, ()>(1), || panic!("connect failed"));
        assert_ne!(policy.generation, before);
        assert_eq!(policy.watch, Some(1));
    }

    #[test]
    fn office_watch_is_lazy_and_drops_when_disabled() {
        let attempts = Cell::new(0);
        let mut policy = WatchPolicy::<u8>::default();
        let connect = || {
            attempts.set(attempts.get() + 1);
            Ok::<_, ()>(1)
        };
        policy.update(false, connect, || panic!("connect failed"));
        assert_eq!(attempts.get(), 0);
        for _ in 0..3 {
            policy.update(true, connect, || panic!("connect failed"));
        }
        assert_eq!(attempts.get(), 1);
        assert_eq!(policy.watch, Some(1));
        policy.update(false, connect, || panic!("connect failed"));
        assert!(policy.watch.is_none());
        policy.update(true, connect, || panic!("connect failed"));
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn office_watch_connect_failure_is_reported_once() {
        let failures = Cell::new(0);
        let mut policy = WatchPolicy::<u8>::default();
        for enabled in [true, true, false, true, true] {
            policy.update(enabled, || Err(()), || failures.set(failures.get() + 1));
        }
        assert_eq!(failures.get(), 1);
    }
}
