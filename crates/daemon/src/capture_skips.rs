//! Short-lived identities of copies explicitly skipped by the user.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_SKIPS: usize = 128;
const SKIP_LIFETIME: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub(super) struct CaptureSkips {
    hashes: VecDeque<(String, Instant)>,
}

impl CaptureSkips {
    pub(super) fn contains(&mut self, hash: &str, now: Instant) -> bool {
        self.forget_expired(now);
        self.hashes.iter().any(|(known, _)| known == hash)
    }

    pub(super) fn remember(&mut self, hash: String, now: Instant) {
        self.forget_expired(now);
        // A newly consumed skip gets its own full lifetime and FIFO position.
        self.hashes.retain(|(known, _)| known != &hash);
        if self.hashes.len() == MAX_SKIPS {
            self.hashes.pop_front();
        }
        self.hashes.push_back((hash, now));
    }

    pub(super) fn forget_expired(&mut self, now: Instant) {
        self.hashes
            .retain(|(_, recorded)| now.saturating_duration_since(*recorded) < SKIP_LIFETIME);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round1_skip_memory_never_writes_to_profile() {
        let profile = std::env::temp_dir().join(format!("cm-skip-memory-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&profile).unwrap();
        let mut skips = CaptureSkips::default();
        let now = Instant::now();
        skips.remember("a".repeat(64), now);
        assert!(skips.contains(&"a".repeat(64), now));
        let files = std::fs::read_dir(&profile).unwrap().count();
        std::fs::remove_dir_all(&profile).unwrap();
        assert_eq!(files, 0, "skip identities must stay in memory");
    }

    #[test]
    fn round1_skip_memory_evicts_the_oldest_at_128() {
        let mut skips = CaptureSkips::default();
        let now = Instant::now();
        for index in 0..MAX_SKIPS {
            skips.remember(format!("{index:064x}"), now);
        }
        assert!(skips.contains(&format!("{:064x}", 0), now));
        skips.remember(format!("{:064x}", MAX_SKIPS), now);
        assert!(!skips.contains(&format!("{:064x}", 0), now));
        assert!(skips.contains(&format!("{:064x}", 1), now));
        assert_eq!(skips.hashes.len(), MAX_SKIPS);
    }

    #[test]
    fn round1_skip_memory_expires_each_identity_after_one_hour() {
        let mut skips = CaptureSkips::default();
        let now = Instant::now();
        skips.remember("old".into(), now);
        skips.remember("new".into(), now + Duration::from_secs(1));
        assert!(skips.contains("old", now + SKIP_LIFETIME - Duration::from_nanos(1)));
        assert!(!skips.contains("old", now + SKIP_LIFETIME));
        assert!(skips.contains("new", now + SKIP_LIFETIME));
        assert!(!skips.contains("new", now + SKIP_LIFETIME + Duration::from_secs(1)));
    }

    #[test]
    fn round1_repeated_skip_refreshes_only_that_identity() {
        let mut skips = CaptureSkips::default();
        let now = Instant::now();
        skips.remember("again".into(), now);
        skips.remember("other".into(), now);
        skips.remember("again".into(), now + Duration::from_secs(1));
        assert!(skips.contains("again", now + SKIP_LIFETIME));
        assert!(!skips.contains("other", now + SKIP_LIFETIME));
    }
}
