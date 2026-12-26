//! The popup application on the runner: the glue between the bridge, the
//! tray, the shell state machine and the two egui windows (popup and
//! Settings). `logic` runs on every pass, hidden or not; `ui` only paints.

mod auto_group;
#[cfg(test)]
mod auto_group_tests;
mod bar_ui;
#[cfg(test)]
mod caps_tests;
mod caps_ui;
mod colour_ui;
mod compact;
mod contrast;
mod drag;
#[cfg(test)]
mod drag_tests;
mod edit_ui;
mod encryption_ui;
#[cfg(test)]
mod encryption_ui_tests;
#[cfg(test)]
mod extension_update_tests;
mod keep_ui;
mod lock_ui;
#[cfg(test)]
mod lock_ui_tests;
mod macro_ui;
mod marks_ui;
mod menu_ui;
#[cfg(test)]
mod name_tests;
mod paste_as_ui;
mod paste_methods_ui;
#[cfg(test)]
mod perm_editor_tests;
mod perm_editor_ui;
mod plugin_ui;
#[cfg(test)]
mod popup_header_tests;
mod popup_keys_ui;
mod popup_ui;
mod qr_ui;
mod reset_ui;
#[cfg(test)]
mod retention_tests;
#[cfg(test)]
mod rules_menu_tests;
#[cfg(test)]
mod rules_test_rig;
#[cfg(test)]
mod rules_tests;
mod rules_ui;
mod sets_ui;
mod settings_ui;
mod thumbnail_ui;
pub mod trace;
#[cfg(test)]
mod transfer_tests;
mod transfer_ui;

use std::any::Any;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use clipmonger_ipc::proto::methods::ShowPopupEvent;
use serde_json::Value;

pub use settings_ui::{render_config_viewport, ConfigWindowState};
pub use trace::{Trace, TraceEvent};

use crate::ipc_bridge::{self, UiCmd, UiEvent};
use crate::runner::{self, WindowKind};
use crate::shell::{Effect, Event, Millis, Shell};
use crate::system_theme::SystemTheme;
use crate::theme::ThemeMode;
use crate::tray_logic::{permanents_menu, PermanentsMenu, TrayAction, TrayInputs};
use crate::{config_model, placement, popup, strings};

/// Status re-poll period.
pub const STATUS_PERIOD: Duration = Duration::from_secs(30);
/// Max bridge events drained per pass.
pub const DRAIN_CAP: usize = 32;
/// How long "pause for one hour" pauses.
pub const PAUSE_PERIOD: Duration = Duration::from_secs(3600);

/// Error text colours. egui's pure red (255, 0, 0) has too little luminance
/// for thin text: under 4.5:1 against both panel fills, and blurred by
/// subpixel and remote-desktop colour rendering. These keep at least 6:1.
pub const ERROR_ON_DARK: egui::Color32 = egui::Color32::from_rgb(255, 120, 120);
pub const ERROR_ON_LIGHT: egui::Color32 = egui::Color32::from_rgb(190, 0, 0);

/// The light popup's background: the Windows menu colour (#F0F0F0), as in
/// the popup menu of `ArsClip`, so the popup stands apart from white windows.
const POPUP_LIGHT_BG: egui::Color32 = egui::Color32::from_rgb(240, 240, 240);

/// Light visuals for the popup: grey panel, and text dark enough to stay
/// readable on it. The search field keeps its white background.
fn popup_light_visuals(visuals: &mut egui::Visuals) {
    visuals.panel_fill = POPUP_LIGHT_BG;
    visuals.window_fill = POPUP_LIGHT_BG;
    visuals.faint_bg_color = egui::Color32::from_gray(228);
    visuals.widgets.noninteractive.fg_stroke.color = egui::Color32::from_gray(10);
    visuals.widgets.inactive.fg_stroke.color = egui::Color32::from_gray(10);
    visuals.weak_text_color = Some(egui::Color32::from_gray(60));
    visuals.error_fg_color = egui::Color32::from_rgb(150, 0, 0);
}

/// What the visuals of a window depend on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Look {
    /// egui takes dark or light from the window.
    ask_window: bool,
    light: bool,
    contrast: bool,
}

/// Unix milliseconds now (the pick time of a paste).
#[must_use]
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// What the process hands to the app.
pub struct AppParts {
    /// Profile directory (shown on the Databases tab).
    pub profile: PathBuf,
    /// Commands to the bridge thread.
    pub cmds: mpsc::Sender<UiCmd>,
    /// Events from the bridge thread: replies and daemon pushes.
    pub events: mpsc::Receiver<UiEvent>,
    /// Shows the tray state and permanent clips, and drains the tray actions
    /// clicked since the last call.
    pub tray: Box<TrayPoll>,
    /// Kept alive for the life of the app (the OS tray icon).
    pub hold: Option<Box<dyn Any>>,
    /// Start with the popup open (no `--minimized`, no `--popup`).
    pub open: bool,
    /// Period of the status poll; [`STATUS_PERIOD`] outside tests.
    pub status_period: Duration,
    /// The UI trace, when enabled.
    pub trace: Option<Trace>,
    /// Runs for [`Effect::AllowForeground`], while the popup still is the
    /// foreground window: `foreground::allow_any` on Windows.
    pub allow_foreground: Box<dyn Fn()>,
}

/// Where a show push asks the popup to open: at a point, or over a window.
fn anchor_of(event: &Event) -> Option<placement::Anchor> {
    let Event::Bridge(UiEvent::ShowPopup(show)) = event else {
        return None;
    };
    if let Some(at) = show.at {
        return Some(placement::Anchor::Spot(at, None));
    }
    show.target_rect.map(|rect| {
        let window = placement::Rect {
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
        };
        placement::Anchor::Window(window, None)
    })
}

/// The position to give egui for a window at `pos`. egui multiplies it by the
/// window's pixels per point, `window`, as it is now.
/// X11 and Windows positions are physical pixels and reach winit as such. On
/// macOS they are points times the scale of the screen they are on, and winit
/// divides by the window's scale instead: divide by that screen's,
/// `destination`, here.
#[allow(clippy::cast_precision_loss)]
fn position_points(pos: (i32, i32), window: f32, destination: f32, macos: bool) -> egui::Pos2 {
    let known = destination.is_finite() && destination > 0.0;
    let scale = if macos && known { destination } else { window };
    egui::pos2(pos.0 as f32 / scale, pos.1 as f32 / scale)
}

/// Size and position the open popup was given, in physical pixels.
struct PopupFrame {
    /// Usable area of the popup's monitor.
    work: placement::Rect,
    /// Physical pixels per point there.
    scale: f32,
    /// Top-left, unknown where the compositor places the popup (Wayland).
    pos: Option<(i32, i32)>,
    /// Pointer the popup was placed from. `pos` is clamped for `size`, which
    /// before the first measure is an estimate: a shorter popup may go lower.
    pointer: Option<(i32, i32)>,
    size: (i32, i32),
    /// Top edge the height is measured from, for popups that open at the cursor.
    top: Option<i32>,
    /// The window the popup stays centred over.
    over: Option<placement::Rect>,
    /// The dragged spot the popup stays at.
    spot: Option<(i32, i32)>,
    /// Wayland: size before the last grow. Changing the size hints makes
    /// Mutter answer that grow with a configure of the old size, which winit
    /// applies; any other height is the Shell extension's trim, which stands.
    grown_from: Option<(i32, i32)>,
    /// Wayland: how many undone grows may be requested again.
    regrows_left: u8,
    /// Size and top-left to return to after the QR view grew the popup.
    before_qr: Option<PlacedSize>,
    /// Placed before the clips were measured, at whatever height the window
    /// had: the first measured size applies also when it is smaller.
    unmeasured: bool,
}

/// Physical size and top-left of the popup.
type PlacedSize = ((i32, i32), Option<(i32, i32)>);

/// Undone grows requested again per show.
const REGROW_LIMIT: u8 = 3;

impl PopupFrame {
    /// Physical size of the popup for a wanted size in points.
    fn size_for(
        work: placement::Rect,
        scale: f32,
        top: Option<i32>,
        fit: (f32, f32),
    ) -> (i32, i32) {
        top.map_or_else(
            || placement::popup_size(fit, scale, work),
            |top| placement::popup_size_from_top(fit, scale, work, top),
        )
    }

    /// The user dropped the popup at `spot`; it is left there until it grows.
    fn moved_to(&mut self, spot: (i32, i32)) {
        self.pos = Some(spot);
        self.spot = Some(spot);
        self.top = Some(spot.1);
        self.over = None;
        if let Some((size, pos)) = self.before_qr.as_mut() {
            *pos = Some(placement::place(
                placement::Placement::Cursor,
                spot,
                &[self.work],
                *size,
            ));
        }
    }

    /// Ask the window for the frame's size and, where known, its position.
    #[allow(clippy::cast_precision_loss)]
    fn send(&self, ctx: &egui::Context) {
        let (w, h) = self.size;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            w as f32 / self.scale,
            h as f32 / self.scale,
        )));
        if let Some(pos) = self.pos {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position_points(
                pos,
                ctx.pixels_per_point(),
                self.scale,
                cfg!(target_os = "macos"),
            )));
        }
    }
}

/// Whether the compositor trims a popup taller than the room below the
/// pointer: the GNOME Shell extension does, and it alone knows the pointer on
/// Wayland.
fn shell_trims_height() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.contains("GNOME"))
}

/// Shows the tray state and permanent clips; returns the clicked actions.
pub type TrayPoll = dyn FnMut(TrayInputs, &PermanentsMenu) -> Vec<TrayAction>;

/// The application behind the runner's windows.
#[allow(clippy::struct_excessive_bools)]
pub struct PopupApp {
    shell: Shell,
    vm: popup::PopupVm,
    config: Arc<Mutex<ConfigWindowState>>,
    cmds: mpsc::Sender<UiCmd>,
    events: mpsc::Receiver<UiEvent>,
    /// One event peeked after the drain cap; handled first on the next pass.
    pending_event: Option<UiEvent>,
    tray: Box<TrayPoll>,
    /// The Settings window is to be brought forward.
    settings_raise: bool,
    /// The program the last [`Effect::ReturnTo`] named.
    #[cfg(test)]
    returned_to: Option<u64>,
    /// What the tray's "Permanent clips" submenu lists.
    tray_permanents: PermanentsMenu,
    _hold: Option<Box<dyn Any>>,
    allow_foreground: Box<dyn Fn()>,
    trace: Option<Trace>,
    status_period: Duration,
    /// Origin of the shell clock.
    start: Instant,
    last_poll: Instant,
    pause_deadline: Option<Instant>,
    paused: bool,
    /// Clips waiting in the paste queue, as the service last said.
    queue_left: usize,
    /// The service could not apply the history limits the last time.
    retention_failed: bool,
    /// The shell closed since the last `Hidden`: confirm it at the next pass.
    hide_unconfirmed: bool,
    /// Popup focus since it opened, and a pending focus loss.
    focus: FocusTracker,
    /// The popup window had the keyboard focus on the last pass.
    popup_focused: bool,
    /// Pressing the popup hotkey again while the popup has the focus.
    cycle: HotkeyCycle,
    /// Shell-clock time of the last hotkey push, auto-repeats included.
    last_hotkey_push: Option<Millis>,
    /// Placement pending for next desktop context.
    placement_pending: bool,
    placement_waiting_for_geometry: bool,
    placement: placement::Placement,
    /// The window the open popup was opened from.
    anchor: Option<placement::Anchor>,
    drag: drag::Dragging,
    /// Desktop snapshot to size and place the popup with at the next pass.
    pending_desktop: Option<placement::DesktopContext>,
    /// Popup size in points the clips need, from the last unfiltered pass.
    popup_fit: Option<(f32, f32)>,
    /// Wayland: the popup's window has put up its first frame.
    popup_shown: bool,
    /// Where the open popup was sized and placed.
    popup_frame: Option<PopupFrame>,
    /// Pixels per point at the last popup pass; a change re-places the popup.
    last_ppp: Option<f32>,
    /// Put the keyboard focus into the search box at the next render.
    focus_search: bool,
    /// What the desktop asks for, where the windows do not say (Linux).
    desktop_theme: Option<SystemTheme>,
    /// A config reply has arrived. Until one does, each status reply asks
    /// again: the request sent at start fails when the daemon is not up yet,
    /// and the popup would keep the default theme and keys.
    config_loaded: bool,
    /// `ui.native_notices`: whether Windows balloons may be shown.
    native_notices: bool,
    /// Update check (seg-12 §4): the newer release found, the check running
    /// in the background, when the last one started, and the first-run
    /// notice shown in this run.
    update: Option<crate::update_check::Release>,
    update_job: Option<mpsc::Receiver<crate::update_check::Outcome>>,
    update_started: Option<Instant>,
    update_notice_seen: bool,
    update_notice_pending: Option<&'static str>,
    update_notice_error: Option<(String, String)>,
    /// The feed to check; `None` (tests) never checks or shows the notice.
    update_feed: Option<String>,
    preview_width: u32,
    preview_lines: u32,
    pending_activation: bool,
    pending_activation_metadata: Option<runner::PopupActivation>,
    pending_reveal: Option<(Option<String>, usize, uuid::Uuid)>,
    last_reveal: Option<(Option<String>, usize, uuid::Uuid)>,
    last_query: String,
    thumbnails: Option<thumbnail_ui::Thumbnails>,
    bar: bar_ui::BarUi,
    compact: compact::Compact,
    /// The `sets` layout (pinned clips, clip sets, permanent groups).
    sets: crate::clip_sets::ClipSets,
    /// `popup.layout` is `sets` (the default), as last applied.
    sets_layout: bool,
    /// The selection to return to when the rows of the daemon's news arrive.
    kept: Option<keep_ui::Kept>,
    list_scroll: keep_ui::ListScroll,
    /// Scroll the selected line of the `sets` layout into view.
    sets_reveal: bool,
    auto_group: auto_group::AutoGroup,
    /// The open "Make permanent…" form.
    make_permanent: Option<sets_ui::MakePermanent>,
    /// History clips marked to be pasted or deleted together.
    marks: marks_ui::Marks,
    /// The open "Edit clip" editor, and the generation of the last one.
    edit: Option<edit_ui::Editor>,
    edit_tag: u64,
    /// A click waiting to see whether it is half of a double click.
    pending_click: Option<popup_ui::PendingClick>,
    last_row_click: Option<popup_ui::RowClick>,
    qr: qr_ui::QrState,
    lock: lock_ui::LockState,
    /// The question, the running macro and what the popup started.
    macros: macro_ui::MacroState,
    /// The height an open clip menu with plugin entries needs.
    menu: menu_ui::Menu,
    menu_size: Option<egui::Vec2>,
    /// The size of the submenu drawn in this pass.
    submenu_size: egui::Vec2,
    /// A layout fixed regardless of `popup.layout` (`true`: sets).
    layout_pin: Option<bool>,
    current_generation: Option<u64>,
    current_pending: Option<u64>,
    current_wanted: bool,
}

