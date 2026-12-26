//! Launcher shell: ensure the daemon, own the IPC link, run the popup.
// Tray app: no console window on Windows (closing one would kill the app).
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::any::Any;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
#[cfg(any(windows, test))]
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipmonger_app_ui::runner;
#[cfg(any(windows, target_os = "macos"))]
use clipmonger_app_ui::tray_logic;
use clipmonger_app_ui::tray_logic::TrayAction;
use clipmonger_app_ui::{app, foreground, ipc_bridge, lifecycle, placement, push, strings};
#[cfg(target_os = "linux")]
use clipmonger_app_ui::{linux_tray, tray_logic};
use clipmonger_core::config::Config;
use clipmonger_core::i18n;
use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;

/// Daemon spawn wait: tries times interval.
const SPAWN_TRIES: u32 = 50;
/// Interval between spawn-wait tries.
const SPAWN_WAIT: Duration = Duration::from_millis(100);
/// Least time between reconnect attempts while the daemon is away.
const RECONNECT_EVERY: Duration = Duration::from_secs(2);

/// Bridge transport to the daemon. Without a link (daemon not up yet, or
/// gone) ordinary calls reconnect, starting the daemon if needed, at most
/// every [`RECONNECT_EVERY`]. An offline Stop returns unavailable without
/// connecting or starting a daemon. A failed call is never retried, so a
/// paste can never run twice.
struct DaemonTransport {
    profile: PathBuf,
    client: Option<Client>,
    last_attempt: Option<Instant>,
}

impl DaemonTransport {
    fn new(profile: PathBuf, client: Option<Client>) -> Self {
        Self {
            profile,
            client,
            last_attempt: Option::None,
        }
    }
}

fn is_stop_method(method: &str) -> bool {
    method == "daemon.stop"
}

impl DaemonTransport {
    fn call_inner<C>(
        client: &mut Option<C>,
        last_attempt: &mut Option<Instant>,
        method: &str,
        params: &Value,
        mut try_connect: impl FnMut() -> Option<C>,
        mut spawn_daemon: impl FnMut() -> bool,
        mut do_call: impl FnMut(&C, &str, Value) -> Result<Value, IpcError>,
    ) -> Result<Value, IpcError> {
        if client.is_none()
            && !is_stop_method(method)
            && last_attempt.is_none_or(|at| at.elapsed() >= RECONNECT_EVERY)
        {
            *last_attempt = Some(Instant::now());
            *client = try_connect().or_else(|| {
                if spawn_daemon() {
                    try_connect()
                } else {
                    Option::None
                }
            });
        }
        let Some(target) = client.as_ref() else {
            return Err(IpcError {
                code: "unavailable".to_string(),
                message: strings::text("app.daemon_not_running").to_string(),
                retryable: true,
                backend: Option::None,
            });
        };
        let outcome = do_call(target, method, params.clone());
        if outcome
            .as_ref()
            .is_err_and(|e| matches!(e.code.as_str(), "io_failed" | "connection_closed"))
        {
            *client = Option::None;
        }
        outcome
    }
}

impl ipc_bridge::Transport for DaemonTransport {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
        DaemonTransport::call_inner(
            &mut self.client,
            &mut self.last_attempt,
            method,
            params,
            || try_connect(&self.profile),
            || spawn_daemon(&self.profile),
            clipmonger_ipc::client::Client::call,
        )
    }
}

/// Listen for daemon pushes (popup requests, history changes) on their own
/// connection, and start the daemon again when it crashed.
fn start_push_listener(
    profile: PathBuf,
    extra: Value,
    events: mpsc::Sender<ipc_bridge::UiEvent>,
    wake: push::Wake,
) {
    let restart_profile = profile.clone();
    push::spawn_listener(
        move || try_connect(&profile),
        move || {
            if lifecycle::daemon_crashed(&restart_profile) {
                let _ = spawn_daemon(&restart_profile);
            }
        },
        extra,
        events,
        wake,
    );
}

/// Another UI holds the profile: have the daemon show that UI's popup.
fn hand_over_to_running_ui(profile: &Path) {
    // Started by the user, this process may pass on the foreground right,
    // so the running popup can come to the front.
    foreground::allow_any();
    if let Some(client) = try_connect(profile) {
        let _ = client.call("popup.open", serde_json::json!({}));
    }
}

/// Try one IPC connect for the profile.
fn try_connect(profile: &Path) -> Option<Client> {
    let connection = clipmonger_app_ui::profile_connection::resolve(profile).ok()?;
    Client::connect(&connection.endpoint, &connection.token).ok()
}

/// Daemon binary next to the running shell binary.
fn sibling_daemon() -> PathBuf {
    let mut dir = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("clipmonger"));
    dir.pop();
    dir.join(format!("clipmonger-daemon{}", std::env::consts::EXE_SUFFIX))
}

