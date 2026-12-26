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

#[cfg(test)]
mod tests {
    use super::*;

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