/// The service shows notices on Linux itself, and macOS has none.
fn native_balloon(message: &str) {
    #[cfg(windows)]
    crate::windows_notice::show(message);
    #[cfg(not(windows))]
    let _ = message;
}

impl PopupApp {
    /// A Windows balloon, unless system notifications are turned off.
    fn balloon(&self, message: &str) {
        if self.native_notices {
            native_balloon(message);
        }
    }

    /// Build the app around `parts`: a shell with the popup open or closed, an
    /// empty popup view-model, fresh Settings state for the profile, the status
    /// poll clock started now. Sends the commands of `Shell::start()` to the
    /// bridge, in their order. With `open`, the search box takes the keyboard
    /// focus at the first render and the trace records
    /// `Open { source: "start", target: false, gesture: false }`.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn new(parts: AppParts) -> Self {
        let AppParts {
            profile,
            cmds,
            events,
            tray,
            hold,
            open,
            status_period,
            trace,
            allow_foreground,
        } = parts;
        let now = Instant::now();
        let mut app = Self {
            shell: Shell::new(open).with_toggle_opening(cfg!(target_os = "macos")),
            vm: popup::PopupVm::new(),
            drag: drag::Dragging::new(profile.clone()),
            config: Arc::new(Mutex::new(ConfigWindowState::new(profile))),
            cmds,
            events,
            pending_event: None,
            tray,
            settings_raise: false,
            #[cfg(test)]
            returned_to: None,
            tray_permanents: PermanentsMenu::default(),
            _hold: hold,
            allow_foreground,
            trace,
            status_period,
            start: now,
            last_poll: now,
            pause_deadline: None,
            paused: false,
            queue_left: 0,
            retention_failed: false,
            hide_unconfirmed: false,
            focus: FocusTracker::default(),
            popup_focused: false,
            cycle: HotkeyCycle::Off,
            last_hotkey_push: None,
            placement_pending: open,
            placement_waiting_for_geometry: false,
            placement: placement::Placement::Center,
            anchor: None,
            pending_desktop: None,
            popup_fit: None,
            popup_shown: false,
            popup_frame: None,
            last_ppp: None,
            focus_search: open,
            desktop_theme: None,
            config_loaded: false,
            native_notices: true,
            update: None,
            update_job: None,
            update_started: None,
            update_notice_seen: false,
            update_notice_pending: None,
            update_notice_error: None,
            update_feed: None,
            preview_width: 80,
            preview_lines: 3,
            pending_activation: false,
            pending_activation_metadata: None,
            pending_reveal: None,
            last_reveal: None,
            last_query: String::new(),
            thumbnails: None,
            bar: bar_ui::BarUi::new(!crate::bar::wayland_session()),
            compact: compact::Compact::new(),
            sets: crate::clip_sets::ClipSets::default(),
            sets_layout: true,
            kept: None,
            list_scroll: keep_ui::ListScroll::default(),
            sets_reveal: false,
            auto_group: auto_group::AutoGroup::default(),
            make_permanent: None,
            marks: marks_ui::Marks::default(),
            edit: None,
            edit_tag: 0,
            pending_click: None,
            last_row_click: None,
            qr: qr_ui::QrState::default(),
            lock: lock_ui::LockState::default(),
            macros: macro_ui::MacroState::default(),
            menu: menu_ui::Menu::default(),
            menu_size: None,
            submenu_size: egui::Vec2::ZERO,
            layout_pin: None,
            current_generation: Some(0),
            current_pending: None,
            current_wanted: false,
        };
        app.start_shell(open);
        app
    }

    fn start_shell(&mut self, open: bool) {
        self.apply_effects(Shell::start());
        if open {
            self.record(&TraceEvent::Open {
                source: "start",
                target: false,
                gesture: false,
            });
        }
    }

    /// Attach the owned thumbnail worker to this popup.
    pub fn attach_thumbnails(&mut self, worker: crate::thumbnail_worker::Worker) {
        self.thumbnails = Some(thumbnail_ui::Thumbnails::new(worker));
    }

    /// The shell state machine.
    #[must_use]
    pub fn shell(&self) -> &Shell {
        &self.shell
    }

    /// The popup view-model.
    #[must_use]
    pub fn vm(&self) -> &popup::PopupVm {
        &self.vm
    }

    pub fn vm_mut(&mut self) -> &mut popup::PopupVm {
        &mut self.vm
    }

    /// The Settings state shared by both windows.
    #[must_use]
    pub fn config(&self) -> &Arc<Mutex<ConfigWindowState>> {
        &self.config
    }

    /// Send one bridge command, ignoring a torn-down bridge.
    fn send(&self, cmd: UiCmd) {
        let _ = self.cmds.send(cmd);
    }

    /// Milliseconds on the shell clock.
    fn millis(&self) -> Millis {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Append one line to the trace, when there is one.
    fn record(&mut self, event: &TraceEvent) {
        if let Some(trace) = &mut self.trace {
            trace.record(event);
        }
    }

    /// The only door into the shell. Takes a snapshot (popup open, context
    /// holds a target, context holds a gesture, error text), calls
    /// `Shell::handle(event, millis())` and then, in this order:
    /// 1. traces the transition: closed to open is
    ///    `Open { source: trace::open_source(&event), target, gesture }` (the
    ///    flags of the new context); open to closed is
    ///    `Hide { reason: trace::hide_reason(&event) }`; an error line that is
    ///    new or changed, or that an event of the kind `PasteFailed`,
    ///    `ExecFailed` or `Error` set again, is `Error` while the popup is open;
    /// 2. `apply_effects`;
    /// 3. closed to open: sends `ListPermanents` and `PermGroups` (the shell
    ///    sends only `ListHistory`) and clears `seen_focus`; open to closed:
    ///    sets `hide_unconfirmed` and clears `seen_focus`.
    fn feed(&mut self, event: Event) {
        self.feed_at(event, self.millis());
    }

    /// Feed an event with its occurrence time on the shell clock.
    fn feed_at(&mut self, event: Event, at: Millis) {
        let activation = match &event {
            Event::Bridge(UiEvent::ShowPopup(show)) if !show.toggle => {
                Some(runner::PopupActivation {
                    x11_time: show.x11_time,
                    activation_token: show.activation_token.clone(),
                })
            }
            _ => None,
        };
        let anchor = anchor_of(&event);
        // The group to open on, for the openings the user asks for. A tray
        // click names none.
        let auto_group = match &event {
            // A toggle that hides is dropped below: it has no `SelectNewest`.
            Event::Bridge(UiEvent::ShowPopup(show)) => Some(show.group.clone()),
            Event::TrayToggle => Some(None),
            _ => None,
        };
        let was_open = self.shell.desired().popup_open;
        let old_error = self.shell.error().map(str::to_owned);
        let error_kind = matches!(
            &event,
            Event::Bridge(
                UiEvent::PasteFailed(_)
                    | UiEvent::PasteNotice(_)
                    | UiEvent::ExecFailed(..)
                    | UiEvent::Error(_)
            )
        );
        let source = trace::open_source(&event);
        let reason = trace::hide_reason(&event);
        let effects = self.shell.handle(event, at);
        let is_open = self.shell.desired().popup_open;
        if was_open != is_open {
            self.pending_click = None;
            self.last_row_click = None;
            self.kept = None;
        }
        if is_open {
            if let Some(activation) = activation {
                self.pending_activation_metadata = Some(activation);
            }
        } else {
            self.pending_activation_metadata = None;
        }
        if !was_open && is_open {
            let context = self.shell.context();
            self.record(&TraceEvent::Open {
                source,
                target: context.target.is_some(),
                gesture: context.gesture.is_some(),
            });
            self.anchor = anchor;
            // Pending placement for closed-to-open transition; not for raise while open.
            self.placement_pending = true;
            self.placement_waiting_for_geometry = false;
            // The last status reply can be almost a period old: an early
            // "offline" (the daemon still starting) or a stale paste queue
            // count would show until the next poll.
            self.last_poll = Instant::now();
            self.vm.forget_clear_note();
            self.send(UiCmd::Status);
        } else if was_open && !is_open {
            self.drag.close();
            self.anchor = None;
            self.pending_desktop = None;
            self.popup_frame = None;
            self.placement_pending = false;
            self.placement_waiting_for_geometry = false;
            self.record(&TraceEvent::Hide { reason });
        }
        let error_shown = is_open
            && self
                .shell
                .error()
                .is_some_and(|error| error_kind || old_error.as_deref() != Some(error));
        if error_shown {
            self.record(&TraceEvent::Error);
        }
        // Every opening, also a press on the popup already open.
        let auto_group = auto_group.filter(|_| effects.contains(&Effect::SelectNewest));
        self.apply_effects(effects);
        if let Some(group) = auto_group {
            self.auto_switch(group);
        }
        if !was_open && is_open {
            self.send(UiCmd::ListPermanents);
            self.send(UiCmd::PermGroups);
            self.focus.reset();
        } else if was_open && !is_open {
            if let Some(thumbs) = &mut self.thumbnails {
                thumbs.revoke_visibility();
            }
            if let Some(cancel) = self.compact.reset(self.vm.query.clone(), false, false) {
                self.send(cancel);
            }
            self.invalidate_current();
            self.marks.clear();
            self.make_permanent = None;
            self.edit = None;
            self.qr.clear();
            self.menu.close();
            self.menu_size = None;
            self.lock.forget_typed();
            // However the popup was closed, nobody can answer any more.
            self.refuse_program();
            self.hide_unconfirmed = true;
            self.focus.reset();
        }
    }

    /// Apply shell effects in order: `Send` goes to the bridge (and is traced
    /// as `Paste { target }` when it is a `PasteClipTo` or an `ExecPermanent`,
    /// with `target` true when it names a window);
    /// `AllowForeground` calls the `allow_foreground` hook; `ReturnTo`
    /// activates that program on macOS and does nothing elsewhere; `Hide`
    /// clears a pending activation and `Raise` sets it; `ClearSearch` empties the search
    /// text and selects row 0;
    /// `SelectNewest` selects row 0; `FocusSearch` sets `focus_search`;
    /// `ApplyTheme` stores the mode and, when present, the font scale in the
    /// Settings state; `ApplyKeys` applies the key overrides to the view-model
    /// (a map with a bad override leaves the default keys).
    #[allow(clippy::cast_possible_truncation)]
    fn apply_effects(&mut self, effects: Vec<Effect>) {
        // macOS: the paste target (a process id) of this batch, activated by
        // the UI itself while it is still the active app.
        #[cfg(target_os = "macos")]
        let paste_target = effects.iter().find_map(|effect| match effect {
            Effect::Send(
                UiCmd::PasteClipTo(_, target, _, _)
                | UiCmd::PasteClipsTo(_, target, _, _)
                | UiCmd::PasteClipAs(_, target, _, _, _)
                | UiCmd::ExecPermanent(_, target, _, _)
                | UiCmd::ExecOnClip(_, _, target, _, _),
            ) => *target,
            _ => None,
        });
        for effect in effects {
            match effect {
                Effect::Send(cmd) => {
                    match &cmd {
                        UiCmd::PasteClipTo(_, target, _, _)
                        | UiCmd::PasteClipsTo(_, target, _, _)
                        | UiCmd::PasteClipAs(_, target, _, _, _)
                        | UiCmd::ExecPermanent(_, target, _, _)
                        | UiCmd::ExecOnClip(_, _, target, _, _) => {
                            self.record(&TraceEvent::Paste {
                                target: target.is_some(),
                            });
                        }
                        _ => {}
                    }
                    if matches!(cmd, UiCmd::ListHistory) {
                        self.reset_compact(false);
                        if self.shell.desired().popup_open {
                            self.refresh_current();
                        }
                    } else {
                        self.send(cmd);
                    }
                }
                Effect::AllowForeground => {
                    (self.allow_foreground)();
                    #[cfg(target_os = "macos")]
                    if let Some(pid) = paste_target {
                        clipmonger_backend_macos::ui::activate_pid(pid);
                    }
                }
                Effect::ReturnTo(pid) => {
                    #[cfg(test)]
                    {
                        self.returned_to = Some(pid);
                    }
                    #[cfg(target_os = "macos")]
                    clipmonger_backend_macos::ui::activate_pid(pid);
                    #[cfg(not(target_os = "macos"))]
                    let _ = pid;
                }
                Effect::Hide => self.pending_activation = false,
                Effect::Raise => self.pending_activation = true,
                Effect::ClearSearch => {
                    self.marks.clear();
                    self.vm.query.clear();
                    self.vm.selected = 0;
                }
                Effect::SelectNewest => {
                    self.vm.selected = 0;
                    self.list_scroll.open();
                }
                Effect::FocusSearch => self.focus_search = true,
                Effect::ApplyTheme { mode, font_scale } => {
                    if let Ok(mut config) = self.config.lock() {
                        config.theme = mode;
                        if let Some(scale) = font_scale {
                            config.font_scale = scale as f32;
                        }
                    }
                }
                Effect::ApplyKeys(keys) => {
                    for skipped in self.vm.apply_keys(&keys).err().into_iter().flatten() {
                        let _ = clipmonger_core::runtime_log::global_emit(
                            clipmonger_core::runtime_log::Role::Ui,
                            clipmonger_core::runtime_log::Severity::Warn,
                            "popup.key_skipped",
                            &[("action", &skipped.action), ("reason", &skipped.reason)],
                        );
                    }
                }
            }
        }
    }

    fn invalidate_current(&mut self) {
        self.current_generation = self.current_generation.and_then(|n| n.checked_add(1));
        self.current_wanted = false;
    }

    fn refresh_current(&mut self) {
        self.current_generation = self.current_generation.and_then(|n| n.checked_add(1));
        self.current_wanted = self.current_generation.is_some();
        self.send_current();
    }

    fn send_current(&mut self) {
        if self.current_wanted && self.current_pending.is_none() {
            let Some(tag) = self.current_generation else {
                return;
            };
            self.current_pending = Some(tag);
            self.current_wanted = false;
            self.send(UiCmd::CompactCurrent(tag));
        }
    }

    fn reset_compact(&mut self, restore: bool) {
        self.kept = None;
        if restore {
            self.vm.set_current(None);
            self.marks.clear();
        }
        if let Some(thumbs) = &mut self.thumbnails {
            thumbs.revoke_visibility();
        }
        self.vm.set_compact_rows(Vec::new());
        self.vm.set_result_total(None);
        self.vm.set_history_total(None);
        self.compact.set_pinned_first(self.sets_layout);
        let (mode, fallback) = self.search_settings();
        self.compact.configure_search(mode, fallback);
        if let Some(cancel) = self.compact.reset(
            self.vm.query.clone(),
            self.shell.desired().popup_open,
            restore,
        ) {
            self.send(cancel);
        }
        self.sets.reset(self.compact.searching());
        if self.compact.searching() && self.compact.error {
            // An invalid pattern is never scanned: no rows will come.
            self.sets.extend(Vec::new(), false);
        }
        self.seed_permanent_search();
        if let Some(cmd) = self.compact.command() {
            self.send(cmd);
        }
    }

    fn search_settings(&self) -> (clipmonger_core::search_matcher::SearchMode, bool) {
        self.config
            .lock()
            .ok()
            .and_then(|config| {
                config.doc.as_ref().map(|doc| {
                    let mode = doc
                        .get("popup.search_mode")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    let fallback = doc
                        .get("popup.search_fuzzy_fallback")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    (mode, fallback)
                })
            })
            .unwrap_or((clipmonger_core::search_matcher::SearchMode::default(), true))
    }

    fn seed_permanent_search(&mut self) {
        if !self.compact.searching() {
            return;
        }
        let rows = self.compact.pattern().map_or_else(Vec::new, |pattern| {
            self.config.lock().map_or_else(
                |_| Vec::new(),
                |config| {
                    config
                        .perm_vm
                        .search_pattern(pattern)
                        .into_iter()
                        .map(|(clip, tier)| {
                            let mut row = popup::CompactRow::from_permanent(clip);
                            row.match_tier = tier;
                            row
                        })
                        .collect()
                },
            )
        });
        self.compact.seed_results(rows);
    }

    fn restart_fuzzy_search(&mut self) {
        self.compact.configure_fuzzy_fallback();
        if let Some(cancel) = self.compact.reset(self.vm.query.clone(), true, false) {
            self.send(cancel);
        }
        self.compact.mark_fuzzy_fallback();
        self.seed_permanent_search();
        if let Some(cmd) = self.compact.command() {
            self.send(cmd);
        }
    }

    /// Search again after the permanents changed under an open results view.
    fn refresh_search(&mut self) {
        if !self.vm.query.is_empty()
            && self.shell.desired().popup_open
            && !self.shell.desired().settings_open
        {
            self.reset_compact(false);
        }
    }

    /// Whether the popup shows a permanents tab: a search shows its results
    /// over whichever tab is active.
    fn permanent_view(&self) -> bool {
        self.compact.query_is_empty(&self.vm.query)
            && self.config.lock().is_ok_and(|c| c.perm_source.is_some())
    }

    fn restore_error_message(&self, message: &str) -> String {
        self.config
            .lock()
            .ok()
            .and_then(|config| config.restore_notice.clone())
            .map_or_else(
                || message.to_owned(),
                |notice| format!("{notice} {message}"),
            )
    }

    /// Handle one bridge event: update the view-model and the Settings state as
    /// the old shell did, and hand the events the shell has rules for to
    /// `feed(Event::Bridge(..))`.
    /// - `Status`: `monitoring_paused` sets `paused` and the view-model's
    ///   paused flag, `version` goes to the Settings state; the shell hears it.
    /// - `History`: `PopupVm::apply_history`; `Changed` also sets the
    ///   current-clipboard slot to the first clip; the shell hears it (it
    ///   decides offline and the error line for a malformed reply).
    /// - `Deleted`, `Pinned`, `HistoryClip`, `Caps`, `Permanents`, `PermGroups`,
    ///   `PermanentSaved`, `PermanentDeleted`, `PermGroupsChanged`,
    ///   `BackupDone`, `RestoreDone`, `LogsTail`, `ConfigError`,
    ///   `MonitorPaused`, `ConfigApplied`, `Purged`: exactly what the old shell's
    ///   `drain_events` did (see git history of `main.rs`); `PasteDone` does
    ///   nothing (the popup hid at the pick).
    /// - `Config`: the Settings document is replaced; unsaved input stays and
    ///   the other edit buffers are cleared. The shell hears it and answers
    ///   with `ApplyTheme` and `ApplyKeys` effects.
    /// - `ConfigChanged`: send `ConfigGet`.
    /// - `ConfigSetFailed`: while the Settings window is open the text goes
    ///   under that setting (or to the error line for a key without a row),
    ///   its text field takes focus and only its key leaves `pending_apply`;
    ///   otherwise the shell hears it as `Error`.
    /// - `Error`: while the Settings window is open or an Apply is pending
    ///   (`pending_apply` not empty) the text goes to the Settings error line
    ///   and `pending_apply` is cleared, and the shell does not hear it;
    ///   otherwise the shell hears it (popup error line).
    /// - `ShowPopup`, `PasteFailed`, `ExecFailed`, `Offline`, `StopFailed`,
    ///   `Stopped`, `AnotherInstance`: the shell hears them, including paste
    ///   and execution failures while Settings is open.
    #[allow(clippy::too_many_lines)]
    fn on_bridge(&mut self, event: UiEvent) {
        if self.bar_bridge(&event) || self.lock_bridge(&event) {
            return;
        }
        match event {
            UiEvent::Status(body) => {
                let recovering = self.shell.offline();
                let paused = body
                    .get("monitoring_paused")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.paused = paused;
                self.vm.set_paused(paused);
                self.queue_left = body
                    .get("paste_queue")
                    .and_then(Value::as_u64)
                    .and_then(|left| usize::try_from(left).ok())
                    .unwrap_or(0);
                self.vm.set_capture_notes(
                    body.get("skip_next")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    recent_skip_reason(&body),
                );
                self.vm.set_clear_offered(
                    body.get("clear_refused")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                );
                self.vm.set_settings_file(
                    body["settings_file"]["path"]
                        .as_str()
                        .zip(body["settings_file"]["using"].as_str()),
                );
                self.vm.set_hotkey_conflict(
                    body.pointer("/caps/popup_hotkey_conflict")
                        .and_then(Value::as_str),
                );
                self.retention_failed = body["retention_failed"] == true;
                if let Ok(mut config) = self.config.lock() {
                    if let Some(version) = body.get("version").and_then(Value::as_str) {
                        config.version_text = version.to_string();
                    }
                    config.autostart_portable = body
                        .get("autostart_portable")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    config.paste_select_unavailable =
                        body.get("paste_select").and_then(Value::as_bool) == Some(false);
                    config.capture_program_unknown =
                        body.get("capture_program").and_then(Value::as_bool) == Some(false);
                    config.target_program_unknown =
                        body.get("target_program").and_then(Value::as_bool) == Some(false);
                    config.restart_needed = config_model::restart_needed(&body);
                    config.extension_update = config_model::ExtensionUpdate::from_status(&body);
                    config.hotkey_command = body
                        .pointer("/caps/popup_hotkey_command")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    config.autostart_command = body
                        .pointer("/caps/autostart_command")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                }
                self.feed(Event::Bridge(UiEvent::Status(body)));
                if !self.config_loaded {
                    self.send(UiCmd::ConfigGet);
                }
                if recovering && self.shell.desired().popup_open {
                    self.reset_compact(false);
                    self.refresh_current();
                }
            }
            UiEvent::CompactHistory(tag, outcome) => {
                // The daemon dropped the snapshot the cursor points into.
                let expired = self.shell.desired().popup_open
                    && self.compact.accepts(&tag)
                    && tag.params.cursor.is_some()
                    && outcome
                        .as_ref()
                        .is_err_and(|error| error.code == "stale_cursor");
                let transport_error = self.shell.desired().popup_open
                    && self.compact.accepts(&tag)
                    && outcome
                        .as_ref()
                        .is_err_and(crate::ipc_bridge::is_transport_error);
                let message = outcome.as_ref().err().map(|error| error.message.clone());
                let (mut rows, cancel) = self.compact.result(tag, outcome);
                if transport_error {
                    self.feed(Event::Bridge(UiEvent::Offline(message.unwrap_or_default())));
                }
                if let Some(cancel) = cancel {
                    self.send(cancel);
                }
                if expired {
                    // Not the user's doing: the place to return to stays.
                    let kept = self.kept.take();
                    self.reset_compact(false);
                    self.kept = kept;
                    rows = None;
                }
                if self.compact.needs_fuzzy_fallback()
                    && !self.compact.query_is_empty(&self.vm.query)
                    && self.shell.desired().popup_open
                {
                    self.restart_fuzzy_search();
                    rows = None;
                }
                if let Some(rows) = rows {
                    if let Some(thumbs) = &mut self.thumbnails {
                        thumbs.revoke_visibility();
                    }
                    if self.sets_layout {
                        self.feed_sets(&rows);
                    }
                    self.vm.set_compact_rows(rows);
                    self.vm.set_result_total(self.compact.results_total());
                    self.return_to_place();
                }
            }
            UiEvent::CompactCurrent(tag, outcome) => {
                if self.current_pending == Some(tag) {
                    self.current_pending = None;
                    if Some(tag) == self.current_generation && self.shell.desired().popup_open {
                        if let Err(error) = &outcome {
                            if crate::ipc_bridge::is_transport_error(error) {
                                self.feed(Event::Bridge(UiEvent::Offline(error.message.clone())));
                            }
                        }
                        if let Ok(body) = outcome {
                            if let Some(clips) = body.get("clips").and_then(Value::as_array) {
                                if clips.len() <= 1 {
                                    if clips.is_empty() {
                                        self.vm.set_current(None);
                                    } else if let Ok(clip) =
                                        serde_json::from_value::<clipmonger_core::model::Clip>(
                                            clips[0].clone(),
                                        )
                                    {
                                        self.vm.set_current(Some(clip));
                                    }
                                }
                            }
                        }
                    }
                    self.send_current();
                }
            }
            UiEvent::History(body) => {
                if self.vm.apply_history(&body) == popup::HistoryApply::Changed {
                    if let Some(thumbs) = &mut self.thumbnails {
                        thumbs.revoke_visibility();
                    }
                    let current = self.vm.clips().first().cloned();
                    self.vm.set_current(current);
                }
                self.feed(Event::Bridge(UiEvent::History(body)));
            }
            UiEvent::Deleted(id) => self.forget_deleted(&[id]),
            UiEvent::DeletedMany(ids) => self.forget_deleted(&ids),
            UiEvent::Pinned(id, pinned) => {
                self.vm.apply_pin(id, pinned);
                self.sets.apply_pin(id, pinned);
                self.compact.pin_result(id, pinned);
                if self.sets_layout
                    && self.compact.query_is_empty(&self.vm.query)
                    && self.shell.desired().popup_open
                {
                    // A pinned clip moves to the top, an unpinned one back
                    // into the sets: list again.
                    self.reset_compact(false);
                }
            }
            // `lock_bridge` took these.
            UiEvent::Encryption(_)
            | UiEvent::Unlocked(_)
            | UiEvent::Locked
            | UiEvent::EncryptionChanged
            | UiEvent::EncryptionReply(..)
            | UiEvent::RestorePassphrase { .. }
            | UiEvent::CompactCancelled
            | UiEvent::PasteDone(_)
            | UiEvent::MacroReplied
            | UiEvent::BarRows(_)
            | UiEvent::BarPasted(_)
            | UiEvent::BarFailed(_)
            | UiEvent::BarOpened
            | UiEvent::Disconnected => {}
            UiEvent::Purged(count) => {
                if self.shell.desired().settings_open {
                    if let Ok(mut config) = self.config.lock() {
                        config.error = strings::counted("config.db_purged", count);
                    }
                    self.send(UiCmd::DbInfo(false));
                }
            }
            UiEvent::HistoryCleared(count) => {
                if self.shell.desired().settings_open {
                    if let Ok(mut config) = self.config.lock() {
                        config.error = strings::counted("config.history_cleared", count);
                    }
                    self.send(UiCmd::DbInfo(false));
                }
            }
            UiEvent::DbInfo(mut body) => {
                if let Ok(mut config) = self.config.lock() {
                    // A plain refresh keeps the last integrity check's result.
                    if body.get("health").is_none() {
                        if let Some(last) = &config.last_health {
                            body["health"] = last.0.clone();
                            body["health_detail"] = last.1.clone();
                        }
                    } else {
                        config.last_health = Some((
                            body["health"].clone(),
                            body.get("health_detail").cloned().unwrap_or(Value::Null),
                        ));
                    }
                    config.db_info = Some(body);
                }
            }
            UiEvent::DbCompacted(before, after) => {
                if let Ok(mut config) = self.config.lock() {
                    config.error = strings::text("config.db_compacted")
                        .replace("{before}", &crate::opener::human_bytes(before))
                        .replace("{after}", &crate::opener::human_bytes(after));
                }
                self.send(UiCmd::DbInfo(false));
            }
            UiEvent::DbError(message) => {
                if let Ok(mut config) = self.config.lock() {
                    config.error = message;
                    // Show the last numbers again instead of "loading".
                    if config.db_info.is_none() {
                        config.db_info = Some(serde_json::json!({}));
                    }
                }
            }
            UiEvent::QrText(id, tag, outcome) => self.qr.reply(id, tag, outcome),
            UiEvent::EditLoaded(tag, outcome) => self.editor_loaded(tag, outcome),
            UiEvent::EditSaved(tag, outcome) => self.editor_saved(tag, outcome),
            UiEvent::HistoryClip(body) => {
                let clip = body.get("clip").and_then(|value| {
                    serde_json::from_value::<clipmonger_core::model::Clip>(value.clone()).ok()
                });
                if let Some(clip) = clip {
                    self.vm.set_current(Some(clip));
                }
            }
            UiEvent::Caps(body) => {
                if let Ok(mut config) = self.config.lock() {
                    config.hotkey_apply = config_model::hotkey_apply(&body);
                    config.caps = Some(body);
                }
            }
            UiEvent::Permanents(body) => {
                if let Ok(mut config) = self.config.lock() {
                    config.perm_vm.apply_list(&body);
                    if config.perm_source.is_some()
                        && self.shell.desired().popup_open
                        && !self.shell.desired().settings_open
                    {
                        config
                            .perm_vm
                            .clamp_for(self.compact.effective_query(&self.vm.query));
                        config.perm_source = Some(config.perm_vm.active_group);
                    }
                }
                self.refresh_tray_permanents();
                self.refresh_search();
            }
            UiEvent::PermGroups(body) => {
                if let Ok(mut config) = self.config.lock() {
                    config.perm_vm.apply_groups(&body);
                    if config.perm_source.is_some()
                        && self.shell.desired().popup_open
                        && !self.shell.desired().settings_open
                    {
                        config
                            .perm_vm
                            .clamp_for(self.compact.effective_query(&self.vm.query));
                        config.perm_source = Some(config.perm_vm.active_group);
                    }
                }
                self.refresh_tray_permanents();
                self.refresh_search();
                self.groups_arrived();
            }
            UiEvent::MacroTested(tag, outcome) => {
                if let Ok(mut config) = self.config.lock() {
                    config.perm_editor.tested(tag, outcome);
                }
            }
            UiEvent::PermanentMade => self.make_permanent_done(None),
            UiEvent::MakePermanentFailed(message) => self.make_permanent_done(Some(message)),
            UiEvent::PermanentSaved => {
                if let Ok(mut config) = self.config.lock() {
                    config.perm_vm.draft = None;
                }
                self.send(UiCmd::ListPermanents);
                self.send(UiCmd::PermGroups);
            }
            UiEvent::PermanentDeleted(id) => {
                if let Ok(mut config) = self.config.lock() {
                    config.perm_vm.remove_confirmed(id);
                    config.perm_confirm_delete = None;
                }
                self.refresh_tray_permanents();
                self.send(UiCmd::PermGroups);
            }
            UiEvent::ConfigChanged => self.send(UiCmd::ConfigGet),
            UiEvent::Plugin(request, outcome) => self.on_plugin(&request, outcome),
            UiEvent::PluginsChanged => self.refresh_plugins(),
            UiEvent::PluginConfirm(question) => self.on_plugin_question(&question),
            UiEvent::Transfer(request, outcome) => self.on_transfer(&request, outcome),
            UiEvent::ConfigReset(request, outcome) => self.on_reset(&request, outcome),
            UiEvent::PermanentsChanged => {
                self.send(UiCmd::ListPermanents);
                self.send(UiCmd::PermGroups);
            }
            UiEvent::PermanentCopied => {
                // The service shows this on Linux itself.
                self.balloon(strings::text("paste.manual"));
            }
            UiEvent::PermanentCopyFailed(error) => {
                let _ = clipmonger_core::runtime_log::global_emit(
                    clipmonger_core::runtime_log::Role::Ui,
                    clipmonger_core::runtime_log::Severity::Warn,
                    "tray.copy_failed",
                    &[("class", error.code.as_str())],
                );
                self.on_bridge(UiEvent::Error(error.message));
            }
            UiEvent::PermGroupsChanged => {
                if let Ok(mut config) = self.config.lock() {
                    config.perm_group_new.clear();
                    config.perm_editor.new_group_hidden = false;
                }
                self.send(UiCmd::ListPermanents);
                self.send(UiCmd::PermGroups);
            }
            UiEvent::BackupDone(path) => {
                if self.shell.desired().settings_open {
                    if let Ok(mut config) = self.config.lock() {
                        let saved = if config.encryption.encrypted() {
                            "config.backup_saved_encrypted"
                        } else {
                            "config.backup_saved"
                        };
                        config.error = strings::text(saved).replace("{path}", &path);
                    }
                }
            }
            UiEvent::RestoreDone { warning } => {
                if let Some(thumbs) = &mut self.thumbnails {
                    thumbs.reset();
                }
                self.reset_compact(true);
                if self.shell.desired().popup_open {
                    self.refresh_current();
                }
                let mut message = strings::text("config.restore_done").to_string();
                if let Some(ref warning) = warning {
                    let id = match warning {
                        ipc_bridge::RestoreWarning::ConfigUnreadable => {
                            "config.restore_warning_config"
                        }
                        ipc_bridge::RestoreWarning::ApplyFailed => "config.restore_warning_apply",
                        ipc_bridge::RestoreWarning::Unavailable => {
                            "config.restore_warning_unavailable"
                        }
                        ipc_bridge::RestoreWarning::Portable => "config.restore_warning_portable",
                        ipc_bridge::RestoreWarning::Unknown => "config.restore_warning_unknown",
                    };
                    message.push(' ');
                    message.push_str(strings::text(id));
                }
                if let Ok(mut config) = self.config.lock() {
                    config.restore_notice = warning.map(|_| message.clone());
                    if self.shell.desired().settings_open {
                        config.error.clone_from(&message);
                    }
                }
                if !self.shell.desired().settings_open {
                    self.feed(Event::Bridge(UiEvent::Error(message)));
                }
                self.send(UiCmd::ConfigGetAfterRestore);
            }
            UiEvent::RestoreFailed(message) => {
                self.on_bridge(UiEvent::ConfigError(message));
                self.send(UiCmd::ConfigGetAfterRestore);
            }
            UiEvent::RestoredConfigError(message) => {
                if let Ok(mut config) = self.config.lock() {
                    config.restore_pending = false;
                }
                self.on_bridge(UiEvent::ConfigError(message));
            }
            UiEvent::RestoredConfig(body) => {
                if let Ok(mut config) = self.config.lock() {
                    config.restore_pending = false;
                    // Nothing typed before the restore applies to it.
                    config.doc = None;
                    config.edits.clear();
                    config.rules = rules_ui::RulesEditor::default();
                    config.theme = ThemeMode::default();
                    config.font_scale = settings_ui::DEFAULT_FONT_SCALE;
                }
                self.on_bridge(UiEvent::Config(body));
            }
            UiEvent::LogsTail {
                source,
                lines,
                sink_error,
            } => {
                if let Ok(mut config) = self.config.lock() {
                    if config.log_source == source {
                        config.log_lines = lines;
                        config.log_error = sink_error.unwrap_or_default();
                    }
                }
            }
            UiEvent::LogsTailError { source, message } => {
                if let Ok(mut config) = self.config.lock() {
                    if config.log_source == source {
                        config.log_error = message;
                    }
                }
            }
            UiEvent::ConfigError(message) => {
                let message = crate::macro_text::visible(&self.restore_error_message(&message));
                if self.shell.desired().settings_open {
                    if let Ok(mut config) = self.config.lock() {
                        config.error = message;
                    }
                } else {
                    self.feed(Event::Bridge(UiEvent::Error(message)));
                }
            }
            UiEvent::MonitorPaused(paused) => {
                self.paused = paused;
                self.vm.set_paused(paused);
                if !paused {
                    self.pause_deadline = None;
                }
            }
            UiEvent::ConfigApplied(key) => {
                if self
                    .update_notice_error
                    .as_ref()
                    .is_some_and(|(refused, _)| refused == &key)
                {
                    self.update_notice_error = None;
                }
                if self.finish_update_notice_save(&key, None) {
                    return;
                }
                if let Ok(mut config) = self.config.lock() {
                    config.pending_apply.retain(|pending| pending != &key);
                    if let Some(doc) = &mut config.doc {
                        let wire_key = if key == "popup.keys" {
                            "popup.keys.*"
                        } else {
                            key.as_str()
                        };
                        doc.mark_applied(wire_key);
                    }
                    config.edits.remove(&key);
                    let row_key = if key == "popup.keys" {
                        "popup.keys.*"
                    } else {
                        key.as_str()
                    };
                    config.field_errors.remove(row_key);
                }
                if matches!(
                    key.as_str(),
                    "popup.search_mode" | "popup.search_fuzzy_fallback"
                ) {
                    self.refresh_search();
                }
            }
            UiEvent::ConfigSetFailed { key, message } => {
                let message = crate::macro_text::visible(&self.restore_error_message(&message));
                if self.finish_update_notice_save(&key, Some(&message)) {
                    return;
                }
                let key = if key == "popup.keys" {
                    "popup.keys.*".to_string()
                } else {
                    key
                };
                let settings_open = self.shell.desired().settings_open;
                let routed = self.config.lock().is_ok_and(|mut config| {
                    if settings_open {
                        config.pending_apply.retain(|pending| pending != &key);
                        if config_model::ROWS.iter().any(|row| row.key == key) {
                            config.field_errors.insert(key.clone(), message.clone());
                            config.focus_field = Some(key.clone());
                        } else {
                            config.error.clone_from(&message);
                        }
                    }
                    settings_open
                });
                if !routed {
                    self.feed(Event::Bridge(UiEvent::Error(message)));
                }
            }
            UiEvent::Config(body) => {
                self.config_loaded = true;
                // Also here: a recovery is announced as a config change, and
                // the next status poll can be half a minute away.
                self.vm.set_settings_file(
                    body["config_path"]
                        .as_str()
                        .zip(body["file_fallback"].as_str()),
                );
                if let Ok(mut config) = self.config.lock() {
                    config.restart_needed = config_model::restart_needed(&body);
                }
                // Also while a restore is pending: what is on screen should
                // follow the reply.
                let doc = config_model::ConfigDoc::from_snapshot(&body);
                let language = |key| doc.get(key).and_then(Value::as_str);
                strings::apply_language(language("ui.locale"), language("ui.fallback_locale"));
                clipmonger_core::runtime_log::set_global_level(language("logging.level"));
                self.native_notices =
                    doc.get("ui.native_notices").and_then(Value::as_bool) != Some(false);
                if self
                    .config
                    .lock()
                    .is_ok_and(|config| config.restore_pending)
                {
                    return;
                }
                let old_search_settings = self.search_settings();
                if doc.get("updates.check").and_then(Value::as_bool) == Some(false)
                    || doc.get("updates.notice_shown").and_then(Value::as_bool) == Some(true)
                {
                    self.update_notice_error = None;
                }
                let width = doc
                    .get("popup.preview_width")
                    .and_then(Value::as_u64)
                    .map_or(80, |n| u32::try_from(n).unwrap_or(80));
                let lines = doc
                    .get("popup.preview_lines")
                    .and_then(Value::as_u64)
                    .map_or(3, |n| u32::try_from(n).unwrap_or(3));
                let placement_str = doc
                    .get("popup.placement")
                    .and_then(Value::as_str)
                    .unwrap_or("center");
                let new_placement = match placement_str {
                    "cursor" => placement::Placement::Cursor,
                    "program" => placement::Placement::Program,
                    "last" => placement::Placement::Last,
                    _ => placement::Placement::Center,
                };
                let placement_changed = new_placement != self.placement;
                if let Ok(mut config) = self.config.lock() {
                    let config = &mut *config;
                    let mut doc = doc;
                    let old = config.doc.take();
                    if let Some(old) = &old {
                        doc.carry_staged(old);
                    }
                    config.doc = Some(doc);
                    config.load_notice = config_model::config_load_notice(&body);
                    // Keep what was typed: the text of settings that show an
                    // error, and text that is not the value it started from.
                    let errors = &config.field_errors;
                    config.edits.retain(|key, text| {
                        errors.contains_key(key)
                            || old.as_ref().is_some_and(|old| typed_over(old, key, text))
                    });
                }
                self.preview_width = width;
                self.preview_lines = lines;
                if placement_changed {
                    self.placement = new_placement;
                    self.placement_waiting_for_geometry = false;
                    // Reposition once for an effective mode change while open.
                    if self.shell.desired().popup_open {
                        self.placement_pending = true;
                    }
                }
                self.feed(Event::Bridge(UiEvent::Config(body)));
                self.relocalise_plugins();
                let new_search_settings = self.search_settings();
                if old_search_settings != new_search_settings {
                    self.compact
                        .configure_search(new_search_settings.0, new_search_settings.1);
                    self.refresh_search();
                }
            }
            UiEvent::Error(message) => {
                let message = crate::macro_text::visible(&self.restore_error_message(&message));
                let settings_open = self.shell.desired().settings_open;
                let routed = self.config.lock().is_ok_and(|mut config| {
                    let routed = settings_open;
                    if routed {
                        config.error.clone_from(&message);
                        config.pending_apply.clear();
                    }
                    routed
                });
                if !routed {
                    self.feed(Event::Bridge(UiEvent::Error(message)));
                }
            }
            UiEvent::QueueStarted => {
                self.marks.clear();
                self.feed(Event::Dismiss);
            }
            UiEvent::QueueCancelled => self.queue_left = 0,
            UiEvent::RefusedCleared(status) => self.vm.refused_cleared(&status),
            UiEvent::CapsChanged => {
                self.send(UiCmd::Status);
                self.send(UiCmd::CapsGet);
            }
            UiEvent::HistoryChanged => {
                if self.shell.desired().popup_open {
                    self.refresh_keeping_place();
                }
            }
            UiEvent::MacroConfirm(question) => self.ask_about_program(&question),
            UiEvent::MacroState(state) => self.macro_state(&state),
            UiEvent::UiOpen(request) => self.open_for_macro(&request),
            UiEvent::ShowPopup(push) if !self.qr.visible() && self.cycles_on(&push) => {
                if !self.auto_repeat(self.millis()) {
                    self.cycle_down();
                }
            }
            UiEvent::ShowPopup(push) if push.source == "hotkey" && !push.toggle => {
                let _ = self.auto_repeat(self.millis());
                self.feed(Event::Bridge(UiEvent::ShowPopup(push)));
            }
            UiEvent::PasteNotice(message) => {
                let message = crate::macro_text::visible(&message);
                self.balloon(&message);
                self.feed(Event::Bridge(UiEvent::PasteNotice(message)));
            }
            UiEvent::Notice(id) => self.balloon(strings::text(id)),
            UiEvent::ExecFailed(id, error) => self.exec_failed(id, error),
            UiEvent::Offline(message) => {
                // A service that is gone took its macro with it.
                self.macros.running = None;
                self.feed(Event::Bridge(UiEvent::Offline(message)));
            }
            UiEvent::PasteFailed(message) => self.feed(Event::Bridge(UiEvent::PasteFailed(
                crate::macro_text::visible(&message),
            ))),
            event @ (UiEvent::ShowPopup(_)
            | UiEvent::StopFailed(_)
            | UiEvent::Stopped
            | UiEvent::AnotherInstance) => self.feed(Event::Bridge(event)),
        }
    }

    /// Take deleted clips out of every list that may hold them.
    fn forget_deleted(&mut self, ids: &[uuid::Uuid]) {
        if let Some(thumbs) = &mut self.thumbnails {
            thumbs.reset();
        }
        let mut news = false;
        for &id in ids {
            self.marks.remove(id);
            self.vm.remove_clip(id);
            let loose = self
                .sets
                .rows()
                .iter()
                .position(|row| row.id == id)
                .map(|row| row >= self.sets.pinned_count());
            news |= self.compact.forget_history(id, loose);
            self.sets.remove(id);
            self.compact.forget_result(id);
            if self.vm.current().is_some_and(|clip| clip.id == id) {
                self.vm.set_current(None);
            }
        }
        // An answer on its way may show the clip as the current one.
        if self.current_pending.is_some() {
            self.refresh_current();
        }
        // The total on its way may still count the clip: scan again.
        if news && self.sets_layout && self.compact.awaiting_total() {
            if let Some(cancel) = self.compact.reset(self.vm.query.clone(), true, false) {
                self.send(cancel);
            }
        }
        if self.compact.searching() {
            self.vm.set_result_total(self.compact.results_total());
        } else if let Some(total) = self.compact.unpinned_total().filter(|_| self.sets_layout) {
            self.sets.set_total(Some(total));
            self.vm
                .set_history_total(Some(total + self.sets.pinned_count()));
        }
    }

    fn refresh_tray_permanents(&mut self) {
        if let Ok(config) = self.config.lock() {
            let plugins = std::mem::take(&mut self.tray_permanents.plugins);
            self.tray_permanents = permanents_menu(
                config.perm_vm.group_infos(),
                &config.perm_vm.permanents,
                &config.perm_vm.omitted_need_clip,
            );
            self.tray_permanents.plugins = plugins;
        }
    }

    /// Handle one tray action:
    /// - `Toggle`: `feed(Event::TrayToggle)`.
    /// - `ToggleAt`: `feed_at(Event::TrayToggle, press time on the shell clock)`.
    /// - `OpenPopup`: a request push, `feed(Event::Bridge(UiEvent::ShowPopup(
    ///   ShowPopupEvent { source: "request", ..Default::default() })))`.
    /// - `TogglePause`: clear the pause deadline, send `MonitorToggle`.
    /// - `PauseFor1h`: unless paused, set the pause deadline [`PAUSE_PERIOD`]
    ///   from now and send `MonitorToggle`.
    /// - `SkipNextCopy`: send `SkipNextCopy` (the daemon drops the next copy).
    /// - `CopyPermanent`: send `CopyPermanent` (copies, never pastes).
    /// - `RunPermanent`: send `RunPermanent`. `StopMacro`: send `MacroStop`.
    /// - `OpenConfig`: `open_settings(None)`. `About`: `open_settings(Some("about"))`.
    /// - `Quit`: `feed(Event::Quit)`.
    fn on_tray(&mut self, action: &TrayAction) {
        match action {
            TrayAction::Toggle => self.feed(Event::TrayToggle),
            TrayAction::ToggleAt(pressed) => {
                let at = u64::try_from(pressed.saturating_duration_since(self.start).as_millis())
                    .unwrap_or(u64::MAX);
                self.feed_at(Event::TrayToggle, at);
            }
            TrayAction::OpenPopup => self.feed(Event::Bridge(UiEvent::ShowPopup(ShowPopupEvent {
                source: "request".to_string(),
                ..ShowPopupEvent::default()
            }))),
            TrayAction::TogglePause => {
                self.pause_deadline = None;
                self.send(UiCmd::MonitorToggle);
            }
            TrayAction::PauseFor1h => {
                if !self.paused {
                    self.pause_deadline = Some(Instant::now() + PAUSE_PERIOD);
                    self.send(UiCmd::MonitorToggle);
                }
            }
            TrayAction::SkipNextCopy => self.send(UiCmd::SkipNextCopy),
            TrayAction::OpenConfig => self.open_settings(None),
            TrayAction::About => self.open_settings(Some("about")),
            TrayAction::CopyPermanent(id) => self.send(UiCmd::CopyPermanent(*id)),
            TrayAction::CancelQueue => self.send(UiCmd::QueueCancel),
            TrayAction::RunPermanent(id) => {
                self.macros.picked = false;
                self.send(UiCmd::RunPermanent(*id));
            }
            TrayAction::StopMacro => self.send(UiCmd::MacroStop),
            TrayAction::PluginInvoke { plugin, item } => self.choose_in_tray(plugin, item),
            TrayAction::LockNow => self.send(UiCmd::EncryptionLock),
            TrayAction::Quit => self.feed(Event::Quit),
        }
    }

    /// Open the Settings window and ask for it to be raised: a tray click does
    /// not activate the app, so the window would stay behind the program in
    /// front. `feed(Event::SettingsOpen)`, select the tab when one is given,
    /// send `ConfigGet`, `CapsGet`, `ListPermanents` and `PermGroups`.
    fn open_settings(&mut self, tab: Option<&str>) {
        self.feed(Event::SettingsOpen);
        self.settings_raise = true;
        if let Some(tab) = tab {
            if let Ok(mut config) = self.config.lock() {
                config.tab = tab.to_string();
            }
        }
        self.send(UiCmd::ConfigGet);
        self.send(UiCmd::CapsGet);
        self.send(UiCmd::ListPermanents);
        self.send(UiCmd::PermGroups);
        if let Ok(mut config) = self.config.lock() {
            config.plugins.opened();
        }
        // The other tabs ask when their own tab is clicked.
        if self
            .config
            .lock()
            .is_ok_and(|config| config.tab == "plugins")
        {
            self.refresh_plugins();
        }
    }

    /// Open Settings at `program`'s capture rule and get the popup, which
    /// stays on top of other windows, out of its way.
    fn open_program_rules(&mut self, program: String) {
        self.open_settings(Some("Privacy"));
        if let Ok(mut config) = self.config.lock() {
            config.filter.clear();
            config.rule_focus = Some(program);
        }
        self.feed(Event::ToSettings);
    }

    /// Focus loss, as an edge on the popup window's focus. While the shell is
    /// open, the ROOT entry of the context's input viewports reporting
    /// `focused` feeds [`FocusTracker::observe`]; a loss it confirms calls
    /// `feed(Event::FocusLost)`. While the shell is closed the tracker is
    /// reset. Never read the egui focus events: a stale one from a hidden pass
    /// would hide a fresh popup.
    fn track_focus(&mut self, ctx: &egui::Context) {
        let open = self.shell.desired().popup_open;
        let focused = ctx.input(|input| {
            input
                .raw
                .viewports
                .get(&egui::ViewportId::ROOT)
                .and_then(|info| info.focused)
        });
        self.popup_focused = open && focused == Some(true);
        if self.popup_focused {
            self.macros.focused();
        }
        // The window manager holds the keyboard while it moves a window.
        if self.drag.running() {
            self.focus.lost_at = None;
            return;
        }
        // Unsaved typing must survive a look at another window.
        if self.focus.observe(open, focused, self.millis()) {
            // The question does not outlive the focus, whatever the setting.
            let asked = self.macros.asking();
            self.refuse_program();
            if self.edit.is_none() && (!asked || self.shell.desired().popup_open) {
                self.feed(Event::FocusLost);
            }
        }
    }

    /// Whether a show push is the popup hotkey pressed again while the
    /// popup has the keyboard focus: that moves down the history list
    /// instead of raising the popup for a new target.
    fn cycles_on(&self, push: &ShowPopupEvent) -> bool {
        push.source == "hotkey"
            && !push.toggle
            && self.shell.desired().popup_open
            && self.popup_focused
            && !self.permanent_view()
            && !self.lock.locked()
            && self.edit.is_none()
            && !self.macros.asking()
    }

    /// Note a hotkey push at `now`: `true` when it follows the last one
    /// faster than a person presses keys, as a held key's auto-repeat does
    /// on desktops that report repeats. A held stream stays ignored.
    fn auto_repeat(&mut self, now: Millis) -> bool {
        let repeat = self
            .last_hotkey_push
            .is_some_and(|last| now.saturating_sub(last) < AUTO_REPEAT_GAP_MS);
        self.last_hotkey_push = Some(now);
        repeat
    }

    /// Move the selection down one row; with a hotkey that has modifiers,
    /// arm "release to paste" ([`Self::watch_cycle_release`]).
    fn cycle_down(&mut self) {
        self.drop_place();
        if self.sets_layout {
            self.sets.next_clip();
            self.sets_reveal = true;
        } else {
            self.vm.clamp_selection();
            let _ = self.vm.on_action(crate::keymap::Action::NavigateDown);
            self.pending_reveal = self.compute_reveal_key();
        }
        if self.cycle == HotkeyCycle::Off && self.hotkey_has_modifiers() {
            self.cycle = HotkeyCycle::Armed { seen_held: false };
        }
    }

    /// Whether the configured popup hotkey includes a modifier key.
    fn hotkey_has_modifiers(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|config| {
                let chord = config
                    .doc
                    .as_ref()?
                    .get("popup.hotkey")?
                    .as_str()?
                    .to_string();
                crate::chord::parse_chord(&chord).ok()
            })
            .is_some_and(|chord| chord.ctrl || chord.alt || chord.shift || chord.super_key)
    }

    /// Alt-Tab style: once a modifier was seen held after a cycling press,
    /// releasing every modifier pastes the selected clip. A popup that lost
    /// the focus or closed disarms it; a modifier state the window never
    /// reports held (a quick tap) only moves the selection.
    fn watch_cycle_release(&mut self, ctx: &egui::Context) {
        let HotkeyCycle::Armed { seen_held } = self.cycle else {
            return;
        };
        // With clips marked, a release must not paste the highlighted one.
        if !self.marks.is_empty()
            || !self.shell.desired().popup_open
            || !self.popup_focused
            || self.qr.visible()
            || self.edit.is_some()
            || self.macros.asking()
            || self.menu.is_open()
        {
            self.cycle = HotkeyCycle::Off;
            return;
        }
        let modifiers = ctx.input(|input| input.modifiers);
        let held = modifiers.ctrl || modifiers.alt || modifiers.shift || modifiers.mac_cmd;
        self.cycle = match (held, seen_held) {
            (true, _) => HotkeyCycle::Armed { seen_held: true },
            (false, true) => {
                let effect = if self.sets_layout {
                    self.sets_paste_effect()
                } else {
                    self.vm.on_action(crate::keymap::Action::Paste)
                };
                self.apply_effect(effect);
                HotkeyCycle::Off
            }
            (false, false) => HotkeyCycle::Armed { seen_held: false },
        };
    }

    /// Follow `desktop` in the `system` theme instead of asking the windows.
    pub fn follow_desktop_theme(&mut self, desktop: SystemTheme) {
        self.desktop_theme = Some(desktop);
    }

    /// Apply the Settings state's theme to `ctx` when it differs from what was
    /// applied to that kind of window: dark, light or high-contrast visuals
    /// (with the readable error colour) and
    /// `ctx.set_zoom_factor(font_scale)` (so the OS scale still counts). Compare
    /// the scale by `f32::to_bits`.
    fn apply_theme(&mut self, ctx: &egui::Context, kind: WindowKind) {
        let (mode, scale) = self
            .config
            .lock()
            .map_or((ThemeMode::default(), 1.0), |config| {
                (config.theme, config.font_scale)
            });
        let desktop_light = self.desktop_theme.as_ref().map(SystemTheme::is_light);
        let look = Look {
            // A window forced to one theme no longer says what the system has.
            ask_window: mode == ThemeMode::System && desktop_light.is_none(),
            light: match mode {
                ThemeMode::Light => true,
                ThemeMode::System => {
                    desktop_light.unwrap_or_else(|| ctx.system_theme() == Some(egui::Theme::Light))
                }
                ThemeMode::Dark | ThemeMode::Contrast => false,
            },
            contrast: mode == ThemeMode::Contrast,
        };
        // Kept in the context itself: a window that is made anew has a new
        // one, which has nothing applied yet.
        let key = egui::Id::unique("theme_applied");
        let wanted = (look, scale.to_bits());
        let applied: Option<(Look, u32)> = ctx.data(|data| data.get_temp(key));
        if applied == Some(wanted) {
            return;
        }
        let asked_window = applied.is_some_and(|(look, _)| look.ask_window);
        ctx.data_mut(|data| data.insert_temp(key, wanted));
        let theme = if look.light {
            egui::Theme::Light
        } else {
            egui::Theme::Dark
        };
        if look.ask_window {
            ctx.set_theme(egui::ThemePreference::System);
            if !asked_window {
                // The window answers only once it is no longer forced.
                ctx.request_repaint();
            }
        } else {
            ctx.set_theme(theme);
        }
        let visuals = if look.contrast {
            contrast::visuals()
        } else {
            let mut visuals = theme.default_visuals();
            visuals.error_fg_color = if look.light {
                ERROR_ON_LIGHT
            } else {
                ERROR_ON_DARK
            };
            if look.light && !matches!(kind, WindowKind::Settings) {
                popup_light_visuals(&mut visuals);
            } else if !look.light {
                // egui's own is under 4.5:1 behind the rows' key hints.
                visuals.weak_text_color = Some(egui::Color32::from_gray(150));
            }
            visuals
        };
        ctx.style_mut_of(theme, |style| {
            style.visuals = visuals;
            // Fading the edge of a scroll area dims the text under it.
            style.spacing.scroll.fade.strength = if look.contrast {
                0.0
            } else {
                egui::style::ScrollFadeStyle::default().strength
            };
        });
        ctx.set_zoom_factor(scale);
    }

    /// Turn the update check on, reading `feed` (seg-12 §4).
    pub fn enable_update_check(&mut self, feed: String) {
        self.update_feed = Some(feed);
    }

    /// The `updates.*` settings: (check on, first-run notice acknowledged).
    /// Unknown until a config reply has arrived.
    pub(super) fn update_settings(&self) -> Option<(bool, bool)> {
        if !self.config_loaded || self.update_feed.is_none() {
            return None;
        }
        let config = self.config.lock().ok()?;
        let doc = config.doc.as_ref()?;
        let flag =
            |key: &str, default: bool| doc.get(key).and_then(Value::as_bool).unwrap_or(default);
        Some((
            flag("updates.check", true),
            flag("updates.notice_shown", false),
        ))
    }

    /// Start a check when one is due and collect a finished one. A check
    /// starts only once the first-run notice was shown (in this run or an
    /// earlier one), then every `update_check::PERIOD`.
    fn poll_update_check(&mut self) {
        if let Some(job) = &self.update_job {
            match job.try_recv() {
                Ok(outcome) => {
                    self.update_job = None;
                    match outcome {
                        crate::update_check::Outcome::Newer(release) => self.update = Some(release),
                        crate::update_check::Outcome::Current => self.update = None,
                        // Offline: keep what an earlier check found.
                        crate::update_check::Outcome::Unreachable => {}
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.update_job = None,
            }
        }
        let Some((enabled, acknowledged)) = self.update_settings() else {
            return;
        };
        if !enabled {
            self.update = None;
            return;
        }
        let due = self
            .update_started
            .is_none_or(|at| at.elapsed() >= crate::update_check::PERIOD);
        if !due || !(acknowledged || self.update_notice_seen) {
            return;
        }
        self.update_started = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        let Some(feed) = self.update_feed.clone() else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let _ = tx.send(crate::update_check::check(env!("CARGO_PKG_VERSION"), &feed));
            });
        if spawned.is_ok() {
            self.update_job = Some(rx);
        }
    }

    /// Footer buttons of the update notice: `off` turns the check off; both
    /// acknowledge the first-run notice.
    pub(super) fn acknowledge_update_notice(&mut self, off: bool) {
        if self.update_notice_pending.is_some() {
            return;
        }
        let key = if off {
            "updates.check"
        } else {
            "updates.notice_shown"
        };
        self.update_notice_pending = Some(key);
        self.send(UiCmd::ConfigSet(key.into(), Value::Bool(!off)));
    }

    fn finish_update_notice_save(&mut self, key: &str, error: Option<&str>) -> bool {
        if self.update_notice_pending != Some(key) {
            return false;
        }
        self.update_notice_pending = None;
        if let Some(message) = error {
            self.update_notice_error = Some((key.to_string(), message.to_string()));
            return true;
        }
        if let Ok(mut config) = self.config.lock() {
            if let Some(doc) = &mut config.doc {
                doc.set_saved(key, Value::Bool(key == "updates.notice_shown"));
            }
        }
        if self
            .update_settings()
            .is_some_and(|(enabled, acknowledged)| !enabled || acknowledged)
        {
            self.update_notice_error = None;
        }
        if key == "updates.check" {
            self.update = None;
            // A refused opt-out must leave the notice available to retry.
            self.acknowledge_update_notice(false);
        }
        true
    }

    /// The earliest time at which `logic` has timed work: the status poll
    /// (`last_poll + status_period`; a zero period is a manual per-pass mode
    /// without a timer), the pause deadline while paused,
    /// `Shell::next_deadline()` and a pending focus loss (both on the shell
    /// clock, origin `start`). Each is consumed by the pass that finds it
    /// elapsed, so the runner cannot spin on one.
    fn next_wake(&self) -> Option<Instant> {
        let poll = (!self.status_period.is_zero())
            .then(|| self.last_poll.checked_add(self.status_period))
            .flatten();
        let pause = self.pause_deadline.filter(|_| self.paused);
        let shell_clock = |ms| self.start.checked_add(Duration::from_millis(ms));
        [
            poll,
            pause,
            self.shell.next_deadline().and_then(shell_clock),
            self.focus.deadline().and_then(shell_clock),
            self.lock_deadline(),
            self.drag
                .running()
                .then(|| Instant::now() + drag::DRAG_POLL),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Ask the runner for one pass at [`Self::next_wake`] with one
    /// `ctx.request_repaint_after(delay)`; clamp elapsed deadlines to 1 ms so
    /// a deadline that passed after tick is still served. No fixed heartbeat.
    fn schedule_wake(&self, ctx: &egui::Context) {
        if let Some(deadline) = self.next_wake() {
            ctx.request_repaint_after(
                deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(1)),
            );
        }
    }

    /// Size and place the popup from a delivered desktop snapshot: the size
    /// the clips need (`popup_fit`, once measured) within the destination
    /// work area, then the position for that size. A DPI or zoom change while
    /// open asks for a new snapshot.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn handle_pending_placement(&mut self, ctx: &egui::Context) {
        let ppp = ctx.pixels_per_point();
        if self.shell.desired().popup_open
            && self
                .last_ppp
                .is_some_and(|last| (last - ppp).abs() > f32::EPSILON)
        {
            self.placement_pending = true;
        }
        self.last_ppp = Some(ppp);
        // A position sent now would fight the drag.
        if self.drag.running() {
            return;
        }
        let Some(mut desktop) = self.pending_desktop.take() else {
            return;
        };
        // A spot the popup was dragged to counts in every mode.
        let (mode, spot) = match desktop.anchor {
            Some(placement::Anchor::Spot(spot, _)) => (placement::Placement::Last, Some(spot)),
            _ => (self.placement, None),
        };
        let work = desktop.destination(mode);
        let scale = ctx.zoom_factor() * desktop.destination_scale as f32;
        if std::mem::take(&mut self.drag.dropped) {
            // Dropped on the same monitor: neither move nor resize it.
            if let (Some(spot), Some(frame)) = (spot, self.popup_frame.as_mut()) {
                if work == Some(frame.work) && (scale - frame.scale).abs() <= f32::EPSILON {
                    frame.moved_to(spot);
                    return;
                }
            }
        }
        let cursor_top = (mode == placement::Placement::Cursor)
            .then(|| {
                desktop.cursor.map(|cursor| cursor.1).or_else(|| {
                    (!desktop.supports_global_position && shell_trims_height())
                        .then(|| work.map(|work| work.y))
                        .flatten()
                })
            })
            .flatten();
        let top = spot.map(|spot| spot.1).or(cursor_top);
        // A Wayland window is new at every show, and winit drops a size
        // requested before its first configure: `grow_popup` sizes it once
        // it paints.
        if let (Some(fit), Some(work), true) =
            (self.wanted_fit(ppp), work, desktop.supports_global_position)
        {
            desktop.popup_physical_size = self.wanted_size(work, scale, top, fit);
            let (w, h) = desktop.popup_physical_size;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                w as f32 / scale,
                h as f32 / scale,
            )));
        }
        let pos = placement::place_with_context(mode, &desktop);
        if let Some(pos) = pos {
            let egui_pos = position_points(pos, ppp, scale, cfg!(target_os = "macos"));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui_pos));
        }
        // A re-placement while the QR view is up sizes for the code; closing it
        // goes back to what the list needs.
        let before_qr = work
            .filter(|_| self.qr.visible() && desktop.supports_global_position)
            .zip(self.popup_fit)
            .map(|(work, fit)| {
                let size = PopupFrame::size_for(work, scale, top, fit);
                let mut listed = desktop.clone();
                listed.popup_physical_size = size;
                (size, placement::place_with_context(mode, &listed))
            });
        let over = match desktop.anchor {
            Some(placement::Anchor::Window(window, _)) if mode == placement::Placement::Program => {
                Some(window)
            }
            _ => None,
        };
        // A new Wayland window has the configured size, whatever was measured
        // for an earlier one.
        let unmeasured = if desktop.supports_global_position {
            self.wanted_fit(ppp).is_none()
        } else {
            !self.popup_shown
        };
        self.popup_frame = work.map(|work| PopupFrame {
            work,
            scale,
            pos,
            pointer: desktop.cursor,
            size: desktop.popup_physical_size,
            top,
            over,
            spot,
            grown_from: None,
            regrows_left: REGROW_LIMIT,
            before_qr,
            unmeasured,
        });
    }

    /// The size in points the popup's current contents ask for.
    fn wanted_fit(&self, ppp: f32) -> Option<(f32, f32)> {
        let fit = self
            .qr
            .fit(ppp)
            .or(self.popup_fit)
            .or_else(|| self.needs_room().then_some(edit_ui::MIN_SIZE));
        let Some(menu) = self.menu_size else {
            return fit;
        };
        let (width, height) = fit.unwrap_or(placement::POPUP_MIN);
        Some((width.max(menu.x), height.max(menu.y)))
    }

    /// Physical popup size for `fit`: the QR view and the editor may pass the
    /// list's share of the monitor, up to the work area.
    fn wanted_size(
        &self,
        work: placement::Rect,
        scale: f32,
        top: Option<i32>,
        fit: (f32, f32),
    ) -> (i32, i32) {
        if self.qr.visible() {
            return qr_ui::popup_size(work, scale, fit);
        }
        let (width, height) = PopupFrame::size_for(work, scale, top, fit);
        if !self.needs_room() {
            return (width, height);
        }
        let least = qr_ui::popup_size(work, scale, edit_ui::MIN_SIZE);
        (width.max(least.0), height.max(least.1))
    }

    /// Whether what the popup shows needs more than a short list does.
    fn needs_room(&self) -> bool {
        self.edit.is_some() || self.macros.asking()
    }

    /// Grow the open popup when its unfiltered clips need more room than it
    /// has, up to the work-area cap; it shrinks only at the next show, or with
    /// the first measure of a popup placed before there was one.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn grow_popup(&mut self, ctx: &egui::Context) {
        if self.placement_pending || self.pending_desktop.is_some() || self.drag.running() {
            return;
        }
        let Some(fit) = self.wanted_fit(ctx.pixels_per_point()) else {
            return;
        };
        let Some((work, scale, top)) = self
            .popup_frame
            .as_ref()
            .map(|frame| (frame.work, frame.scale, frame.top))
        else {
            return;
        };
        let (width, height) = self.wanted_size(work, scale, top, fit);
        let Some(frame) = self.popup_frame.as_mut() else {
            return;
        };
        let viewport = ctx.viewport_rect().size() * frame.scale;
        let actual = (viewport.x.round() as i32, viewport.y.round() as i32);
        let near = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1;
        let undone =
            frame.grown_from.is_some_and(|from| near(actual, from)) && frame.regrows_left > 0;
        if undone {
            frame.regrows_left -= 1;
        }
        let first = std::mem::take(&mut frame.unmeasured);
        let grows =
            width > frame.size.0.saturating_add(2) || height > frame.size.1.saturating_add(2);
        let shrinks = first && height < frame.size.1.saturating_sub(2);
        if !grows && !shrinks && !undone {
            return;
        }
        if grows || shrinks {
            if self.qr.visible() && frame.before_qr.is_none() {
                frame.before_qr = Some((frame.size, frame.pos));
            }
            if frame.pos.is_none() {
                frame.grown_from = Some(actual);
            }
            frame.size = if first {
                (width, height)
            } else {
                (frame.size.0.max(width), frame.size.1.max(height))
            };
        }
        if let Some(pos) = frame.pos {
            let cursor = placement::Placement::Cursor;
            frame.pos = Some(match (frame.spot, frame.over) {
                (Some(spot), _) => placement::place(cursor, spot, &[frame.work], frame.size),
                (None, Some(window)) => placement::over_window(window, frame.work, frame.size),
                (None, None) => {
                    let from = frame.pointer.unwrap_or(pos);
                    placement::place(self.placement, from, &[frame.work], frame.size)
                }
            });
        }
        frame.send(ctx);
    }

    /// Undo the growth of the QR view once it closes. A list that has come to
    /// need more room in the meantime grows again on its next pass.
    #[allow(clippy::cast_possible_truncation)]
    fn restore_popup(&mut self, ctx: &egui::Context) {
        let Some(frame) = self.popup_frame.as_mut() else {
            return;
        };
        let Some((size, pos)) = frame.before_qr.take() else {
            return;
        };
        if frame.pos.is_none() {
            // Mutter may answer the shrink with the old size, as with a grow.
            let viewport = ctx.viewport_rect().size() * frame.scale;
            frame.grown_from = Some((viewport.x.round() as i32, viewport.y.round() as i32));
        }
        frame.size = size;
        frame.pos = pos;
        frame.send(ctx);
    }
}

