//! Hold the right mouse button to open the popup (Windows only). [`machine`]
//! decides what happens to each event, `Core` adds when a press may be held,
//! and `hook` talks to Windows.

#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
#[allow(unsafe_code)]
mod hook;
mod machine;
mod shutdown;
pub mod trace;
#[cfg(windows)]
#[allow(unsafe_code)]
mod trace_windows;

use std::collections::VecDeque;

use machine::{physical, Action, Button, Input, Machine, Point, ReplayKind, State, Step};

#[cfg(windows)]
pub use hook::{bring_to_front, install, Hook};
#[cfg(windows)]
pub use trace_windows::stop_notice;

/// A right press held long enough.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    /// Where the press went down, in physical screen pixels.
    pub x: i32,
    pub y: i32,
    /// The top-level `HWND` then under the pointer.
    pub window: Option<i64>,
}

/// What came of bringing the window under a hold to the front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fronted {
    InFront,
    /// Windows kept another window in front.
    Refused,
    /// The desktop or a taskbar: no program to paste into.
    Shell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Held(Held),
    Failed {
        operation: &'static str,
        class: &'static str,
    },
}

/// What a press is judged by. Asked inside the hook callback, so no answer may
/// wait on another process.
pub(crate) trait Desktop {
    fn popup_open(&self) -> bool;
    fn full_screen_in_front(&self) -> bool;
    /// The top-level window, and whether it is one of Clipmonger's.
    fn window_at(&self, at: Point) -> Option<(i64, bool)>;
    fn we_are_elevated(&self) -> Option<bool>;
    /// Whether the process of the window runs elevated.
    fn elevated(&self, window: i64) -> Option<bool>;
    /// Left and right are swapped.
    fn swapped(&self) -> bool;
    /// Whether the physical button is down.
    fn button_down(&self, button: Button) -> bool;
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Press {
    pub hold: bool,
    /// The event is none of our business: the state machine must not handle it.
    pub bypass: bool,
    pub window: Option<i64>,
}

/// Windows drops input injected into a more privileged process without an
/// error, so a click held back over one could never be handed back.
fn out_of_reach(desktop: &impl Desktop, window: i64) -> bool {
    desktop.we_are_elevated() != Some(true) && desktop.elevated(window) != Some(false)
}

/// Whether a button other than the one this right press came from is down.
/// Leaving that one out makes the answer the same before and after Windows
/// records the press.
fn another_button_down(desktop: &impl Desktop) -> bool {
    use Button::{Left, Middle, Right, X1, X2};
    let own = physical(Right, desktop.swapped());
    [Left, Right, Middle, X1, X2]
        .into_iter()
        .any(|button| button != own && desktop.button_down(button))
}

pub(crate) fn look(desktop: &impl Desktop, at: Point) -> Press {
    let window = desktop.window_at(at);
    if window.is_some_and(|(window, _)| out_of_reach(desktop, window)) {
        return Press {
            bypass: true,
            ..Press::default()
        };
    }
    // A right press with another button down cancels a drag; held back, it
    // would drop what is dragged instead.
    if desktop.popup_open() || desktop.full_screen_in_front() || another_button_down(desktop) {
        return Press::default();
    }
    match window {
        Some((_, true)) => Press::default(),
        other => Press {
            hold: true,
            bypass: false,
            window: other.map(|(window, _)| window),
        },
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ReplayProgress {
    Expected(usize),
    Finished(usize),
}

/// Register callbacks before starting injection on a separate thread. The hook
/// owner must keep pumping until `finished`, then account for refused input.
pub(super) fn replay(
    count: usize,
    mut progress: impl FnMut(ReplayProgress),
    inject: impl FnOnce() -> usize + Send + 'static,
) -> Replay {
    progress(ReplayProgress::Expected(count));
    Replay {
        count,
        thread: std::thread::Builder::new()
            .name("right-hold-replay".into())
            .spawn(inject)
            .ok(),
    }
}

pub(super) struct Replay {
    count: usize,
    thread: Option<std::thread::JoinHandle<usize>>,
}

impl Replay {
    pub fn finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }

    /// Called only after `finished`, so joining cannot block hook dispatch.
    pub fn finish(self, mut progress: impl FnMut(ReplayProgress)) -> bool {
        let sent = self.thread.map_or(0, |thread| thread.join().unwrap_or(0));
        progress(ReplayProgress::Finished(sent));
        sent == self.count
    }
}

#[cfg(test)]
fn finish_replay(replay: Replay, progress: impl FnMut(ReplayProgress)) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !replay.finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "replay worker did not finish"
        );
        std::thread::yield_now();
    }
    replay.finish(progress)
}

