//! Controls for foreground UIPI decisions, cached queries and replay receipts.
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use super::reach::{IntegritySource, Reach};
use super::watch::ReplayWatch;
use super::*;

struct Source {
    foreground: Cell<Option<i64>>,
    pid: Cell<Option<u32>>,
    level: Cell<Option<u32>>,
    reads: Cell<usize>,
}

impl Source {
    fn new(level: Option<u32>) -> Self {
        Self {
            foreground: Cell::new(Some(10)),
            pid: Cell::new(Some(20)),
            level: Cell::new(level),
            reads: Cell::new(0),
        }
    }
}

impl IntegritySource for Source {
    fn foreground(&self) -> Option<i64> {
        self.foreground.get()
    }
    fn process_id(&self, _: i64) -> Option<u32> {
        self.pid.get()
    }
    fn level(&self, _: u32) -> Option<u32> {
        self.reads.set(self.reads.get() + 1);
        self.level.get()
    }
}

#[test]
fn foreground_and_pointer_compare_actual_integrity_levels() {
    for own in [None, Some(0x1000), Some(0x2000), Some(0x3000), Some(0x4000)] {
        for target in [None, Some(0x1000), Some(0x2000), Some(0x3000), Some(0x4000)] {
            let source = Source::new(target);
            let mut reach = Reach::new(own);
            let blocked = match (own, target) {
                (Some(own), Some(target)) => target > own,
                (None, target) => target.is_some_and(|level| level > 0x2000),
                (Some(_), None) => true,
            };
            assert_eq!(reach.pointer_out_of_reach(&source, 11), blocked);
            assert_eq!(reach.foreground_out_of_reach(&source), blocked);
        }
    }
}

#[test]
fn foreground_cache_keys_both_window_and_process_and_caches_denial() {
    let source = Source::new(Some(0x2000));
    let mut reach = Reach::new(Some(0x2000));
    for _ in 0..5 {
        assert!(!reach.foreground_out_of_reach(&source));
    }
    assert_eq!(source.reads.get(), 1);
    source.foreground.set(Some(11));
    assert!(!reach.foreground_out_of_reach(&source));
    assert_eq!(source.reads.get(), 2);
    source.pid.set(Some(21)); // The same HWND was reused by another process.
    source.level.set(None); // Includes access denied.
    assert!(reach.foreground_out_of_reach(&source));
    assert!(reach.foreground_out_of_reach(&source));
    assert_eq!(source.reads.get(), 3);
    source.foreground.set(None);
    assert!(!reach.foreground_out_of_reach(&source));
    source.foreground.set(Some(11));
    source.level.set(Some(0x2000));
    assert!(!reach.foreground_out_of_reach(&source));
    assert_eq!(source.reads.get(), 4);
    source.pid.set(None);
    assert!(reach.foreground_out_of_reach(&source));
    source.pid.set(Some(21));
    source.level.set(Some(0x3000));
    assert!(reach.foreground_out_of_reach(&source));
    assert_eq!(source.reads.get(), 5);
}

struct Screen {
    foreground: Source,
    reach: RefCell<Reach>,
}

impl Desktop for Screen {
    fn popup_open(&self) -> bool {
        false
    }
    fn full_screen_in_front(&self) -> bool {
        false
    }
    fn window_at(&self, _: Point) -> Option<(i64, bool)> {
        Some((7, false))
    }
    fn window_out_of_reach(&self, window: i64) -> bool {
        self.reach
            .borrow()
            .pointer_out_of_reach(&Source::new(Some(0x2000)), window)
    }
    fn foreground_out_of_reach(&self) -> bool {
        self.reach
            .borrow_mut()
            .foreground_out_of_reach(&self.foreground)
    }
    fn swapped(&self) -> bool {
        false
    }
    fn button_down(&self, _: Button) -> bool {
        false
    }
}

#[test]
fn elevated_foreground_bypasses_the_press_and_release_over_a_normal_window() {
    for level in [Some(0x3000), None] {
        let screen = Screen {
            foreground: Source::new(level),
            reach: RefCell::new(Reach::new(Some(0x2000))),
        };
        let mut core = Core::new(Point { x: 4, y: 4 });
        core.ready();
        assert!(!core.mouse_on(&screen, Input::Down(Button::Right), Point::default()));
        assert!(!core.mouse_on(&screen, Input::Up(Button::Right), Point::default()));
        assert!(!core.has_pending());
        assert_eq!(core.machine.state(), State::Idle);
    }
}