impl PopupApp {
    fn compute_reveal_key(&self) -> Option<(Option<String>, usize, uuid::Uuid)> {
        let config = self.config.lock().ok()?;
        if config.perm_source.is_some() && self.compact.query_is_empty(&self.vm.query) {
            let group = config
                .perm_vm
                .group_names()
                .get(config.perm_vm.active_group)?
                .clone();
            Some((
                Some(group),
                config.perm_vm.selected,
                config
                    .perm_vm
                    .selected_id(self.compact.effective_query(&self.vm.query))?,
            ))
        } else {
            Some((
                None,
                self.vm.selected,
                self.vm
                    .compact_rows()
                    .and_then(|rows| rows.get(self.vm.selected))
                    .map(|row| row.id)
                    .or_else(|| self.vm.clip_at(self.vm.selected).map(|clip| clip.id))?,
            ))
        }
    }

    fn request_reveal(&mut self, ctx: &egui::Context) {
        self.pending_reveal = self.compute_reveal_key();
        if self.pending_reveal.is_some() {
            ctx.request_repaint();
        }
    }
}

impl runner::App for PopupApp {
    /// Popup, in this order:
    /// 1. `hide_unconfirmed` set: clear it and `feed(Event::Hidden)`;
    /// 2. the ROOT viewport events contain Close: `feed(Event::CloseRequest)`;
    /// 3. drain at most [`DRAIN_CAP`] bridge events through `on_bridge`;
    /// 4. drain the tray closure through `on_tray`;
    /// 5. `track_focus`;
    /// 6. `Shell::tick(millis())` effects through `apply_effects`;
    /// 7. timers: send `Status` once `status_period` has passed since
    ///    `last_poll` (and reset it); when the pause deadline has passed while
    ///    paused, clear it and send `MonitorToggle`;
    /// 8. `vm.set_offline(shell.offline())`, `apply_theme`;
    /// 9. emit a position supplied by the runner for this open;
    /// 10. `schedule_wake`.
    ///
    /// Settings: `apply_theme`; when the ROOT viewport events contain Close,
    /// `feed(Event::SettingsClose)`.
    #[allow(clippy::too_many_lines)]
    fn logic(&mut self, ctx: &egui::Context, kind: WindowKind) {
        let close_requested = ctx.input(|input| {
            input
                .raw
                .viewports
                .get(&egui::ViewportId::ROOT)
                .is_some_and(egui::ViewportInfo::close_requested)
        });
        match kind {
            WindowKind::Popup => {
                if let Some(thumbs) = &mut self.thumbnails {
                    thumbs.context(ctx);
                }
                if std::mem::take(&mut self.hide_unconfirmed) {
                    self.feed(Event::Hidden);
                }
                if close_requested {
                    self.feed(Event::CloseRequest);
                }
                for _ in 0..DRAIN_CAP {
                    let Some(event) = self
                        .pending_event
                        .take()
                        .or_else(|| self.events.try_recv().ok())
                    else {
                        break;
                    };
                    self.on_bridge(event);
                }
                self.sync_sets();
                self.bar_poll();
                if let Some(cmd) = self.compact.command() {
                    self.send(cmd);
                }
                self.pending_event = self.events.try_recv().ok();
                if self.pending_event.is_some() {
                    ctx.request_repaint();
                }
                self.lock_tick(ctx);
                let tray_inputs = TrayInputs {
                    paused: self.paused,
                    degraded: false,
                    attached: !self.shell.offline(),
                    // A service that is gone took its queue with it.
                    queued: if self.shell.offline() {
                        0
                    } else {
                        self.queue_left
                    },
                    extension_update: self
                        .config
                        .lock()
                        .ok()
                        .and_then(|config| config.extension_update)
                        .filter(|_| !self.shell.offline()),
                    macro_running: self.macros.running.is_some(),
                    lockable: self.lock.lockable() && !self.shell.offline(),
                };
                for action in (self.tray)(tray_inputs, &self.tray_permanents) {
                    self.on_tray(&action);
                }
                self.track_focus(ctx);
                self.watch_cycle_release(ctx);
                let effects = self.shell.tick(self.millis());
                self.apply_effects(effects);
                if self.last_poll.elapsed() >= self.status_period {
                    self.last_poll = Instant::now();
                    self.send(UiCmd::Status);
                }
                if self.paused && self.pause_deadline.is_some_and(|at| Instant::now() >= at) {
                    self.pause_deadline = None;
                    self.send(UiCmd::MonitorToggle);
                }
                if let Some(thumbs) = &mut self.thumbnails {
                    if !self.shell.desired().popup_open {
                        thumbs.revoke_visibility();
                    }
                    thumbs.drain();
                }
                self.vm.set_offline(self.shell.offline());
                self.poll_update_check();
                self.apply_theme(ctx, kind);
                self.handle_pending_placement(ctx);
                self.schedule_wake(ctx);
            }
            WindowKind::Bar => {
                self.apply_theme(ctx, kind);
                self.bar_logic(ctx);
            }
            WindowKind::Settings => {
                self.apply_theme(ctx, kind);
                if close_requested {
                    self.feed(Event::SettingsClose);
                    if let Ok(mut config) = self.config.lock() {
                        config.error.clear();
                        config.pending_apply.clear();
                        config.key_editor = popup_keys_ui::KeyEditor::default();
                        config.encryption.forget_typed();
                        config.rule_focus = None;
                    }
                }
            }
        }
    }

