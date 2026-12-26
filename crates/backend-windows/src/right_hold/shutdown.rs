//! Decide when the hook may be removed after stop or quit.
use std::time::Duration;

pub(super) const REPLAY_WAIT: Duration = Duration::from_millis(500);
pub(super) const RELEASE_GRACE: Duration = Duration::from_secs(5);

pub(super) fn ready(elapsed: Duration, owes_release: bool, unseen: usize) -> bool {
    if owes_release {
        elapsed >= RELEASE_GRACE
    } else {
        unseen == 0 || elapsed >= REPLAY_WAIT
    }
}

/// Keep the same delivery path alive while waiting for tagged input.
pub(super) fn message<T>(
    stopping: bool,
    context: &mut T,
    wait: impl FnOnce(&mut T),
    poll: impl FnOnce(&mut T),
) {
    if stopping {
        poll(context);
    } else {
        wait(context);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix2_stopping_pumps_callbacks_until_replay_delivery() {
        use super::super::{machine::Point, Core};
        let mut core = Core::new(Point::default());
        core.expect_replay(2);
        for remaining in [1, 0] {
            message(
                true,
                &mut core,
                |_| panic!("shutdown must poll without blocking"),
                |core| {
                    assert!(!core.injected(true));
                },
            );
            assert_eq!(core.unseen_replay(), remaining);
            assert_eq!(
                ready(Duration::ZERO, false, core.unseen_replay()),
                remaining == 0
            );
        }
        let mut waits = 0;
        message(
            false,
            &mut waits,
            |n| *n += 1,
            |_| panic!("normal delivery should wait"),
        );
        assert_eq!(waits, 1);
    }

    #[test]
    fn stop_waits_for_the_tagged_replay_before_unhooking() {
        assert!(!ready(Duration::ZERO, false, 2));
        assert!(!ready(REPLAY_WAIT / 2, false, 1));
        assert!(ready(REPLAY_WAIT / 2, false, 0));
    }
    #[test]
    fn missing_replay_and_release_have_bounded_waits() {
        assert!(!ready(
            REPLAY_WAIT.checked_sub(Duration::from_millis(1)).unwrap(),
            false,
            1
        ));
        assert!(ready(REPLAY_WAIT, false, 1));
        assert!(!ready(
            RELEASE_GRACE.checked_sub(Duration::from_millis(1)).unwrap(),
            true,
            0
        ));
        assert!(ready(RELEASE_GRACE, true, 0));
    }
}
