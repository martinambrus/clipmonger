//! Decide when the hook may be removed after stop or quit.
use std::time::Duration;

pub(super) const REPLAY_WAIT: Duration = Duration::from_millis(500);
pub(super) const RELEASE_GRACE: Duration = Duration::from_secs(5);

pub(super) fn ready(
    elapsed: Duration,
    owes_release: bool,
    unseen: usize,
    passing_press: bool,
) -> bool {
    if unseen > 0 {
        return elapsed >= REPLAY_WAIT && !passing_press && !owes_release;
    }
    !owes_release || elapsed >= RELEASE_GRACE
}

/// The caller may return after this deadline, but an active sender or an
/// unacknowledged held press still owns the installed hook.
pub(super) fn timed_out(elapsed: Duration, unseen: usize, sending: bool) -> bool {
    elapsed >= REPLAY_WAIT && (unseen > 0 || sending)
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

/// Dispatch callbacks through a nonblocking poll during shutdown. An empty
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
    fn fix3_hook_pump_drains_inserted_replays_through_injected_callbacks() {
        use super::super::{
            finish_replay,
            machine::{Point, ReplayKind, Step},
            replay, Core,
        };
        use std::cell::{Cell, RefCell};
        for sent in 0..=2 {
            let core = RefCell::new(Core::new(Point::default()));
            let steps = [Step::MoveTo(Point::default()); 2];
            assert_eq!(
                finish_replay(
                    replay(
                        steps.len(),
                        |progress| core.borrow_mut().replay_progress(
                            ReplayKind::Queued,
                            &steps,
                            progress
                        ),
                        move || sent,
                    ),
                    |progress| core.borrow_mut().replay_progress(
                        ReplayKind::Queued,
                        &steps,
                        progress
                    ),
                ),
                sent == 2
            );
            let mut core = core.into_inner();
            assert_eq!(core.unseen_replay(), sent);
            let idles = Cell::new(0);
            for remaining in (0..sent).rev() {
                assert_eq!(
                    pump(
                        true,
                        &mut core,
                        |_| panic!("shutdown must not block awaiting posted messages"),
                        |core| {
                            assert!(!core.injected(false));
                            assert_eq!(core.unseen_replay(), remaining + 1);
                            assert!(!core.injected(true));
                            Read::Empty
                        },
                        || idles.set(idles.get() + 1),
                        &|_| panic!("empty queue is not an error")
                    ),
                    Message::Run
                );
                assert_eq!(core.unseen_replay(), remaining);
                assert_eq!(
                    ready(Duration::ZERO, false, core.unseen_replay(), false),
                    remaining == 0
                );
            }
            assert_eq!(idles.get(), sent);
            assert!(ready(Duration::ZERO, false, core.unseen_replay(), false));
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
        assert!(!ready(Duration::ZERO, false, 2, true));
        assert!(!ready(REPLAY_WAIT / 2, false, 1, true));
        assert!(ready(REPLAY_WAIT / 2, false, 0, true));
    }
    #[test]
    fn unseen_replay_timeout_keeps_the_hook_for_the_held_press() {
        assert!(!ready(REPLAY_WAIT, false, 1, true));
        assert!(!ready(RELEASE_GRACE * 2, false, 1, true));
    }

    #[test]
    fn missing_replay_and_release_have_bounded_waits() {
        assert!(!ready(
            REPLAY_WAIT.checked_sub(Duration::from_millis(1)).unwrap(),
            false,
            1,
            false
        ));
        assert!(ready(REPLAY_WAIT, false, 1, false));
        assert!(!ready(
            RELEASE_GRACE.checked_sub(Duration::from_millis(1)).unwrap(),
            true,
            0,
            false
        ));
        assert!(ready(RELEASE_GRACE, true, 0, false));
    }
}