    fn logic_deadline(&self, kind: WindowKind) -> Option<Instant> {
        match kind {
            WindowKind::Popup => self.next_wake(),
            WindowKind::Bar => self.bar.model.message_until(),
            WindowKind::Settings => None,
        }
    }

    /// Popup: the contents while the shell is open, an empty panel while it is
    /// closed (the daemon shows the window before the push arrives, so a
    /// closed shell must not paint stale rows). Settings: the Settings body.
    fn ui(&mut self, ui: &mut egui::Ui, kind: WindowKind) {
        // The runner creates this Ui before logic applies the configured theme.
        ui.set_style(ui.ctx().global_style());
        match kind {
            WindowKind::Popup => {
                if self.shell.desired().popup_open {
                    self.render(ui);
                } else {
                    if let Some(thumbs) = &mut self.thumbnails {
                        thumbs.revoke_visibility();
                    }
                    egui::CentralPanel::default().show(ui, |_| {});
                }
            }
            WindowKind::Settings => render_config_viewport(ui, &self.config, &self.cmds),
            WindowKind::Bar => self.render_bar(ui),
        }
    }

    fn bar(&self) -> Option<crate::bar::Window> {
        self.bar_window()
    }

    fn place_bar(&mut self, layout: crate::bar_layout::Layout) {
        self.set_bar_layout(layout);
    }

