//! Covered Wayland controls: real app logic and runner scheduling, no compositor.

use super::*;
use crate::app::{AppParts, PopupApp, FOCUS_LOSS_GRACE_MS, PAUSE_PERIOD};
use crate::ipc_bridge::{UiCmd, UiEvent};
use crate::shell::QUIT_TIMEOUT_MS;
use crate::tray_logic::TrayAction;
use std::path::PathBuf;
use std::sync::{mpsc, Mutex};

/// The real popup app, counting the frames the runner asks it to draw.
struct Counted {
    app: PopupApp,
    frames: usize,
    /// Ask for an immediate repaint in every `logic`: egui then drops the
    /// app's own delayed request.
    busy: bool,
}

impl App for Counted {
    fn logic(&mut self, ctx: &egui::Context, kind: WindowKind) {
        if self.busy {
            ctx.request_repaint();
        }
        self.app.logic(ctx, kind);
    }

    fn ui(&mut self, ui: &mut egui::Ui, kind: WindowKind) {
        self.frames += 1;
        self.app.ui(ui, kind);
    }

    fn desired(&self) -> Desired {
        self.app.desired()
    }

    fn logic_deadline(&self, kind: WindowKind) -> Option<Instant> {
        self.app.logic_deadline(kind)
    }
}

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        // A panic here during unwinding would abort the whole test run.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Rig {
    app: Counted,
    slot: Slot,
    requests: Arc<Mutex<Vec<(Duration, u64)>>>,
    frame_throttle: bool,
    awaiting_frame: bool,
    redraw_after_frame: bool,
    focus: Focus,
    events: mpsc::Sender<UiEvent>,
    commands: mpsc::Receiver<UiCmd>,
    // Last, so that it drops after the app.
    _profile: TestDir,
}

impl Rig {
    fn new() -> Self {
        Self::with(Duration::from_secs(3600), Vec::new())
    }

    /// `tray` is delivered to the app on its first pass.
    fn with(status_period: Duration, mut tray: Vec<TrayAction>) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let profile = std::env::temp_dir().join(format!(
            "clipmonger-covered-focus-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&profile).unwrap();
        let guard = TestDir(profile.clone());
        let (cmds, commands) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let app = PopupApp::new(AppParts {
            profile,
            cmds,
            events: event_rx,
            tray: Box::new(move |_, _| std::mem::take(&mut tray)),
            hold: None,
            open: true,
            status_period,
            trace: None,
            allow_foreground: Box::new(|| {}),
        })
        .with_tabs_layout();
        let ctx = new_context();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        ctx.set_request_repaint_callback(move |info| {
            captured
                .lock()
                .unwrap()
                .push((info.delay, info.current_cumulative_pass_nr));
        });
        let mut rig = Self {
            app: Counted {
                app,
                frames: 0,
                busy: false,
            },
            slot: Slot {
                kind: WindowKind::Popup,
                ctx,
                rasterizer: render::Rasterizer::new(),
                pending_raw: RawInput::default(),
                deadline: sched::Deadline::new(),
                host: None,
                native_input: NativeInput::default(),
            },
            requests,
            frame_throttle: true,
            awaiting_frame: false,
            redraw_after_frame: false,
            focus: Focus::Focused,
            events,
            commands,
            _profile: guard,
        };
        // Withhold the callback of the initial popup frame.
        rig.pass(true);
        rig.slot.deadline.clear();
        rig
    }

    fn focused(&mut self, focused: bool) {
        self.focus = if focused {
            Focus::Focused
        } else {
            Focus::Lost { paints: 0 }
        };
        // egui-winit forwards Focused and asks the runner for a pass.
        self.slot
            .pending_raw
            .events
            .push(egui::Event::WindowFocused(focused));
        self.slot.deadline.at(Instant::now());
        self.pass(focused);
    }

    fn pass(&mut self, focused: bool) {
        self.slot.deadline.clear();
        // What egui-winit would take from the window.
        let mut fresh = RawInput {
            focused,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, 360.0),
            )),
            ..RawInput::default()
        };
        fresh.viewports.get_mut(&ViewportId::ROOT).unwrap().focused = Some(focused);
        self.slot.pending_raw.append(fresh);
        let paintable = self
            .focus
            .paintable(self.frame_throttle, self.awaiting_frame);
        let frames = self.app.frames;
        run_slot_pass(&mut self.app, &mut self.slot, WindowKind::Popup, paintable);
        if self.app.frames > frames {
            if self.frame_throttle {
                frame_sent(&mut self.awaiting_frame, &mut self.focus);
            }
        } else if self.awaiting_frame {
            self.redraw_after_frame = true;
        }
        // Deliver exactly the repaint events produced by the real egui pass.
        for (delay, pass) in self.requests.lock().unwrap().drain(..) {
            request_repaint(
                &self.slot.ctx,
                &mut self.slot.deadline,
                Some((self.awaiting_frame, &mut self.redraw_after_frame)),
                Instant::now(),
                delay,
                pass,
            );
        }
    }

    /// What the runner does when it wakes: run only a due deadline.
    fn tick(&mut self, focused: bool) {
        if self.slot.take_due(Instant::now()) {
            self.pass(focused);
        }
    }

    fn outlast_grace(&mut self, focused: bool) {
        std::thread::sleep(Duration::from_millis(FOCUS_LOSS_GRACE_MS + 40));
        // No frame callback or unrelated wake.
        self.tick(focused);
    }

    /// The armed deadline, which must lie in the future and within `limit`.
    fn armed_within(&self, limit: Duration) {
        let now = Instant::now();
        let at = self.slot.deadline.next().expect("no deadline armed");
        assert!(at > now, "an elapsed deadline would busy-loop the runner");
        assert!(at <= now + limit, "armed too late: {:?}", at - now);
    }

    fn status_polls(&self) -> usize {
        self.commands
            .try_iter()
            .filter(|cmd| matches!(cmd, UiCmd::Status))
            .count()
    }
}

