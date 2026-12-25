//! The clipboard bar's window: created while the bar is shown, docked to its
//! screen edge, looked after on a timer and never given the focus.

use std::time::{Duration, Instant};

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

use super::{window, work_rect, App, RunError, Runner, Slot, WindowKind};
use crate::bar::Window as Wanted;
use crate::bar_layout::{self, Layout};

/// How often monitors, the work area and (on Windows) a full-screen window in
/// front are looked at while the bar is up. Nothing runs while it is off.
const CHECK: Duration = if cfg!(windows) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(2)
};

pub(super) struct BarState {
    /// Dropped before the slot's window.
    native: Option<Native>,
    pub(super) slot: Slot,
    wanted: Option<Wanted>,
    /// Where it was put, and the index of that monitor.
    placed: Option<(Layout, usize)>,
    shown: bool,
    pub(super) next_check: Option<Instant>,
}

/// The monitors' names, as `bar.monitor` stores them.
pub(super) fn monitor_names(event_loop: &ActiveEventLoop) -> Vec<String> {
    bar_layout::unique_names(
        event_loop
            .available_monitors()
            .map(|monitor| monitor.name().unwrap_or_default())
            .collect(),
    )
}

impl<A: App> Runner<A> {
    /// The bar, when `id` is its window.
    pub(super) fn bar_kind(&self, id: winit::window::WindowId) -> Option<WindowKind> {
        let host = self.bar.as_ref()?.slot.host.as_ref()?;
        (host.window.id() == id).then_some(WindowKind::Bar)
    }

    /// Make the window match what the app wants.
    pub(super) fn reconcile_bar(&mut self, event_loop: &ActiveEventLoop) {
        // Wayland: a client cannot place its window.
        let wanted = self
            .app
            .as_ref()
            .filter(|_| !self.per_show)
            .and_then(App::bar);
        let Some(wanted) = wanted else {
            self.bar = None;
            return;
        };
        if self.bar.is_none() {
            // A bar that cannot be made is left out until it is turned off
            // and on: the application works without it.
            if let Err(error) = self.create_bar(event_loop) {
                eprintln!("cannot create the clipboard bar: {error}");
                if let Some(bar) = self.bar.as_mut() {
                    bar.release();
                }
            }
        }
        let now = Instant::now();
        let (Some(app), Some(bar)) = (self.app.as_mut(), self.bar.as_mut()) else {
            return;
        };
        if bar.native.is_none() {
            return;
        }
        let changed = bar.wanted.as_ref() != Some(&wanted);
        if changed || bar.next_check.is_none_or(|at| now >= at) {
            bar.next_check = Some(now + CHECK);
            bar.place(event_loop, app, &wanted, changed);
            bar.wanted = Some(wanted);
        }
    }

    fn create_bar(&mut self, event_loop: &ActiveEventLoop) -> Result<(), RunError> {
        self.bar = Some(BarState {
            native: None,
            slot: Slot::new(WindowKind::Bar, &self.proxy, &self.fonts),
            wanted: None,
            placed: None,
            shown: false,
            next_check: None,
        });
        let host = self.create_host(event_loop, WindowKind::Bar, false, None)?;
        let native = Native::new(&host.window).map_err(RunError::NativeWindow)?;
        if let Some(bar) = self.bar.as_mut() {
            bar.native = Some(native);
            bar.slot.host = Some(host);
        }
        Ok(())
    }
}

impl BarState {
    /// Release the window, the native part first.
    pub(super) fn release(&mut self) {
        self.native = None;
        self.slot.host = None;
    }

    pub(super) fn shown(&self) -> bool {
        self.shown
    }

    /// Where the bar is and on which monitor, while it is on screen.
    pub(super) fn on_screen(&self) -> Option<(Layout, usize)> {
        self.placed.filter(|_| self.shown)
    }

