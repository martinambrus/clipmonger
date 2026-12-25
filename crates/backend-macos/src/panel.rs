//! The clipboard bar's window as a non-activating panel: a click in it neither
//! activates the application nor makes the window key, so the program being
//! pasted into keeps the keyboard.
//!
//! winit has no such window, so the class of its window is changed to an
//! `NSPanel` subclass and changed back before the window is released (winit
//! removes a key-value observer then, which expects the class it was on).
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{class, define_class, msg_send, sel, ClassType, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSPanel, NSResponder, NSView, NSWindow};
use objc2_foundation::{NSObject, NSPoint};

define_class!(
    // SAFETY: NSPanel has no subclassing requirements beyond NSWindow's, and
    // this adds no instance variables.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ClipmongerBarPanel"]
    struct BarPanel;

    impl BarPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }
    }
);

/// `NSWindowStyleMaskNonactivatingPanel`.
const NONACTIVATING_PANEL: usize = 1 << 7;
/// Above ordinary windows (0) and below floating ones (3), which the popup is.
const BAR_LEVEL: isize = 2;
/// Every space, staying put in Mission Control, not in the window cycle, and
/// `FullScreenNone`: without it a panel on every space is on full-screen ones
/// too.
const BEHAVIOUR: usize = 1 | (1 << 4) | (1 << 6) | (1 << 9);

/// A window turned into the bar's panel.
pub struct Panel {
    window: Retained<NSWindow>,
    class: &'static AnyClass,
}

impl Panel {
    /// Make the window of `view` a panel. `None` off the main thread, for a
    /// view without a window, or if the classes do not fit.
    ///
    /// # Safety
    /// `view` must point to a live `NSView`, and the `Panel` must be dropped
    /// before the window's owner releases it.
    #[must_use]
    pub unsafe fn adopt(view: NonNull<c_void>) -> Option<Self> {
        MainThreadMarker::new()?;
        // SAFETY: the caller's contract.
        let view: &NSView = unsafe { view.cast().as_ref() };
        let window = view.window()?;
        let object: &AnyObject = window.as_ref();
        let panel = BarPanel::class();
        // A larger class would write past the object winit allocated.
        if panel.instance_size() > object.class().instance_size() {
            return None;
        }
        // SAFETY: the new class is an NSWindow subclass without instance
        // variables that fits the object.
        let class =
            unsafe { objc2::ffi::object_setClass(std::ptr::from_ref(object).cast_mut(), panel) };
        // SAFETY: an object always has a class.
        let class: &'static AnyClass = unsafe { class.as_ref() }?;
        // SAFETY: documented NSWindow and NSPanel setters with their declared
        // argument types; the private one only where it exists.
        unsafe {
            let mask: usize = msg_send![&*window, styleMask];
            let _: () = msg_send![&*window, setStyleMask: mask | NONACTIVATING_PANEL];
            // Setting the style after creation does not tell the window server.
            let prevents = sel!(_setPreventsActivation:);
            let known: Bool = msg_send![&*window, respondsToSelector: prevents];
            if known.as_bool() {
                let _: () = msg_send![&*window, _setPreventsActivation: Bool::YES];
            }
            let _: () = msg_send![&*window, setHidesOnDeactivate: Bool::NO];
            // The popup's close hides the application.
            let _: () = msg_send![&*window, setCanHide: Bool::NO];
            let _: () = msg_send![&*window, setLevel: BAR_LEVEL];
            let _: () = msg_send![&*window, setCollectionBehavior: BEHAVIOUR];
        }
        Some(Self { window, class })
    }

    pub fn set_alpha(&self, alpha: f64) {
        // SAFETY: `alphaValue` is a CGFloat, f64 on every supported Mac.
        unsafe {
            let _: () = msg_send![&*self.window, setAlphaValue: alpha];
        }
    }

    /// Show without activating.
    pub fn show(&self) {
        // SAFETY: an NSWindow method without arguments.
        unsafe {
            let _: () = msg_send![&*self.window, orderFrontRegardless];
        }
    }

    pub fn hide(&self) {
        // SAFETY: the sender may be nil.
        unsafe {
            let _: () = msg_send![&*self.window, orderOut: std::ptr::null::<AnyObject>()];
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        let object: &AnyObject = self.window.as_ref();
        // SAFETY: the class the object had before `adopt`.
        unsafe {
            objc2::ffi::object_setClass(std::ptr::from_ref(object).cast_mut(), self.class);
        }
    }
}

/// Let the user go on moving the window of `view` with the held button.
///
/// `performWindowDragWithEvent:` keeps the point of a mouse-down event under
/// the pointer. The press is long over when a drag is known to be one, and
/// with the event of the moment the window's corner jumps to the pointer, so
/// this hands over a press at the pointer's present place. `false` when there
/// is nothing to move.
///
/// # Safety
/// `view` must point to a live `NSView`.
#[must_use]
pub unsafe fn drag(view: NonNull<c_void>) -> bool {
    const LEFT_MOUSE_DOWN: usize = 1;
    if MainThreadMarker::new().is_none() {
        return false;
    }
    // Safety: a live view, says the caller.
    let view: &NSView = unsafe { view.cast().as_ref() };
    let Some(window) = view.window() else {
        return false;
    };
    // Safety: documented selectors with their documented types, on the main
    // thread; the event may have no graphics context.
    unsafe {
        let at: NSPoint = msg_send![&*window, mouseLocationOutsideOfEventStream];
        let number: isize = msg_send![&*window, windowNumber];
        let process: Retained<AnyObject> = msg_send![class!(NSProcessInfo), processInfo];
        let now: f64 = msg_send![&*process, systemUptime];
        let press: Option<Retained<AnyObject>> = msg_send![
            class!(NSEvent),
            mouseEventWithType: LEFT_MOUSE_DOWN,
            location: at,
            modifierFlags: 0_usize,
            timestamp: now,
            windowNumber: number,
            context: std::ptr::null::<AnyObject>(),
            eventNumber: 0_isize,
            clickCount: 1_isize,
            pressure: 1.0_f32,
        ];
        let Some(press) = press else {
            return false;
        };
        let _: () = msg_send![&*window, performWindowDragWithEvent: &*press];
    }
    true
}
