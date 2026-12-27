//! Hook decisions shared by the Windows adapter and headless tests.

#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "hook_windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::{bring_to_front, install, Hook};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MSLLHOOKSTRUCT, XBUTTON1, XBUTTON2};

use std::time::Instant;

use super::machine::{absolute, physical, Action, Button, Point, ReplayKind, Step};
use super::shutdown::{Message, Read};
use super::{Core, Desktop, Event, Held, ReplayProgress};

#[derive(Default)]
pub(super) struct ReplayReports {
    stopped: bool,
    refused: bool,
}

impl ReplayReports {
    pub fn run(
        &mut self,
        stopping: bool,
        count: usize,
        reject: impl FnOnce() -> bool,
        send: impl FnOnce() -> bool,
        events: &impl Fn(Event),
    ) {
        if reject() {
            if stopping && !self.stopped {
                self.stopped = true;
                events(Event::ReplayBlocked { count });
            }
        } else if !send() && !self.refused {
            self.refused = true;
            events(Event::Failed {
                operation: "replay",
                class: "blocked",
            });
        }
    }

    pub fn expire(core: &mut Core, now: Instant, events: &impl Fn(Event)) {
        let count = core.expire_replays(now);
        if count > 0 {
            events(Event::ReplayUnseen { count });
        }
    }

    pub fn finish(core: &mut Core, events: &impl Fn(Event)) {
        let count = core.finish_replays();
        if count > 0 {
            events(Event::ReplayUnseen { count });
        }
    }
}

/// The receipt exists before encoding/injecting input, including reentrant callbacks.
pub(super) fn send(
    steps: &[Step],
    swapped: bool,
    bounds: (Point, Point),
    progress: impl FnMut(ReplayProgress),
    tag: impl FnOnce() -> usize,
    inject: impl FnOnce(&[MOUSEINPUT]) -> usize,
) -> bool {
    super::replay(steps.len(), progress, || {
        let tag = tag();
        let inputs: Vec<MOUSEINPUT> = steps
            .iter()
            .copied()
            .map(|step| input(step, swapped, tag, bounds))
            .collect();
        inject(&inputs)
    })
}

pub(super) fn injected(core: &mut Core, event: &MSLLHOOKSTRUCT) -> bool {
    core.injected_tag(event.dwExtraInfo)
}

pub(super) fn mouse_input(
    dx: i32,
    dy: i32,
    data: u32,
    flags: MOUSE_EVENT_FLAGS,
    tag: usize,
) -> MOUSEINPUT {
    MOUSEINPUT {
        dx,
        dy,
        mouseData: data,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: tag,
    }
}

fn input(step: Step, swapped: bool, tag: usize, bounds: (Point, Point)) -> MOUSEINPUT {
    let (mut dx, mut dy, mut data) = (0, 0, 0u32);
    let flags = match step {
        Step::MoveTo(to) => {
            dx = absolute(to.x - bounds.0.x, bounds.1.x);
            dy = absolute(to.y - bounds.0.y, bounds.1.y);
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
        }
        Step::Down(button) | Step::Up(button) => {
            let (press, release) = match physical(button, swapped) {
                Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                Button::X1 => {
                    data = u32::from(XBUTTON1);
                    (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP)
                }
                Button::X2 => {
                    data = u32::from(XBUTTON2);
                    (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP)
                }
            };
            if matches!(step, Step::Down(_)) {
                press
            } else {
                release
            }
        }
        Step::Wheel { horizontal, delta } => {
            // The field is unsigned; a negative delta travels as its bits.
            data = i32::from(delta).cast_unsigned();
            if horizontal {
                MOUSEEVENTF_HWHEEL
            } else {
                MOUSEEVENTF_WHEEL
            }
        }
    };
    mouse_input(dx, dy, data, flags, tag)
}