#[test]
fn covered_focus_loss_hides_without_frame_callbacks() {
    let mut rig = Rig::new();
    rig.focused(false);
    assert_eq!(
        rig.slot
            .ctx
            .input(|input| input.raw.viewports[&ViewportId::ROOT].focused),
        Some(false),
        "logic-only input must contain the fresh native focus loss"
    );
    rig.outlast_grace(false);
    assert!(
        !rig.app.desired().popup_open,
        "covered popup stayed open after the focus grace without frame callbacks; deadline={:?}",
        rig.slot.deadline.next()
    );
}

#[test]
fn covered_focus_return_within_grace_keeps_popup_open() {
    if FOCUS_LOSS_GRACE_MS == 0 {
        return;
    }
    let mut rig = Rig::new();
    rig.focused(false);
    assert!(rig.app.desired().popup_open, "grace must delay dismissal");
    rig.focused(true);
    rig.outlast_grace(true);
    assert!(rig.app.desired().popup_open);
}

#[test]
fn covered_focus_loss_never_presents_while_awaiting_frame() {
    let mut rig = Rig::new();
    let frames = rig.app.frames;
    rig.focused(false);
    rig.outlast_grace(false);
    assert!(rig.awaiting_frame, "no frame callback was delivered");
    assert_eq!(rig.app.frames, frames, "covered surface must not present");
    assert!(!Focus::Lost { paints: 1 }.paintable(true, false));
    assert!(Focus::Lost { paints: 1 }.paintable(false, false));
}

#[test]
fn covered_settings_focus_loss_does_not_close_windows() {
    let mut rig = Rig::with(Duration::from_secs(3600), vec![TrayAction::OpenConfig]);
    rig.slot.kind = WindowKind::Settings;
    rig.focused(false);
    std::thread::sleep(Duration::from_millis(FOCUS_LOSS_GRACE_MS + 40));
    // The rig has no window, so `tick` would treat Settings as closed.
    if rig.slot.deadline.is_due(Instant::now()) {
        rig.pass(false);
    }
    assert!(rig.app.desired().popup_open);
    assert!(rig.app.desired().settings_open);
    assert!(rig.app.logic_deadline(WindowKind::Settings).is_none());
}

#[test]
fn painted_focus_loss_hides_without_a_frame_callback() {
    let mut rig = Rig::new();
    // The first frame's callback arrives: nothing is outstanding.
    rig.awaiting_frame = false;
    rig.app.busy = true;
    let frames = rig.app.frames;
    rig.focused(false);
    assert_eq!(rig.app.frames, frames + 1, "the loss paints once");
    assert!(rig.awaiting_frame);
    assert!(rig.focus == Focus::Lost { paints: 1 });
    rig.outlast_grace(false);
    assert_eq!(rig.app.frames, frames + 1);
    assert!(
        !rig.app.desired().popup_open,
        "popup stayed open after the grace; deadline={:?}",
        rig.slot.deadline.next()
    );
}

#[test]
fn covered_status_poll_keeps_running() {
    let period = Duration::from_millis(200);
    let mut rig = Rig::with(period, Vec::new());
    // egui answers the event with an immediate repaint request, which swallows
    // the delayed one of the same pass.
    rig.focused(true);
    rig.armed_within(period);
    rig.status_polls();
    for round in 0..3 {
        std::thread::sleep(period + Duration::from_millis(40));
        rig.tick(true);
        assert_eq!(rig.status_polls(), 1, "round {round}");
        rig.armed_within(period);
    }
}

#[test]
fn covered_pause_resume_stays_armed() {
    let mut rig = Rig::with(Duration::ZERO, vec![TrayAction::PauseFor1h]);
    rig.events.send(UiEvent::MonitorPaused(true)).unwrap();
    rig.focused(true);
    rig.armed_within(PAUSE_PERIOD);
    assert!(rig.slot.deadline.next() > Some(Instant::now() + PAUSE_PERIOD / 2));
}

#[test]
fn covered_quit_timeout_stays_armed() {
    let mut rig = Rig::with(Duration::ZERO, vec![TrayAction::Quit]);
    rig.focused(true);
    rig.armed_within(Duration::from_millis(QUIT_TIMEOUT_MS));
}

#[test]
fn covered_pass_with_nothing_pending_arms_nothing_elapsed() {
    let mut rig = Rig::with(Duration::ZERO, Vec::new());
    rig.focused(true);
    assert!(rig
        .slot
        .deadline
        .next()
        .is_none_or(|at| at > Instant::now()));
}
