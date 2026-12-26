//! Off-macOS stand-in for `appkit`: same signatures, every call reports
//! `Unavailable` so the neutral modules compile and test everywhere.

use clipmonger_platform::types::{Error, Result};

use crate::caps::PasteboardAccess;
use crate::foreground::RunningApp;
use crate::mime::{Item, TypeNames, WritePlan};

fn unavailable<T>() -> Result<T> {
    Err(Error::Unavailable("macOS backend needs macOS".to_string()))
}

pub(crate) fn type_names() -> Result<TypeNames> {
    #[cfg(test)]
    if session::active() {
        return Ok(crate::mime::test_names());
    }
    unavailable()
}
pub(crate) fn change_count() -> Result<isize> {
    #[cfg(test)]
    if session::active() {
        return Ok(session::with(|s| s.clipboard_count));
    }
    unavailable()
}
pub(crate) fn types() -> Result<Vec<String>> {
    unavailable()
}
pub(crate) fn data(uti: &str, _max: u64) -> Result<Option<Vec<u8>>> {
    #[cfg(not(test))]
    let _ = uti;
    #[cfg(test)]
    if session::active() {
        return Ok(session::with(|s| {
            s.clipboard.first().and_then(|item| {
                item.iter()
                    .find(|(uti_name, _)| uti_name == uti)
                    .map(|(_, bytes)| bytes.clone())
            })
        }));
    }
    unavailable()
}
pub(crate) fn string_utf8(_max: u64) -> Result<Option<Vec<u8>>> {
    unavailable()
}
pub(crate) fn file_urls(_file_url_type: &str) -> Result<Vec<String>> {
    unavailable()
}
pub(crate) fn snapshot(_max_total: u64) -> Result<Vec<Item>> {
    #[cfg(test)]
    if session::active() {
        return Ok(session::with(|s| s.clipboard.clone()));
    }
    unavailable()
}
pub(crate) fn clear() -> Result<()> {
    unavailable()
}
pub(crate) fn write(plan: &WritePlan) -> Result<isize> {
    #[cfg(not(test))]
    let _ = plan;
    #[cfg(test)]
    if session::active() {
        return Ok(session::with(|s| {
            s.clipboard_count += 1;
            s.clipboard = vec![plan.data.clone()];
            if s.deny_after_write {
                s.refuse_input = true;
            }
            s.clipboard_count
        }));
    }
    unavailable()
}
pub(crate) fn restore(items: &[Item]) -> Result<isize> {
    #[cfg(not(test))]
    let _ = items;
    #[cfg(test)]
    if session::active() {
        return Ok(session::with(|s| {
            s.restores += 1;
            s.clipboard = items.to_vec();
            s.clipboard_count += 1;
            s.clipboard_count
        }));
    }
    unavailable()
}
pub(crate) fn access() -> PasteboardAccess {
    PasteboardAccess::Unrestricted
}
pub(crate) fn tiff_to_png(_tiff: &[u8]) -> Option<Vec<u8>> {
    None
}
pub(crate) fn png_to_tiff(_png: &[u8]) -> Option<Vec<u8>> {
    None
}
pub(crate) fn frontmost() -> Option<RunningApp> {
    #[cfg(test)]
    if session::active() {
        return session::frontmost();
    }
    None
}
pub(crate) fn app_for_pid(_pid: i32) -> Option<RunningApp> {
    #[cfg(test)]
    if session::active() {
        return Some(session::app());
    }
    None
}
pub(crate) fn process_exists(_pid: i32) -> bool {
    false
}
pub(crate) fn activate(_pid: i32) -> bool {
    #[cfg(test)]
    if session::active() {
        return session::activate();
    }
    false
}
pub(crate) fn accessibility_trusted(_prompt: bool) -> bool {
    #[cfg(test)]
    if session::active() {
        return session::with(|s| !s.refuse_input);
    }
    false
}
pub(crate) fn secure_input_enabled() -> bool {
    #[cfg(test)]
    if session::active() {
        return session::with(|s| s.secure_input);
    }
    false
}
pub(crate) fn held_modifier_flags() -> u64 {
    0
}

pub(crate) fn post_key(code: u16, down: bool, _flags: u64) -> Result<()> {
    #[cfg(not(test))]
    let _ = (code, down);
    #[cfg(test)]
    if session::active() {
        session::posted_key(code, down);
        return Ok(());
    }
    unavailable()
}
pub(crate) fn post_unicode(_units: &[u16]) -> Result<()> {
    #[cfg(test)]
    if session::active() {
        session::posted_unicode();
        return Ok(());
    }
    unavailable()
}
pub(crate) fn ax_focused_app_pid() -> Option<i32> {
    #[cfg(test)]
    if session::active() {
        return session::focused_pid();
    }
    None
}