/// The hook's state, without the operating system.
pub(crate) struct Core {
    machine: Machine,
    pending: VecDeque<Action>,
    accepting: bool,
    window: Option<i64>,
    unseen_replay: usize,
    consumed: Vec<Button>,
}

#[cfg(windows)]
pub(super) struct Snapshot {
    owes_release: bool,
    unseen_replay: usize,
    accepting: bool,
    machine: State,
}

#[cfg(windows)]
impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("owes_release", &self.owes_release)
            .field("unseen_replay", &self.unseen_replay)
            .field("accepting", &self.accepting)
            .field("machine", &self.machine)
            .finish()
    }
}

impl Core {
    pub fn new(drag: Point) -> Self {
        Core {
            machine: Machine::new(drag),
            pending: VecDeque::new(),
            accepting: false,
            window: None,
            unseen_replay: 0,
            consumed: Vec::new(),
        }
    }

    /// The message loop runs, so a held press can be timed and handed back.
    pub fn ready(&mut self) {
        self.accepting = true;
    }

    pub fn accepting(&self) -> bool {
        self.accepting
    }

    /// Handle physical input using the same desktop dispatch as the hook.
    pub fn mouse_on(&mut self, desktop: &impl Desktop, input: Input, at: Point) -> bool {
        let press = if input == Input::Down(Button::Right) && self.accepting() {
            look(desktop, at)
        } else {
            Press::default()
        };
        // Windows does not record a swallowed press in its async button state.
        self.mouse(input, at, press)
    }

    /// Stop through the hook's desktop entry point without querying its swallowed press.
    pub fn stop_on(&mut self, _desktop: &impl Desktop) {
        self.stop();
    }

    /// Returns whether to swallow the event. `press` matters for a right press only.
    pub fn mouse(&mut self, input: Input, at: Point, press: Press) -> bool {
        if let Input::Down(button) | Input::Up(button) = input {
            if let Some(index) = self.consumed.iter().position(|b| *b == button) {
                self.consumed.remove(index);
                if input == Input::Up(button) {
                    return true;
                }
            }
        }
        if input == Input::Down(Button::Right) {
            if press.bypass {
                // An earlier hold may still wait for a release that was lost,
                // and would take this press's release for its own.
                self.pending.extend(self.machine.abandon());
                return false;
            }
            self.window = press.window;
        }
        let decision = self.machine.mouse(input, at, self.accepting && press.hold);
        self.pending.extend(decision.actions);
        decision.swallow
    }

    pub fn delay_elapsed(&mut self, press: u64) {
        let actions = self.machine.delay_elapsed(press);
        self.pending.extend(actions);
    }

    pub fn replay_progress(&mut self, kind: ReplayKind, steps: &[Step], progress: ReplayProgress) {
        match progress {
            ReplayProgress::Expected(count) => self.expect_replay(count),
            ReplayProgress::Finished(sent) => self.replay_result(kind, steps, sent),
        }
    }

    pub fn expect_replay(&mut self, count: usize) {
        self.unseen_replay += count;
    }

    pub fn injected(&mut self, replay: bool) -> bool {
        if replay {
            self.replay_seen();
        }
        false
    }