#[test]
fn elevated_foreground_cancels_an_earlier_hold_without_a_replay() {
    let screen = Screen {
        foreground: Source::new(Some(0x2000)),
        reach: RefCell::new(Reach::new(Some(0x2000))),
    };
    let mut core = Core::new(Point { x: 4, y: 4 });
    core.ready();
    assert!(core.mouse_on(&screen, Input::Down(Button::Right), Point::default()));
    assert!(matches!(core.next_action(), Some(Action::StartDelay(1))));
    screen.foreground.foreground.set(Some(12));
    screen.foreground.level.set(Some(0x3000));
    assert!(!core.mouse_on(&screen, Input::Down(Button::Right), Point::default()));
    assert_eq!(core.next_action(), Some(Action::CancelDelay));
    assert!(!core.has_pending());
    core.delay_elapsed(1);
    assert!(!core.has_pending());
    assert!(!core.mouse_on(&screen, Input::Up(Button::Right), Point::default()));
}

#[test]
fn stop_replay_is_rejected_if_foreground_became_elevated() {
    let screen = Screen {
        foreground: Source::new(Some(0x2000)),
        reach: RefCell::new(Reach::new(Some(0x2000))),
    };
    let mut core = Core::new(Point::default());
    core.ready();
    assert!(core.mouse_on(&screen, Input::Down(Button::Right), Point::default()));
    core.next_action();
    core.stop_on(&screen);
    assert_eq!(core.next_action(), Some(Action::CancelDelay));
    let Some(Action::Replay(kind, steps)) = core.next_action() else {
        panic!("expected stop replay")
    };
    // Focus changes even after stop was requested, before the pending send.
    screen.foreground.foreground.set(Some(12));
    screen.foreground.level.set(Some(0x3000));
    assert!(core.reject_unreachable_replay(&screen, kind, &steps));
    assert!(!core.replay_waiting());
    assert!(core.mouse_on(&screen, Input::Up(Button::Right), Point::default()));
    assert!(!core.owes_release());
    assert!(core.shutdown_ready(Duration::ZERO));
}

#[test]
fn late_callbacks_from_a_lost_replay_cannot_complete_a_new_replay() {
    let mut watch = ReplayWatch::default();
    let now = Instant::now();
    let old = watch.expect(2, now);
    let new = watch.expect(2, now);
    assert_ne!(old, new);
    watch.seen(old);
    watch.seen(old);
    watch.seen(old);
    watch.seen(old);
    assert!(
        watch.waiting(),
        "old callbacks cannot complete the new batch"
    );
    watch.seen(new);
    assert!(watch.waiting(), "the new batch needs both callbacks");
    watch.seen(new);
    assert!(!watch.waiting());
    watch.seen(new);
    assert_eq!(watch.finish(), 0);
}

#[test]
fn unseen_click_replays_expire_once_without_stopping_or_further_input() {
    let mut watch = ReplayWatch::default();
    let now = Instant::now();
    let old = watch.expect(4, now);
    watch.seen(old);
    watch.refused(1);
    let new = watch.expect(2, now + Duration::from_millis(100));
    watch.seen(new);
    watch.seen(new);
    assert!(watch.waiting(), "the old batch still needs two callbacks");
    assert_eq!(
        watch.expire(
            (now + shutdown::REPLAY_WAIT)
                .checked_sub(Duration::from_millis(1))
                .unwrap()
        ),
        0
    );
    assert_eq!(watch.expire(now + shutdown::REPLAY_WAIT), 2);
    assert_eq!(watch.expire(now + shutdown::REPLAY_WAIT), 0);
    assert_eq!(watch.expire(now + Duration::from_secs(10)), 0);
}

#[test]
fn refused_and_fully_seen_replays_never_warn_or_hold_shutdown() {
    let now = Instant::now();
    let mut watch = ReplayWatch::default();
    let id = watch.expect(3, now);
    watch.seen(id);
    watch.refused(2);
    assert!(!watch.waiting());
    assert_eq!(watch.expire(now + shutdown::REPLAY_WAIT), 0);
    let id = watch.expect(2, now);
    watch.seen(id);
    watch.seen(id);
    assert_eq!(watch.expire(now + shutdown::REPLAY_WAIT), 0);
}