    fn set_monitor_names(&mut self, names: Vec<String>) {
        if let Ok(mut config) = self.config.lock() {
            config.monitor_names = names;
        }
    }

    fn settings_title(&self) -> Option<&str> {
        Some(strings::text("config.title"))
    }

    fn desired(&self) -> runner::Desired {
        let want = self.shell.desired();
        runner::Desired {
            popup_open: want.popup_open,
            settings_open: want.settings_open,
            exit: want.exit,
        }
    }

    fn preserve_native_super(&self, kind: runner::WindowKind) -> bool {
        kind == runner::WindowKind::Popup
    }

    fn native_key_override(
        &self,
        kind: runner::WindowKind,
        key: egui::Key,
        modifiers: egui::Modifiers,
    ) -> bool {
        if kind != runner::WindowKind::Popup || self.macros.asking() {
            return false;
        }
        let Some(key) = Self::egui_key_to_chord_name(key) else {
            return false;
        };
        self.vm.has_binding(&crate::keymap::KeyEvent {
            key,
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            super_key: modifiers.mac_cmd,
        })
    }

    fn take_popup_activation_metadata(&mut self) -> Option<runner::PopupActivation> {
        self.pending_activation_metadata.take()
    }

    fn take_popup_activation(&mut self) -> bool {
        std::mem::take(&mut self.pending_activation)
    }