    pub fn replay_seen(&mut self) {
        self.unseen_replay = self.unseen_replay.saturating_sub(1);
    }

    pub fn unseen_replay(&self) -> usize {
        self.unseen_replay
    }

    pub fn sent(&mut self) {
        self.machine.sent();
    }

    pub fn replay_result(&mut self, kind: ReplayKind, steps: &[Step], sent: usize) {
        let sent = sent.min(steps.len());
        self.unseen_replay = self.unseen_replay.saturating_sub(steps.len() - sent);
        if sent == steps.len() {
            self.sent();
            return;
        }
        self.machine.cancelled();
        let missing = &steps[sent..];
        for button in [
            Button::Left,
            Button::Right,
            Button::Middle,
            Button::X1,
            Button::X2,
        ] {
            let up = Step::Up(button);
            let down = Step::Down(button);
            if missing.contains(&down)
                && !missing.contains(&up)
                && !self.discard_following_release(button)
            {
                if button == Button::Right {
                    let origin = steps
                        .iter()
                        .find_map(|step| match step {
                            Step::MoveTo(at) => Some(*at),
                            _ => None,
                        })
                        .unwrap_or_default();
                    self.machine.consume_press(origin);
                } else if !self.consumed.contains(&button) {
                    self.consumed.push(button);
                }
            }
            if kind != ReplayKind::LostRelease && !missing.contains(&down) && missing.contains(&up)
            {
                self.pending.push_front(self.machine.repair_release(button));
            }
        }
    }

    /// Input already swallowed behind a refused press must not replay a lone
    /// release. A later press supersedes a release that never arrived.
    fn discard_following_release(&mut self, button: Button) -> bool {
        let mut accounted = false;
        for action in &mut self.pending {
            if let Action::Replay(_, steps) = action {
                if !accounted && steps.contains(&Step::Down(button)) {
                    accounted = true;
                } else if !accounted && steps.contains(&Step::Up(button)) {
                    steps.retain(|step| *step != Step::Up(button));
                    accounted = true;
                }
            }
        }
        self.pending.retain(|action| {
            if let Action::Replay(_, steps) = action {
                if steps.iter().all(|step| matches!(step, Step::MoveTo(_))) {
                    self.machine.cancelled();
                    return false;
                }
            }
            true
        });
        accounted
    }

    /// No new holds; a held press goes back to programs.
    pub fn stop(&mut self) {
        self.accepting = false;
        let actions = self.machine.stop();
        self.pending.extend(actions);
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn next_action(&mut self) -> Option<Action> {
        self.pending.pop_front()
    }

    /// A replayed press still has its physical release to come. Retain the hook
    /// if its injected down has not been acknowledged at the replay deadline.
    pub fn passing_press(&self) -> bool {
        matches!(self.machine.state(), State::Passing)
    }

    /// A consumed hold keeps the hook swallowing until release or the stop grace expires.
    pub fn owes_release(&self) -> bool {
        matches!(self.machine.state(), State::Opened { .. }) || !self.consumed.is_empty()
    }

    #[cfg(windows)]
    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            owes_release: self.owes_release(),
            unseen_replay: self.unseen_replay(),
            accepting: self.accepting,
            machine: self.machine.state(),
        }
    }

    #[cfg(windows)]
    pub(super) fn trace_state(&self, event: std::fmt::Arguments<'_>) {
        trace::record(format_args!("{event} core={:?}", self.snapshot()));
    }

    /// The window under the right press.
    pub fn window(&self) -> Option<i64> {
        self.window
    }
}

#[cfg(test)]
mod tests {
    use super::machine::{ReplayKind, Step};
    use super::*;

    const AT: Point = Point { x: 100, y: 200 };
    const DOWN: Input = Input::Down(Button::Right);

