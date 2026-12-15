//! Keep the additional selection connection only while capture policy needs it.
pub(crate) struct WatchPolicy<W> {
    pub(crate) watch: Option<W>,
    pub(crate) generation: u64,
    retry_after: Option<std::time::Instant>,
    failure_logged: bool,
}

impl<W> Default for WatchPolicy<W> {
    fn default() -> Self {
        Self {
            watch: None,
            generation: 0,
            retry_after: None,
            failure_logged: false,
        }
    }
}

impl<W> WatchPolicy<W> {
    pub(crate) fn invalidate(&mut self) {
        self.watch = None;
        self.retry_after = None;
    }

    pub(crate) fn update<E>(
        &mut self,
        enabled: bool,
        connect: impl FnOnce() -> Result<W, E>,
        report: impl FnOnce(),
    ) {
        if !enabled {
            self.watch = None;
            self.retry_after = None;
            return;
        }
        if self.watch.is_some()
            || self
                .retry_after
                .is_some_and(|at| std::time::Instant::now() < at)
        {
            return;
        }
        self.retry_after = Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
        match connect() {
            Ok(watch) => {
                self.generation = self.generation.wrapping_add(1);
                self.watch = Some(watch);
            }
            Err(_) if !self.failure_logged => {
                self.failure_logged = true;
                report();
            }
            Err(_) => {}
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