    fn place<A: App>(
        &mut self,
        event_loop: &ActiveEventLoop,
        app: &mut A,
        wanted: &Wanted,
        changed: bool,
    ) {
        let (Some(native), Some(host)) = (self.native.as_mut(), self.slot.host.as_ref()) else {
            return;
        };
        let window = &*host.window;
        let names = monitor_names(event_loop);
        let monitors: Vec<_> = event_loop.available_monitors().collect();
        let primary = event_loop
            .primary_monitor()
            .and_then(|primary| {
                monitors
                    .iter()
                    .position(|monitor| monitor.position() == primary.position())
            })
            .unwrap_or(0);
        let chosen = bar_layout::pick_monitor(&names, &wanted.monitor, primary);
        app.set_monitor_names(names);
        let Some(monitor) = monitors.get(chosen) else {
            return;
        };
        let layout = bar_layout::layout(
            wanted.edge,
            wanted.chips,
            wanted.button,
            native.work_area(work_rect(monitor)),
            monitor.scale_factor() * f64::from(wanted.font_scale),
        );
        app.place_bar(layout);
        self.placed = Some((layout, chosen));
        window.set_content_protected(wanted.protect && !window::remote_session());
        native.set_opacity(wanted.opacity);
        // First: which monitor is covered depends on where the window is.
        move_to(window, layout);
        let show = !native.covered();
        if show && !self.shown {
            native.show(window);
            self.shown = true;
            self.slot.deadline.at(Instant::now());
            // A window manager may place a window anew when it is mapped. The
            // place read back can still be the one before that, so it is not
            // compared.
            window.set_outer_position(PhysicalPosition::new(layout.rect.x, layout.rect.y));
        } else if !show && self.shown {
            native.hide(window);
            self.shown = false;
        }
        if changed {
            self.slot.deadline.at(Instant::now());
        }
    }
}

/// Size and place the window, where it differs.
fn move_to(window: &Window, layout: Layout) {
    let rect = layout.rect;
    let size = PhysicalSize::new(
        u32::try_from(rect.w).unwrap_or(1),
        u32::try_from(rect.h).unwrap_or(1),
    );
    if window.inner_size() != size {
        let _ = window.request_inner_size(size);
    }
    let position = PhysicalPosition::new(rect.x, rect.y);
    if window.outer_position().ok() != Some(position) {
        window.set_outer_position(position);
    }
}

#[cfg(target_os = "linux")]
pub(super) fn desktop_work_area() -> Option<crate::placement::Rect> {
    x11::desktop_work_area()
}

/// X11: a dock that takes no input focus, on every desktop.
#[cfg(target_os = "linux")]
struct Native {
    x11: x11::Dock,
}

#[cfg(target_os = "linux")]
impl Native {
    fn new(window: &Window) -> std::io::Result<Self> {
        Ok(Self {
            x11: x11::Dock::new(window)?,
        })
    }

    fn work_area(&self, monitor: crate::placement::Rect) -> crate::placement::Rect {
        self.x11
            .work_area()
            .map_or(monitor, |work| bar_layout::within(monitor, work))
    }

    fn set_opacity(&mut self, percent: u8) {
        // Writing the property again would wake the compositor for nothing;
        // `prepare` writes it before every map.
        if self.x11.opacity != percent {
            self.x11.opacity = percent;
            self.x11.apply_opacity();
        }
    }

    #[allow(clippy::unused_self)] // The window manager does this on X11.
    fn covered(&self) -> bool {
        false
    }

    fn show(&mut self, window: &Window) {
        // Window managers drop these on unmap: written before every map.
        self.x11.prepare();
        window.set_visible(true);
    }

    #[allow(clippy::unused_self)]
    fn hide(&mut self, window: &Window) {
        window.set_visible(false);
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use std::io;

    use winit::window::Window;
    use x11rb::connection::Connection as _;
    use x11rb::properties::WmHints;
    use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, PropMode};
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    use crate::placement::Rect;

    pub(super) struct Dock {
        connection: RustConnection,
        root: u32,
        window: u32,
        pub(super) opacity: u8,
    }

    impl Dock {
        pub(super) fn new(window: &Window) -> io::Result<Self> {
            let id = super::window::x11_window(window)
                .and_then(|id| u32::try_from(id).ok())
                .ok_or_else(|| io::Error::other("the bar has no X11 window"))?;
            let (connection, screen) = x11rb::connect(None).map_err(io::Error::other)?;
            let root = connection
                .setup()
                .roots
                .get(screen)
                .ok_or_else(|| io::Error::other("no X11 screen"))?
                .root;
            Ok(Self {
                connection,
                root,
                window: id,
                opacity: 100,
            })
        }

