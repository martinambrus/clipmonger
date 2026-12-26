//! Dragging the popup by its footer.
use std::sync::mpsc;
use std::time::Duration;

use egui::{pos2, vec2, Event, PointerButton, Pos2, ViewportCommand};

use super::{AppParts, Event as ShellEvent, PopupApp, UiEvent, WindowKind};
use crate::placement::{self, DesktopContext, Rect};
use crate::runner::App;
use crate::{popup_position, strings};

const WIDTH: f32 = 480.0;
const HEIGHT: f32 = 360.0;

struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    // Last, so that it drops after the app.
    profile: crate::test_dir::TestDir,
}

/// What one pass left behind.
struct Pass {
    commands: Vec<ViewportCommand>,
    texts: Vec<(String, egui::Rect)>,
    cursor: egui::CursorIcon,
}

fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
    match shape {
        egui::Shape::Text(text) => out.push((
            text.galley.job.text.clone(),
            egui::Rect::from_min_size(text.pos, text.galley.size()),
        )),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
        _ => {}
    }
}

impl Rig {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let profile = std::env::temp_dir().join(format!(
            "clipmonger-drag-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&profile).expect("create the profile");
        let guard = crate::test_dir::TestDir(profile.clone());
        let (cmds, _) = mpsc::channel();
        let (_, events) = mpsc::channel();
        let app = PopupApp::new(AppParts {
            profile,
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: true,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        })
        .with_tabs_layout();
        let mut rig = Self {
            app,
            ctx: egui::Context::default(),
            profile: guard,
        };
        rig.pass(Vec::new());
        rig.pass(Vec::new());
        rig
    }

    fn pass(&mut self, events: Vec<Event>) -> Pass {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, HEIGHT))),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(input, |ui| {
            app.logic(ui.ctx(), WindowKind::Popup);
            app.ui(ui, WindowKind::Popup);
        });
        output.textures_delta.clear();
        let mut texts = Vec::new();
        output
            .shapes
            .iter()
            .for_each(|s| walk(&s.shape, &mut texts));
        Pass {
            commands: output
                .viewport_output
                .remove(&egui::ViewportId::ROOT)
                .map(|viewport| viewport.commands)
                .unwrap_or_default(),
            texts,
            cursor: output.platform_output.cursor_icon,
        }
    }

    fn text(&mut self, text: &str) -> egui::Rect {
        let pass = self.pass(Vec::new());
        pass.texts
            .iter()
            .find(|(drawn, _)| drawn == text)
            .unwrap_or_else(|| panic!("{text:?} is not drawn: {:?}", pass.texts))
            .1
    }

    /// Press at `from`, move by 30 points, release; returns the commands.
    fn drag(&mut self, from: Pos2) -> Vec<ViewportCommand> {
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let to = from + vec2(30.0, 0.0);
        let mut commands = self.pass(vec![Event::PointerMoved(from)]).commands;
        commands.extend(self.pass(vec![button(from, true)]).commands);
        commands.extend(self.pass(vec![Event::PointerMoved(to)]).commands);
        commands.extend(self.pass(vec![button(to, false)]).commands);
        commands
    }

    /// The blank part of the footer, right of its button.
    fn blank(&mut self) -> Pos2 {
        let button = self.text(strings::text("config.open_config"));
        pos2(WIDTH / 2.0 + 100.0, button.center().y)
    }

    fn status_line(&mut self) -> Pos2 {
        let line = self.app.vm.status_line();
        self.text(&line).center()
    }
}

fn starts_drag(commands: &[ViewportCommand]) -> bool {
    commands.contains(&ViewportCommand::StartDrag)
}

#[test]
fn the_blank_part_of_the_footer_drags_the_popup() {
    let mut rig = Rig::new();
    let at = rig.blank();
    assert!(starts_drag(&rig.drag(at)));
}

#[test]
fn the_status_line_drags_the_popup() {
    let mut rig = Rig::new();
    let at = rig.status_line();
    assert!(starts_drag(&rig.drag(at)));
}

