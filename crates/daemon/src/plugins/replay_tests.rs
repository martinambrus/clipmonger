use super::*;
use crate::test_dir::TestDir;
use clipmonger_core::Store;

fn replay(name: &str, check: impl FnOnce(&DaemonState, CaptureEvents, Vec<uuid::Uuid>)) {
    let profile = TestDir(
        std::env::temp_dir().join(format!("cm-plugin-replay-{name}-{}", std::process::id())),
    );
    std::fs::create_dir_all(&profile).unwrap();
    let state = DaemonState::new(Store::open(&profile).unwrap());
    let events = state.plugin_captures_for_test();
    let held = (0..crate::history_lock::HELD_COPIES)
        .map(|_| uuid::Uuid::now_v7())
        .collect::<Vec<_>>();
    state.plugin_held_captured(&held);
    check(&state, events, held);
}

#[test]
fn a_live_capture_during_replay_is_not_lost() {
    replay("live", |state, events, held| {
        let live = uuid::Uuid::now_v7();
        state.plugin_captured(live);
        let delivered = (0..=held.len())
            .filter_map(|_| events.recv_timeout(Duration::from_millis(100)).ok())
            .collect::<Vec<_>>();
        assert!(
            delivered.contains(&live),
            "live capture was dropped during replay"
        );
    });
}

#[test]
fn live_captures_follow_all_held_ids_in_order() {
    replay("order", |state, events, mut expected| {
        // Free one slot while the old feeder is still backlogged.
        assert_eq!(
            events.recv_timeout(Duration::from_secs(2)),
            Ok(expected.remove(0))
        );
        for _ in 0..4 {
            let live = uuid::Uuid::now_v7();
            state.plugin_captured(live);
            expected.push(live);
        }
        let delivered = (0..expected.len())
            .filter_map(|_| events.recv_timeout(Duration::from_millis(100)).ok())
            .collect::<Vec<_>>();
        assert_eq!(
            delivered, expected,
            "live captures must follow every held id"
        );
    });
}

#[test]
fn a_replay_queue_keeps_only_a_bounded_set_of_the_newest_ids() {
    replay("bounded", |state, events, mut expected| {
        for _ in 0..EVENT_QUEUE + 7 {
            let live = uuid::Uuid::now_v7();
            state.plugin_captured(live);
            expected.push(live);
        }
        let delivered = events.try_iter().collect::<Vec<_>>();
        assert_eq!(delivered.len(), CAPTURE_QUEUE);
        assert_eq!(delivered, expected[expected.len() - CAPTURE_QUEUE..]);
    });
}
