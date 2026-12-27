//! The low-level mouse hook. Its callback only decides and posts: Windows
//! silently removes a hook that is too slow. Actions are carried out from the
//! thread's message loop.

use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{channel, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use clipmonger_platform::types::PlatformHandle;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    MOUSE_EVENT_FLAGS, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, FindWindowExW, GetAncestor, GetCursorPos, GetMessageW, GetSystemMetrics,
    IsWindowVisible, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW,
    UnhookWindowsHookEx, WindowFromPoint, GA_ROOT, HC_ACTION, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, PM_REMOVE, SM_CXDRAG, SM_CXVIRTUALSCREEN, SM_CYDRAG, SM_CYVIRTUALSCREEN,
    SM_SWAPBUTTON, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SYSTEM_METRICS_INDEX, WH_MOUSE_LL, WM_APP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1,
    XBUTTON2,
};

use super::machine::{absolute, physical, place, Action, Button, Input, Point, ReplayKind, Step};
use super::reach::{IntegritySource, Reach};
use super::shutdown::{Message, Read};
use super::{Core, Desktop, Event, Fronted, Held};
use crate::window_rect::SHELL_CLASSES;

/// Marks the events the hook thread injects ("RHLD").
const TAG: usize = 0x5248_4C44;
const WM_RUN: u32 = WM_APP + 1;
const WM_STOP: u32 = WM_APP + 2;

thread_local! {
    /// Owned by the hook thread; the callback runs on that thread too.
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
    static REACH: RefCell<Reach> = const { RefCell::new(Reach::new(None)) };
}

/// `None` when the state is busy or gone: the callback must never panic.
fn with_core<T>(f: impl FnOnce(&mut Core) -> T) -> Option<T> {
    CORE.try_with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
        .ok()
        .flatten()
}

/// Dropping the hook hands back a pending press and waits for replay delivery
/// or a consumed hold's release, within the shutdown limits.
pub struct Hook {
    id: u32,
    thread: Option<JoinHandle<()>>,
}

/// `events` runs on the hook thread and must only hand the event on.
///
/// # Errors
///
/// The class of the failure: `refused` by Windows, or no `thread`.
pub fn install(
    delay: Duration,
    events: impl Fn(Event) + Send + 'static,
) -> Result<Hook, &'static str> {
    let delay = u32::try_from(delay.as_millis()).unwrap_or(u32::MAX);
    let (ready, started) = channel();
    let thread = thread::Builder::new()
        .name("right-hold".into())
        .spawn(move || run(delay, &events, &ready))
        .map_err(|_| "thread")?;
    match started.recv() {
        Ok(Ok(id)) => Ok(Hook {
            id,
            thread: Some(thread),
        }),
        Ok(Err(class)) => {
            let _ = thread.join();
            Err(class)
        }
        Err(_) => Err("thread"),
    }
}

/// The desktop and the taskbars are left alone: they are no program to open
/// over.
#[must_use]
pub fn bring_to_front(window: i64) -> Fronted {
    let class = crate::sys::window_class(&PlatformHandle::WinHwnd(window));
    if SHELL_CLASSES.contains(&class.as_str()) {
        return Fronted::Shell;
    }
    if crate::sys::activate_window(window as HWND) {
        Fronted::InFront
    } else {
        Fronted::Refused
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // SAFETY: posting plain integers.
        let posted =
            !thread.is_finished() && unsafe { PostThreadMessageW(self.id, WM_STOP, 0, 0) } != 0;
        // Without the message the thread would never end.
        if posted || thread.is_finished() {
            let _ = thread.join();
        }
    }
}

fn metric(index: SYSTEM_METRICS_INDEX) -> i32 {
    // SAFETY: takes an integer, returns an integer.
    unsafe { GetSystemMetrics(index) }
}

fn message(msg: &MSG) -> Read {
    Read::Message(match msg.message {
        WM_STOP => Message::Stop,
        WM_TIMER => Message::Timer(msg.wParam),
        _ => Message::Run,
    })
}