#[test]
fn footer_buttons_click_and_the_rest_of_the_popup_does_not_drag() {
    let mut rig = Rig::new();
    let button = rig.text(strings::text("config.open_config")).center();
    let pressed = |pressed| Event::PointerButton {
        pos: button,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut commands = rig.pass(vec![Event::PointerMoved(button)]).commands;
    let hover = rig.pass(Vec::new()).cursor;
    commands.extend(rig.pass(vec![pressed(true)]).commands);
    commands.extend(rig.pass(vec![pressed(false)]).commands);
    assert!(!starts_drag(&commands), "a click on a button drags");
    assert!(rig.app.desired().settings_open, "the button did not click");
    assert_ne!(hover, egui::CursorIcon::Grab);
    let mut rig = Rig::new();
    assert!(
        !starts_drag(&rig.drag(pos2(WIDTH / 2.0, HEIGHT / 2.0))),
        "the list drags the popup"
    );
}

#[test]
fn a_drag_starting_on_a_footer_button_does_not_move_the_popup() {
    let mut rig = Rig::new();
    let button = rig.text(strings::text("config.open_config")).center();
    assert!(!starts_drag(&rig.drag(button)));
}

#[test]
fn the_drag_area_shows_a_grab_cursor() {
    let mut rig = Rig::new();
    for at in [rig.blank(), rig.status_line()] {
        rig.pass(vec![Event::PointerMoved(at)]);
        assert_eq!(
            rig.pass(Vec::new()).cursor,
            egui::CursorIcon::Grab,
            "{at:?}"
        );
    }
}

const MAIN: Rect = Rect {
    x: 0,
    y: 0,
    w: 1920,
    h: 1080,
};
const RIGHT: Rect = Rect {
    x: 1920,
    y: 0,
    w: 1920,
    h: 1080,
};

impl Rig {
    fn mode(&mut self, mode: &str) {
        let body = serde_json::json!({"config": {"popup": {"placement": mode}}});
        self.app.on_bridge(UiEvent::Config(body));
    }

    /// Answer the request for a desktop snapshot as the runner does.
    fn snapshot(&mut self) {
        self.snapshot_where(true);
    }

    fn snapshot_where(&mut self, supports_global_position: bool) {
        self.snapshot_from((10, 10), supports_global_position);
    }

    fn snapshot_from(&mut self, cursor: (i32, i32), supports_global_position: bool) {
        assert!(self.app.wants_desktop_context(), "no snapshot asked for");
        let monitors = [(MAIN, 1.0), (RIGHT, 1.0)];
        let anchor = self
            .app
            .placement_anchor()
            .and_then(|anchor| placement::resolve_anchor(anchor, &monitors, false));
        self.app.provide_desktop_context(DesktopContext {
            monitors: vec![MAIN, RIGHT],
            cursor: Some(cursor),
            current_monitor: Some(MAIN),
            primary_monitor: Some(MAIN),
            popup_physical_size: (480, 360),
            supports_global_position,
            destination_scale: 1.0,
            anchor,
        });
    }

    /// The sizes one growth of the popup to `height` points asks for, with a
    /// window `window` points high.
    fn resize(&mut self, window: f32, height: f32) -> Vec<(i32, i32)> {
        self.app.popup_fit = Some((480.0, height));
        let app = &mut self.app;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, window),
            )),
            ..egui::RawInput::default()
        };
        let mut output = self.ctx.run_ui(input, |ui| app.grow_popup(ui.ctx()));
        output.textures_delta.clear();
        #[expect(clippy::cast_possible_truncation, reason = "whole test pixels")]
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .filter_map(|command| match command {
                ViewportCommand::InnerSize(size) => Some((size.x as i32, size.y as i32)),
                _ => None,
            })
            .collect()
    }

    /// A popup the compositor places, as on Wayland.
    fn unplaceable() -> Self {
        let mut rig = Self::new();
        rig.mode("center");
        rig.snapshot_where(false);
        rig.pass(Vec::new());
        rig
    }

    /// A centred popup that has been placed.
    fn placed() -> Self {
        let mut rig = Self::new();
        rig.mode("center");
        rig.snapshot();
        assert_eq!(positions(&rig.pass(Vec::new()).commands), [(720, 360)]);
        rig
    }

    /// The runner's samples of one whole drag.
    fn dragged(&mut self, from: (i32, i32), to: (i32, i32)) {
        self.app.start_drag(&self.ctx);
        self.app.popup_drag(Some(from), false);
        self.app.popup_drag(Some(to), false);
        self.app.popup_drag(Some(to), true);
    }

    /// The commands of one growth of the popup to `height` points.
    fn grow(&mut self, height: f32) -> Vec<(i32, i32)> {
        self.app.popup_fit = Some((480.0, height));
        let app = &mut self.app;
        let mut output = self
            .ctx
            .run_ui(egui::RawInput::default(), |ui| app.grow_popup(ui.ctx()));
        output.textures_delta.clear();
        positions(&output.viewport_output[&egui::ViewportId::ROOT].commands)
    }

    fn stored(&self) -> Option<(i32, i32)> {
        popup_position::load(&self.profile.0)
    }

    fn hide(&mut self) {
        self.app.feed(ShellEvent::Dismiss);
        assert!(!self.app.desired().popup_open);
    }

    /// One logic pass with the window focused or not.
    fn focus(&mut self, focused: bool) -> bool {
        let mut input = egui::RawInput::default();
        input.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                focused: Some(focused),
                ..egui::ViewportInfo::default()
            },
        );
        let app = &mut self.app;
        let _ = self
            .ctx
            .run_logic(&input, |ctx| app.logic(ctx, WindowKind::Popup));
        self.app.desired().popup_open
    }
}