/// Spawn the sibling daemon and wait for its rendezvous file. A thread waits
/// on the child so a daemon that later exits is reaped, not left defunct.
fn spawn_daemon(profile: &Path) -> bool {
    let outcome = std::process::Command::new(sibling_daemon())
        .arg("--profile-dir")
        .arg(profile)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = outcome else {
        return false;
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..SPAWN_TRIES {
        if profile.join("rendezvous.json").exists() {
            return true;
        }
        std::thread::sleep(SPAWN_WAIT);
    }
    false
}

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Launch {
    /// Start, or show the popup of the UI that runs; `hidden` starts without
    /// showing it (the daemon holds a popup request for the UI it starts).
    Run {
        profile: Option<PathBuf>,
        hidden: bool,
    },
    Help,
    Unknown(String),
    /// An option that came without its value.
    MissingValue(&'static str),
}

/// Read the arguments after the program name.
fn parse_args(args: impl IntoIterator<Item = OsString>) -> Launch {
    let mut profile: Option<PathBuf> = Option::None;
    let mut hidden = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--profile-dir" {
            match args.next().filter(|dir| !dir.is_empty()) {
                Some(dir) => profile = Some(PathBuf::from(dir)),
                None => return Launch::MissingValue("--profile-dir"),
            }
        } else if arg == "--minimized" || arg == "--popup" {
            hidden = true;
        } else if arg == "--help" || arg == "-h" {
            return Launch::Help;
        } else if !arg.to_string_lossy().starts_with("-psn_") {
            return Launch::Unknown(arg.to_string_lossy().into_owned());
        }
    }
    Launch::Run { profile, hidden }
}

/// Answer a command line that starts nothing: the usage, after what was wrong
/// with it when something was.
fn answer(launch: &Launch) -> ExitCode {
    i18n::init(Option::None, i18n::system_locales());
    let problem = match launch {
        Launch::Unknown(argument) => Some(("cli.unknown_argument", argument.as_str())),
        Launch::MissingValue(option) => Some(("cli.missing_value", *option)),
        Launch::Help | Launch::Run { .. } => Option::None,
    };
    let usage = strings::text("cli.usage");
    if let Some((id, argument)) = problem {
        let what = strings::text(id).replace("{argument}", argument);
        print_text(&format!("{what}\n\n{usage}"), true);
        ExitCode::from(2)
    } else {
        print_text(usage, false);
        ExitCode::SUCCESS
    }
}

/// Write `text` to the error or the standard output.
fn write_text(text: &str, error: bool) {
    // A pipe that was closed early is not worth a panic.
    let _ = if error {
        writeln!(std::io::stderr(), "{text}")
    } else {
        writeln!(std::io::stdout(), "{text}")
    };
}

#[cfg(not(windows))]
fn print_text(text: &str, error: bool) {
    write_text(text, error);
}

/// This program has no console of its own: print in the one it was started
/// from, else show a message box.
#[cfg(windows)]
#[allow(unsafe_code)]
fn print_text(text: &str, error: bool) {
    use windows::core::{w, HSTRING};
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
    };
    // SAFETY: AttachConsole takes no pointer.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok() {
        write_text(text, error);
        return;
    }
    let icon = if error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    // SAFETY: both strings are terminated and outlive the call.
    unsafe {
        MessageBoxW(
            Option::None,
            &HSTRING::from(text),
            w!("Clipmonger"),
            MB_OK | icon,
        );
    }
}

/// Default profile dir: beside the binary in portable mode (a
/// `portable.marker` file next to it, seg-03 S6), else the OS data dir.
fn default_profile() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let dir = exe
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let portable = dir.join("portable.marker").is_file();
    Config::resolve_paths(portable, &dir).data_dir
}

/// Shows the current state (pause/resume label, permanent clips) and drains
/// the actions clicked since the last call.
type TrayPoll =
    Box<dyn FnMut(tray_logic::TrayInputs, &tray_logic::PermanentsMenu) -> Vec<TrayAction>>;

/// What the platform tray gives the app.
struct TrayParts {
    poll: TrayPoll,
    /// Kept alive for the life of the app.
    hold: Option<Box<dyn Any>>,
}

/// Name of the event `cleanup.ps1` sets to ask the UI with `pid` to quit.
#[cfg(any(windows, test))]
fn quit_event_name(pid: u32) -> String {
    format!("Local\\ClipmongerQuit-{pid}")
}

/// `poll`, which also yields one Quit after `asked` is set.
#[cfg(any(windows, test))]
fn quit_when_asked(mut poll: TrayPoll, asked: Arc<AtomicBool>) -> TrayPoll {
    Box::new(move |now, permanents| {
        let mut actions = poll(now, permanents);
        if asked.swap(false, Ordering::SeqCst) {
            actions.push(TrayAction::Quit);
        }
        actions
    })
}

/// Listen for the installer asking this UI to quit, waking the runner when it
/// does. Without the event the app still runs; the installer ends the process.
#[cfg(windows)]
#[allow(unsafe_code)]
fn watch_quit_event(wake: push::Wake) -> Arc<AtomicBool> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
    let asked = Arc::new(AtomicBool::new(false));
    let name = HSTRING::from(quit_event_name(std::process::id()));
    // SAFETY: name is a terminated string that outlives the call.
    match unsafe { CreateEventW(None, true, false, &name) } {
        Ok(event) => {
            let flag = asked.clone();
            // HANDLE is not Send, so the thread gets its value.
            let event = event.0 as usize;
            std::thread::spawn(move || {
                let event = HANDLE(event as *mut std::ffi::c_void);
                // SAFETY: the handle is never closed, so it stays valid.
                if unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 {
                    flag.store(true, Ordering::SeqCst);
                    wake();
                }
            });
        }
        Err(_) => {
            let _ = clipmonger_core::runtime_log::global_emit(
                clipmonger_core::runtime_log::Role::Ui,
                clipmonger_core::runtime_log::Severity::Warn,
                "ui.quit_event_unavailable",
                &[("class", "io")],
            );
        }
    }
    asked
}

