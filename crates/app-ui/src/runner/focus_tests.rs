//! Covered Wayland controls: real app logic and runner scheduling, no compositor.

use super::*;
use crate::app::{AppParts, PopupApp, FOCUS_LOSS_GRACE_MS};
use crate::ipc_bridge::{UiCmd, UiEvent};
use std::path::PathBuf;
use std::sync::{mpsc, Mutex};

struct Rig {
    app: PopupApp,
    slot: Slot,
    requests: Arc<Mutex<Vec<(Duration, u64)>>>,
    frame_throttle: bool,
    awaiting_frame: bool,
    redraw_after_frame: bool,
    focus: Focus,
    presents: usize,
    profile: PathBuf,
    _events: mpsc::Sender<UiEvent>,
    _commands: mpsc::Receiver<UiCmd>,
}

impl Rig {
    fn new() -> Self {
        Self::with_settings(false)
    }

    fn with_settings(mut open_settings: bool) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let profile = std::env::temp_dir().join(format!(
            "clipmonger-covered-focus-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&profile).unwrap();
        let (cmds, commands) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let app = PopupApp::new(AppParts {
            profile: profile.clone(),
            cmds,
            events: event_rx,
            tray: Box::new(move |_| {
                if std::mem::take(&mut open_settings) {
                    vec![crate::tray_logic::TrayAction::OpenConfig]
                } else {
                    Vec::new()
                }
            }),
            hold: None,
            open: true,
            status_period: Duration::from_secs(3600),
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
            app,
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
            presents: 0,
            profile,
            _events: events,
            _commands: commands,
        };
        // Withhold the callback of the initial popup frame.
        rig.pass(true);
        rig.awaiting_frame = true;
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
        let mut raw = std::mem::take(&mut self.slot.pending_raw);
        let mut fresh = RawInput {
            focused,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, 360.0),
            )),
            ..RawInput::default()
        };
        fresh.viewports.get_mut(&ViewportId::ROOT).unwrap().focused = Some(focused);
        raw.append(fresh);
        if self
            .focus
            .paintable(self.frame_throttle, self.awaiting_frame)
        {
            let app = &mut self.app;
            let mut output = self.slot.ctx.run_ui(raw, |ui| {
                app.logic(ui.ctx(), WindowKind::Popup);
                app.ui(ui, WindowKind::Popup);
            });
            output.textures_delta.clear();
            self.slot.schedule_logic(&self.app);
            self.presents += 1;
        } else {
            let _ = self.slot.run_logic(&mut self.app, raw);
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

    fn outlast_grace(&mut self, focused: bool) {
        std::thread::sleep(Duration::from_millis(FOCUS_LOSS_GRACE_MS + 40));
        // tick runs only due deadlines; no frame callback or unrelated wake.
        if self.slot.deadline.is_due(Instant::now()) {
            self.pass(focused);
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.profile).unwrap();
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
    let presents = rig.presents;
    rig.focused(false);
    rig.outlast_grace(false);
    assert!(rig.awaiting_frame, "no frame callback was delivered");
    assert_eq!(rig.presents, presents, "covered surface must not present");
    assert!(!Focus::Lost { paints: 1 }.paintable(true, false));
    assert!(Focus::Lost { paints: 1 }.paintable(false, false));
}

#[test]
fn covered_settings_focus_loss_does_not_close_windows() {
    let mut rig = Rig::with_settings(true);
    rig.slot.kind = WindowKind::Settings;
    rig.focused(false);
    rig.outlast_grace(false);
    assert!(rig.app.desired().popup_open);
    assert!(rig.app.desired().settings_open);
    assert!(rig.app.logic_deadline(WindowKind::Settings).is_none());
}