fn positions(commands: &[ViewportCommand]) -> Vec<(i32, i32)> {
    #[expect(clippy::cast_possible_truncation, reason = "whole test pixels")]
    commands
        .iter()
        .filter_map(|command| match command {
            ViewportCommand::OuterPosition(pos) => Some((pos.x as i32, pos.y as i32)),
            _ => None,
        })
        .collect()
}

/// The first show is placed before anything was measured, at the height the
/// window was created with.
#[test]
fn the_first_popup_takes_a_measured_size_that_is_smaller() {
    let mut rig = Rig::placed();
    assert_eq!(rig.grow(200.0), [(720, 440)]);
    // From then on an open popup only grows.
    assert_eq!(rig.grow(150.0), []);
}

/// A new Wayland window has the configured size, also when the list measured
/// for an earlier one is shorter.
#[test]
fn a_new_wayland_popup_takes_a_measured_size_that_is_smaller() {
    let mut rig = Rig::unplaceable();
    assert!(rig.app.popup_unsized());
    assert_eq!(rig.resize(360.0, 200.0), [(480, 200)]);
    assert!(!rig.app.popup_unsized());
    assert_eq!(rig.resize(200.0, 150.0), []);
}

/// Where the first placement put a popup opened with the pointer at `cursor`,
/// and where its first measure, `height` points high, moves it.
fn first_measure(mut rig: Rig, cursor: (i32, i32), height: f32) -> [Vec<(i32, i32)>; 2] {
    rig.snapshot_from(cursor, true);
    let placed = positions(&rig.pass(Vec::new()).commands);
    [placed, rig.grow(height)]
}

fn in_mode(mode: &str) -> Rig {
    let mut rig = Rig::new();
    rig.mode(mode);
    rig
}

/// The estimate is taller than a short list: its clamped place must not stand
/// in for the pointer.
#[test]
fn the_first_measure_places_a_short_list_from_the_pointer() {
    assert_eq!(
        first_measure(in_mode("cursor"), (100, 1000), 200.0),
        [[(100, 720)], [(100, 880)]]
    );
    // Room below the pointer for the list, though not for the estimate.
    assert_eq!(
        first_measure(in_mode("cursor"), (100, 800), 200.0),
        [[(100, 720)], [(100, 800)]]
    );
}