/// Real OS tray (Windows/macOS via tray-icon); left click toggles the popup, a
/// menu click or a left click wakes the runner. Creation failure is degraded,
/// never fatal.
#[cfg(any(windows, target_os = "macos"))]
fn create_tray(wake: push::Wake, online: bool) -> TrayParts {
    use tray_icon::menu::MenuEvent;
    use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
    let inputs = tray_logic::TrayInputs {
        paused: false,
        degraded: false,
        attached: online,
        queued: 0,
        extension_update: None,
        macro_running: false,
        lockable: false,
    };
    let (tx, rx) = mpsc::channel::<TrayAction>();
    let (menu, pause_item) = native_menu(inputs, &tray_logic::PermanentsMenu::default());
    let click_tx = tx.clone();
    let click_wake = wake.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let button_event = match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Down,
                ..
            } => Some(tray_logic::LeftButtonEvent::Down),
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => Some(tray_logic::LeftButtonEvent::Up),
            TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => Some(tray_logic::LeftButtonEvent::DoubleClick),
            _ => None,
        };
        if let Some(action) =
            button_event.and_then(|event| tray_logic::left_button_action(event, Instant::now()))
        {
            let _ = click_tx.send(action);
            click_wake();
        }
    }));
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Some(action) = tray_logic::menu_id_action(&event.id().0) {
            let _ = tx.send(action);
            wake();
        }
    }));
    let built = native_tray_icon(tray_logic::icon_state(&inputs))
        .and_then(|icon| build_native_tray(&icon, &menu));
    if let Some(tray) = built {
        TrayParts {
            poll: windows_tray_poll(inputs, pause_item, tray.clone(), rx),
            hold: Some(Box::new(tray)),
        }
    } else {
        eprintln!("tray unavailable: degraded, window still opens");
        let _ = clipmonger_core::runtime_log::global_emit(
            clipmonger_core::runtime_log::Role::Ui,
            clipmonger_core::runtime_log::Severity::Warn,
            "tray.unavailable",
            &[("class", "tray_build_failed")],
        );
        TrayParts {
            poll: Box::new(|_, _| Vec::new()),
            hold: Option::None,
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn native_tray_builder(
    icon: tray_icon::Icon,
    menu: tray_icon::menu::Menu,
) -> tray_icon::TrayIconBuilder {
    tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_icon(icon)
        .with_tooltip(strings::text("tray.tooltip"))
}

/// The icon under the GUID when no live process has it, else one without.
#[cfg(windows)]
fn build_native_tray(
    icon: &tray_icon::Icon,
    menu: &tray_icon::menu::Menu,
) -> Option<tray_icon::TrayIcon> {
    use clipmonger_app_ui::tray_identity::{self, Identity};
    use clipmonger_app_ui::windows_notice;
    let plan = tray_identity::plan(windows_notice::claim_tray_identity());
    if plan.delete_stale {
        windows_notice::delete_stale_icon();
    }
    let (identity, tray) = tray_identity::build_first(
        plan.attempts,
        |identity| {
            let builder = native_tray_builder(icon.clone(), menu.clone());
            let builder = match identity {
                Identity::Guid => builder.with_guid(windows_notice::tray_guid()),
                Identity::WindowAndId => builder,
            };
            builder.build().ok()
        },
        // `build` succeeds even when the shell refused the icon; changing it
        // only succeeds for an icon the shell has.
        |tray| tray.set_icon(Some(icon.clone())).is_ok(),
    )?;
    windows_notice::set_tray_window(tray.window_handle(), identity);
    Some(tray)
}

#[cfg(target_os = "macos")]
fn build_native_tray(
    icon: &tray_icon::Icon,
    menu: &tray_icon::menu::Menu,
) -> Option<tray_icon::TrayIcon> {
    native_tray_builder(icon.clone(), menu.clone()).build().ok()
}

/// The tray-icon menu, each item under the id `menu_id_action` reads, and its
/// pause/resume item.
#[cfg(any(windows, target_os = "macos"))]
fn native_menu(
    inputs: tray_logic::TrayInputs,
    permanents: &tray_logic::PermanentsMenu,
) -> (tray_icon::menu::Menu, Option<tray_icon::menu::MenuItem>) {
    use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
    let menu = Menu::new();
    let mut pause_item = None;
    for entry in tray_logic::menu_entries(&inputs) {
        match entry {
            tray_logic::MenuEntry::Separator => {
                let _ = menu.append(&PredefinedMenuItem::separator());
            }
            tray_logic::MenuEntry::Item(id) => {
                let item = MenuItem::with_id(id, tray_logic::entry_label(id, &inputs), true, None);
                let _ = menu.append(&item);
                if id == "tray.pause" || id == "tray.resume" {
                    pause_item = Some(item);
                }
                if id == "tray.show" && !permanents.groups.is_empty() {
                    let _ = menu.append(&permanents_submenu(permanents));
                }
                if id == "tray.show" && !permanents.plugins.is_empty() {
                    let _ = menu.append(&plugins_submenu(&permanents.plugins));
                }
            }
        }
    }
    (menu, pause_item)
}

/// The "Permanent clips" submenu, one submenu per group.
#[cfg(any(windows, target_os = "macos"))]
fn permanents_submenu(permanents: &tray_logic::PermanentsMenu) -> tray_icon::menu::Submenu {
    use tray_icon::menu::{MenuItem, Submenu};
    let note = |count| MenuItem::new(tray_logic::more_label(count), false, None);
    let root = Submenu::new(strings::text("tray.permanents"), true);
    for group in &permanents.groups {
        let sub = Submenu::new(tray_logic::escape_mnemonic(&group.label, '&'), true);
        for (id, label) in &group.clips {
            let _ = sub.append(&MenuItem::with_id(
                permanents.clip_menu_id(*id),
                tray_logic::escape_mnemonic(label, '&'),
                true,
                None,
            ));
        }
        if group.more > 0 {
            let _ = sub.append(&note(group.more));
        }
        let _ = root.append(&sub);
    }
    if permanents.more > 0 {
        let _ = root.append(&note(permanents.more));
    }
    root
}

/// The "Plugins" submenu.
#[cfg(any(windows, target_os = "macos"))]
fn plugins_submenu(entries: &[clipmonger_app_ui::plugin_menu::Entry]) -> tray_icon::menu::Submenu {
    use tray_icon::menu::{MenuItem, Submenu};
    let root = Submenu::new(strings::text("tray.plugins"), true);
    for (id, label) in clipmonger_app_ui::plugin_menu::native_entries(entries, '&') {
        let _ = root.append(&MenuItem::with_id(id, label, true, None));
    }
    root
}

/// The tray-icon image for `state`: the notification area's size on Windows;
/// on macOS a size that stays sharp when `AppKit` draws it 18 points tall.
#[cfg(any(windows, target_os = "macos"))]
fn native_tray_icon(state: tray_logic::TrayUiState) -> Option<tray_icon::Icon> {
    #[cfg(windows)]
    let wanted = {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
        // SAFETY: GetSystemMetrics only reads a system value.
        #[allow(unsafe_code)]
        let edge = unsafe { GetSystemMetrics(SM_CXSMICON) };
        u32::try_from(edge).unwrap_or(16)
    };
    #[cfg(target_os = "macos")]
    let wanted = 48;
    let (edge, rgba) = tray_logic::icon_rgba(state, wanted);
    tray_icon::Icon::from_rgba(rgba.to_vec(), edge, edge).ok()
}

/// Tray poll for the tray-icon menu: rebuild the menu when the permanent
/// clips change, else relabel the pause item when the paused state changes, swap the icon when its state changes, then drain the
/// clicked actions.
#[cfg(any(windows, target_os = "macos"))]
fn windows_tray_poll(
    mut shown: tray_logic::TrayInputs,
    mut pause_item: Option<tray_icon::menu::MenuItem>,
    tray: tray_icon::TrayIcon,
    rx: mpsc::Receiver<TrayAction>,
) -> TrayPoll {
    let mut listed = tray_logic::PermanentsMenu::default();
    let mut language = i18n::generation();
    Box::new(move |now, permanents| {
        let relabel = i18n::generation() != language;
        language = i18n::generation();
        let state = tray_logic::icon_state(&now);
        if state != tray_logic::icon_state(&shown) {
            if let Some(icon) = native_tray_icon(state) {
                let _ = tray.set_icon(Some(icon));
            }
        }
        let update = now.extension_update != shown.extension_update;
        if tray_logic::tip_changed(&shown, &now, relabel) {
            let tip = tray_logic::status_tip(&now);
            let name = strings::text("tray.tooltip");
            let tip = if tip.is_empty() {
                name.to_string()
            } else {
                format!("{name}\n{tip}")
            };
            #[cfg(windows)]
            clipmonger_app_ui::windows_notice::set_tip(&tip);
            #[cfg(target_os = "macos")]
            let _ = tray.set_tooltip(Some(tip));
        }
        if *permanents != listed
            || now.queued != shown.queued
            || now.macro_running != shown.macro_running
            || now.lockable != shown.lockable
            || update
            || relabel
        {
            let (menu, item) = native_menu(now, permanents);
            tray.set_menu(Some(Box::new(menu)));
            pause_item = item;
            listed.clone_from(permanents);
        } else if now.paused != shown.paused {
            if let Some(item) = &pause_item {
                item.set_text(strings::text(if now.paused {
                    "tray.resume"
                } else {
                    "tray.pause"
                }));
            }
        }
        shown = now;
        rx.try_iter().collect()
    })
}

/// Linux tray over ksni; a click wakes the runner.
#[cfg(target_os = "linux")]
fn create_tray(wake: push::Wake, online: bool) -> TrayParts {
    let inputs = tray_logic::TrayInputs {
        paused: false,
        degraded: false,
        attached: online,
        queued: 0,
        extension_update: None,
        macro_running: false,
        lockable: false,
    };
    let mut tray = linux_tray::LinuxTray::spawn(&inputs, wake);
    TrayParts {
        poll: Box::new(move |now, permanents| {
            tray.show(now, permanents);
            tray.poll()
        }),
        hold: Option::None,
    }
}

/// No tray on other platforms.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn create_tray(wake: push::Wake, online: bool) -> TrayParts {
    let _ = (wake, online);
    TrayParts {
        poll: Box::new(|_, _| Vec::new()),
        hold: Option::None,
    }
}

/// Build the app once the runner is up: the bridge (its replies wake the
/// runner), the push listener (registering the popup window on Windows), the
/// tray and the application.
fn build_app(
    startup: &runner::Startup,
    profile: PathBuf,
    transport: Box<dyn ipc_bridge::Transport>,
    online: bool,
    open: bool,
) -> app::PopupApp {
    let wake = startup.handle.waker();
    let (cmds, push_events, events) =
        ipc_bridge::Bridge::spawn_shared_with_wake(transport, wake.clone());
    let extra = serde_json::json!({ "popup_hwnd": startup.popup_hwnd, "popup_x11_window": startup.popup_x11_window, "macro_questions": true });
    start_push_listener(profile.clone(), extra, push_events, wake.clone());
    let worker =
        clipmonger_app_ui::thumbnail_worker::Worker::start(profile.clone(), wake.clone()).ok();
    let (bar_profile, bar_wake) = (profile.clone(), wake.clone());
    #[cfg(windows)]
    let quit_asked = watch_quit_event(wake.clone());
    #[cfg(target_os = "linux")]
    let desktop_theme = clipmonger_app_ui::system_theme::watch(wake.clone());
    let tray = create_tray(wake, online);
    #[cfg(windows)]
    let tray = TrayParts {
        poll: quit_when_asked(tray.poll, quit_asked),
        hold: tray.hold,
    };
    let mut app = app::PopupApp::new(app::AppParts {
        profile,
        cmds,
        events,
        tray: tray.poll,
        hold: tray.hold,
        open,
        status_period: app::STATUS_PERIOD,
        trace: app::Trace::from_env(),
        allow_foreground: Box::new(foreground::allow_any),
    });
    if let Some(worker) = worker {
        app.attach_thumbnails(worker);
    }
    app.attach_bar_thumbnails(move || {
        clipmonger_app_ui::thumbnail_worker::Worker::start(bar_profile, bar_wake).ok()
    });
    #[cfg(target_os = "linux")]
    app.follow_desktop_theme(desktop_theme);
    app.enable_update_check(clipmonger_app_ui::update_check::feed());
    app
}

#[allow(clippy::cast_precision_loss)]
fn main() -> ExitCode {
    // Before anything is claimed or started.
    let (profile_arg, hidden) = match parse_args(std::env::args_os().skip(1)) {
        Launch::Run { profile, hidden } => (profile, hidden),
        other => return answer(&other),
    };
    let profile = profile_arg.unwrap_or_else(default_profile);
    // One UI per profile; a second launch shows the running UI's popup.
    let _instance = match lifecycle::claim_single_instance(&profile) {
        lifecycle::InstanceClaim::Primary(lock) => lock,
        lifecycle::InstanceClaim::Secondary => {
            hand_over_to_running_ui(&profile);
            return ExitCode::SUCCESS;
        }
    };
    if let Err(e) =
        clipmonger_core::runtime_log::init_global(&profile, clipmonger_core::runtime_log::Role::Ui)
    {
        eprintln!("ui: runtime log init failed: {e}");
    }
    clipmonger_core::runtime_log::apply_saved_level(&profile);
    let client = try_connect(&profile).or_else(|| {
        if spawn_daemon(&profile) {
            try_connect(&profile)
        } else {
            Option::None
        }
    });
    let online = lifecycle::start_mode(client.is_some()) == lifecycle::StartMode::Attached;
    let transport: Box<dyn ipc_bridge::Transport> =
        Box::new(DaemonTransport::new(profile.clone(), client));
    // Before the tray and the window titles are built.
    i18n::init(Some(&profile), i18n::system_locales());
    strings::apply_saved_language(&profile);
    let (popup_w, popup_h) = placement::window_size_for(false);
    let (settings_w, settings_h) = placement::window_size_for(true);
    let config = runner::Config {
        popup_title: "clipmonger".to_string(),
        popup_size: [popup_w as f32, popup_h as f32],
        popup_position: Option::None,
        settings_title: strings::text("config.title").to_string(),
        settings_size: [settings_w as f32, settings_h as f32],
        settings_state_path: Some(profile.join("ui-window-state.json")),
    };
    let result = runner::run(config, move |startup| {
        build_app(&startup, profile, transport, online, !hidden)
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = clipmonger_core::runtime_log::global_emit(
                clipmonger_core::runtime_log::Role::Ui,
                clipmonger_core::runtime_log::Severity::Error,
                "ui.shell_failed",
                &[("class", error.runtime_class())],
            );
            eprintln!("shell failed: {error}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod command_line_tests {
    use super::*;

    fn parsed(args: &[&str]) -> Launch {
        parse_args(args.iter().map(OsString::from))
    }

    fn run(profile: Option<&str>, hidden: bool) -> Launch {
        Launch::Run {
            profile: profile.map(PathBuf::from),
            hidden,
        }
    }

    #[test]
    fn the_known_command_line_options_start_the_ui() {
        assert_eq!(parsed(&[]), run(None, false));
        assert_eq!(parsed(&["--popup"]), run(None, true));
        assert_eq!(
            parsed(&["--minimized", "--profile-dir", "/p"]),
            run(Some("/p"), true)
        );
        // Finder passes a process serial number.
        assert_eq!(parsed(&["-psn_0_12345"]), run(None, false));
    }

    #[test]
    fn the_command_line_help_and_mistakes_start_nothing() {
        assert_eq!(parsed(&["--help"]), Launch::Help);
        assert_eq!(parsed(&["--popup", "-h"]), Launch::Help);
        assert_eq!(
            parsed(&["--verbose"]),
            Launch::Unknown("--verbose".to_string())
        );
        assert_eq!(parsed(&["stray"]), Launch::Unknown("stray".to_string()));
        assert_eq!(
            parsed(&["--profile-dir"]),
            Launch::MissingValue("--profile-dir")
        );
        assert_eq!(
            parsed(&["--profile-dir", ""]),
            Launch::MissingValue("--profile-dir")
        );
    }
}

#[cfg(test)]
mod quit_request_tests {
    use super::*;

    const INPUTS: tray_logic::TrayInputs = tray_logic::TrayInputs {
        queued: 0,
        paused: false,
        degraded: false,
        attached: true,
        extension_update: None,
        macro_running: false,
        lockable: false,
    };

    #[test]
    fn quit_event_is_named_after_the_process() {
        assert_eq!(quit_event_name(4321), r"Local\ClipmongerQuit-4321");
    }

    #[test]
    fn installer_script_opens_the_event_the_ui_creates() {
        let script = include_str!("../../../packaging/windows/cleanup.ps1");
        let name = quit_event_name(7);
        let prefix = name
            .strip_suffix('7')
            .expect("name ends with the process id");
        assert_ne!(prefix, "");
        assert!(script.contains(&format!("\"{prefix}$($process.Id)\"")));
    }

    #[test]
    fn a_quit_request_adds_one_quit_after_the_clicked_actions() {
        let asked = Arc::new(AtomicBool::new(false));
        let mut poll = quit_when_asked(Box::new(|_, _| vec![TrayAction::About]), asked.clone());
        let menu = tray_logic::PermanentsMenu::default();
        assert_eq!(poll(INPUTS, &menu), vec![TrayAction::About]);
        asked.store(true, Ordering::SeqCst);
        assert_eq!(
            poll(INPUTS, &menu),
            vec![TrayAction::About, TrayAction::Quit]
        );
        assert_eq!(poll(INPUTS, &menu), vec![TrayAction::About]);
    }
}

#[cfg(test)]
mod daemon_transport_tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FakeClient(u32);

    fn io_failed() -> IpcError {
        IpcError {
            code: "io_failed".to_string(),
            message: "io".to_string(),
            retryable: false,
            backend: None,
        }
    }

    fn connection_closed() -> IpcError {
        IpcError {
            code: "connection_closed".to_string(),
            message: "closed".to_string(),
            retryable: false,
            backend: None,
        }
    }

    fn server_error() -> IpcError {
        IpcError {
            code: "internal".to_string(),
            message: "boom".to_string(),
            retryable: false,
            backend: None,
        }
    }

    #[test]
    fn offline_stop_zero_attempts_unavailable() {
        let mut client: Option<FakeClient> = None;
        let mut last: Option<Instant> = None;
        let connect_calls = Rc::new(Cell::new(0));
        let spawn_calls = Rc::new(Cell::new(0));
        let cc = connect_calls.clone();
        let sc = spawn_calls.clone();
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "daemon.stop",
            &serde_json::json!({}),
            move || {
                cc.set(cc.get() + 1);
                None
            },
            move || {
                sc.set(sc.get() + 1);
                true
            },
            |_, _, _| panic!("should not call"),
        );
        let err = result.unwrap_err();
        assert_eq!(err.code, "unavailable");
        assert_eq!(err.message, "daemon not running");
        assert!(err.retryable);
        assert!(err.backend.is_none());
        assert_eq!(connect_calls.get(), 0);
        assert_eq!(spawn_calls.get(), 0);
        assert!(client.is_none());
        assert!(last.is_none());
        // A second offline Stop also leaves the daemon unstarted.
        let mut client2: Option<FakeClient> = None;
        let mut last2: Option<Instant> = None;
        let sc2 = Rc::new(Cell::new(0));
        let sc2c = sc2.clone();
        let err2 = DaemonTransport::call_inner(
            &mut client2,
            &mut last2,
            "daemon.stop",
            &serde_json::json!({}),
            || None,
            move || {
                sc2c.set(sc2c.get() + 1);
                true
            },
            |_, _, _| Ok(serde_json::json!({})),
        )
        .unwrap_err();
        assert_eq!(err2.code, "unavailable");
        assert_eq!(sc2.get(), 0);
        assert!(last2.is_none());
    }

    #[test]
    fn offline_stop_preserves_recent_ordinary_throttle() {
        let mut client: Option<FakeClient> = None;
        let mut last = Some(Instant::now());
        let original_last = last;
        let connect_calls = Rc::new(Cell::new(0));
        let spawn_calls = Rc::new(Cell::new(0));
        let cc = connect_calls.clone();
        let sc = spawn_calls.clone();
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "history.list",
            &serde_json::json!({}),
            move || {
                cc.set(cc.get() + 1);
                Some(FakeClient(1))
            },
            move || {
                sc.set(sc.get() + 1);
                true
            },
            |_, _, _| Ok(serde_json::json!({"ok": true})),
        );
        assert_eq!(result.unwrap_err().code, "unavailable");
        assert_eq!(connect_calls.get(), 0);
        assert_eq!(spawn_calls.get(), 0);
        assert!(client.is_none());
        let cc2 = connect_calls.clone();
        let sc2 = spawn_calls.clone();
        // Stop under the same throttle makes no attempt and leaves it unchanged.
        let mut call_seen = false;
        let result2 = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "daemon.stop",
            &serde_json::json!({}),
            move || {
                cc2.set(cc2.get() + 1);
                Some(FakeClient(99))
            },
            move || {
                sc2.set(sc2.get() + 1);
                true
            },
            |c, m, _| {
                assert_eq!(c, &FakeClient(99));
                assert_eq!(m, "daemon.stop");
                call_seen = true;
                Ok(serde_json::json!({"stopped": true}))
            },
        );
        assert_eq!(result2.unwrap_err().code, "unavailable");
        assert!(!call_seen);
        assert_eq!(connect_calls.get(), 0);
        assert_eq!(spawn_calls.get(), 0);
        assert!(client.is_none());
        assert_eq!(last, original_last);
    }

    #[test]
    fn offline_ordinary_connect_spawn_reconnect_once_and_throttle() {
        let mut client: Option<FakeClient> = None;
        let mut last: Option<Instant> = None;
        let connect_calls = Rc::new(Cell::new(0));
        let spawn_calls = Rc::new(Cell::new(0));
        let cc = connect_calls.clone();
        let sc = spawn_calls.clone();
        let mut call_count = 0;
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "history.list",
            &serde_json::json!({}),
            {
                let cc = cc.clone();
                move || {
                    let n = cc.get();
                    cc.set(n + 1);
                    if n == 0 {
                        None
                    } else {
                        Some(FakeClient(2))
                    }
                }
            },
            move || {
                sc.set(sc.get() + 1);
                true
            },
            |c, m, _| {
                call_count += 1;
                assert_eq!(c, &FakeClient(2));
                assert_eq!(m, "history.list");
                Ok(serde_json::json!({"ok": true}))
            },
        );
        assert!(result.is_ok());
        assert_eq!(call_count, 1);
        assert_eq!(connect_calls.get(), 2);
        assert_eq!(spawn_calls.get(), 1);
        assert!(client.is_some());
        assert!(last.is_some());
        let mut client2: Option<FakeClient> = None;
        let mut last2 = Some(Instant::now());
        let cc2 = Rc::new(Cell::new(0));
        let sc2 = Rc::new(Cell::new(0));
        let cc2c = cc2.clone();
        let sc2c = sc2.clone();
        let result2 = DaemonTransport::call_inner(
            &mut client2,
            &mut last2,
            "history.list",
            &serde_json::json!({}),
            move || {
                cc2c.set(cc2c.get() + 1);
                Some(FakeClient(3))
            },
            move || {
                sc2c.set(sc2c.get() + 1);
                true
            },
            |_, _, _| Ok(serde_json::json!({})),
        );
        assert!(result2.is_err());
        assert_eq!(result2.unwrap_err().code, "unavailable");
        assert_eq!(cc2.get(), 0);
        assert_eq!(sc2.get(), 0);
    }

    #[test]
    fn connected_stop_forwarded_once() {
        let mut client = Some(FakeClient(10));
        let mut last: Option<Instant> = None;
        let connect_calls = Rc::new(Cell::new(0));
        let spawn_calls = Rc::new(Cell::new(0));
        let cc = connect_calls.clone();
        let sc = spawn_calls.clone();
        let mut call_count = 0;
        let mut seen_method = String::new();
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "daemon.stop",
            &serde_json::json!({}),
            move || {
                cc.set(cc.get() + 1);
                Some(FakeClient(11))
            },
            move || {
                sc.set(sc.get() + 1);
                true
            },
            |c, m, p| {
                call_count += 1;
                seen_method = m.to_string();
                assert_eq!(c, &FakeClient(10));
                assert_eq!(p, serde_json::json!({}));
                Ok(serde_json::json!({"ok": true}))
            },
        );
        assert!(result.is_ok());
        assert_eq!(call_count, 1);
        assert_eq!(seen_method, "daemon.stop");
        assert_eq!(connect_calls.get(), 0);
        assert_eq!(spawn_calls.get(), 0);
        assert!(client.is_some());
    }

    #[test]
    fn stale_stop_io_failed_clears_link_no_retry() {
        let mut client = Some(FakeClient(20));
        let mut last: Option<Instant> = None;
        let connect_calls = Rc::new(Cell::new(0));
        let spawn_calls = Rc::new(Cell::new(0));
        let cc = connect_calls.clone();
        let sc = spawn_calls.clone();
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "daemon.stop",
            &serde_json::json!({}),
            move || {
                cc.set(cc.get() + 1);
                Some(FakeClient(21))
            },
            move || {
                sc.set(sc.get() + 1);
                true
            },
            |_, _, _| Err(io_failed()),
        );
        assert_eq!(result.unwrap_err().code, "io_failed");
        assert!(client.is_none());
        assert_eq!(connect_calls.get(), 0);
        assert_eq!(spawn_calls.get(), 0);
        let mut client2 = Some(FakeClient(20));
        let mut last2: Option<Instant> = None;
        let cc2 = Rc::new(Cell::new(0));
        let cc2c = cc2.clone();
        let result2 = DaemonTransport::call_inner(
            &mut client2,
            &mut last2,
            "daemon.stop",
            &serde_json::json!({}),
            move || {
                cc2c.set(cc2c.get() + 1);
                None
            },
            || true,
            |_, _, _| Err(connection_closed()),
        );
        assert_eq!(result2.unwrap_err().code, "connection_closed");
        assert!(client2.is_none());
        assert_eq!(cc2.get(), 0);
    }

    #[test]
    fn stale_stop_connection_closed_clears_link_no_retry() {
        let mut client = Some(FakeClient(30));
        let mut last: Option<Instant> = None;
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "daemon.stop",
            &serde_json::json!({}),
            || Some(FakeClient(31)),
            || true,
            |_, _, _| Err(connection_closed()),
        );
        assert_eq!(result.unwrap_err().code, "connection_closed");
        assert!(client.is_none());
    }

    #[test]
    fn non_io_server_error_retains_link() {
        let mut client = Some(FakeClient(40));
        let mut last: Option<Instant> = None;
        let connect_calls = Rc::new(Cell::new(0));
        let cc = connect_calls.clone();
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "daemon.stop",
            &serde_json::json!({}),
            move || {
                cc.set(cc.get() + 1);
                Some(FakeClient(41))
            },
            || true,
            |_, _, _| Err(server_error()),
        );
        assert_eq!(result.unwrap_err().code, "internal");
        assert!(client.is_some());
        assert_eq!(client, Some(FakeClient(40)));
        assert_eq!(connect_calls.get(), 0);
        let mut client2 = Some(FakeClient(50));
        let mut last2: Option<Instant> = None;
        let result2 = DaemonTransport::call_inner(
            &mut client2,
            &mut last2,
            "history.list",
            &serde_json::json!({}),
            || Some(FakeClient(51)),
            || true,
            |_, _, _| Err(server_error()),
        );
        assert_eq!(result2.unwrap_err().code, "internal");
        assert!(client2.is_some());
    }

    #[test]
    fn is_stop_method_exact_only() {
        assert!(is_stop_method("daemon.stop"));
        assert!(!is_stop_method("daemon.stop.extra"));
        assert!(!is_stop_method("daemon.stopping"));
        assert!(!is_stop_method("history.list"));
        assert!(!is_stop_method(""));
    }

    #[test]
    fn offline_stop_order_no_attempt() {
        let mut client: Option<FakeClient> = None;
        let mut last: Option<Instant> = None;
        let order = Rc::new(Cell::new(Vec::<String>::new()));
        let order_c = order.clone();
        let order_s = order.clone();
        let cc = Rc::new(Cell::new(0));
        let cc_c = cc.clone();
        let sc = Rc::new(Cell::new(0));
        let sc_c = sc.clone();
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "daemon.stop",
            &serde_json::json!({}),
            move || {
                let mut v = order_c.take();
                v.push("connect".to_string());
                order_c.set(v);
                cc_c.set(cc_c.get() + 1);
                None
            },
            move || {
                let mut v = order_s.take();
                v.push("spawn".to_string());
                order_s.set(v);
                sc_c.set(sc_c.get() + 1);
                true
            },
            |_, _, _| Ok(serde_json::json!({})),
        );
        assert_eq!(result.unwrap_err().code, "unavailable");
        assert_eq!(cc.get(), 0);
        assert_eq!(sc.get(), 0);
        assert_eq!(order.take(), [] as [String; 0]);
        assert!(last.is_none());
    }

    #[test]
    fn offline_ordinary_order_connect_spawn_connect() {
        let mut client: Option<FakeClient> = None;
        let mut last: Option<Instant> = None;
        let order = Rc::new(Cell::new(Vec::<String>::new()));
        let order_c = order.clone();
        let order_s = order.clone();
        let cc = Rc::new(Cell::new(0));
        let cc_c = cc.clone();
        let sc = Rc::new(Cell::new(0));
        let sc_c = sc.clone();
        let result = DaemonTransport::call_inner(
            &mut client,
            &mut last,
            "history.list",
            &serde_json::json!({}),
            move || {
                let mut v = order_c.take();
                v.push("connect".to_string());
                order_c.set(v);
                let n = cc_c.get();
                cc_c.set(n + 1);
                if n == 0 {
                    None
                } else {
                    Some(FakeClient(99))
                }
            },
            move || {
                let mut v = order_s.take();
                v.push("spawn".to_string());
                order_s.set(v);
                sc_c.set(sc_c.get() + 1);
                true
            },
            |c, _, _| Ok(serde_json::json!({"ok": c.0})),
        );
        assert!(result.is_ok());
        assert_eq!(cc.get(), 2);
        assert_eq!(sc.get(), 1);
        assert_eq!(order.take(), vec!["connect", "spawn", "connect"]);
    }
}