/// Never made here.
#[derive(PartialEq)]
pub struct FocusedWindow(u32);

pub(crate) fn ax_window_frame(_pid: i32) -> crate::window_rect::Frame {
    crate::window_rect::Frame::default()
}

pub(crate) fn ax_focused_window(_pid: i32) -> Result<Option<FocusedWindow>> {
    #[cfg(test)]
    if session::active() {
        if session::with(|s| {
            if s.query_denied_at.contains(&(s.window_reads + 1)) {
                s.window_reads += 1;
                true
            } else {
                false
            }
        }) {
            return Err(Error::Denied(crate::caps::NEEDS_ACCESSIBILITY.into()));
        }
        if session::with(|s| s.refuse_input) {
            return Err(Error::Internal("focused window unavailable".into()));
        }
        if session::with(|s| s.query_fails) {
            return Err(Error::Internal("no answer about the focused window".into()));
        }
        if session::with(|s| {
            if s.query_errors_at.contains(&(s.window_reads + 1)) {
                s.window_reads += 1;
                true
            } else {
                false
            }
        }) {
            return Err(Error::Internal("target busy".into()));
        }
        return Ok(session::window());
    }
    unavailable()
}

#[cfg(test)]
pub(crate) mod session {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    #[allow(clippy::struct_excessive_bools)] // Independent session and input conditions.
    pub struct State {
        pub window: Option<u32>,
        pub query_fails: bool,
        pub query_errors_at: Vec<usize>,
        pub query_denied_at: Vec<usize>,
        pub clipboard_count: isize,
        pub clipboard: Vec<Item>,
        pub restores: usize,
        pub deny_after_write: bool,
        pub change_on_window_check: bool,
        pub change_after_input: bool,
        pub change_after_left: usize,
        pub window_reads: usize,
        pub unicode_chunks: usize,
        pub left_presses: usize,
        pub paste_presses: usize,
        pub activations: usize,
        pub front_polls: usize,
        pub activate_after_polls: usize,
        pub front: bool,
        pub refuse_activation: bool,
        pub refuse_input: bool,
        pub secure_input: bool,
    }

    thread_local! { static STATE: RefCell<Option<State>> = const { RefCell::new(None) }; }

    pub struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            STATE.with(|s| *s.borrow_mut() = None);
        }
    }
    pub fn start(state: State) -> Guard {
        STATE.with(|s| *s.borrow_mut() = Some(state));
        Guard
    }
    pub fn active() -> bool {
        STATE.with(|s| s.borrow().is_some())
    }
    pub fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
        STATE.with(|s| f(s.borrow_mut().as_mut().unwrap()))
    }
    pub fn app() -> RunningApp {
        RunningApp {
            pid: 7,
            bundle_id: Some("test.editor".into()),
            executable: None,
            name: None,
        }
    }
    pub fn focused_pid() -> Option<i32> {
        with(|s| {
            if s.activations > 0 && s.activate_after_polls > 0 {
                s.front_polls += 1;
                if s.front_polls >= s.activate_after_polls {
                    s.front = true;
                }
            }
            s.front.then_some(7)
        })
    }
    pub fn frontmost() -> Option<RunningApp> {
        focused_pid().map(|_| app())
    }
    pub fn activate() -> bool {
        with(|s| {
            s.activations += 1;
            if !s.refuse_activation && s.activate_after_polls == 0 {
                s.front = true;
            }
            !s.refuse_activation
        })
    }
    pub fn window() -> Option<FocusedWindow> {
        with(|s| {
            s.window_reads += 1;
            if s.change_on_window_check && s.window_reads > 1 {
                s.window = Some(2);
            }
            s.window.map(FocusedWindow)
        })
    }
    pub fn posted_key(code: u16, down: bool) {
        with(|s| {
            if down && code == crate::keys::KVK_V {
                s.paste_presses += 1;
            }
            if down && code == crate::keys::KVK_LEFT {
                s.left_presses += 1;
            }
            if s.change_after_input
                || (s.change_after_left > 0 && s.left_presses >= s.change_after_left)
            {
                s.window = Some(2);
            }
        });
    }
    pub fn posted_unicode() {
        with(|s| {
            s.unicode_chunks += 1;
            if s.change_after_input {
                s.window = Some(2);
            }
        });
    }
}
