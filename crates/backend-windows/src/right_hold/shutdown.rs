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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Message {
    Run,
    Stop,
    Timer(usize),
}

pub(super) enum Read {
    Message(Message),
    End,
    Failed,
    Empty,
}

/// Dispatch callbacks through a nonblocking poll while awaiting replay or shutdown. An empty
/// queue still needs another iteration to drain input or reach the deadline.
pub(super) fn pump<T>(
    stopping: bool,
    context: &mut T,
    wait: impl FnOnce(&mut T) -> Read,
    poll: impl FnOnce(&mut T) -> Read,
    idle: impl FnOnce(),
    events: &impl Fn(super::Event),
) -> Message {
    let read = if stopping {
        poll(context)
    } else {
        wait(context)
    };
    match read {
        Read::Message(message) => message,
        Read::End => Message::Stop,
        Read::Failed => {
            events(super::Event::Failed {
                operation: "message_loop",
                class: "failed",
            });
            Message::Stop
        }
        Read::Empty => {
            idle();
            Message::Run
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_pump_waits_for_every_receipt_through_production_shutdown_ready() {
        use super::super::{
            machine::{Point, ReplayKind, Step},
            replay, Core,
        };
        use std::cell::{Cell, RefCell};
        for sent in 0..=2 {
            let core = RefCell::new(Core::new(Point::default()));
            core.borrow_mut().expect_replay(1);
            let old = core.borrow().replay_tag();
            let steps = [Step::MoveTo(Point::default()); 2];
            assert_eq!(
                replay(
                    steps.len(),
                    |progress| core.borrow_mut().replay_progress(
                        ReplayKind::Queued,
                        &steps,
                        progress
                    ),
                    || sent,
                ),
                sent == 2
            );
            let mut core = core.into_inner();
            let latest = core.replay_tag();
            let idles = Cell::new(0);
            for _ in 0..sent {
                assert!(!core.shutdown_ready(Duration::ZERO));
                assert_eq!(
                    pump(
                        true,
                        &mut core,
                        |_| panic!("shutdown must not block awaiting posted messages"),
                        |core| {
                            assert!(!core.injected_tag(0));
                            assert!(!core.shutdown_ready(Duration::ZERO));
                            assert!(!core.injected_tag(latest));
                            Read::Empty
                        },
                        || idles.set(idles.get() + 1),
                        &|_| panic!("empty queue is not an error"),
                    ),
                    Message::Run
                );
            }
            assert_eq!(idles.get(), sent);
            assert!(
                !core.shutdown_ready(Duration::ZERO),
                "the older receipt is still outstanding"
            );
            assert!(core.shutdown_ready(REPLAY_WAIT));
            core.injected_tag(old);
            assert!(core.shutdown_ready(Duration::ZERO));
            assert_eq!(core.finish_replays(), 0);
        }
    }

    #[test]
    fn fix3_hook_pump_maps_quit_errors_and_timers() {
        use std::cell::Cell;
        for stopping in [false, true] {
            for (read, expected) in [
                (Read::End, Message::Stop),
                (Read::Failed, Message::Stop),
                (Read::Message(Message::Timer(7)), Message::Timer(7)),
            ] {
                let failed = matches!(read, Read::Failed);
                let reported = Cell::new(false);
                let mut next = Some(read);
                assert_eq!(
                    pump(
                        stopping,
                        &mut next,
                        |next| {
                            assert!(!stopping);
                            next.take().unwrap()
                        },
                        |next| {
                            assert!(stopping);
                            next.take().unwrap()
                        },
                        || panic!("a message must not idle"),
                        &|event| {
                            assert!(matches!(
                                event,
                                super::super::Event::Failed {
                                    operation: "message_loop",
                                    class: "failed"
                                }
                            ));
                            reported.set(true);
                        }
                    ),
                    expected
                );
                assert_eq!(reported.get(), failed);
            }
        }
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