#[test]
fn shutdown_waits_for_older_receipts_after_the_newest_batch_is_refused() {
    for refused in [false, true] {
        let mut core = Core::new(Point::default());
        core.expect_replay(2);
        let old = core.replay_tag();
        core.expect_replay(1);
        let latest = core.replay_tag();
        if refused {
            core.replay_result(ReplayKind::Queued, &[Step::MoveTo(Point::default())], 0);
        } else {
            core.injected_tag(latest);
        }
        assert!(core.replay_waiting());
        assert!(
            !core.shutdown_ready(Duration::ZERO),
            "older batch still needs its callbacks"
        );
        assert!(!core.shutdown_ready(
            shutdown::REPLAY_WAIT
                .checked_sub(Duration::from_millis(1))
                .unwrap()
        ));
        assert!(
            core.shutdown_ready(shutdown::REPLAY_WAIT),
            "the cap belongs to the stop, not the latest batch"
        );
        core.injected_tag(old);
        assert!(!core.shutdown_ready(Duration::ZERO));
        core.injected_tag(old);
        assert!(core.shutdown_ready(Duration::ZERO));
    }
}

#[test]
fn unknown_own_integrity_holds_ordinary_windows_and_blocks_only_known_higher_levels() {
    let mut reach = Reach::new(None);
    for (target, blocked) in [
        (Some(0x1000), false),
        (Some(0x2000), false),
        (Some(0x3000), true),
        (None, false),
    ] {
        let source = Source::new(target);
        assert_eq!(
            reach.pointer_out_of_reach(&source, 11),
            blocked,
            "target {target:?}"
        );
        reach = Reach::new(None);
        assert_eq!(
            reach.foreground_out_of_reach(&source),
            blocked,
            "target {target:?}"
        );
    }
    let source = Source::new(None);
    source.pid.set(None);
    assert!(!reach.pointer_out_of_reach(&source, 11));
    assert!(!reach.foreground_out_of_reach(&source));
    let screen = Screen {
        foreground: Source::new(Some(0x2000)),
        reach: RefCell::new(Reach::new(None)),
    };
    let mut core = Core::new(Point::default());
    core.ready();
    assert!(core.mouse_on(&screen, Input::Down(Button::Right), Point::default()));
    assert_eq!(core.next_action(), Some(Action::StartDelay(1)));
}

#[test]
fn unknown_own_integrity_reports_one_count_only_warning_at_startup() {
    let events = RefCell::new(Vec::new());
    let mut reach = Reach::start(None, &|event| events.borrow_mut().push(event));
    for _ in 0..10 {
        reach.foreground_out_of_reach(&Source::new(Some(0x2000)));
        reach.pointer_out_of_reach(&Source::new(None), 11);
    }
    assert_eq!(*events.borrow(), [Event::IntegrityUnknown { count: 1 }]);
    let _known = Reach::start(Some(0x2000), &|event| events.borrow_mut().push(event));
    assert_eq!(events.borrow().len(), 1);
}

#[test]
fn a_foreground_that_becomes_elevated_during_the_delay_replays_a_click_without_opening() {
    for level in [Some(0x3000), None] {
        let screen = Screen {
            foreground: Source::new(Some(0x2000)),
            reach: RefCell::new(Reach::new(Some(0x2000))),
        };
        let mut core = Core::new(Point { x: 4, y: 4 });
        core.ready();
        let at = Point { x: 20, y: 30 };
        assert!(core.mouse_on(&screen, Input::Down(Button::Right), at));
        assert_eq!(core.next_action(), Some(Action::StartDelay(1)));
        screen.foreground.foreground.set(Some(12));
        screen.foreground.level.set(level);
        core.delay_elapsed_on(&screen, 1);
        assert!(
            !core.has_pending(),
            "no popup or premature press replay for this hold"
        );
        assert!(
            !core.owes_release(),
            "the press is still a click, not a consumed popup hold"
        );
        // Even if focus returns, this press must never open the popup.
        screen.foreground.foreground.set(Some(13));
        screen.foreground.level.set(Some(0x2000));
        core.delay_elapsed_on(&screen, 1);
        assert!(!core.has_pending());
        assert!(core.mouse_on(&screen, Input::Up(Button::Right), at));
        assert_eq!(core.next_action(), Some(Action::CancelDelay));
        assert_eq!(
            core.next_action(),
            Some(Action::Replay(
                ReplayKind::Click,
                vec![
                    Step::MoveTo(at),
                    Step::Down(Button::Right),
                    Step::MoveTo(at),
                    Step::Up(Button::Right)
                ]
            ))
        );
        assert!(!core.has_pending());
        // The next press can hold normally again; a stale timer cannot block it.
        assert!(core.mouse_on(&screen, Input::Down(Button::Right), at));
        assert_eq!(core.next_action(), Some(Action::StartDelay(2)));
        core.delay_elapsed_on(&screen, 1);
        assert!(!core.has_pending());
        core.delay_elapsed_on(&screen, 2);
        assert_eq!(core.next_action(), Some(Action::Open(at)));
    }
}