    #[derive(Clone, Copy)]
    struct Fake {
        popup: bool,
        full_screen: bool,
        window: Option<(i64, bool)>,
        we_elevated: Option<bool>,
        elevated: Option<bool>,
        swapped: bool,
        down: &'static [Button],
    }

    impl Desktop for Fake {
        fn popup_open(&self) -> bool {
            self.popup
        }
        fn full_screen_in_front(&self) -> bool {
            self.full_screen
        }
        fn window_at(&self, _: Point) -> Option<(i64, bool)> {
            self.window
        }
        fn we_are_elevated(&self) -> Option<bool> {
            self.we_elevated
        }
        fn elevated(&self, _: i64) -> Option<bool> {
            self.elevated
        }
        fn swapped(&self) -> bool {
            self.swapped
        }
        fn button_down(&self, button: Button) -> bool {
            self.down.contains(&button)
        }
    }

    const OTHER: Fake = Fake {
        popup: false,
        full_screen: false,
        window: Some((7, false)),
        we_elevated: Some(false),
        elevated: Some(false),
        swapped: false,
        down: &[],
    };

    fn core() -> Core {
        Core::new(Point { x: 4, y: 4 })
    }

    fn ready() -> Core {
        let mut core = core();
        core.ready();
        core
    }

    fn press(core: &mut Core, desktop: Fake) -> bool {
        core.mouse(DOWN, AT, look(&desktop, AT))
    }

    fn actions(core: &mut Core) -> Vec<Action> {
        std::iter::from_fn(|| core.next_action()).collect()
    }

    fn assert_passes(mut core: Core, desktop: Fake) {
        assert!(!press(&mut core, desktop));
        assert!(!core.has_pending());
    }

    #[test]
    fn a_press_over_our_own_window_passes() {
        assert_passes(
            ready(),
            Fake {
                window: Some((7, true)),
                ..OTHER
            },
        );
    }

    #[test]
    fn a_press_with_a_full_screen_window_in_front_passes() {
        assert_passes(
            ready(),
            Fake {
                full_screen: true,
                ..OTHER
            },
        );
    }

    #[test]
    fn a_press_with_the_popup_open_passes() {
        assert_passes(
            ready(),
            Fake {
                popup: true,
                ..OTHER
            },
        );
    }

    #[test]
    fn a_press_before_ready_or_after_stop_passes() {
        assert_passes(core(), OTHER);
        let mut stopped = ready();
        stopped.stop();
        assert!(!stopped.accepting());
        assert_passes(stopped, OTHER);
    }

    #[test]
    fn a_press_over_another_window_is_held_and_reports_it() {
        let mut core = ready();
        assert!(press(&mut core, OTHER));
        assert_eq!(actions(&mut core), [Action::StartDelay(1)]);
        core.delay_elapsed(1);
        assert_eq!(actions(&mut core), [Action::Open(AT)]);
        assert_eq!(core.window(), Some(7));
        assert!(core.owes_release());
    }