/// Outstanding receipts must wake the loop even if no posted message arrives.
pub(super) fn pump<T>(
    polling: (bool, bool),
    context: &mut T,
    wait: impl FnOnce(&mut T) -> Read,
    poll: impl FnOnce(&mut T) -> Read,
    idle: impl FnOnce(),
    events: &impl Fn(Event),
) -> Message {
    super::shutdown::pump(polling.0 || polling.1, context, wait, poll, idle, events)
}

/// The loop owns decisions and receipt lifecycle; the adapter supplies only OS operations.
pub(super) trait Runtime {
    type Screen: Desktop;

    fn core<T>(&self, f: impl FnOnce(&mut Core) -> T) -> Option<T>;
    fn desktop(&self) -> &Self::Screen;
    fn read(&self, polling: (bool, bool), events: &impl Fn(Event)) -> Message;
    fn now(&self) -> Instant;
    fn start_delay(&self, delay: u32) -> usize;
    fn cancel_delay(&self, id: usize);
    fn send(&self, kind: ReplayKind, steps: &[Step]) -> bool;
    fn grant_foreground(&self);
}

pub(super) fn drive(delay: u32, runtime: &impl Runtime, events: &impl Fn(Event)) {
    let mut timer = None;
    let mut stopping = None;
    let mut reports = ReplayReports::default();
    loop {
        let waiting = runtime.core(|core| core.replay_waiting()).unwrap_or(false);
        match runtime.read((stopping.is_some(), waiting), events) {
            Message::Timer(elapsed_id) => {
                if let Some((id, press)) = timer {
                    if elapsed_id == id {
                        cancel_delay(runtime, &mut timer);
                        runtime.core(|core| core.delay_elapsed_on(runtime.desktop(), press));
                    }
                }
            }
            Message::Stop => {
                stopping.get_or_insert_with(|| runtime.now());
                runtime.core(|core| core.stop_on(runtime.desktop()));
            }
            Message::Run => {}
        }
        actions(
            runtime,
            delay,
            &mut timer,
            stopping.is_some(),
            &mut reports,
            events,
        );
        runtime.core(|core| ReplayReports::expire(core, runtime.now(), events));
        if let Some(started) = stopping {
            let elapsed = runtime.now().saturating_duration_since(started);
            if runtime
                .core(|core| core.shutdown_ready(elapsed))
                .unwrap_or(true)
            {
                break;
            }
        }
    }
    runtime.core(|core| ReplayReports::finish(core, events));
    cancel_delay(runtime, &mut timer);
}

fn cancel_delay(runtime: &impl Runtime, timer: &mut Option<(usize, u64)>) {
    if let Some((id, _)) = timer.take() {
        runtime.cancel_delay(id);
    }
}

