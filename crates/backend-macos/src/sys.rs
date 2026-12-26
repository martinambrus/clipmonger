//! Raw C FFI (macOS only): `CGEvent` posting, Accessibility trust, Secure
//! Input, and the `CoreServices` UTI constants `AppKit` lacks before 10.13.
//!
//! The only plain-C unsafe boundary of the crate (`appkit` holds the
//! Objective-C sends). Every call here takes plain values or pointers it
//! owns for the duration of the call.
#![allow(unsafe_code)]

use std::ffi::c_void;

use clipmonger_platform::types::{Error, Result};
use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSNumber, NSRect, NSString};

type CFTypeRef = *const c_void;
/// Toll-free bridged to `NSString`.
pub(crate) type CFStringRef = *const c_void;
type CGEventRef = *mut c_void;

/// `kCGHIDEventTap`.
const HID_EVENT_TAP: u32 = 0;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> std::ffi::c_ulong;
    fn CFBooleanGetTypeID() -> std::ffi::c_ulong;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        s: *const std::ffi::c_char,
        encoding: u32,
    ) -> CFStringRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, len: std::ffi::c_ulong, s: *const u16);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, seconds: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXValueGetTypeID() -> std::ffi::c_ulong;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> u8;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> i32;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kUTTypeFileURL: CFStringRef;
    static kUTTypeUTF16PlainText: CFStringRef;
}

/// `kUTTypeFileURL` (`NSPasteboardTypeFileURL` needs 10.13).
pub(crate) fn uti_file_url() -> CFStringRef {
    // Safety: immutable framework constant.
    unsafe { kUTTypeFileURL }
}

/// `kUTTypeUTF16PlainText` (no `AppKit` constant).
pub(crate) fn uti_utf16() -> CFStringRef {
    // Safety: immutable framework constant.
    unsafe { kUTTypeUTF16PlainText }
}

/// `kAXTrustedCheckOptionPrompt`.
pub(crate) fn ax_prompt_key() -> CFStringRef {
    // Safety: immutable framework constant.
    unsafe { kAXTrustedCheckOptionPrompt }
}

/// `AXIsProcessTrustedWithOptions(options)`; `options` is a live
/// `CFDictionary` (or null) owned by the caller.
pub(crate) fn ax_trusted_with(options: *const c_void) -> bool {
    // Safety: the caller keeps `options` alive across the call.
    unsafe { AXIsProcessTrustedWithOptions(options) != 0 }
}

/// Pid of the application that has the keyboard focus, asked live through
/// the Accessibility API (needs Accessibility trust). Unlike
/// `NSWorkspace.frontmostApplication`, which some macOS versions (10.15)
/// refresh only late in a background process, this reflects an activation
/// as soon as the window server has done it.
pub(crate) fn ax_focused_app_pid() -> Option<i32> {
    const UTF8: u32 = 0x0800_0100;
    // Safety: every CF object created here is checked for null and released
    // once; the out pointers are locals that live across the calls.
    unsafe {
        let attr =
            CFStringCreateWithCString(std::ptr::null(), c"AXFocusedApplication".as_ptr(), UTF8);
        if attr.is_null() {
            return None;
        }
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            CFRelease(attr);
            return None;
        }
        AXUIElementSetMessagingTimeout(system, 0.25);
        let mut app: CFTypeRef = std::ptr::null();
        let err = AXUIElementCopyAttributeValue(system, attr, &raw mut app);
        CFRelease(attr);
        CFRelease(system);
        if err != 0 || app.is_null() {
            return None;
        }
        let mut pid = 0;
        let err = AXUIElementGetPid(app, &raw mut pid);
        CFRelease(app);
        (err == 0 && pid > 0).then_some(pid)
    }
}

/// `kAXErrorNoValue`: the application has no focused window.
const AX_NO_VALUE: i32 = -25212;

/// A window of another application, as the Accessibility API names it.
pub struct FocusedWindow(CFTypeRef);

// Safety: an `AXUIElement` is an immutable reference with an atomic count.
unsafe impl Send for FocusedWindow {}

impl Drop for FocusedWindow {
    fn drop(&mut self) {
        // Safety: created with a count of its own and released once.
        unsafe { CFRelease(self.0) }
    }
}

impl PartialEq for FocusedWindow {
    fn eq(&self, other: &Self) -> bool {
        // Safety: both are live CF objects.
        unsafe { CFEqual(self.0, other.0) != 0 }
    }
}