    #[test]
    fn stop_hands_back_a_held_press() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        core.stop();
        assert_eq!(
            actions(&mut core),
            [
                Action::CancelDelay,
                Action::Replay(
                    ReplayKind::Press,
                    vec![Step::MoveTo(AT), Step::Down(Button::Right)]
                ),
            ]
        );
        assert!(!core.owes_release());
    }

    #[test]
    fn stop_keeps_an_opened_hold_consumed_until_release() {
        let mut core = ready();
        press(&mut core, OTHER);
        core.delay_elapsed(1);
        actions(&mut core);
        core.stop();
        assert!(!core.accepting());
        assert!(core.owes_release());
        assert!(
            actions(&mut core).is_empty(),
            "the popup must receive no replayed press"
        );
        assert!(core.mouse(UP, AT, Press::default()));
        assert_eq!(actions(&mut core), [Action::ReleaseSwallowed]);
        assert!(!core.owes_release());
    }

    #[test]
    fn rejected_stop_replay_swallows_the_matching_release() {
        for sent in 0..2 {
            let mut core = ready();
            press(&mut core, OTHER);
            actions(&mut core);
            core.stop();
            let queued = actions(&mut core);
            let Action::Replay(_, steps) = &queued[1] else {
                panic!("expected a held press")
            };
            core.expect_replay(steps.len());
            core.replay_result(ReplayKind::Press, steps, sent);
            for _ in 0..sent {
                core.replay_seen();
            }
            assert_eq!(
                core.unseen_replay(),
                0,
                "refused input is not awaiting delivery"
            );
            assert!(core.owes_release());
            assert!(core.mouse(UP, AT, Press::default()));
            assert!(!core.owes_release());
            assert_eq!(actions(&mut core), [Action::ReleaseSwallowed]);
        }
    }

    #[test]
    fn rejected_press_drops_a_release_already_queued_behind_it() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        core.stop();
        let queued = actions(&mut core);
        let Action::Replay(_, steps) = &queued[1] else {
            panic!("expected a held press")
        };
        assert!(core.mouse(UP, AT, Press::default()));
        core.expect_replay(steps.len());
        core.replay_result(ReplayKind::Press, steps, 0);
        assert!(
            actions(&mut core).is_empty(),
            "a release without a delivered press must never replay"
        );
        assert!(!core.owes_release());
    }

    #[test]
    fn partly_inserted_click_repairs_the_missing_release() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        assert!(core.mouse(UP, AT, Press::default()));
        actions(&mut core);
        let steps = [Step::Down(Button::Right), Step::Up(Button::Right)];
        core.expect_replay(steps.len());
        core.replay_result(ReplayKind::Click, &steps, 1);
        core.replay_seen();
        assert_eq!(core.unseen_replay(), 0);
        assert_eq!(
            actions(&mut core),
            [Action::Replay(
                ReplayKind::LostRelease,
                vec![Step::Up(Button::Right)]
            )]
        );
    }

    #[test]
    fn rejected_queued_release_gets_one_repair_attempt() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        core.stop();
        let queued = actions(&mut core);
        let Action::Replay(_, steps) = &queued[1] else {
            panic!("expected a held press")
        };
        assert!(core.mouse(UP, AT, Press::default()));
        core.expect_replay(steps.len());
        core.replay_result(ReplayKind::Press, steps, steps.len());
        for _ in steps {
            core.replay_seen();
        }
        assert!(matches!(
            actions(&mut core).as_slice(),
            [Action::Replay(ReplayKind::Queued, _)]
        ));
        let release = [Step::Up(Button::Right)];
        core.expect_replay(1);
        core.replay_result(ReplayKind::Queued, &release, 0);
        assert_eq!(core.unseen_replay(), 0);
        assert_eq!(
            actions(&mut core),
            [Action::Replay(ReplayKind::LostRelease, release.to_vec())]
        );
        core.expect_replay(1);
        core.replay_result(ReplayKind::LostRelease, &release, 0);
        assert!(
            actions(&mut core).is_empty(),
            "a refused repair must not retry forever"
        );
    }

    #[test]
    fn fix3_swallowed_press_moves_one_pixel_then_releases_as_a_click() {
        let mut core = ready();
        assert!(core.mouse_on(&OTHER, DOWN, AT));
        assert_eq!(actions(&mut core), [Action::StartDelay(1)]);
        let moved = Point { x: AT.x + 1, ..AT };
        assert!(!core.mouse_on(&OTHER, Input::Move, moved));
        assert_eq!(actions(&mut core), []);
        assert!(core.mouse_on(&OTHER, UP, moved));
        assert_eq!(
            actions(&mut core),
            [
                Action::CancelDelay,
                Action::Replay(
                    ReplayKind::Click,
                    vec![
                        Step::MoveTo(AT),
                        Step::Down(Button::Right),
                        Step::MoveTo(moved),
                        Step::Up(Button::Right),
                    ]
                ),
            ]
        );
    }

    #[test]
    fn fix3_swallowed_press_far_move_replays_press_before_move() {
        let mut core = ready();
        assert!(core.mouse_on(&OTHER, DOWN, AT));
        actions(&mut core);
        let moved = Point { x: 500, y: 600 };
        assert!(core.mouse_on(&OTHER, Input::Move, moved));
        assert_eq!(
            actions(&mut core),
            [
                Action::CancelDelay,
                Action::Replay(
                    ReplayKind::Press,
                    vec![
                        Step::MoveTo(AT),
                        Step::Down(Button::Right),
                        Step::MoveTo(moved),
                    ]
                ),
            ]
        );
    }

    #[test]
    fn fix3_swallowed_press_stop_replays_then_physical_release_passes() {
        let mut core = ready();
        assert!(core.mouse_on(&OTHER, DOWN, AT));
        actions(&mut core);
        core.stop_on(&OTHER);
        let steps = vec![Step::MoveTo(AT), Step::Down(Button::Right)];
        assert_eq!(
            actions(&mut core),
            [
                Action::CancelDelay,
                Action::Replay(ReplayKind::Press, steps.clone()),
            ]
        );
        core.expect_replay(steps.len());
        core.replay_result(ReplayKind::Press, &steps, steps.len());
        assert!(!core.mouse_on(&OTHER, UP, AT));
        assert_eq!(actions(&mut core), []);
    }

    #[test]
    fn fix3_swallowed_press_small_move_still_opens_after_delay() {
        let mut core = ready();
        assert!(core.mouse_on(&OTHER, DOWN, AT));
        actions(&mut core);
        core.mouse_on(&OTHER, Input::Move, Point { x: AT.x + 1, ..AT });
        core.delay_elapsed(1);
        assert_eq!(actions(&mut core), [Action::Open(AT)]);
    }

    #[test]
    fn fix2_refused_other_button_press_consumes_its_release() {
        for button in [Button::Left, Button::Middle, Button::X1, Button::X2] {
            let mut core = ready();
            core.expect_replay(1);
            core.replay_result(ReplayKind::Queued, &[Step::Down(button)], 0);
            assert!(core.owes_release());
            assert!(core.mouse(Input::Up(button), AT, Press::default()));
            assert!(!core.owes_release());
            assert!(actions(&mut core).iter().all(
                |a| !matches!(a, Action::Replay(_, steps) if steps.contains(&Step::Up(button)))
            ));
        }
    }

    #[test]
    fn fix2_partly_inserted_other_button_click_repairs_release_once() {
        for button in [Button::Left, Button::Middle, Button::X1, Button::X2] {
            let mut core = ready();
            core.expect_replay(2);
            core.replay_result(
                ReplayKind::Queued,
                &[Step::Down(button), Step::Up(button)],
                1,
            );
            assert_eq!(
                actions(&mut core),
                [Action::Replay(
                    ReplayKind::LostRelease,
                    vec![Step::Up(button)]
                )]
            );
            core.expect_replay(1);
            core.replay_result(ReplayKind::LostRelease, &[Step::Up(button)], 0);
            assert_eq!(actions(&mut core), []);
        }
    }

    #[test]
    fn refused_other_press_removes_queued_release_without_losing_other_input() {
        let mut core = ready();
        core.pending.push_back(Action::Replay(
            ReplayKind::Queued,
            vec![
                Step::MoveTo(AT),
                Step::Up(Button::Left),
                Step::Up(Button::Middle),
            ],
        ));
        core.expect_replay(1);
        core.replay_result(ReplayKind::Queued, &[Step::Down(Button::Left)], 0);
        assert_eq!(
            actions(&mut core),
            [Action::Replay(
                ReplayKind::Queued,
                vec![Step::MoveTo(AT), Step::Up(Button::Middle)]
            )]
        );
        assert!(!core.owes_release());
    }

    #[test]
    fn replay_injection_runs_off_the_hook_thread() {
        let hook_thread = std::thread::current().id();
        let replay = replay(
            1,
            |_| {},
            move || usize::from(std::thread::current().id() != hook_thread),
        );
        assert!(finish_replay(replay, |_| {}));
    }

    #[test]
    fn hook_can_dispatch_callbacks_and_queue_release_while_sender_is_busy() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        core.stop();
        actions(&mut core);
        let steps = [Step::Down(Button::Right)];
        let (resume, wait) = std::sync::mpsc::channel();
        let replay = replay(
            1,
            |progress| core.replay_progress(ReplayKind::Press, &steps, progress),
            move || {
                wait.recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
                1
            },
        );
        assert!(!replay.finished());
        assert_eq!(core.unseen_replay(), 1);
        assert!(!core.injected(true));
        assert_eq!(core.unseen_replay(), 0);
        assert!(shutdown::timed_out(
            shutdown::REPLAY_WAIT,
            core.unseen_replay(),
            !replay.finished()
        ));
        assert!(!shutdown::timed_out(
            shutdown::REPLAY_WAIT / 2,
            core.unseen_replay(),
            !replay.finished()
        ));
        assert!(core.mouse(UP, AT, Press::default()));
        resume.send(()).unwrap();
        assert!(finish_replay(replay, |progress| core.replay_progress(
            ReplayKind::Press,
            &steps,
            progress
        )));
        assert!(matches!(
            actions(&mut core).as_slice(),
            [Action::Replay(ReplayKind::Queued, _)]
        ));
    }

    #[test]
    fn failed_sender_retires_the_replay_and_consumes_its_release() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        core.stop();
        actions(&mut core);
        let steps = [Step::Down(Button::Right)];
        let replay = replay(
            1,
            |progress| core.replay_progress(ReplayKind::Press, &steps, progress),
            || panic!("sender failed"),
        );
        assert!(!finish_replay(replay, |progress| core.replay_progress(
            ReplayKind::Press,
            &steps,
            progress
        )));
        assert_eq!(core.unseen_replay(), 0);
        assert!(core.owes_release());
        assert!(core.mouse(UP, AT, Press::default()));
        assert!(!core.owes_release());
    }

    #[test]
    fn timeout_retains_an_unseen_press_until_its_physical_release() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        core.stop();
        actions(&mut core);
        let steps = [Step::Down(Button::Right)];
        core.expect_replay(1);
        core.replay_result(ReplayKind::Press, &steps, 1);
        assert!(core.passing_press());
        assert!(shutdown::timed_out(
            shutdown::REPLAY_WAIT,
            core.unseen_replay(),
            false
        ));
        assert!(!shutdown::timed_out(shutdown::REPLAY_WAIT, 0, false));
        assert!(!shutdown::ready(
            shutdown::REPLAY_WAIT,
            core.owes_release(),
            core.unseen_replay(),
            core.passing_press()
        ));
        assert!(!core.mouse(UP, AT, Press::default()));
        assert!(!core.passing_press());
        assert!(shutdown::ready(
            shutdown::REPLAY_WAIT,
            core.owes_release(),
            core.unseen_replay(),
            core.passing_press()
        ));
        assert!(!core.mouse(DOWN, AT, Press::default()));
        assert!(!core.accepting());
    }

    #[test]
    fn stop_replay_plan_keeps_the_press_when_the_pointer_has_not_moved() {
        let mut core = ready();
        assert!(press(&mut core, OTHER));
        actions(&mut core);
        core.stop();
        let queued = actions(&mut core);
        let Action::Replay(ReplayKind::Press, steps) = &queued[1] else {
            panic!("expected a held press")
        };
        assert_eq!(machine::place(steps, Some(AT)), [Step::Down(Button::Right)]);
        assert!(core.mouse(UP, AT, Press::default()));
        assert!(matches!(
            actions(&mut core).as_slice(),
            [Action::Replay(ReplayKind::Queued, _)]
        ));
    }

    #[test]
    fn fix2_replay_counts_inserted_events_and_callbacks_but_not_refusals() {
        for sent in 0..=2 {
            let mut core = ready();
            let steps = [Step::MoveTo(AT), Step::MoveTo(AT)];
            assert_eq!(
                finish_replay(
                    replay(
                        steps.len(),
                        |progress| core.replay_progress(ReplayKind::Queued, &steps, progress),
                        move || sent,
                    ),
                    |progress| core.replay_progress(ReplayKind::Queued, &steps, progress),
                ),
                sent == 2
            );
            assert_eq!(core.unseen_replay(), sent);
            assert!(!core.injected(false));
            assert_eq!(core.unseen_replay(), sent);
            for _ in 0..sent {
                assert!(!core.injected(true));
            }
            assert_eq!(core.unseen_replay(), 0);
        }
    }

    const UP: Input = Input::Up(Button::Right);
    const ELEVATED: Fake = Fake {
        window: Some((9, false)),
        elevated: Some(true),
        ..OTHER
    };

    #[test]
    fn a_press_over_a_window_out_of_reach_never_reaches_the_machine() {
        for elevated in [Some(true), None] {
            for we_elevated in [Some(false), None] {
                let mut core = ready();
                let desktop = Fake {
                    we_elevated,
                    elevated,
                    ..ELEVATED
                };
                assert!(!press(&mut core, desktop), "{elevated:?} {we_elevated:?}");
                assert!(!core.has_pending());
                assert_eq!(core.machine.state(), State::Idle);
                assert!(!core.mouse(UP, AT, Press::default()));
                assert!(!core.has_pending());
            }
        }
    }

    #[test]
    fn a_press_over_a_window_out_of_reach_ends_a_held_press() {
        let mut core = ready();
        press(&mut core, OTHER);
        actions(&mut core);
        assert!(!press(&mut core, ELEVATED));
        assert_eq!(actions(&mut core), [Action::CancelDelay]);
        assert_eq!(core.machine.state(), State::Idle);
        assert!(!core.owes_release());
        core.delay_elapsed(1);
        assert!(!core.has_pending());
        assert!(!core.mouse(UP, AT, Press::default()));
        assert!(!core.has_pending());
    }

    #[test]
    fn a_press_over_a_window_out_of_reach_ends_an_opened_hold() {
        let mut core = ready();
        press(&mut core, OTHER);
        core.delay_elapsed(1);
        actions(&mut core);
        assert!(!press(&mut core, ELEVATED));
        assert!(!core.has_pending());
        assert_eq!(core.machine.state(), State::Idle);
        assert!(!core.owes_release());
        core.delay_elapsed(1);
        assert!(!core.mouse(UP, AT, Press::default()));
        assert!(!core.has_pending());
    }

    #[test]
    fn an_elevated_process_holds_over_an_elevated_window() {
        let desktop = Fake {
            we_elevated: Some(true),
            ..ELEVATED
        };
        assert!(press(&mut ready(), desktop));
    }

    #[test]
    fn a_press_with_another_button_down_passes() {
        use Button::{Left, Middle, Right, X1, X2};
        for (swapped, down) in [
            (false, &[Left] as &[Button]),
            (false, &[Middle]),
            (false, &[X1]),
            (false, &[X2]),
            (true, &[Right]),
        ] {
            let desktop = Fake {
                swapped,
                down,
                ..OTHER
            };
            assert_passes(ready(), desktop);
        }
    }

    #[test]
    fn the_button_of_the_press_itself_does_not_count() {
        for (swapped, down) in [
            (false, &[Button::Right] as &[Button]),
            (true, &[Button::Left]),
        ] {
            let desktop = Fake {
                swapped,
                down,
                ..OTHER
            };
            assert!(press(&mut ready(), desktop), "swapped {swapped}");
        }
    }
}
