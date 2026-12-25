//! The runner's side of dragging the popup: the window manager moves it, and
//! the pointer's button tells when that is over.

use egui::ViewportCommand;
use winit::event::WindowEvent;
use winit::window::Window;

use super::{App, WindowKind};

/// Whether these commands of a window of `kind` ask for a drag: beside what
/// [`super::window::allows`], the popup alone may do that.
pub(super) fn asked(kind: WindowKind, commands: &[ViewportCommand]) -> bool {
    kind == WindowKind::Popup && commands.contains(&ViewportCommand::StartDrag)
}

/// Give the popup to the window manager to move, from where it is now.
///
/// Not through egui-winit, which starts no drag while winit has seen no focus:
/// the press that begins one may be what gives the popup the focus. A move
/// asked for after the release would follow the pointer until the next click,
/// so that is what is checked.
pub(super) fn start(app: &mut impl App, window: &Window, wayland: bool) {
    app.popup_drag(position(window), false);
    if button_down(wayland) != Some(false) {
        if let Err(error) = move_with_pointer(window) {
            eprintln!("cannot drag the popup: {error}");
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn move_with_pointer(window: &Window) -> Result<(), winit::error::ExternalError> {
    window.drag_window()
}

/// Not winit's: it hands macOS the event of the moment, which is no press.
#[cfg(target_os = "macos")]
fn move_with_pointer(window: &Window) -> std::io::Result<()> {
    use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    let Ok(RawWindowHandle::AppKit(handle)) = window.window_handle().map(|handle| handle.as_raw())
    else {
        return Err(std::io::Error::other("no AppKit view"));
    };
    // SAFETY: the view of a live window.
    #[allow(unsafe_code)]
    let moved = unsafe { clipmonger_backend_macos::panel::drag(handle.ns_view) };
    moved
        .then_some(())
        .ok_or_else(|| std::io::Error::other("nothing to move"))
}

/// The popup's top-left as it is stored and placed against: physical pixels,
/// points on macOS, where monitors of different scales cover each other in
/// pixels. `None` on Wayland.
pub(super) fn position(window: &Window) -> Option<(i32, i32)> {
    let position = window.outer_position().ok()?;
    if cfg!(target_os = "macos") {
        let points = position.to_logical::<i32>(window.scale_factor());
        return Some((points.x, points.y));
    }
    Some((position.x, position.y))
}

/// Whether the primary button is held; `None` where the platform does not
/// say (Wayland).
fn button_down(wayland: bool) -> Option<bool> {
    if wayland {
        return None;
    }
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
        // SAFETY: both only read the input state.
        #[allow(unsafe_code)]
        let state = unsafe {
            // The key state is of the physical buttons.
            let primary = if GetSystemMetrics(SM_SWAPBUTTON) == 0 {
                VK_LBUTTON
            } else {
                VK_RBUTTON
            };
            GetAsyncKeyState(i32::from(primary.0))
        };
        Some(state < 0)
    }
    #[cfg(target_os = "macos")]
    {
        clipmonger_backend_macos::ui::left_button_down()
    }
    #[cfg(target_os = "linux")]
    {
        use x11rb::protocol::xproto::KeyButMask;
        use x11rb::{connection::Connection as _, protocol::xproto::ConnectionExt as _};
        let (connection, _) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.first()?.root;
        let pointer = connection.query_pointer(root).ok()?.reply().ok()?;
        Some(pointer.mask.contains(KeyButMask::BUTTON1))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Without a button to ask about, the pointer reaching the window again is
/// the end: a compositor keeps it for as long as it moves the window.
fn ends_drag(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::MouseInput { .. }
            | WindowEvent::CursorEntered { .. }
            | WindowEvent::Focused(true)
    )
}

/// The window manager keeps the button's release, so egui is told of it.
fn release(ctx: &egui::Context) -> Option<egui::Event> {
    let (down, pos) = ctx.input(|input| {
        (
            input.pointer.primary_down(),
            input.pointer.latest_pos().unwrap_or_default(),
        )
    });
    down.then_some(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    })
}

/// Hand the app a look at the dragged popup, adding to `input` what a drag
/// that is over leaves egui to learn.
fn sample(
    app: &mut impl App,
    position: Option<(i32, i32)>,
    over: bool,
    ctx: &egui::Context,
    input: &mut egui::RawInput,
) {
    app.popup_drag(position, over);
    if over {
        input.events.extend(release(ctx));
    }
}

/// Before a popup pass.
pub(super) fn poll(
    app: &mut impl App,
    window: &Window,
    wayland: bool,
    ctx: &egui::Context,
    input: &mut egui::RawInput,
) {
    if app.popup_dragging() {
        let over = button_down(wayland) == Some(false);
        sample(app, position(window), over, ctx, input);
    }
}

/// An event of the popup window; `true` when it ended a drag.
pub(super) fn window_event(
    app: &mut impl App,
    event: &WindowEvent,
    wayland: bool,
    ctx: &egui::Context,
    input: &mut egui::RawInput,
) -> bool {
    let over = app.popup_dragging() && ends_drag(event) && button_down(wayland).is_none();
    if over {
        sample(app, None, true, ctx, input);
    }
    over
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts the samples of a drag.
    #[derive(Default)]
    struct Dragged {
        running: bool,
        samples: Vec<bool>,
    }

    impl App for Dragged {
        fn logic(&mut self, _: &egui::Context, _: WindowKind) {}
        fn ui(&mut self, _: &mut egui::Ui, _: WindowKind) {}
        fn desired(&self) -> crate::runner::Desired {
            crate::runner::Desired::default()
        }
        fn popup_dragging(&self) -> bool {
            self.running
        }
        fn popup_drag(&mut self, _: Option<(i32, i32)>, over: bool) {
            self.samples.push(over);
            self.running = !over;
        }
    }

    fn pressed() -> egui::Context {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::PointerButton {
                pos: egui::pos2(4.0, 5.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |_| {});
        output.textures_delta.clear();
        ctx
    }

    #[test]
    fn only_the_popup_may_start_a_drag() {
        let commands = [ViewportCommand::Focus, ViewportCommand::StartDrag];
        assert!(asked(WindowKind::Popup, &commands));
        assert!(!asked(WindowKind::Settings, &commands));
        assert!(!asked(WindowKind::Popup, &commands[..1]));
        assert!(!crate::runner::window::allows(&ViewportCommand::StartDrag));
    }

    #[test]
    fn without_a_button_state_the_pointer_coming_back_ends_the_drag() {
        let ctx = pressed();
        let mut input = egui::RawInput::default();
        let mut app = Dragged {
            running: true,
            ..Dragged::default()
        };
        let left = WindowEvent::Focused(false);
        assert!(!window_event(&mut app, &left, true, &ctx, &mut input));
        assert!(app.samples.is_empty() && input.events.is_empty());
        let back = WindowEvent::Focused(true);
        assert!(window_event(&mut app, &back, true, &ctx, &mut input));
        assert_eq!(app.samples, [true]);
        assert!(
            matches!(
                input.events[..],
                [egui::Event::PointerButton { pressed: false, .. }]
            ),
            "{:?}",
            input.events
        );
        assert!(!window_event(&mut app, &back, true, &ctx, &mut input));
        assert_eq!(app.samples, [true], "no drag, no sample");
    }

    #[test]
    fn a_released_pointer_is_not_released_again() {
        assert!(release(&egui::Context::default()).is_none());
        assert!(release(&pressed()).is_some());
    }
}