        fn atom(&self, name: &str) -> Option<Atom> {
            let cookie = self.connection.intern_atom(false, name.as_bytes()).ok()?;
            Some(cookie.reply().ok()?.atom)
        }

        fn set(&self, name: &str, kind: AtomEnum, values: &[u32]) {
            let Some(property) = self.atom(name) else {
                return;
            };
            // Checked: a round trip, so the server has it before winit's own
            // connection maps the window.
            if let Ok(cookie) = self.connection.change_property32(
                PropMode::REPLACE,
                self.window,
                property,
                kind,
                values,
            ) {
                let _ = cookie.check();
            }
        }

        /// What keeps the window a dock that is never focused. Not
        /// `_NET_WM_STATE_ABOVE`, which would cover full-screen video.
        pub(super) fn prepare(&self) {
            let mut hints = WmHints::new();
            hints.input = Some(false);
            if let Ok(cookie) = hints.set(&self.connection, self.window) {
                let _ = cookie.check();
            }
            let states: Vec<u32> = [
                "_NET_WM_STATE_SKIP_TASKBAR",
                "_NET_WM_STATE_SKIP_PAGER",
                "_NET_WM_STATE_STICKY",
            ]
            .iter()
            .filter_map(|name| self.atom(name))
            .collect();
            self.set("_NET_WM_STATE", AtomEnum::ATOM, &states);
            self.set("_NET_WM_DESKTOP", AtomEnum::CARDINAL, &[u32::MAX]);
            self.apply_opacity();
        }

        /// Needs a compositing manager; without one the bar is opaque.
        pub(super) fn apply_opacity(&self) {
            const NAME: &str = "_NET_WM_WINDOW_OPACITY";
            if self.opacity < 100 {
                let value = u32::MAX / 100 * u32::from(self.opacity);
                self.set(NAME, AtomEnum::CARDINAL, &[value]);
            } else if let Some(property) = self.atom(NAME) {
                if let Ok(cookie) = self.connection.delete_property(self.window, property) {
                    let _ = cookie.check();
                }
            }
        }

        pub(super) fn work_area(&self) -> Option<Rect> {
            net_work_area(&self.connection, self.root)
        }
    }

    fn cardinals(connection: &RustConnection, root: u32, name: &str) -> Option<Vec<u32>> {
        let property = connection
            .intern_atom(false, name.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom;
        let reply = connection
            .get_property(false, root, property, AtomEnum::CARDINAL, 0, 256)
            .ok()?
            .reply()
            .ok()?;
        let values = reply.value32()?.collect();
        Some(values)
    }

    /// `_NET_WORKAREA` of the current desktop: the screen without panels.
    fn net_work_area(connection: &RustConnection, root: u32) -> Option<Rect> {
        let all = cardinals(connection, root, "_NET_WORKAREA")?;
        let desktop = cardinals(connection, root, "_NET_CURRENT_DESKTOP")
            .and_then(|current| current.first().copied())
            .and_then(|current| usize::try_from(current).ok())
            .unwrap_or(0);
        let start = desktop.saturating_mul(4);
        let area = all
            .get(start..start.saturating_add(4))
            .or_else(|| all.get(..4))?;
        let number = |value: u32| i32::try_from(value).ok();
        Some(Rect {
            x: number(area[0])?,
            y: number(area[1])?,
            w: number(area[2])?,
            h: number(area[3])?,
        })
    }

    /// The work area of the default screen, over a connection of its own.
    pub(super) fn desktop_work_area() -> Option<Rect> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        net_work_area(&connection, root)
    }
}

/// Windows: the styles are kept by the subclass of `windows_popup`.
#[cfg(target_os = "windows")]
struct Native {
    hwnd: windows::Win32::Foundation::HWND,
    opacity: Option<u8>,
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
impl Native {
    fn new(window: &Window) -> std::io::Result<Self> {
        let raw = window::hwnd(window)
            .ok_or_else(|| std::io::Error::other("the bar has no native window"))?;
        let mut native = Self {
            hwnd: windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void),
            opacity: None,
        };
        // A layered window is not drawn until its attributes are set.
        native.set_opacity(100);
        Ok(native)
    }

    #[allow(clippy::unused_self)] // The work area is already without the taskbar.
    fn work_area(&self, monitor: crate::placement::Rect) -> crate::placement::Rect {
        monitor
    }