    fn take_settings_raise(&mut self) -> bool {
        std::mem::take(&mut self.settings_raise)
    }

    fn popup_window_created(&mut self) {
        self.popup_shown = false;
        self.placement_pending = self.shell.desired().popup_open;
    }

    fn popup_unsized(&self) -> bool {
        !self.lock.locked()
            && !self.popup_shown
            && self.shell.desired().popup_open
            && (self.placement_pending
                || self.pending_desktop.is_some()
                || self
                    .popup_frame
                    .as_ref()
                    .is_some_and(|frame| frame.unmeasured))
    }

    fn popup_window_shown(&mut self) {
        self.popup_shown = true;
        // A shrink would now be seen.
        if let Some(frame) = self.popup_frame.as_mut() {
            frame.unmeasured = false;
        }
    }

    fn wants_desktop_context(&self) -> bool {
        self.shell.desired().popup_open && self.placement_pending && !self.drag.running()
    }

    fn hide_popup_from_capture(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|config| {
                config
                    .doc
                    .as_ref()
                    .and_then(|doc| doc.get("popup.hide_from_capture"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false)
    }

    fn placement_anchor(&self) -> Option<crate::placement::Anchor> {
        let spot = |spot| placement::Anchor::Spot(spot, None);
        if let Some(moved) = self.drag.moved {
            return Some(spot(moved));
        }
        // The point a right button was held at counts in every mode.
        if let Some(placement::Anchor::Spot(..)) = self.anchor {
            return self.anchor;
        }
        match self.placement {
            placement::Placement::Program => self.anchor,
            placement::Placement::Last => self
                .config
                .lock()
                .ok()
                .and_then(|config| crate::popup_position::load(&config.profile))
                .map(spot),
            _ => None,
        }
    }

    fn popup_dragging(&self) -> bool {
        self.drag.running()
    }

    fn popup_drag(&mut self, position: Option<(i32, i32)>, over: bool) {
        self.sample_drag(position, over);
    }

    fn provide_desktop_context(&mut self, ctx: crate::placement::DesktopContext) {
        if !self.wants_desktop_context() {
            return;
        }
        self.placement_pending = false;
        self.placement_waiting_for_geometry = ctx.supports_global_position
            && !ctx
                .monitors
                .iter()
                .any(|monitor| monitor.w > 0 && monitor.h > 0);
        self.pending_desktop = (!self.placement_waiting_for_geometry).then_some(ctx);
    }

    fn desktop_geometry_changed(&mut self) {
        if self.shell.desired().popup_open && self.placement_waiting_for_geometry {
            self.placement_pending = true;
            self.placement_waiting_for_geometry = false;
        }
    }
}

/// How long a popup focus loss must last before it dismisses. On GNOME
/// Xorg, Mutter grabs the keyboard right after it focuses a new window, so
/// the popup sees a focus-out that reverses moments later; a loss that ends
/// within this grace is ignored. Windows dismisses at once, as before.
pub const FOCUS_LOSS_GRACE_MS: Millis = if cfg!(windows) { 0 } else { 150 };

/// Whether the edit buffer `text` of setting `key` no longer shows the value
/// saved in `doc`, which it started from.
fn typed_over(doc: &config_model::ConfigDoc, key: &str, text: &str) -> bool {
    config_model::ROWS
        .iter()
        .find(|row| row.key == key)
        .is_some_and(|row| {
            let saved = doc.get(key).map_or_else(String::new, |value| {
                config_model::value_text(row.kind, value)
            });
            saved != text
        })
}

/// Hotkey pushes closer together than this are a held key's auto-repeat
/// (repeat rates run 25–33 per second; deliberate presses are slower).
const AUTO_REPEAT_GAP_MS: Millis = 90;

/// Hotkey cycling state ([`PopupApp::watch_cycle_release`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyCycle {
    /// Not cycling.
    Off,
    /// Cycling; `seen_held` once a modifier was seen held since.
    Armed { seen_held: bool },
}

/// Popup focus since it opened, and a focus loss waiting out its grace.
#[derive(Debug, Default)]
struct FocusTracker {
    seen: bool,
    lost_at: Option<Millis>,
}

impl FocusTracker {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feed one pass: `true` when a loss after the popup was seen focused
    /// has lasted [`FOCUS_LOSS_GRACE_MS`] without the focus returning.
    fn observe(&mut self, open: bool, focused: Option<bool>, now: Millis) -> bool {
        if !open {
            self.reset();
            return false;
        }
        match focused {
            Some(true) => {
                self.seen = true;
                self.lost_at = None;
            }
            Some(false) if self.seen => {
                self.lost_at.get_or_insert(now);
            }
            _ => {}
        }
        let confirmed = self
            .lost_at
            .is_some_and(|at| now >= at.saturating_add(FOCUS_LOSS_GRACE_MS));
        if confirmed {
            self.reset();
        }
        confirmed
    }