fn read_message(msg: &mut MSG, polling: bool, events: &impl Fn(Event)) -> Message {
    super::shutdown::pump(
        polling,
        msg,
        |msg| {
            // SAFETY: `msg` is writable. The hook callback runs inside this call.
            match unsafe { GetMessageW(msg, null_mut(), 0, 0) } {
                0 => Read::End,
                n if n < 0 => Read::Failed,
                _ => message(msg),
            }
        },
        |msg| {
            // SAFETY: `msg` is writable. Peek also dispatches hook callbacks,
            // even when there is no posted message to retrieve.
            if unsafe { PeekMessageW(msg, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                Read::Empty
            } else {
                message(msg)
            }
        },
        || thread::sleep(Duration::from_millis(1)),
        events,
    )
}

fn run(delay: u32, events: &impl Fn(Event), ready: &Sender<Result<u32, &'static str>>) {
    crate::pointer::init_thread();
    // SAFETY: MSG is plain data, valid when zeroed.
    let mut msg: MSG = unsafe { zeroed() };
    // SAFETY: `msg` is writable; this creates the thread's queue.
    unsafe { PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
    // SAFETY: no arguments.
    let thread = unsafe { GetCurrentThreadId() };
    let drag = Point {
        x: metric(SM_CXDRAG),
        y: metric(SM_CYDRAG),
    };
    REACH.with(|cell| {
        *cell.borrow_mut() = Reach::new(crate::sys::current_process_integrity_level());
    });
    CORE.with(|cell| *cell.borrow_mut() = Some(Core::new(drag)));
    // SAFETY: a null name asks for this program's own module.
    let module = unsafe { GetModuleHandleW(null()) };
    // SAFETY: `callback` has the hook signature and lives as long as the program.
    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(callback), module, 0) };
    if hook.is_null() {
        let _ = ready.send(Err("refused"));
        return;
    }
    let _ = ready.send(Ok(thread));
    with_core(Core::ready);

    // The running delay: timer id and press number.
    let mut timer: Option<(usize, u64)> = None;
    let mut stopping: Option<Instant> = None;
    let mut replay_reports = ReplayReports::default();
    loop {
        // Await receipts through the same bounded, nonblocking pump used for
        // shutdown. A dropped replay produces no message to wake GetMessage.
        let polling =
            stopping.is_some() || with_core(|core| core.replay_waiting()).unwrap_or(false);
        match read_message(&mut msg, polling, events) {
            Message::Timer(elapsed_id) => {
                if let Some((id, press)) = timer {
                    if elapsed_id == id {
                        kill(&mut timer);
                        with_core(|core| core.delay_elapsed(press));
                    }
                }
            }
            Message::Stop => {
                stopping.get_or_insert_with(Instant::now);
                with_core(|core| core.stop_on(&Screen));
            }
            Message::Run => {}
        }
        // Injected input reaches the hook later through this thread's message
        // loop, after SendInput returns (LowLevelMouseProc delivery).
        while let Some((action, window)) =
            with_core(|core| core.next_action().map(|a| (a, core.window()))).flatten()
        {
            match action {
                Action::StartDelay(press) => {
                    kill(&mut timer);
                    // SAFETY: a thread timer without a callback.
                    let id = unsafe { SetTimer(null_mut(), 0, delay, None) };
                    if id == 0 {
                        events(Event::Failed {
                            operation: "delay",
                            class: "failed",
                        });
                    }
                    timer = Some((id, press));
                }
                Action::CancelDelay => kill(&mut timer),
                Action::Replay(kind, steps) => {
                    run_replay(
                        kind,
                        &steps,
                        stopping.is_some(),
                        &mut replay_reports,
                        events,
                    );
                }
                Action::Open(at) => {
                    // This process then has the last input, so it may set the
                    // foreground window. A blocked one shows up there.
                    inject(&[mouse_input(0, 0, 0, MOUSEEVENTF_MOVE, TAG)]);
                    events(Event::Held(Held {
                        x: at.x,
                        y: at.y,
                        window,
                    }));
                }
                Action::ReleaseSwallowed => {}
            }
        }
        let unseen = with_core(|core| core.expire_replays(Instant::now())).unwrap_or_default();
        if unseen > 0 {
            events(Event::ReplayUnseen { count: unseen });
        }
        if let Some(started) = stopping {
            let (owes_release, unseen) =
                with_core(|core| (core.owes_release(), core.unseen_replay())).unwrap_or_default();
            if super::shutdown::ready(started.elapsed(), owes_release, unseen) {
                break;
            }
        }
    }
    let unseen = with_core(Core::finish_replays).unwrap_or_default();
    if unseen > 0 {
        events(Event::ReplayUnseen { count: unseen });
    }
    kill(&mut timer);
    // SAFETY: the hook installed above, removed once.
    if unsafe { UnhookWindowsHookEx(hook) } == 0 {
        // Windows had already removed it.
        events(Event::Failed {
            operation: "remove",
            class: "not_installed",
        });
    }
}