/// The window of the application `pid` that takes its keys, if it has one; an
/// error when the application does not say.
pub(crate) fn ax_focused_window(pid: i32) -> Result<Option<FocusedWindow>> {
    const UTF8: u32 = 0x0800_0100;
    let unknown = || Error::Internal("no answer about the focused window".to_string());
    // Safety: every CF object created here is checked for null and released
    // once; the out pointer is a local that lives across the call.
    unsafe {
        let attr = CFStringCreateWithCString(std::ptr::null(), c"AXFocusedWindow".as_ptr(), UTF8);
        if attr.is_null() {
            return Err(unknown());
        }
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            CFRelease(attr);
            return Err(unknown());
        }
        AXUIElementSetMessagingTimeout(app, 0.25);
        let mut window: CFTypeRef = std::ptr::null();
        let err = AXUIElementCopyAttributeValue(app, attr, &raw mut window);
        CFRelease(attr);
        CFRelease(app);
        match err {
            0 if !window.is_null() => Ok(Some(FocusedWindow(window))),
            AX_NO_VALUE => Ok(None),
            -25211 => Err(Error::Denied(crate::caps::NEEDS_ACCESSIBILITY.to_string())),
            _ => Err(unknown()),
        }
    }
}

/// What Accessibility says about the focused window of `pid`.
pub(crate) fn ax_window_frame(pid: i32) -> crate::window_rect::Frame {
    let mut frame = crate::window_rect::Frame {
        trusted: ax_trusted_with(std::ptr::null()),
        ..Default::default()
    };
    if !frame.trusted {
        return frame;
    }
    let Ok(Some(window)) = ax_focused_window(pid) else {
        return frame;
    };
    // Safety: the window is a live element; the timeout of the application
    // element it came from does not carry over to it.
    unsafe { AXUIElementSetMessagingTimeout(window.0, 0.25) };
    frame.minimised = ax_attribute(&window, c"AXMinimized").map(|value| {
        // Safety: the attribute is a CFBoolean; the type is checked first.
        unsafe { CFGetTypeID(value.0) == CFBooleanGetTypeID() && CFBooleanGetValue(value.0) != 0 }
    });
    frame.position = ax_attribute(&window, c"AXPosition").and_then(|value| ax_pair(&value, 1));
    frame.size = ax_attribute(&window, c"AXSize").and_then(|value| ax_pair(&value, 2));
    frame
}

/// An owned CF object, released on drop.
struct Owned(CFTypeRef);

impl Drop for Owned {
    fn drop(&mut self) {
        // Safety: created with a count of its own and released once.
        unsafe { CFRelease(self.0) }
    }
}

fn ax_attribute(window: &FocusedWindow, name: &std::ffi::CStr) -> Option<Owned> {
    const UTF8: u32 = 0x0800_0100;
    // Safety: the string is checked for null and released once; the out
    // pointer is a local that lives across the call.
    unsafe {
        let attr = CFStringCreateWithCString(std::ptr::null(), name.as_ptr(), UTF8);
        if attr.is_null() {
            return None;
        }
        let mut value: CFTypeRef = std::ptr::null();
        let err = AXUIElementCopyAttributeValue(window.0, attr, &raw mut value);
        CFRelease(attr);
        (err == 0 && !value.is_null()).then(|| Owned(value))
    }
}

/// The two doubles of a `CGPoint` (`kind` 1) or `CGSize` (`kind` 2) value.
fn ax_pair(value: &Owned, kind: u32) -> Option<(f64, f64)> {
    let mut pair = [0f64; 2];
    // Safety: the type is checked, and both structs are two doubles.
    let read = unsafe {
        CFGetTypeID(value.0) == AXValueGetTypeID()
            && AXValueGetValue(value.0, kind, pair.as_mut_ptr().cast()) != 0
    };
    read.then_some((pair[0], pair[1]))
}

/// Whether Secure Event Input is on (password field, Secure Keyboard Entry).
pub(crate) fn secure_input_enabled() -> bool {
    // Safety: no arguments, no state.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// Owned `CGEvent`, released on drop.
struct Event(CGEventRef);

impl Drop for Event {
    fn drop(&mut self) {
        // Safety: created by a CGEventCreate* call and released once.
        unsafe { CFRelease(self.0.cast_const()) }
    }
}

fn keyboard_event(code: u16, down: bool) -> Result<Event> {
    // Safety: null source is allowed; the result is checked for null.
    let event = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), code, down) };
    if event.is_null() {
        return Err(Error::Io("CGEventCreateKeyboardEvent failed".to_string()));
    }
    Ok(Event(event))
}