fn actions(
    runtime: &impl Runtime,
    delay: u32,
    timer: &mut Option<(usize, u64)>,
    stopping: bool,
    reports: &mut ReplayReports,
    events: &impl Fn(Event),
) {
    while let Some((action, window)) = runtime
        .core(|core| core.next_action().map(|action| (action, core.window())))
        .flatten()
    {
        match action {
            Action::StartDelay(press) => {
                cancel_delay(runtime, timer);
                let id = runtime.start_delay(delay);
                if id == 0 {
                    events(Event::Failed {
                        operation: "delay",
                        class: "failed",
                    });
                }
                *timer = Some((id, press));
            }
            Action::CancelDelay => cancel_delay(runtime, timer),
            Action::Replay(kind, steps) => reports.run(
                stopping,
                steps.len(),
                || {
                    runtime
                        .core(|core| {
                            core.reject_unreachable_replay(runtime.desktop(), kind, &steps)
                        })
                        .unwrap_or(true)
                },
                || runtime.send(kind, &steps),
                events,
            ),
            Action::Open(at) => {
                runtime.grant_foreground();
                events(Event::Held(Held {
                    x: at.x,
                    y: at.y,
                    window,
                }));
            }
            Action::ReleaseSwallowed => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    use super::*;
    use crate::right_hold::machine::{Point, ReplayKind};

    #[test]
    fn unreachable_replays_never_send_and_only_stopping_reports_once() {
        let mut reports = ReplayReports::default();
        let events = RefCell::new(Vec::new());
        let report = |event| events.borrow_mut().push(event);
        // Running input bypasses injection without a stop warning.
        reports.run(
            false,
            2,
            || true,
            || panic!("blocked batch must not inject"),
            &report,
        );
        for count in [2, 4] {
            reports.run(
                true,
                count,
                || true,
                || panic!("blocked batch must not inject"),
                &report,
            );
        }
        assert_eq!(*events.borrow(), [Event::ReplayBlocked { count: 2 }]);
        reports.run(true, 1, || false, || true, &report);
        assert_eq!(events.borrow().len(), 1);
    }

    #[test]
    fn blocked_stop_reports_only_once() {
        let mut reports = ReplayReports::default();
        let events = RefCell::new(Vec::new());
        for count in [2, 4] {
            reports.run(true, count, || true, || panic!("must reject"), &|event| {
                events.borrow_mut().push(event);
            });
        }
        assert_eq!(*events.borrow(), [Event::ReplayBlocked { count: 2 }]);
    }

    #[test]
    fn every_input_kind_carries_the_batch_tag() {
        let bounds = (Point::default(), Point { x: 1920, y: 1080 });
        let mut steps = vec![
            Step::MoveTo(Point::default()),
            Step::Wheel {
                horizontal: false,
                delta: -120,
            },
            Step::Wheel {
                horizontal: true,
                delta: 120,
            },
        ];
        for button in [
            Button::Left,
            Button::Right,
            Button::Middle,
            Button::X1,
            Button::X2,
        ] {
            steps.extend([Step::Down(button), Step::Up(button)]);
        }
        for swapped in [false, true] {
            for step in &steps {
                assert_eq!(input(*step, swapped, 12345, bounds).dwExtraInfo, 12345);
            }
        }
    }

    #[test]
    fn batches_encode_their_receipt_tag_and_callbacks_acknowledge_only_that_batch() {
        let core = RefCell::new(Core::new(Point::default()));
        core.borrow_mut().expect_replay(1);
        let old = core.borrow().replay_tag();
        let steps = [Step::MoveTo(Point::default()); 2];
        assert!(send(
            &steps,
            false,
            (Point::default(), Point { x: 1920, y: 1080 }),
            |progress| core
                .borrow_mut()
                .replay_progress(ReplayKind::Queued, &steps, progress),
            || core.borrow().replay_tag(),
            |inputs| {
                let tag = core.borrow().replay_tag();
                assert_ne!(tag, old);
                assert!(inputs.iter().all(|encoded| encoded.dwExtraInfo == tag));
                // A foreign injection and a late old callback cannot finish this batch.
                assert!(!core.borrow_mut().injected_tag(0));
                assert!(!core.borrow_mut().injected_tag(old));
                assert_eq!(core.borrow().unseen_replay(), 2);
                for encoded in inputs {
                    let event = MSLLHOOKSTRUCT {
                        pt: windows_sys::Win32::Foundation::POINT { x: 0, y: 0 },
                        mouseData: 0,
                        flags: 1,
                        time: 0,
                        dwExtraInfo: encoded.dwExtraInfo,
                    };
                    assert!(!injected(&mut core.borrow_mut(), &event));
                }
                assert_eq!(core.borrow().unseen_replay(), 0);
                inputs.len()
            }
        ));
        assert!(!core.borrow().replay_waiting());
    }

    #[test]
    fn lost_replay_polls_and_warns_without_any_posted_message() {
        let mut core = Core::new(Point::default());
        let now = Instant::now();
        core.replays.expect(2, now);
        let events = RefCell::new(Vec::new());
        let idle = Cell::new(0);
        for elapsed in [Duration::ZERO, super::super::shutdown::REPLAY_WAIT] {
            assert_eq!(
                pump(
                    (false, core.replay_waiting()),
                    &mut core,
                    |_| panic!("a lost replay never posts a message"),
                    |_| Read::Empty,
                    || idle.set(idle.get() + 1),
                    &|event| {
                        events.borrow_mut().push(event);
                    }
                ),
                Message::Run
            );
            ReplayReports::expire(&mut core, now + elapsed, &|event| {
                events.borrow_mut().push(event);
            });
        }
        assert_eq!(idle.get(), 2);
        assert_eq!(*events.borrow(), [Event::ReplayUnseen { count: 2 }]);
        assert!(!core.replay_waiting());
        ReplayReports::expire(&mut core, now + Duration::from_secs(2), &|event| {
            events.borrow_mut().push(event);
        });
        assert_eq!(events.borrow().len(), 1);
        // With no receipts and no stop, blocking is appropriate again.
        assert_eq!(
            pump(
                (false, false),
                &mut (),
                |()| Read::Message(Message::Timer(7)),
                |()| panic!("no need to poll"),
                || {},
                &|_| {}
            ),
            Message::Timer(7)
        );
    }

    #[test]
    fn hook_removal_warns_for_remaining_receipts_once_and_drains_them() {
        let mut core = Core::new(Point::default());
        core.expect_replay(3);
        let old = core.replay_tag();
        core.expect_replay(2);
        core.injected_tag(old);
        let events = RefCell::new(Vec::new());
        ReplayReports::finish(&mut core, &|event| events.borrow_mut().push(event));
        ReplayReports::finish(&mut core, &|event| events.borrow_mut().push(event));
        assert_eq!(*events.borrow(), [Event::ReplayUnseen { count: 4 }]);
        assert!(!core.replay_waiting());
    }
    struct Screen(Cell<bool>);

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
        fn window_out_of_reach(&self, _: i64) -> bool {
            false
        }
        fn foreground_out_of_reach(&self) -> bool {
            self.0.get()
        }
        fn swapped(&self) -> bool {
            false
        }
        fn button_down(&self, _: Button) -> bool {
            false
        }
    }

    enum Script {
        Message(Message),
        Focus(bool),
        Release,
    }

    struct Harness {
        core: RefCell<Core>,
        screen: Screen,
        base: Instant,
        now: Cell<Instant>,
        advance: Duration,
        send_after: Duration,
        release_on_poll: bool,
        script: RefCell<std::collections::VecDeque<Script>>,
        observe_injected: bool,
        delivered: RefCell<Vec<Step>>,
        opened: Cell<usize>,
        reads: RefCell<Vec<(bool, bool)>>,
        sends: Cell<usize>,
        cancelled: RefCell<Vec<usize>>,
    }

    impl Harness {
        fn new(base: Instant, advance: Duration) -> Self {
            let mut core = Core::new(Point::default());
            core.ready();
            Self {
                core: RefCell::new(core),
                screen: Screen(Cell::new(false)),
                base,
                now: Cell::new(base),
                advance,
                send_after: Duration::ZERO,
                release_on_poll: false,
                script: RefCell::new(std::collections::VecDeque::new()),
                observe_injected: false,
                delivered: RefCell::new(Vec::new()),
                opened: Cell::new(0),
                reads: RefCell::new(Vec::new()),
                sends: Cell::new(0),
                cancelled: RefCell::new(Vec::new()),
            }
        }

        fn hold(&self) {
            assert!(self.core.borrow_mut().mouse_on(
                &self.screen,
                super::super::Input::Down(Button::Right),
                Point::default()
            ));
        }
    }

    impl Runtime for Harness {
        type Screen = Screen;

        fn core<T>(&self, f: impl FnOnce(&mut Core) -> T) -> Option<T> {
            Some(f(&mut self.core.borrow_mut()))
        }
        fn desktop(&self) -> &Screen {
            &self.screen
        }
        fn read(&self, polling: (bool, bool), events: &impl Fn(Event)) -> Message {
            self.reads.borrow_mut().push(polling);
            assert!(
                self.reads.borrow().len() <= 12,
                "receipt lifecycle must make progress without posted messages"
            );
            if let Some(step) = self.script.borrow_mut().pop_front() {
                return match step {
                    Script::Message(message) => message,
                    Script::Focus(blocked) => {
                        self.screen.0.set(blocked);
                        Message::Run
                    }
                    Script::Release => {
                        if !self.core.borrow_mut().mouse_on(
                            &self.screen,
                            super::super::Input::Up(Button::Right),
                            Point::default(),
                        ) {
                            self.delivered.borrow_mut().push(Step::Up(Button::Right));
                        }
                        Message::Run
                    }
                };
            }
            pump(
                polling,
                &mut (),
                |()| Read::Message(Message::Stop),
                |()| {
                    if self.release_on_poll {
                        assert!(self.core.borrow_mut().mouse_on(
                            &self.screen,
                            super::super::Input::Up(Button::Right),
                            Point::default()
                        ));
                    }
                    Read::Empty
                },
                || self.now.set(self.now.get() + self.advance),
                events,
            )
        }
        fn now(&self) -> Instant {
            self.now.get()
        }
        fn start_delay(&self, _: u32) -> usize {
            1
        }
        fn cancel_delay(&self, id: usize) {
            self.cancelled.borrow_mut().push(id);
        }
        fn send(&self, kind: ReplayKind, steps: &[Step]) -> bool {
            self.sends.set(self.sends.get() + 1);
            self.now.set(self.base + self.send_after);
            let mut core = self.core.borrow_mut();
            core.replays.expect(steps.len(), self.now.get());
            if self.observe_injected && !self.screen.foreground_out_of_reach() {
                self.delivered.borrow_mut().extend_from_slice(steps);
                for _ in steps {
                    let tag = core.replay_tag();
                    core.injected_tag(tag);
                }
            }
            core.replay_result(kind, steps, steps.len());
            true
        }
        fn grant_foreground(&self) {
            self.opened.set(self.opened.get() + 1);
        }
    }

    #[test]
    fn driver_expires_a_lost_replay_with_no_posted_message() {
        let base = Instant::now();
        let runtime = Harness::new(base, super::super::shutdown::REPLAY_WAIT);
        runtime.core.borrow_mut().replays.expect(2, base);
        let events = RefCell::new(Vec::new());
        drive(400, &runtime, &|event| events.borrow_mut().push(event));
        assert_eq!(*events.borrow(), [Event::ReplayUnseen { count: 2 }]);
        assert_eq!(*runtime.reads.borrow(), [(false, true), (false, false)]);
        assert!(!runtime.core.borrow().replay_waiting());
        assert_eq!(
            runtime.now.get(),
            base + super::super::shutdown::REPLAY_WAIT
        );
    }

    #[test]
    fn driver_finishes_a_late_stop_receipt_at_the_per_stop_cap() {
        let base = Instant::now();
        let mut runtime = Harness::new(base, Duration::from_millis(100));
        runtime.send_after = Duration::from_millis(400);
        runtime.hold();
        let events = RefCell::new(Vec::new());
        drive(400, &runtime, &|event| events.borrow_mut().push(event));
        assert_eq!(*events.borrow(), [Event::ReplayUnseen { count: 2 }]);
        assert_eq!(*runtime.reads.borrow(), [(false, false), (true, true)]);
        assert_eq!(*runtime.cancelled.borrow(), [1]);
        assert_eq!(runtime.sends.get(), 1);
        assert!(!runtime.core.borrow().replay_waiting());
        assert_eq!(
            runtime.now.get(),
            base + super::super::shutdown::REPLAY_WAIT
        );
    }

    #[test]
    fn driver_rejects_an_unreachable_stop_replay_and_reports_the_block() {
        let base = Instant::now();
        let mut runtime = Harness::new(base, Duration::from_millis(1));
        runtime.hold();
        runtime.screen.0.set(true);
        runtime.release_on_poll = true;
        let events = RefCell::new(Vec::new());
        drive(400, &runtime, &|event| events.borrow_mut().push(event));
        assert_eq!(*events.borrow(), [Event::ReplayBlocked { count: 2 }]);
        assert_eq!(runtime.sends.get(), 0);
        assert_eq!(*runtime.reads.borrow(), [(false, false), (true, false)]);
        assert!(!runtime.core.borrow().owes_release());
    }

    /// SendInput reports success even when UIPI drops every injected event.
    struct Delivery<'a> {
        core: &'a RefCell<Core>,
        screen: &'a Screen,
        received: Vec<Step>,
        attempts: usize,
    }

    impl Delivery<'_> {
        fn physical(&mut self, input: super::super::Input, at: Point) {
            if !self.core.borrow_mut().mouse_on(self.screen, input, at) {
                let step = match input {
                    super::super::Input::Move => Step::MoveTo(at),
                    super::super::Input::Down(button) => Step::Down(button),
                    super::super::Input::Up(button) => Step::Up(button),
                    super::super::Input::Wheel { horizontal, delta } => {
                        Step::Wheel { horizontal, delta }
                    }
                };
                self.received.push(step);
            }
        }

        fn drain(&mut self, events: &impl Fn(Event)) {
            let mut reports = ReplayReports::default();
            loop {
                let action = self.core.borrow_mut().next_action();
                let Some(action) = action else { break };
                if let Action::Replay(kind, steps) = action {
                    reports.run(
                        false,
                        steps.len(),
                        || {
                            self.core.borrow_mut().reject_unreachable_replay(
                                self.screen,
                                kind,
                                &steps,
                            )
                        },
                        || {
                            self.attempts += 1;
                            let mut core = self.core.borrow_mut();
                            core.expect_replay(steps.len());
                            if !self.screen.foreground_out_of_reach() {
                                self.received.extend(steps.iter().copied());
                                for _ in &steps {
                                    let tag = core.replay_tag();
                                    core.injected_tag(tag);
                                }
                            }
                            core.replay_result(kind, &steps, steps.len());
                            true
                        },
                        events,
                    );
                }
            }
        }
    }

    #[test]
    fn unreachable_foreground_passes_the_release_and_other_physical_input() {
        use super::super::Input;
        let at = Point { x: 20, y: 30 };
        for trigger in [
            Input::Up(Button::Right),
            Input::Move,
            Input::Down(Button::Left),
            Input::Wheel {
                horizontal: false,
                delta: 120,
            },
        ] {
            let runtime = Harness::new(Instant::now(), Duration::ZERO);
            runtime.hold();
            runtime.screen.0.set(true);
            runtime
                .core
                .borrow_mut()
                .delay_elapsed_on(&runtime.screen, 1);
            let events = RefCell::new(Vec::new());
            let report = |event| events.borrow_mut().push(event);
            let mut delivery = Delivery {
                core: &runtime.core,
                screen: &runtime.screen,
                received: Vec::new(),
                attempts: 0,
            };
            delivery.physical(trigger, at);
            if trigger != Input::Up(Button::Right) {
                // A second event before draining used to become a Queued replay.
                delivery.physical(Input::Up(Button::Right), at);
            }
            delivery.drain(&report);
            ReplayReports::expire(
                &mut runtime.core.borrow_mut(),
                Instant::now() + Duration::from_secs(1),
                &report,
            );
            assert!(
                delivery.received.contains(&Step::Up(Button::Right)),
                "release lost after {trigger:?}"
            );
            assert_eq!(
                delivery.attempts, 0,
                "must pass physical input after {trigger:?}"
            );
            assert_eq!(
                delivery.received.len(),
                if trigger == Input::Up(Button::Right) {
                    1
                } else {
                    2
                }
            );
            assert!(
                events.borrow().is_empty(),
                "no replay_unseen for bypassed input"
            );
            runtime.screen.0.set(false);
            runtime.hold();
            assert_eq!(
                runtime.core.borrow_mut().next_action(),
                Some(Action::StartDelay(2))
            );
            assert!(
                !runtime.core.borrow().has_pending(),
                "a passed release must not need a later repair"
            );
        }
    }

    #[test]
    fn a_blocked_hold_replays_the_click_if_focus_is_reachable_at_release() {
        let runtime = Harness::new(Instant::now(), Duration::ZERO);
        runtime.hold();
        runtime.screen.0.set(true);
        runtime
            .core
            .borrow_mut()
            .delay_elapsed_on(&runtime.screen, 1);
        runtime.screen.0.set(false);
        let mut delivery = Delivery {
            core: &runtime.core,
            screen: &runtime.screen,
            received: Vec::new(),
            attempts: 0,
        };
        delivery.physical(super::super::Input::Up(Button::Right), Point::default());
        let events = RefCell::new(Vec::new());
        delivery.drain(&|event| events.borrow_mut().push(event));
        assert_eq!(delivery.attempts, 1);
        assert!(delivery.received.contains(&Step::Down(Button::Right)));
        assert!(delivery.received.contains(&Step::Up(Button::Right)));
        assert!(!runtime.core.borrow().replay_waiting());
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn a_running_replay_is_never_injected_after_focus_becomes_unreachable() {
        let runtime = Harness::new(Instant::now(), Duration::ZERO);
        runtime.hold();
        assert!(runtime.core.borrow_mut().mouse_on(
            &runtime.screen,
            super::super::Input::Move,
            Point { x: 20, y: 30 }
        ));
        assert!(runtime.core.borrow_mut().mouse_on(
            &runtime.screen,
            super::super::Input::Wheel {
                horizontal: false,
                delta: 120
            },
            Point::default()
        ));
        runtime.screen.0.set(true);
        let mut reports = ReplayReports::default();
        let events = RefCell::new(Vec::new());
        actions(&runtime, 400, &mut None, false, &mut reports, &|event| {
            events.borrow_mut().push(event)
        });
        assert_eq!(runtime.sends.get(), 0);
        assert!(!runtime.core.borrow_mut().mouse_on(
            &runtime.screen,
            super::super::Input::Up(Button::Right),
            Point::default()
        ));
        assert!(!runtime.core.borrow().replay_waiting());
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn driver_checks_foreground_when_the_hold_delay_expires() {
        for reachable_again in [false, true] {
            let mut runtime = Harness::new(Instant::now(), Duration::from_millis(500));
            runtime.observe_injected = true;
            runtime.hold();
            runtime.script.borrow_mut().extend([
                Script::Message(Message::Run),
                Script::Focus(true),
                Script::Message(Message::Timer(1)),
                Script::Focus(!reachable_again),
                Script::Message(Message::Timer(1)), // cancelled timer must stay stale
                Script::Release,
                Script::Message(Message::Stop),
            ]);
            let events = RefCell::new(Vec::new());
            drive(400, &runtime, &|event| events.borrow_mut().push(event));
            assert_eq!(
                runtime.opened.get(),
                0,
                "foreground must be checked by drive itself"
            );
            assert!(
                events.borrow().is_empty(),
                "no popup or unseen warning: {:?}",
                events.borrow()
            );
            assert_eq!(runtime.sends.get(), usize::from(reachable_again));
            assert!(runtime
                .delivered
                .borrow()
                .contains(&Step::Up(Button::Right)));
            assert_eq!(
                runtime
                    .delivered
                    .borrow()
                    .contains(&Step::Down(Button::Right)),
                reachable_again
            );
            assert_eq!(*runtime.cancelled.borrow(), [1]);
        }
    }
}
