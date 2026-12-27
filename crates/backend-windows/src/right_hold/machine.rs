//! Decides what happens to each mouse event while "hold the right button to open" is on.
//!
//! No operating system calls: the caller feeds events in, swallows or passes the event as told,
//! and carries out the actions later, in order, outside the hook callback.
//!
//! A replay is carried out some time after it was decided, and more real events can arrive in
//! between. Letting one of those pass would put it ahead of the replay, so while a replay is
//! outstanding every button and wheel event is swallowed and replayed behind it.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// Buttons as programs see them, after any swapping of left and right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Move,
    Down(Button),
    Up(Button),
    Wheel { horizontal: bool, delta: i16 },
}

/// One thing to inject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    MoveTo(Point),
    Down(Button),
    Up(Button),
    Wheel { horizontal: bool, delta: i16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayKind {
    /// The button came up before the delay: the whole click.
    Click,
    /// The hold turned into something else: the press, so that it carries on normally.
    Press,
    /// The release that never arrived for a press programs already have.
    LostRelease,
    /// A later event that must not overtake an outstanding replay.
    Queued,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Start the hold delay; report its end with [`Machine::delay_elapsed`] and this number.
    StartDelay(u64),
    CancelDelay,
    /// Inject these steps as one batch, then call [`Machine::sent`].
    Replay(ReplayKind, Vec<Step>),
    Open(Point),
    /// The release that ends a hold which opened something was swallowed.
    ReleaseSwallowed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    pub swallow: bool,
    pub actions: Vec<Action>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    /// The press is swallowed and no program knows about it.
    Held {
        press: u64,
        origin: Point,
    },
    /// Programs have the press.
    Passing,
    /// The hold was consumed; no program should receive its press or release.
    Opened {
        origin: Point,
    },
}

pub struct Machine {
    state: State,
    drag: Point,
    origin: Point,
    presses: u64,
    outstanding: u32,
}

impl Machine {
    /// `drag` is how far the pointer may stray from the press on each axis and still be a hold.
    pub fn new(drag: Point) -> Self {
        Machine {
            state: State::Idle,
            drag,
            origin: Point::default(),
            presses: 0,
            outstanding: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    fn transition(&mut self, to: State, reason: &'static str) {
        if self.state != to {
            super::trace::record(format_args!(
                "event=transition from={:?} to={to:?} reason={reason}",
                self.state
            ));
        }
        self.state = to;
    }

    /// `may_hold` is read for a right press only: the feature is on and nothing is full screen.
    pub fn mouse(&mut self, input: Input, at: Point, may_hold: bool) -> Decision {
        let mut actions = Vec::new();
        let swallow = match (self.state, input) {
            (state, Input::Down(Button::Right)) => {
                // A second press means the release was lost. Only a passed press left
                // programs holding the button.
                match state {
                    State::Held { .. } => actions.push(Action::CancelDelay),
                    State::Passing => self.replay(
                        ReplayKind::LostRelease,
                        vec![Step::MoveTo(self.origin), Step::Up(Button::Right)],
                        &mut actions,
                    ),
                    State::Idle | State::Opened { .. } => {}
                }
                self.origin = at;
                if may_hold {
                    self.presses += 1;
                    self.transition(
                        State::Held {
                            press: self.presses,
                            origin: at,
                        },
                        "mouse.right_down.hold",
                    );
                    actions.push(Action::StartDelay(self.presses));
                    true
                } else {
                    self.transition(State::Passing, "mouse.right_down.pass");
                    self.forward(input, at, &mut actions)
                }
            }
            (State::Held { origin, .. }, Input::Up(Button::Right)) => {
                let mut steps = press_steps(origin);
                steps.extend([Step::MoveTo(at), Step::Up(Button::Right)]);
                self.transition(State::Idle, "mouse.right_up");
                actions.push(Action::CancelDelay);
                self.replay(ReplayKind::Click, steps, &mut actions);
                true
            }
            (State::Held { origin, .. }, Input::Move) => {
                let far = at.x.abs_diff(origin.x) > self.drag.x.unsigned_abs()
                    || at.y.abs_diff(origin.y) > self.drag.y.unsigned_abs();
                if far {
                    // Passed on, this move would reach programs before the press does.
                    let mut steps = press_steps(origin);
                    steps.push(Step::MoveTo(at));
                    self.end_hold(steps, &mut actions, "mouse.move.drag");
                }
                far
            }
            (State::Held { origin, .. }, Input::Down(_) | Input::Wheel { .. }) => {
                let mut steps = press_steps(origin);
                steps.extend(step(input).into_iter().flat_map(|s| [Step::MoveTo(at), s]));
                self.end_hold(steps, &mut actions, "mouse.other_down_or_wheel");
                true
            }
            (State::Passing, Input::Up(Button::Right)) => {
                self.transition(State::Idle, "mouse.right_up");
                self.forward(input, at, &mut actions)
            }
            (State::Opened { .. }, Input::Up(Button::Right)) => {
                self.transition(State::Idle, "mouse.right_up");
                actions.push(Action::ReleaseSwallowed);
                true
            }
            // Includes a right release nobody here saw the press of: programs may well have it.
            _ => self.forward(input, at, &mut actions),
        };
        Decision { swallow, actions }
    }

    /// The delay started for press number `press` is over.
    pub fn delay_elapsed(&mut self, press: u64) -> Vec<Action> {
        match self.state {
            State::Held {
                press: held,
                origin,
            } if held == press => {
                self.transition(State::Opened { origin }, "delay_elapsed");
                vec![Action::Open(origin)]
            }
            _ => Vec::new(),
        }
    }

    /// A right press went by that this machine is not to see, so a press still kept from
    /// programs lost its release: forget it. A passed press keeps its own release.
    pub fn abandon(&mut self) -> Vec<Action> {
        match self.state {
            State::Held { .. } => {
                self.transition(State::Idle, "abandon");
                vec![Action::CancelDelay]
            }
            State::Opened { .. } => {
                self.transition(State::Idle, "abandon");
                Vec::new()
            }
            State::Idle | State::Passing => Vec::new(),
        }
    }

    /// One [`Action::Replay`] has been injected.
    pub fn sent(&mut self) {
        self.outstanding = self.outstanding.saturating_sub(1);
    }

    /// Retire a refused replay without crediting its input as delivered.
    pub fn cancelled(&mut self) {
        self.outstanding = self.outstanding.saturating_sub(1);
    }

    /// A replayed press was refused and its physical release is still due.
    pub fn consume_press(&mut self, origin: Point) {
        if self.state == State::Passing {
            self.transition(State::Opened { origin }, "consume_refused_press");
        }
    }

    /// Finish a click whose press was inserted but whose release was refused.
    pub fn repair_release(&mut self, button: Button) -> Action {
        self.outstanding += 1;
        Action::Replay(ReplayKind::LostRelease, vec![Step::Up(button)])
    }

    /// Hand back a press still waiting for its delay. An opened hold remains
    /// consumed, so the hook must keep swallowing its release during shutdown.
    pub fn stop(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        if let State::Held { origin, .. } = self.state {
            self.end_hold(press_steps(origin), &mut actions, "stop");
        }
        actions
    }

    fn end_hold(&mut self, steps: Vec<Step>, actions: &mut Vec<Action>, reason: &'static str) {
        self.transition(State::Passing, reason);
        actions.push(Action::CancelDelay);
        self.replay(ReplayKind::Press, steps, actions);
    }

    fn replay(&mut self, kind: ReplayKind, steps: Vec<Step>, actions: &mut Vec<Action>) {
        self.outstanding += 1;
        actions.push(Action::Replay(kind, steps));
    }

    /// Lets an event through, behind any outstanding replay. Returns whether to swallow it.
    fn forward(&mut self, input: Input, at: Point, actions: &mut Vec<Action>) -> bool {
        match step(input) {
            Some(step) if self.outstanding > 0 => {
                let steps = vec![Step::MoveTo(at), step];
                self.replay(ReplayKind::Queued, steps, actions);
                true
            }
            _ => false,
        }
    }
}

fn step(input: Input) -> Option<Step> {
    match input {
        Input::Move => None,
        Input::Down(button) => Some(Step::Down(button)),
        Input::Up(button) => Some(Step::Up(button)),
        Input::Wheel { horizontal, delta } => Some(Step::Wheel { horizontal, delta }),
    }
}

/// The right press where it really happened.
fn press_steps(origin: Point) -> Vec<Step> {
    vec![Step::MoveTo(origin), Step::Down(Button::Right)]
}

/// What to inject for the steps of a replay, with `pointer` where the pointer is just
/// before. In a replay every button and wheel step follows a move to the point where it
/// happened, and a move at the very end is one that was swallowed. Moves to where the
/// pointer already is are left out. The pointer goes back unless a swallowed move or a
/// press ends the batch: with the button down, going back would be a drag. An unknown
/// pointer keeps every move.
pub fn place(steps: &[Step], pointer: Option<Point>) -> Vec<Step> {
    let mut placed = Vec::with_capacity(steps.len() + 1);
    let mut here = pointer;
    for &step in steps {
        if let Step::MoveTo(to) = step {
            if here == Some(to) {
                continue;
            }
            // Stays unknown, so that no later move is left out.
            here = here.map(|_| to);
        }
        placed.push(step);
    }
    let stays = matches!(steps.last(), Some(Step::MoveTo(_) | Step::Down(_)));
    if let Some(back) = pointer.filter(|&back| !stays && here != Some(back)) {
        placed.push(Step::MoveTo(back));
    }
    placed
}

/// Injected buttons are physical ones, which the system swaps again on the way to programs.
pub fn physical(button: Button, swapped: bool) -> Button {
    match button {
        Button::Left if swapped => Button::Right,
        Button::Right if swapped => Button::Left,
        other => other,
    }
}

/// A pixel offset on the virtual desktop in the 0..65536 units of absolute mouse input,
/// rounded up so that the system's rounding down returns the same pixel.
pub fn absolute(offset: i32, extent: i32) -> i32 {
    let extent = i64::from(extent.max(1));
    let offset = i64::from(offset).clamp(0, extent - 1);
    // The offset is below the extent, so the result is at most 65536.
    i32::try_from((offset * 65536 + extent - 1) / extent).unwrap_or(i32::MAX)
}

#[cfg(test)]
// The random walk casts numbers below a few dozen.
#[allow(clippy::cast_possible_truncation)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const R: Button = Button::Right;
    const L: Button = Button::Left;
    const O: Point = Point { x: 100, y: 200 };

    fn at(dx: i32, dy: i32) -> Point {
        Point {
            x: O.x + dx,
            y: O.y + dy,
        }
    }

    fn machine() -> Machine {
        Machine::new(Point { x: 4, y: 4 })
    }

    fn held() -> Machine {
        let mut m = machine();
        m.mouse(Input::Down(R), O, true);
        m
    }

    fn passing() -> Machine {
        let mut m = machine();
        m.mouse(Input::Down(R), O, false);
        m
    }

    fn opened() -> Machine {
        let mut m = held();
        m.delay_elapsed(1);
        m
    }

    fn pass() -> Decision {
        Decision {
            swallow: false,
            actions: vec![],
        }
    }

    fn swallow(actions: Vec<Action>) -> Decision {
        Decision {
            swallow: true,
            actions,
        }
    }

    fn replay(kind: ReplayKind, steps: &[Step]) -> Action {
        Action::Replay(kind, steps.to_vec())
    }

    #[test]
    fn fix2_lost_release_is_repaired_at_the_original_press() {
        let mut m = passing();
        let d = m.mouse(Input::Down(R), at(500, 500), true);
        assert!(d.actions.contains(&replay(
            ReplayKind::LostRelease,
            &[Step::MoveTo(O), Step::Up(R)]
        )));
    }

    #[test]
    fn idle_right_press_is_held() {
        let mut m = machine();
        let d = m.mouse(Input::Down(R), O, true);
        assert_eq!(d, swallow(vec![Action::StartDelay(1)]));
        assert_eq!(
            m.state(),
            State::Held {
                press: 1,
                origin: O
            }
        );
    }

    #[test]
    fn refused_right_press_passes() {
        let mut m = machine();
        assert_eq!(m.mouse(Input::Down(R), O, false), pass());
        assert_eq!(m.state(), State::Passing);
    }

    #[test]
    fn idle_passes_everything_else() {
        let mut m = machine();
        for input in [
            Input::Move,
            Input::Down(L),
            Input::Up(L),
            Input::Wheel {
                horizontal: false,
                delta: 120,
            },
            // A press from before the hook was installed.
            Input::Up(R),
        ] {
            assert_eq!(m.mouse(input, O, true), pass(), "{input:?}");
            assert_eq!(m.state(), State::Idle);
        }
    }

    #[test]
    fn early_release_replays_the_click() {
        let mut m = held();
        let d = m.mouse(Input::Up(R), O, false);
        assert_eq!(
            d,
            swallow(vec![
                Action::CancelDelay,
                replay(
                    ReplayKind::Click,
                    &[Step::MoveTo(O), Step::Down(R), Step::MoveTo(O), Step::Up(R)]
                ),
            ])
        );
        assert_eq!(m.state(), State::Idle);
    }

    #[test]
    fn click_after_jitter_presses_where_the_press_was() {
        let mut m = held();
        let d = m.mouse(Input::Up(R), at(2, 1), false);
        assert_eq!(
            d.actions[1],
            replay(
                ReplayKind::Click,
                &[
                    Step::MoveTo(O),
                    Step::Down(R),
                    Step::MoveTo(at(2, 1)),
                    Step::Up(R)
                ]
            )
        );
    }

    #[test]
    fn move_within_the_threshold_keeps_holding() {
        let mut m = held();
        for p in [at(4, 4), at(-4, -4), at(0, 0)] {
            assert_eq!(m.mouse(Input::Move, p, false), pass());
            assert!(matches!(m.state(), State::Held { .. }));
        }
    }

    #[test]
    fn move_past_the_threshold_on_either_axis_becomes_a_drag() {
        for p in [at(5, 0), at(-5, 0), at(0, 5), at(0, -5)] {
            let mut m = held();
            let d = m.mouse(Input::Move, p, false);
            let steps = [Step::MoveTo(O), Step::Down(R), Step::MoveTo(p)];
            assert_eq!(
                d,
                swallow(vec![Action::CancelDelay, replay(ReplayKind::Press, &steps)])
            );
            assert_eq!(m.state(), State::Passing);
        }
    }

    #[test]
    fn another_button_or_the_wheel_follows_the_press() {
        let cases = [
            (Input::Down(L), Step::Down(L)),
            (Input::Down(Button::Middle), Step::Down(Button::Middle)),
            (Input::Down(Button::X1), Step::Down(Button::X1)),
            (Input::Down(Button::X2), Step::Down(Button::X2)),
            (
                Input::Wheel {
                    horizontal: false,
                    delta: -120,
                },
                Step::Wheel {
                    horizontal: false,
                    delta: -120,
                },
            ),
            (
                Input::Wheel {
                    horizontal: true,
                    delta: 120,
                },
                Step::Wheel {
                    horizontal: true,
                    delta: 120,
                },
            ),
        ];
        for (input, then) in cases {
            let mut m = held();
            let d = m.mouse(input, O, false);
            assert_eq!(
                d,
                swallow(vec![
                    Action::CancelDelay,
                    replay(
                        ReplayKind::Press,
                        &[Step::MoveTo(O), Step::Down(R), Step::MoveTo(O), then]
                    ),
                ]),
                "{input:?}"
            );
            assert_eq!(m.state(), State::Passing);
        }
    }

    #[test]
    fn another_buttons_release_passes_while_holding() {
        let mut m = held();
        assert_eq!(m.mouse(Input::Up(L), O, false), pass());
        assert!(matches!(m.state(), State::Held { .. }));
    }

    #[test]
    fn the_delay_opens_at_the_press() {
        let mut m = held();
        assert_eq!(m.delay_elapsed(1), vec![Action::Open(O)]);
        assert_eq!(m.state(), State::Opened { origin: O });
        assert_eq!(m.delay_elapsed(1), vec![]);
    }

    #[test]
    fn passing_passes_everything_until_the_release() {
        let mut m = passing();
        for input in [Input::Move, Input::Down(L), Input::Up(L)] {
            assert_eq!(m.mouse(input, at(50, 50), true), pass());
            assert_eq!(m.state(), State::Passing);
        }
        assert_eq!(m.mouse(Input::Up(R), O, false), pass());
        assert_eq!(m.state(), State::Idle);
    }

    #[test]
    fn opened_swallows_the_release_and_nothing_else() {
        let mut m = opened();
        assert_eq!(m.mouse(Input::Move, at(90, 90), false), pass());
        assert_eq!(m.mouse(Input::Down(L), O, false), pass());
        assert_eq!(
            m.mouse(Input::Up(R), O, false),
            swallow(vec![Action::ReleaseSwallowed])
        );
        assert_eq!(m.state(), State::Idle);
    }

    #[test]
    fn lost_release_while_held_drops_the_unseen_press() {
        let mut m = held();
        let d = m.mouse(Input::Down(R), at(9, 9), true);
        assert_eq!(d, swallow(vec![Action::CancelDelay, Action::StartDelay(2)]));
        assert_eq!(
            m.state(),
            State::Held {
                press: 2,
                origin: at(9, 9)
            }
        );
    }

    #[test]
    fn lost_release_while_passing_releases_first() {
        let mut m = passing();
        let d = m.mouse(Input::Down(R), O, true);
        assert_eq!(
            d,
            swallow(vec![
                replay(ReplayKind::LostRelease, &[Step::MoveTo(O), Step::Up(R)]),
                Action::StartDelay(1),
            ])
        );
    }

    #[test]
    fn lost_release_then_refused_press_stays_behind_the_release() {
        let mut m = passing();
        let d = m.mouse(Input::Down(R), O, false);
        assert_eq!(
            d,
            swallow(vec![
                replay(ReplayKind::LostRelease, &[Step::MoveTo(O), Step::Up(R)]),
                replay(ReplayKind::Queued, &[Step::MoveTo(O), Step::Down(R)]),
            ])
        );
        assert_eq!(m.state(), State::Passing);
    }

    #[test]
    fn lost_release_after_opening_starts_afresh() {
        let mut m = opened();
        let d = m.mouse(Input::Down(R), O, true);
        assert_eq!(d, swallow(vec![Action::StartDelay(2)]));

        let mut m = opened();
        assert_eq!(m.mouse(Input::Down(R), O, false), pass());
        assert_eq!(m.state(), State::Passing);
    }

    #[test]
    fn late_timer_for_an_earlier_press_does_nothing() {
        let mut m = held();
        m.mouse(Input::Up(R), O, false);
        assert_eq!(m.delay_elapsed(1), vec![]);
        m.mouse(Input::Down(R), O, true);
        assert_eq!(m.delay_elapsed(1), vec![]);
        assert!(matches!(m.state(), State::Held { press: 2, .. }));
        assert_eq!(m.delay_elapsed(2), vec![Action::Open(O)]);
    }

    #[test]
    fn events_do_not_overtake_an_outstanding_replay() {
        let mut m = held();
        m.mouse(Input::Move, at(10, 0), false);
        assert_eq!(m.mouse(Input::Move, at(11, 0), false), pass());
        assert_eq!(
            m.mouse(Input::Up(R), at(11, 0), false),
            swallow(vec![replay(
                ReplayKind::Queued,
                &[Step::MoveTo(at(11, 0)), Step::Up(R)]
            )])
        );
        m.sent();
        // The queued release is itself still outstanding.
        assert!(m.mouse(Input::Down(L), O, false).swallow);
        m.sent();
        m.sent();
        assert_eq!(m.mouse(Input::Up(L), O, false), pass());
    }

    #[test]
    fn abandoning_a_held_press_cancels_its_delay() {
        let mut m = held();
        assert_eq!(m.abandon(), vec![Action::CancelDelay]);
        assert_eq!(m.state(), State::Idle);
        assert_eq!(m.delay_elapsed(1), vec![]);
        assert_eq!(m.mouse(Input::Up(R), O, false), pass());
    }

    #[test]
    fn abandoning_an_opened_hold_lets_the_next_release_pass() {
        let mut m = opened();
        assert_eq!(m.abandon(), vec![]);
        assert_eq!(m.state(), State::Idle);
        assert_eq!(m.mouse(Input::Up(R), O, false), pass());
    }

    #[test]
    fn abandoning_changes_nothing_when_no_press_is_kept_back() {
        let mut m = machine();
        assert_eq!(m.abandon(), vec![]);
        assert_eq!(m.state(), State::Idle);

        let mut m = passing();
        assert_eq!(m.abandon(), vec![]);
        assert_eq!(m.state(), State::Passing);
        assert_eq!(m.mouse(Input::Up(R), O, false), pass());
    }

    #[test]
    fn stopping_a_withheld_press_replays_before_an_early_release() {
        let mut m = held();
        assert_eq!(
            m.stop(),
            vec![
                Action::CancelDelay,
                replay(ReplayKind::Press, &[Step::MoveTo(O), Step::Down(R)])
            ]
        );
        assert_eq!(m.state(), State::Passing);
        assert_eq!(
            m.mouse(Input::Up(R), at(2, 1), false),
            swallow(vec![replay(
                ReplayKind::Queued,
                &[Step::MoveTo(at(2, 1)), Step::Up(R)]
            )])
        );
        m.sent();
        m.sent();
        assert_eq!(m.outstanding, 0);
        assert_eq!(m.state(), State::Idle);
    }

    #[test]
    fn stopping_a_withheld_press_returns_it_before_hook_removal() {
        let mut m = held();
        let actions = m.stop();
        assert_eq!(replayed(&actions), [Step::MoveTo(O), Step::Down(R)]);
        m.sent();
        assert_eq!(m.state(), State::Passing);
        assert!(m.stop().is_empty(), "the press is replayed only once");
        assert!(m.delay_elapsed(1).is_empty(), "a stopped delay cannot open");
        assert_eq!(m.mouse(Input::Up(R), at(1, 1), false), pass());
        assert_eq!(m.state(), State::Idle);
    }

    #[test]
    fn stopping_an_opened_hold_with_a_lost_release_never_injects_a_press() {
        let mut m = opened();
        assert_eq!(m.stop(), Vec::<Action>::new());
        assert!(matches!(m.state(), State::Opened { .. }));
        assert_eq!(m.stop(), Vec::<Action>::new());
        assert_eq!(m.outstanding, 0);
    }

    #[test]
    fn stopping_hands_back_a_held_press_and_leaves_passed_presses_alone() {
        let mut m = held();
        assert_eq!(
            m.stop(),
            vec![
                Action::CancelDelay,
                replay(ReplayKind::Press, &[Step::MoveTo(O), Step::Down(R)])
            ]
        );
        assert_eq!(machine().stop(), vec![]);
        assert_eq!(passing().stop(), vec![]);
    }

    #[test]
    fn swapped_buttons_exchange_left_and_right_only() {
        assert_eq!(physical(R, false), R);
        assert_eq!(physical(R, true), L);
        assert_eq!(physical(L, true), R);
        assert_eq!(physical(Button::Middle, true), Button::Middle);
    }

    #[test]
    fn absolute_units_round_trip_to_the_same_pixel() {
        for extent in [800, 1366, 1920, 2560, 5760, 11520] {
            for pixel in 0..extent {
                let back = i64::from(absolute(pixel, extent)) * i64::from(extent) / 65536;
                assert_eq!(back, i64::from(pixel), "extent {extent}");
            }
        }
    }

    /// The steps of the only replay among the actions.
    fn replayed(actions: &[Action]) -> &[Step] {
        let mut all = actions.iter().filter_map(|action| match action {
            Action::Replay(_, steps) => Some(steps.as_slice()),
            _ => None,
        });
        let steps = all.next().expect("a replay");
        assert_eq!(all.next(), None, "one replay");
        steps
    }

    const WHEEL: Step = Step::Wheel {
        horizontal: false,
        delta: -120,
    };

    fn click() -> Vec<Step> {
        let d = held().mouse(Input::Up(R), O, false);
        replayed(&d.actions).to_vec()
    }

    #[test]
    fn a_click_with_the_pointer_still_there_adds_no_moves() {
        assert_eq!(place(&click(), Some(O)), [Step::Down(R), Step::Up(R)]);
    }

    #[test]
    fn a_click_is_delivered_where_it_happened_after_the_pointer_moved_on() {
        assert_eq!(
            place(&click(), Some(at(30, 40))),
            [
                Step::MoveTo(O),
                Step::Down(R),
                Step::Up(R),
                Step::MoveTo(at(30, 40)),
            ]
        );
    }

    #[test]
    fn a_queued_click_lands_at_its_own_point() {
        let mut m = held();
        m.mouse(Input::Up(R), O, false);
        let down = m.mouse(Input::Down(L), at(50, 0), false);
        let up = m.mouse(Input::Up(L), at(50, 0), false);
        // The pointer is further on by the time each is injected. Moving back
        // with the button down would drag.
        assert_eq!(
            place(replayed(&down.actions), Some(at(90, 0))),
            [Step::MoveTo(at(50, 0)), Step::Down(L)]
        );
        assert_eq!(
            place(replayed(&up.actions), Some(at(90, 0))),
            [
                Step::MoveTo(at(50, 0)),
                Step::Up(L),
                Step::MoveTo(at(90, 0))
            ]
        );
    }

    #[test]
    fn a_press_handed_back_does_not_drag_to_the_pointer() {
        let steps = held().stop();
        assert_eq!(
            place(replayed(&steps), Some(at(30, 40))),
            [Step::MoveTo(O), Step::Down(R)]
        );
    }

    #[test]
    fn a_queued_wheel_turns_where_it_was_turned() {
        let mut m = held();
        m.mouse(Input::Up(R), O, false);
        let wheel = Input::Wheel {
            horizontal: false,
            delta: -120,
        };
        let d = m.mouse(wheel, at(50, 0), false);
        let steps = replayed(&d.actions);
        assert_eq!(place(steps, Some(at(50, 0))), [WHEEL]);
        assert_eq!(
            place(steps, Some(O)),
            [Step::MoveTo(at(50, 0)), WHEEL, Step::MoveTo(O)]
        );
    }

    #[test]
    fn several_events_in_one_batch_move_only_between_their_points() {
        let mut m = held();
        let d = m.mouse(Input::Down(L), at(2, 1), false);
        assert_eq!(
            place(replayed(&d.actions), Some(at(2, 1))),
            [
                Step::MoveTo(O),
                Step::Down(R),
                Step::MoveTo(at(2, 1)),
                Step::Down(L),
            ]
        );
    }

    #[test]
    fn a_drag_ends_at_the_move_that_was_held_back() {
        let mut m = held();
        let d = m.mouse(Input::Move, at(10, 0), false);
        // Swallowing the move left the pointer where it was.
        assert_eq!(
            place(replayed(&d.actions), Some(O)),
            [Step::Down(R), Step::MoveTo(at(10, 0))]
        );
    }

    #[test]
    fn an_unknown_pointer_gets_every_move_to_the_points() {
        assert_eq!(
            place(&click(), None),
            [Step::MoveTo(O), Step::Down(R), Step::MoveTo(O), Step::Up(R),]
        );
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// What programs behind the hook receive, and the replays still on their way to them.
    #[derive(Default)]
    struct World {
        seen: Vec<(Step, Point)>,
        /// The same events, each with the point where it really happened.
        expected: Vec<(Step, Point)>,
        pointer: Point,
        /// Where the latest right press went down.
        pressed_at: Point,
        queue: VecDeque<Vec<Step>>,
        delays: Vec<u64>,
        opened: u32,
        /// Button and wheel events that have to arrive, in this order, besides the right button.
        others_sent: Vec<Step>,
    }

    impl World {
        fn take(&mut self, actions: Vec<Action>) {
            for action in actions {
                match action {
                    Action::Replay(_, steps) => self.queue.push_back(steps),
                    Action::StartDelay(press) => self.delays.push(press),
                    Action::Open(_) => self.opened += 1,
                    Action::CancelDelay | Action::ReleaseSwallowed => {}
                }
            }
        }

        fn deliver(&mut self, m: &mut Machine) {
            if let Some(steps) = self.queue.pop_front() {
                let before = self.pointer;
                for step in place(&steps, Some(before)) {
                    match step {
                        Step::MoveTo(to) => self.pointer = to,
                        other => self.seen.push((other, self.pointer)),
                    }
                }
                match steps.last() {
                    Some(&Step::MoveTo(to)) => assert_eq!(self.pointer, to),
                    Some(Step::Down(_)) => {}
                    _ => assert_eq!(self.pointer, before),
                }
                m.sent();
            }
        }

        fn feed(&mut self, m: &mut Machine, input: Input, p: Point, may_hold: bool) {
            if !matches!(input, Input::Down(R) | Input::Up(R)) {
                self.others_sent.extend(step(input));
            }
            let previous_press = self.pressed_at;
            if input == Input::Down(R) {
                self.pressed_at = p;
            }
            // A button or the wheel acts where the pointer is.
            if input != Input::Move {
                self.pointer = p;
            }
            let d = m.mouse(input, p, may_hold);
            if !d.swallow {
                self.pointer = p;
                if let Some(step) = step(input) {
                    self.seen.push((step, p));
                    self.expected.push((step, p));
                }
            }
            for action in &d.actions {
                let Action::Replay(kind, steps) = action else {
                    continue;
                };
                for &step in steps {
                    let point = match step {
                        Step::MoveTo(_) => continue,
                        Step::Down(R) => self.pressed_at,
                        Step::Up(R) if *kind == ReplayKind::LostRelease => previous_press,
                        _ => p,
                    };
                    self.expected.push((step, point));
                }
            }
            self.take(d.actions);
        }
    }

    #[test]
    fn programs_always_see_press_and_release_alternate() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let (mut clicks, mut opens) = (0usize, 0);
        for run in 0..50_000 {
            let mut m = machine();
            let mut w = World::default();
            let mut right_is_down = false;
            let mut trace = Vec::new();
            for _ in 0..40 {
                let p = at(random.below(13) as i32 - 6, random.below(13) as i32 - 6);
                let choice = random.below(12);
                trace.push((choice, p));
                match choice {
                    // A press while already down stands for a lost release.
                    0..=2 => {
                        right_is_down = true;
                        w.feed(&mut m, Input::Down(R), p, random.below(4) != 0);
                    }
                    3 if right_is_down => {
                        right_is_down = false;
                        w.feed(&mut m, Input::Up(R), p, false);
                    }
                    4 => w.feed(&mut m, Input::Move, p, false),
                    5 => w.feed(&mut m, Input::Down(L), p, false),
                    6 => w.feed(&mut m, Input::Up(L), p, false),
                    7 => {
                        let wheel = Input::Wheel {
                            horizontal: false,
                            delta: 120,
                        };
                        w.feed(&mut m, wheel, p, false);
                    }
                    8 if !w.delays.is_empty() => {
                        // Old timers fire too.
                        let press = w.delays[random.below(w.delays.len() as u64) as usize];
                        let actions = m.delay_elapsed(press);
                        w.take(actions);
                    }
                    9..=11 => w.deliver(&mut m),
                    _ => {}
                }
            }
            if right_is_down {
                w.feed(&mut m, Input::Up(R), O, false);
            }
            while !w.queue.is_empty() {
                w.deliver(&mut m);
            }

            let mut down = false;
            let mut others = Vec::new();
            assert_eq!(w.seen, w.expected, "run {run}: {trace:?}");
            for (seen, _) in &w.seen {
                match seen {
                    Step::Down(R) => {
                        assert!(!down, "two presses, run {run}: {trace:?}");
                        down = true;
                        clicks += 1;
                    }
                    Step::Up(R) => {
                        assert!(down, "release without press, run {run}: {trace:?}");
                        down = false;
                    }
                    other => others.push(*other),
                }
            }
            assert!(!down, "button left down, run {run}: {trace:?}");
            assert_eq!(others, w.others_sent, "run {run}: {trace:?}");
            assert_eq!(m.outstanding, 0);
            opens += w.opened;
        }
        println!("right presses seen: {clicks}, opens: {opens}");
        assert!(clicks > 10_000 && opens > 1_000);
    }
}