#[test]
fn the_first_measure_moves_a_long_list_up_as_far_as_it_must() {
    assert_eq!(
        first_measure(in_mode("cursor"), (100, 1000), 900.0),
        [[(100, 720)], [(100, 648)]]
    );
}

#[test]
fn the_first_measure_keeps_a_centred_popup_centred() {
    assert_eq!(
        first_measure(in_mode("center"), (100, 1000), 200.0),
        [[(720, 360)], [(720, 440)]]
    );
}

/// A popup opened at a point a right button was held at, not at the pointer.
#[test]
fn the_first_measure_places_a_popup_at_a_point_from_that_point() {
    let mut rig = in_mode("center");
    rig.app.anchor = Some(placement::Anchor::Spot((100, 1000), None));
    assert_eq!(
        first_measure(rig, (10, 10), 200.0),
        [[(100, 720)], [(100, 880)]]
    );
}

fn past_the_grace() {
    std::thread::sleep(Duration::from_millis(super::FOCUS_LOSS_GRACE_MS + 60));
}

#[test]
fn only_a_move_by_dragging_is_stored_when_the_popup_hides() {
    // Placed by us and never dragged.
    let mut rig = Rig::placed();
    rig.hide();
    assert_eq!(rig.stored(), None);
    // A press on the drag area that moves nothing.
    let mut rig = Rig::placed();
    rig.dragged((720, 360), (720, 360));
    rig.hide();
    assert_eq!(rig.stored(), None);
    // Dragged: stored at the hide, not before.
    let mut rig = Rig::placed();
    rig.dragged((720, 360), (100, 200));
    assert_eq!(rig.stored(), None);
    rig.dragged((100, 200), (100, 200));
    rig.hide();
    assert_eq!(rig.stored(), Some((100, 200)));
}

#[test]
fn a_popup_hidden_while_dragged_stores_where_it_was_last_seen() {
    let mut rig = Rig::placed();
    rig.app.start_drag(&rig.ctx);
    rig.app.popup_drag(Some((720, 360)), false);
    rig.app.popup_drag(Some((300, 40)), false);
    rig.hide();
    assert_eq!(rig.stored(), Some((300, 40)));
    assert!(!rig.app.popup_dragging());
}

#[test]
fn a_running_drag_is_looked_at_again_soon() {
    let mut rig = Rig::placed();
    rig.app.start_drag(&rig.ctx);
    let wake = rig.app.next_wake().expect("a wake");
    assert!(wake <= std::time::Instant::now() + super::drag::DRAG_POLL);
}

#[test]
fn a_drag_does_not_dismiss_and_the_next_focus_loss_does() {
    let mut rig = Rig::placed();
    assert!(rig.focus(true));
    // A loss already waiting out its grace when the drag starts; without a
    // grace, as on Windows, it would dismiss at once.
    if super::FOCUS_LOSS_GRACE_MS != 0 {
        assert!(rig.focus(false));
    }
    rig.app.start_drag(&rig.ctx);
    past_the_grace();
    assert!(rig.focus(false), "a drag dismissed the popup");
    past_the_grace();
    assert!(rig.focus(false), "a drag dismissed the popup");
    rig.app.popup_drag(None, true);
    assert!(rig.focus(true));
    rig.focus(false);
    past_the_grace();
    assert!(!rig.focus(false), "a later loss no longer dismisses");
}

#[test]
fn nothing_moves_a_popup_while_it_is_dragged() {
    let mut rig = Rig::placed();
    // A snapshot that arrives just before the drag.
    rig.mode("cursor");
    rig.snapshot();
    rig.app.start_drag(&rig.ctx);
    rig.app.popup_drag(Some((720, 360)), false);
    assert_eq!(positions(&rig.pass(Vec::new()).commands), []);
    assert_eq!(rig.grow(900.0), []);
    rig.mode("center");
    assert!(!rig.app.wants_desktop_context());
    // Dropped: the old snapshot does not take it back.
    rig.app.popup_drag(Some((100, 200)), true);
    assert_eq!(positions(&rig.pass(Vec::new()).commands), []);
}

