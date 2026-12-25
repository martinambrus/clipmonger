//! Main-thread event loop. `AppKit` (global hotkeys via Carbon, activation,
//! workspace notifications) needs the main thread's run loop: the daemon
//! hands its work to [`run`], which keeps the main thread in
//! `NSApplication.run` as an accessory app (no Dock icon) and exits the
//! process with the work's code. Off macOS, [`run`] just runs the work.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

static RUNNING: AtomicBool = AtomicBool::new(false);

static REOPEN: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// What to do when the app is started while it already runs. Finder, the Dock
/// and `open` take this process for the running app, so they send it a reopen
/// event instead of starting a second program.
pub fn on_reopen(f: impl Fn() + Send + Sync + 'static) {
    let _ = REOPEN.set(Box::new(f));
}

/// Run the registered callback, off the thread that must keep serving events.
#[cfg(any(target_os = "macos", test))]
fn reopen() {
    if let Some(callback) = REOPEN.get() {
        std::thread::spawn(callback);
    }
}

/// Whether [`run`] is serving the main thread.
#[must_use]
pub fn is_running() -> bool {
    RUNNING.load(Ordering::Acquire)
}

/// Run `work` on a new thread while the main thread runs the `AppKit` loop;
/// the process exits with `work`'s code (101 if it panics).
///
/// # Panics
///
/// When called off the main thread.
pub fn run(work: impl FnOnce() -> i32 + Send + 'static) -> ! {
    let guarded =
        move || std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or(101);
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

        let mtm =
            MainThreadMarker::new().expect("main_loop::run must be called on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        // AppKit does not retain its delegate: this frame holds it for good.
        let delegate = delegate::Delegate::new(mtm);
        app.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*delegate)));
        RUNNING.store(true, Ordering::Release);
        std::thread::Builder::new()
            .name("clipmonger-main-work".to_string())
            .spawn(move || std::process::exit(guarded()))
            .expect("spawn work thread");
        app.run();
        std::process::exit(0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        RUNNING.store(true, Ordering::Release);
        std::process::exit(guarded())
    }
}

#[cfg(target_os = "macos")]
mod delegate {
    #![allow(unsafe_code)]

    use objc2::rc::Retained;
    use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSApplicationDelegate};
    use objc2_foundation::{NSObject, NSObjectProtocol};

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and this adds no
        // instance variables.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "ClipmongerAppDelegate"]
        pub(super) struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl NSApplicationDelegate for Delegate {
            #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
            fn should_handle_reopen(&self, _app: &NSApplication, _windows: bool) -> bool {
                super::reopen();
                // There is nothing left for AppKit to open.
                false
            }
        }
    );

    impl Delegate {
        pub(super) fn new(mtm: MainThreadMarker) -> Retained<Self> {
            // SAFETY: `init` of NSObject, on a freshly allocated object.
            unsafe { msg_send![Self::alloc(mtm), init] }
        }
    }
}

/// Run `f` synchronously on the main thread (directly when already there,
/// else `dispatch_sync` to the main queue). Blocks until the main thread
/// serves its queue, so off the main thread it needs [`run`] first.
pub fn on_main<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    #[cfg(target_os = "macos")]
    {
        dispatch2::run_on_main(|_| f())
    }
    #[cfg(not(target_os = "macos"))]
    {
        f()
    }
}

/// [`on_main`] that gives up after `limit`, with `None`; `f` then still runs
/// once the main thread gets to it. Off macOS it just runs `f`.
#[cfg_attr(not(target_os = "macos"), allow(clippy::unnecessary_wraps))]
pub(crate) fn on_main_within<R: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    #[cfg(target_os = "macos")]
    {
        let (answer, answered) = std::sync::mpsc::sync_channel(1);
        dispatch2::DispatchQueue::main().exec_async(move || {
            let _ = answer.send(f());
        });
        answered.recv_timeout(limit).ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = limit;
        Some(f())
    }
}

/// Whether the current thread is the process main thread.
#[must_use]
pub fn is_main_thread() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2::MainThreadMarker::new().is_some()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::thread::current().name() == Some("main")
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn on_main_runs_inline_off_macos() {
        let value = std::thread::spawn(|| on_main(|| 7)).join().unwrap();
        assert_eq!(value, 7);
        assert!(!is_running());
    }

    #[test]
    fn a_reopen_runs_the_callback_on_another_thread() {
        let (ran, runs) = std::sync::mpsc::channel();
        let ran = std::sync::Mutex::new(ran);
        on_reopen(move || {
            let _ = ran.lock().unwrap().send(std::thread::current().id());
        });
        reopen();
        let on = runs.recv_timeout(Duration::from_secs(5)).expect("it ran");
        assert_ne!(on, std::thread::current().id());
    }
}