#[derive(Default)]
struct ReplayReports {
    stopped: bool,
    refused: bool,
}

fn run_replay(
    kind: ReplayKind,
    steps: &[Step],
    stopping: bool,
    reported: &mut ReplayReports,
    events: &impl Fn(Event),
) {
    if stopping
        && with_core(|core| core.reject_unreachable_replay(&Screen, kind, steps)).unwrap_or(true)
    {
        if !reported.stopped {
            reported.stopped = true;
            events(Event::ReplayBlocked { count: steps.len() });
        }
    } else if !send(kind, steps) && !reported.refused {
        reported.refused = true;
        events(Event::Failed {
            operation: "replay",
            class: "blocked",
        });
    }
}

fn kill(timer: &mut Option<(usize, u64)>) {
    if let Some((id, _)) = timer.take() {
        // SAFETY: a timer of the calling thread.
        unsafe { KillTimer(null_mut(), id) };
    }
}

fn pointer() -> Option<Point> {
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: `at` is writable.
    (unsafe { GetCursorPos(&raw mut at) } != 0).then_some(Point { x: at.x, y: at.y })
}

/// Injects the steps as one batch, which other input cannot split, each at the
/// point where it happened.
fn send(kind: ReplayKind, steps: &[Step]) -> bool {
    let swapped = metric(SM_SWAPBUTTON) != 0;
    let placed = place(steps, pointer());
    super::replay(
        placed.len(),
        |progress| {
            with_core(|core| core.replay_progress(kind, &placed, progress));
        },
        || {
            let Some(tag) = with_core(|core| core.replay_tag()) else {
                return 0;
            };
            let inputs: Vec<INPUT> = placed
                .iter()
                .copied()
                .map(|step| input(step, swapped, tag))
                .collect();
            inject(&inputs)
        },
    )
}

fn inject(inputs: &[INPUT]) -> usize {
    let (Ok(count), Ok(size)) = (
        u32::try_from(inputs.len()),
        i32::try_from(size_of::<INPUT>()),
    ) else {
        return 0;
    };
    // SAFETY: `inputs` holds `count` initialised elements of the size given.
    let sent = unsafe { SendInput(count, inputs.as_ptr(), size) };
    usize::try_from(sent).unwrap_or_default()
}

fn mouse_input(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS, tag: usize) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: tag,
            },
        },
    }
}