#[test]
fn a_dropped_popup_stays_where_it_is_until_it_grows() {
    let mut rig = Rig::placed();
    rig.dragged((720, 360), (100, 900));
    rig.snapshot();
    assert_eq!(positions(&rig.pass(Vec::new()).commands), []);
    // Taller: up from the dropped spot only as far as it must, not centred.
    assert_eq!(rig.grow(600.0), [(100, 648)]);
}

#[test]
fn a_config_change_keeps_a_dropped_popup_at_its_spot() {
    let mut rig = Rig::placed();
    rig.dragged((720, 360), (100, 900));
    rig.snapshot();
    rig.pass(Vec::new());
    rig.mode("cursor");
    rig.snapshot();
    assert_eq!(positions(&rig.pass(Vec::new()).commands), [(100, 720)]);
}

#[test]
fn a_drop_on_another_monitor_places_the_popup_there() {
    let mut rig = Rig::placed();
    rig.dragged((720, 360), (3600, 50));
    rig.snapshot();
    assert_eq!(positions(&rig.pass(Vec::new()).commands), [(3360, 50)]);
}

#[test]
fn leaving_the_qr_view_returns_to_the_dropped_spot() {
    let mut rig = Rig::placed();
    let frame = rig.app.popup_frame.as_mut().expect("placed");
    frame.before_qr = Some(((480, 360), Some((720, 360))));
    rig.dragged((720, 360), (100, 200));
    rig.snapshot();
    rig.pass(Vec::new());
    let app = &mut rig.app;
    let mut output = rig
        .ctx
        .run_ui(egui::RawInput::default(), |ui| app.restore_popup(ui.ctx()));
    output.textures_delta.clear();
    assert_eq!(
        positions(&output.viewport_output[&egui::ViewportId::ROOT].commands),
        [(100, 200)]
    );
}

#[test]
fn a_spot_is_the_anchor_only_in_last_mode_or_after_a_drag() {
    let mut rig = Rig::new();
    popup_position::save(&rig.profile.0, (7, 8)).expect("save");
    rig.mode("center");
    assert_eq!(rig.app.placement_anchor(), None);
    rig.mode("last");
    assert_eq!(
        rig.app.placement_anchor(),
        Some(placement::Anchor::Spot((7, 8), None))
    );
}

#[test]
fn growth_waits_for_the_drag_to_end() {
    let mut rig = Rig::placed();
    rig.app.start_drag(&rig.ctx);
    rig.app.popup_drag(Some((720, 360)), false);
    assert_eq!(rig.grow(900.0), []);
    rig.app.popup_drag(Some((720, 360)), true);
    assert_eq!(rig.grow(900.0).len(), 1);
}

#[test]
fn quitting_with_the_popup_open_stores_the_dropped_spot() {
    let mut rig = Rig::placed();
    rig.dragged((720, 360), (100, 200));
    let Rig { app, profile, .. } = rig;
    drop(app);
    assert_eq!(popup_position::load(&profile.0), Some((100, 200)));
}

/// Once a frame is on screen the window only grows, until the runner makes a
/// new one.
#[test]
fn a_shown_wayland_popup_shrinks_only_in_a_new_window() {
    let mut rig = Rig::unplaceable();
    rig.app.popup_window_shown();
    assert!(!rig.app.popup_unsized());
    assert_eq!(rig.resize(360.0, 200.0), []);
    rig.app.popup_window_created();
    assert!(rig.app.popup_unsized());
    rig.snapshot_where(false);
    rig.pass(Vec::new());
    assert_eq!(rig.resize(360.0, 200.0), [(480, 200)]);
}

#[test]
fn a_locked_wayland_popup_does_not_wait_for_list_measurement() {
    let mut rig = Rig::unplaceable();
    assert!(rig.app.popup_unsized());
    rig.app
        .on_bridge(UiEvent::Status(serde_json::json!({"locked": true})));
    assert!(!rig.app.popup_unsized());
    rig.app.on_bridge(UiEvent::Encryption(Ok(
        serde_json::json!({"locked": false}),
    )));
    assert!(rig.app.popup_unsized());
}