    /// Shell-clock time at which a pending loss is confirmed.
    fn deadline(&self) -> Option<Millis> {
        self.lost_at
            .map(|at| at.saturating_add(FOCUS_LOSS_GRACE_MS))
    }
}

/// How long the popup keeps saying why a copy was not stored.
const SKIP_NOTICE_FOR_MS: i64 = 10 * 60 * 1000;

/// The reason in a `status` reply's `last_skip`, unless it is older than
/// [`SKIP_NOTICE_FOR_MS`].
fn recent_skip_reason(status: &Value) -> Option<&str> {
    let skip = status.get("last_skip")?;
    let at_ms = skip.get("at_ms")?.as_i64()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())?;
    (now_ms.saturating_sub(at_ms) < SKIP_NOTICE_FOR_MS)
        .then(|| skip.get("reason").and_then(Value::as_str))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_x5_elapsed_deadline_requests_a_prompt_follow_up() {
        let (cmds, _) = mpsc::channel();
        let (_, events) = mpsc::channel();
        let mut app = PopupApp::new(AppParts {
            profile: PathBuf::from("deadline-rig"),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: false,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        })
        .with_tabs_layout();
        app.paused = true;
        app.pause_deadline = Some(app.start);
        let ctx = egui::Context::default();
        let raw = egui::RawInput::default();
        for _ in 0..3 {
            let _ = ctx.run_logic(&raw, |_| {});
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        ctx.set_request_repaint_callback(move |info| {
            captured.lock().expect("requests").push(info.delay);
        });
        let _ = ctx.run_logic(&raw, |ctx| app.schedule_wake(ctx));
        assert_eq!(
            *requests.lock().expect("requests"),
            vec![Duration::from_millis(1)],
            "a deadline that elapsed after tick must still wake the runner"
        );
    }
    #[test]
    fn fix_x7_held_tray_press_does_not_reopen_a_focus_loss_hide() {
        use crate::tray_logic::{left_button_action, LeftButtonEvent};
        for focus_first in [true, false] {
            let (cmds, _) = mpsc::channel();
            let (_, events) = mpsc::channel();
            let mut app = PopupApp::new(AppParts {
                profile: PathBuf::from("tray-rig"),
                cmds,
                events,
                tray: Box::new(|_, _| Vec::new()),
                hold: None,
                open: true,
                status_period: STATUS_PERIOD,
                trace: None,
                allow_foreground: Box::new(|| {}),
            })
            .with_tabs_layout();
            app.start = Instant::now()
                .checked_sub(Duration::from_secs(1))
                .expect("tray clock origin");
            let pressed = app.start + Duration::from_millis(10);
            if focus_first {
                app.feed_at(Event::FocusLost, 10);
            }
            if let Some(action) = left_button_action(LeftButtonEvent::Down, pressed) {
                app.on_tray(&action);
            }
            if !focus_first {
                app.feed_at(Event::FocusLost, 10);
            }
            if let Some(action) =
                left_button_action(LeftButtonEvent::Up, pressed + Duration::from_secs(1))
            {
                app.on_tray(&action);
            }
            assert!(!app.shell.desired().popup_open, "focus_first={focus_first}");
        }
    }

    pub(super) fn cycle_rig() -> PopupApp {
        let (cmds, _) = mpsc::channel();
        let (_, events) = mpsc::channel();
        let mut app = PopupApp::new(AppParts {
            profile: PathBuf::from("cycle-rig"),
            cmds,
            events,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: true,
            status_period: STATUS_PERIOD,
            trace: None,
            allow_foreground: Box::new(|| {}),
        })
        .with_tabs_layout();
        app.config.lock().unwrap().doc = Some(config_model::ConfigDoc::from_snapshot(
            &serde_json::json!({"popup": {"hotkey": "ctrl+alt+j"}}),
        ));
        app.vm.set_compact_rows(
            (1..=3)
                .map(|n| popup::CompactRow {
                    match_tier: 0,
                    id: uuid::Uuid::from_u128(n),
                    pinned: false,
                    preview: format!("clip {n}"),
                    preview_truncated: false,
                    kind: clipmonger_core::store::CompactKind::Text,
                    thumbnail_hash: None,
                    title: None,
                    last_used_ms: 0,
                    facts: clipmonger_core::store::ClipFacts::default(),
                    group: None,
                })
                .collect(),
        );
        app.popup_focused = true;
        app.start = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("cycle clock origin");
        app
    }

    fn hotkey_push() -> ShowPopupEvent {
        ShowPopupEvent {
            source: "hotkey".to_string(),
            ..ShowPopupEvent::default()
        }
    }

    pub(super) fn pass(app: &mut PopupApp, ctx: &egui::Context, ctrl: bool) {
        let raw = egui::RawInput {
            events: vec![egui::Event::ModifiersChanged(egui::Modifiers {
                ctrl,
                ..egui::Modifiers::default()
            })],
            ..egui::RawInput::default()
        };
        // Shown, the popup's logic runs inside `run_ui`, where input is fresh.
        let mut output = ctx.run_ui(raw, |ui| app.watch_cycle_release(ui.ctx()));
        output.textures_delta.clear();
    }

    #[test]
    fn releasing_ctrl_after_marking_a_row_does_not_paste() {
        let mut app = cycle_rig();
        let ctx = egui::Context::default();
        app.on_bridge(UiEvent::ShowPopup(hotkey_push()));
        pass(&mut app, &ctx, true);
        assert_eq!(app.cycle, HotkeyCycle::Armed { seen_held: true });
        let held = egui::Modifiers {
            ctrl: true,
            command: true,
            ..egui::Modifiers::default()
        };
        let raw = egui::RawInput {
            events: vec![egui::Event::ModifiersChanged(held)],
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(raw, |ui| {
            app.click_row(
                ui.ctx(),
                super::popup_ui::Click::Primary { double: false },
                |app| {
                    app.vm.selected = 2;
                },
            );
        });
        output.textures_delta.clear();
        pass(&mut app, &ctx, false);
        assert!(app.shell.desired().popup_open, "the release must not paste");
    }

    #[test]
    fn fallback_keeps_substring_whitespace_literal_on_the_next_edit() {
        let mut app = cycle_rig();
        app.vm.query = "absent".into();
        app.reset_compact(false);
        app.restart_fuzzy_search();
        app.vm.query = " ".into();
        assert!(!app.compact.query_is_empty(&app.vm.query));
        app.vm.query.clear();
        app.on_bridge(UiEvent::Config(
            serde_json::json!({"popup":{"search_mode":"words"}}),
        ));
        assert!(app.compact.query_is_empty(" "));
    }

    #[test]
    fn status_shows_an_unreadable_settings_file_until_the_config_reply_is_clean() {
        let mut app = cycle_rig();
        app.on_bridge(UiEvent::Status(serde_json::json!({
            "settings_file": {"path": "/p/config.toml", "using": "nothing"}
        })));
        assert!(app.vm.banner().contains("/p/config.toml"));
        app.on_bridge(UiEvent::Config(
            serde_json::json!({"config": {}, "file_fallback": null}),
        ));
        assert_eq!(app.vm.banner(), "");
    }

    #[test]
    fn config_refresh_preserves_results_until_search_settings_change() {
        let mut app = cycle_rig();
        app.vm.query = "clip".into();
        app.vm.selected = 1;
        app.on_bridge(UiEvent::Config(
            serde_json::json!({"popup":{"preview_width":90}}),
        ));
        assert_eq!(app.vm.selected, 1);
        assert_eq!(app.vm.compact_rows().unwrap().len(), 3);
        app.on_bridge(UiEvent::Config(
            serde_json::json!({"popup":{"search_mode":"words"}}),
        ));
        assert_eq!(app.vm.compact_rows().unwrap().len(), 0);
    }

    #[test]
    fn hotkey_again_moves_down_and_releasing_the_modifiers_pastes() {
        let mut app = cycle_rig();
        let ctx = egui::Context::default();
        app.on_bridge(UiEvent::ShowPopup(hotkey_push()));
        // A deliberate second press comes well after the first.
        app.start -= Duration::from_millis(500);
        app.on_bridge(UiEvent::ShowPopup(hotkey_push()));
        assert_eq!(app.vm.selected, 2, "each press moves down one row");
        assert!(app.hotkey_has_modifiers());
        assert_eq!(app.cycle, HotkeyCycle::Armed { seen_held: false });
        pass(&mut app, &ctx, true);
        assert_eq!(app.cycle, HotkeyCycle::Armed { seen_held: true });
        assert!(app.shell.desired().popup_open, "still held: no paste yet");
        pass(&mut app, &ctx, false);
        assert!(!app.shell.desired().popup_open, "release picks the clip");
        assert_eq!(app.cycle, HotkeyCycle::Off);
    }

    #[test]
    fn a_quick_tap_only_moves_and_an_unfocused_popup_is_raised_instead() {
        let mut app = cycle_rig();
        let ctx = egui::Context::default();
        app.on_bridge(UiEvent::ShowPopup(hotkey_push()));
        assert_eq!(app.vm.selected, 1);
        pass(&mut app, &ctx, false);
        pass(&mut app, &ctx, false);
        assert!(app.shell.desired().popup_open, "modifiers never seen held");

        let mut held = cycle_rig();
        for at in [1_000, 1_030, 1_060, 1_090, 1_120] {
            if held.cycles_on(&hotkey_push()) && !held.auto_repeat(at) {
                held.cycle_down();
            }
        }
        assert_eq!(held.vm.selected, 1, "a held key's auto-repeat moves once");

        let mut unfocused = cycle_rig();
        unfocused.popup_focused = false;
        unfocused.on_bridge(UiEvent::ShowPopup(hotkey_push()));
        assert_eq!(
            unfocused.vm.selected, 0,
            "raised for a new target, not cycled"
        );
        assert_eq!(unfocused.cycle, HotkeyCycle::Off);
    }

    #[test]
    fn focus_loss_waits_out_the_grace_and_a_returning_focus_cancels_it() {
        use super::{FocusTracker, FOCUS_LOSS_GRACE_MS as GRACE};
        let mut focus = FocusTracker::default();
        assert!(
            !focus.observe(true, Some(false), 0),
            "never focused: no loss"
        );
        assert!(!focus.observe(true, Some(true), 1));
        let fired = focus.observe(true, Some(false), 2);
        assert_eq!(
            fired,
            cfg!(windows),
            "a loss fires at once only without a grace"
        );
        if !cfg!(windows) {
            assert_eq!(focus.deadline(), Some(2 + GRACE));
            assert!(
                !focus.observe(true, Some(true), 3),
                "Mutter's grab ends: focus back"
            );
            assert_eq!(focus.deadline(), None);
            assert!(!focus.observe(true, Some(false), 10));
            assert!(!focus.observe(true, Some(false), 9 + GRACE));
            assert!(
                focus.observe(true, Some(false), 10 + GRACE),
                "a lasting loss dismisses"
            );
        }
        assert!(
            !focus.observe(true, Some(false), 1000),
            "fires once per focus"
        );
        assert!(!focus.observe(false, Some(true), 1001));
        assert!(
            !focus.observe(true, Some(false), 1002),
            "closing clears what was seen"
        );
    }

    /// The texts painted by one pass of the popup, and where.
    fn painted(
        app: &mut PopupApp,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 800.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.render(ui));
        output.textures_delta.clear();
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some((
                    text.galley.job.text.clone(),
                    text.pos + text.galley.size() / 2.0,
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_refused_copy_offers_to_clear_the_clipboard() {
        let mut app = cycle_rig();
        let (cmds, sent) = mpsc::channel();
        app.cmds = cmds;
        let ctx = egui::Context::default();
        let button = |texts: &[(String, egui::Pos2)]| {
            texts
                .iter()
                .find(|(text, _)| text == "Clear clipboard")
                .map(|(_, at)| *at)
        };
        let status = |flag: bool| UiEvent::Status(serde_json::json!({"clear_refused": flag}));
        app.on_bridge(status(false));
        let _ = painted(&mut app, &ctx, Vec::new());
        assert!(button(&painted(&mut app, &ctx, Vec::new())).is_none());

        app.on_bridge(status(true));
        let _ = painted(&mut app, &ctx, Vec::new());
        let at = button(&painted(&mut app, &ctx, Vec::new())).expect("the button");
        while sent.try_recv().is_ok() {}
        for pressed in [true, false] {
            let _ = painted(
                &mut app,
                &ctx,
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let clears = std::iter::from_fn(|| sent.try_recv().ok())
            .filter(|cmd| *cmd == UiCmd::ClearRefused)
            .count();
        assert_eq!(clears, 1);

        app.on_bridge(UiEvent::RefusedCleared("changed".to_string()));
        let texts = painted(&mut app, &ctx, Vec::new());
        assert!(button(&texts).is_none());
        assert!(
            texts
                .iter()
                .any(|(text, _)| text.contains("the clipboard already holds something else")),
            "{texts:?}"
        );
    }
}

#[cfg(test)]
mod position_tests {
    use super::position_points;

    #[test]
    fn a_position_is_divided_by_the_scale_its_platform_works_in() {
        // Physical pixels: winit converts nothing, so the window's scale.
        assert_eq!(
            position_points((600, 400), 2.0, 1.0, false),
            egui::pos2(300.0, 200.0)
        );
        // macOS: points times the destination screen's scale, which winit
        // divides by the window's. A window on a Retina screen (2.0) sent to
        // an ordinary one (1.0) at (600, 400).
        assert_eq!(
            position_points((600, 400), 2.0, 1.0, true),
            egui::pos2(600.0, 400.0)
        );
        assert_eq!(
            position_points((600, 400), 1.0, 2.0, true),
            egui::pos2(300.0, 200.0)
        );
    }
}