fn input(step: Step, swapped: bool, tag: usize) -> INPUT {
    let (mut dx, mut dy, mut data) = (0, 0, 0u32);
    let flags = match step {
        Step::MoveTo(to) => {
            dx = absolute(to.x - metric(SM_XVIRTUALSCREEN), metric(SM_CXVIRTUALSCREEN));
            dy = absolute(to.y - metric(SM_YVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN));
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

fn decode(message: u32, data: u32) -> Option<Input> {
    // The high word of a u32 always fits.
    let high = u16::try_from(data >> 16).unwrap_or_default();
    let side = if high == XBUTTON1 {
        Button::X1
    } else {
        Button::X2
    };
    Some(match message {
        WM_MOUSEMOVE => Input::Move,
        WM_LBUTTONDOWN => Input::Down(Button::Left),
        WM_LBUTTONUP => Input::Up(Button::Left),
        WM_RBUTTONDOWN => Input::Down(Button::Right),
        WM_RBUTTONUP => Input::Up(Button::Right),
        WM_MBUTTONDOWN => Input::Down(Button::Middle),
        WM_MBUTTONUP => Input::Up(Button::Middle),
        WM_XBUTTONDOWN => Input::Down(side),
        WM_XBUTTONUP => Input::Up(side),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Input::Wheel {
            horizontal: message == WM_MOUSEHWHEEL,
            delta: high.cast_signed(),
        },
        _ => return None,
    })
}

struct WindowsIntegrity;

impl IntegritySource for WindowsIntegrity {
    fn foreground(&self) -> Option<i64> {
        crate::sys::foreground_hwnd().map(|window| window as i64)
    }

    fn process_id(&self, window: i64) -> Option<u32> {
        crate::sys::window_pid(window as HWND)
    }

    fn level(&self, pid: u32) -> Option<u32> {
        crate::sys::process_integrity_level(pid)
    }
}

struct Screen;

impl Desktop for Screen {
    fn popup_open(&self) -> bool {
        let class: Vec<u16> = clipmonger_core::POPUP_WINDOW_CLASS
            .encode_utf16()
            .chain([0])
            .collect();
        let mut window = null_mut();
        loop {
            // SAFETY: the class is NUL-terminated; without a title no window is asked.
            window = unsafe { FindWindowExW(null_mut(), window, class.as_ptr(), null()) };
            if window.is_null() {
                return false;
            }
            // SAFETY: a plain query; a window that is gone answers with 0.
            if unsafe { IsWindowVisible(window) } != 0 {
                return true;
            }
        }
    }

    fn full_screen_in_front(&self) -> bool {
        crate::pointer::front_covers_monitor()
    }

    fn window_at(&self, at: Point) -> Option<(i64, bool)> {
        // SAFETY: a plain query; null where there is no window.
        let child = unsafe { WindowFromPoint(POINT { x: at.x, y: at.y }) };
        // SAFETY: a null or stale window gives null.
        let window = unsafe { GetAncestor(child, GA_ROOT) };
        (!window.is_null()).then(|| (window as i64, crate::pointer::is_ours(window)))
    }

    fn window_out_of_reach(&self, window: i64) -> bool {
        REACH.with(|cell| {
            cell.borrow()
                .pointer_out_of_reach(&WindowsIntegrity, window)
        })
    }

    fn foreground_out_of_reach(&self) -> bool {
        REACH.with(|cell| cell.borrow_mut().foreground_out_of_reach(&WindowsIntegrity))
    }

    fn swapped(&self) -> bool {
        metric(SM_SWAPBUTTON) != 0
    }

    fn button_down(&self, button: Button) -> bool {
        // The virtual-key codes, which name physical buttons here.
        let key = match button {
            Button::Left => VK_LBUTTON,
            Button::Right => VK_RBUTTON,
            Button::Middle => VK_MBUTTON,
            Button::X1 => VK_XBUTTON1,
            Button::X2 => VK_XBUTTON2,
        };
        // SAFETY: a virtual-key code.
        unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
    }
}

/// Returns whether to swallow.
fn handle(message: u32, event: &MSLLHOOKSTRUCT) -> bool {
    // Our own replays are counted, and all injected input passes.
    if event.dwExtraInfo == TAG || event.flags & LLMHF_INJECTED != 0 {
        return with_core(|core| core.injected_tag(event.dwExtraInfo)).unwrap_or(false);
    }
    let Some(input) = decode(message, event.mouseData) else {
        return false;
    };
    let at = Point {
        x: event.pt.x,
        y: event.pt.y,
    };
    with_core(|core| {
        let queued = core.has_pending();
        let swallow = core.mouse_on(&Screen, input, at);
        if !queued && core.has_pending() {
            // SAFETY: posting plain integers to our own thread.
            unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_RUN, 0, 0) };
        }
        swallow
    })
    .unwrap_or(false)
}

unsafe extern "system" fn callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if u32::try_from(code) == Ok(HC_ACTION) {
        // SAFETY: for HC_ACTION the system passes a valid MSLLHOOKSTRUCT that outlives
        // this call.
        let event = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        if u32::try_from(wparam).is_ok_and(|message| handle(message, event)) {
            return 1;
        }
    }
    // SAFETY: passes on the arguments as received.
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}