    fn set_opacity(&mut self, percent: u8) {
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::UI::WindowsAndMessaging::{SetLayeredWindowAttributes, LWA_ALPHA};
        if self.opacity == Some(percent) {
            return;
        }
        let alpha = u8::try_from(u32::from(percent) * 255 / 100).unwrap_or(u8::MAX);
        // SAFETY: the handle is the bar's live window, on its own thread.
        if unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA) }.is_ok() {
            self.opacity = Some(percent);
        }
    }

    /// Whether a full-screen window of another program is in front on the
    /// bar's monitor. A topmost window would cover it.
    fn covered(&self) -> bool {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        use windows::Win32::System::Threading::GetCurrentProcessId;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect,
            GetWindowThreadProcessId, GWL_STYLE, WS_CAPTION,
        };
        // SAFETY: these calls only read window and monitor state; every out
        // pointer is a live local of the right type.
        unsafe {
            let front = GetForegroundWindow();
            if front.is_invalid() || front == GetShellWindow() {
                return false;
            }
            let mut process = 0;
            GetWindowThreadProcessId(front, Some(&raw mut process));
            if process == GetCurrentProcessId() {
                return false;
            }
            let mut name = [0u16; 16];
            let length = usize::try_from(GetClassNameW(front, &mut name)).unwrap_or(0);
            let class = String::from_utf16_lossy(&name[..length.min(name.len())]);
            if class == "Progman" || class == "WorkerW" {
                return false;
            }
            // A maximised window covers the monitor too when the taskbar
            // hides itself; a full-screen one has no caption.
            let style = GetWindowLongW(front, GWL_STYLE).cast_unsigned();
            if style & WS_CAPTION.0 == WS_CAPTION.0 {
                return false;
            }
            let monitor = MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST);
            if monitor != MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) {
                return false;
            }
            let mut info = MONITORINFO {
                cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(0),
                ..MONITORINFO::default()
            };
            let mut rect = RECT::default();
            GetMonitorInfoW(monitor, &raw mut info).as_bool()
                && GetWindowRect(front, &raw mut rect).is_ok()
                && rect.left <= info.rcMonitor.left
                && rect.top <= info.rcMonitor.top
                && rect.right >= info.rcMonitor.right
                && rect.bottom >= info.rcMonitor.bottom
        }
    }

    fn show(&mut self, window: &Window) {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        };
        // Created with `active` false, so winit shows it without activating.
        window.set_visible(true);
        // SAFETY: the bar's live window, on its own thread.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
        };
    }

    #[allow(clippy::unused_self)]
    fn hide(&mut self, window: &Window) {
        window.set_visible(false);
    }
}

/// macOS: a non-activating panel, ordered without winit, whose `set_visible`
/// makes the window key.
#[cfg(target_os = "macos")]
struct Native {
    panel: clipmonger_backend_macos::panel::Panel,
}

#[cfg(target_os = "macos")]
impl Native {
    fn new(window: &Window) -> std::io::Result<Self> {
        use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
        let view = match window.window_handle().map(|handle| handle.as_raw()) {
            Ok(RawWindowHandle::AppKit(handle)) => handle.ns_view,
            _ => return Err(std::io::Error::other("the bar has no AppKit view")),
        };
        // SAFETY: the view of a live window, on the event-loop (main) thread;
        // the runner drops the panel before the window.
        #[allow(unsafe_code)]
        let panel = unsafe { clipmonger_backend_macos::panel::Panel::adopt(view) }
            .ok_or_else(|| std::io::Error::other("cannot make the bar a panel"))?;
        Ok(Self { panel })
    }

    #[allow(clippy::unused_self)] // Already without the menu bar and the Dock.
    fn work_area(&self, monitor: crate::placement::Rect) -> crate::placement::Rect {
        monitor
    }

    fn set_opacity(&mut self, percent: u8) {
        self.panel.set_alpha(f64::from(percent) / 100.0);
    }

    #[allow(clippy::unused_self)] // The panel stays out of full-screen spaces.
    fn covered(&self) -> bool {
        false
    }

    fn show(&mut self, _window: &Window) {
        self.panel.show();
    }

    fn hide(&mut self, _window: &Window) {
        self.panel.hide();
    }
}