/// Post one key event with explicit modifier `flags` to the HID tap.
pub(crate) fn post_key(code: u16, down: bool, flags: u64) -> Result<()> {
    let event = keyboard_event(code, down)?;
    // Safety: `event.0` is a live keyboard event.
    unsafe {
        CGEventSetFlags(event.0, flags);
        CGEventPost(HID_EVENT_TAP, event.0);
    }
    Ok(())
}

/// Modifier flags (Shift, Control, Option, Command) held on the hardware
/// keyboard right now (`kCGEventSourceStateHIDSystemState`).
pub(crate) fn held_modifier_flags() -> u64 {
    const HID_SYSTEM_STATE: i32 = 1;
    // Shift | Control | Alternate | Command (CGEventFlags masks).
    const MODIFIERS: u64 = 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000;
    // Safety: pure query without pointers.
    unsafe { CGEventSourceFlagsState(HID_SYSTEM_STATE) & MODIFIERS }
}

/// Post a down/up pair carrying `units` as the typed string.
pub(crate) fn post_unicode(units: &[u16]) -> Result<()> {
    let len = std::ffi::c_ulong::try_from(units.len())
        .map_err(|_| Error::Internal("unicode chunk too long".to_string()))?;
    for down in [true, false] {
        let event = keyboard_event(0, down)?;
        // Safety: `units` outlives the call; the event copies the string.
        unsafe {
            CGEventSetFlags(event.0, 0);
            CGEventKeyboardSetUnicodeString(event.0, len, units.as_ptr());
            CGEventPost(HID_EVENT_TAP, event.0);
        }
    }
    Ok(())
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> NSRect;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
}

/// `(x, y, width, height)` of each active display, in points.
pub(crate) fn display_bounds() -> Vec<(f64, f64, f64, f64)> {
    let mut displays = [0u32; 16];
    let mut count = 0;
    // Safety: the list has room for the 16 entries asked for.
    if unsafe { CGGetActiveDisplayList(16, displays.as_mut_ptr(), &raw mut count) } != 0 {
        return Vec::new();
    }
    displays
        .iter()
        .take(count as usize)
        .map(|&display| {
            // Safety: a plain query about a listed display.
            let r = unsafe { CGDisplayBounds(display) };
            (r.origin.x, r.origin.y, r.size.width, r.size.height)
        })
        .collect()
}

/// Layer and bounds of each window on screen, front to back, without the
/// desktop. Neither needs the Screen Recording permission; names would.
pub(crate) fn windows_on_screen() -> Vec<(i64, (f64, f64, f64, f64))> {
    // `kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements`.
    const ON_SCREEN: u32 = 1 | 16;
    autoreleasepool(|_| {
        // Safety: no window to be relative to; the array is owned by us.
        let list = unsafe { CGWindowListCopyWindowInfo(ON_SCREEN, 0) };
        if list.is_null() {
            return Vec::new();
        }
        let (layer, bounds) = (
            NSString::from_str("kCGWindowLayer"),
            NSString::from_str("kCGWindowBounds"),
        );
        let sides = ["X", "Y", "Width", "Height"].map(NSString::from_str);
        // Safety: a CFArray of CFDictionary is toll-free bridged, and lives
        // until the release below.
        let windows: &NSArray<AnyObject> = unsafe { &*list.cast() };
        let found = windows
            .iter()
            .filter_map(|window| {
                // Safety: the documented types of the two entries.
                let number: Option<Retained<NSNumber>> =
                    unsafe { msg_send![&*window, objectForKey: &*layer] };
                let area: Option<Retained<AnyObject>> =
                    unsafe { msg_send![&*window, objectForKey: &*bounds] };
                let area = area?;
                let [x, y, w, h] = sides.each_ref().map(|side| {
                    // Safety: the bounds dictionary holds numbers.
                    let value: Option<Retained<NSNumber>> =
                        unsafe { msg_send![&*area, objectForKey: &**side] };
                    value.map_or(0.0, |value| value.doubleValue())
                });
                Some((number?.longLongValue(), (x, y, w, h)))
            })
            .collect();
        // Safety: from a Copy function, released once, after its last use.
        unsafe { CFRelease(list) };
        found
    })
}
