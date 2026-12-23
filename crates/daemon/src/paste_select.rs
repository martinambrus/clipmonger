//! `popup.paste_and_select`: whether a paste may be followed by selecting it.

// A build without a backend that sends keys only reports it unavailable.
#![cfg_attr(
    not(any(
        all(windows, feature = "backend-windows"),
        linux_x11,
        macos_backend,
        test
    )),
    allow(dead_code, unused_imports)
)]

use clipmonger_platform::paste_policy::{is_terminal, PasteMethod};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation as _;

use super::DaemonState;

/// Longest text that is selected, in grapheme clusters.
const MAX_GRAPHEMES: usize = 2000;
/// Longest text in bytes: well under what an X11 transfer splits into parts,
/// so a target that has asked for the text gets all of it at once.
const MAX_BYTES: usize = 64 * 1024;

/// Whether Shift+Left presses cannot be counted for `c`: Left moves the other
/// way through right-to-left text, and a program may drop other characters.
fn uncountable(c: char) -> bool {
    matches!(
        c,
        '\u{590}'..='\u{8ff}'
            | '\u{200f}'
            | '\u{202b}'
            | '\u{202e}'
            | '\u{2067}'
            | '\u{feff}'
            | '\u{fb1d}'..='\u{fdff}'
            | '\u{fe70}'..='\u{fefc}'
            | '\u{10800}'..='\u{10fff}'
            | '\u{1e800}'..='\u{1efff}'
    ) || (c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
}

/// Whether `params` belong to a paste from the paste queue, whose next paste
/// would replace a selection.
pub(super) fn from_queue(params: &Value) -> bool {
    params.get("queue").and_then(Value::as_bool) == Some(true)
}

/// The number of Shift+Left presses that select `payloads` once pasted.
fn selectable_graphemes(payloads: &[(String, Vec<u8>)]) -> Option<usize> {
    let plain = |mime: &str| mime.split(';').next().unwrap_or_default().trim() == "text/plain";
    if !payloads.iter().all(|(mime, _)| plain(mime)) {
        return None;
    }
    let (_, bytes) = payloads
        .iter()
        .find(|(mime, _)| mime == "text/plain;charset=utf-8")
        .or_else(|| payloads.first())?;
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if text.is_empty() || text.chars().any(uncountable) {
        return None;
    }
    let count = text.graphemes(true).take(MAX_GRAPHEMES + 1).count();
    (count <= MAX_GRAPHEMES).then_some(count)
}

impl DaemonState {
    /// Whether this daemon pastes by sending keys itself and can follow them
    /// with Shift+Left. Wayland and the GNOME extension cannot.
    #[allow(clippy::unused_self)] // self used only in backend cfg branches
    pub(super) fn paste_select_available(&self) -> bool {
        #[cfg(all(windows, feature = "backend-windows"))]
        if self.caps.has_backend("windows") {
            return true;
        }
        #[cfg(linux_x11)]
        if super::x11_session() && self.caps.has_backend("x11") {
            return true;
        }
        #[cfg(macos_backend)]
        if self.caps.has_backend("macos") {
            return true;
        }
        false
    }

    /// The presses to send after pasting `payloads` with `method` into the
    /// program named by `ids`; `queue` marks a paste from the paste queue.
    pub(super) fn select_count(
        &self,
        payloads: &[(String, Vec<u8>)],
        method: PasteMethod,
        ids: &[&str],
        queue: bool,
    ) -> Option<usize> {
        let enabled = self
            .config
            .lock()
            .is_ok_and(|config| config.popup.paste_and_select);
        let keyed = matches!(
            method,
            PasteMethod::CtrlV | PasteMethod::ShiftInsert | PasteMethod::Type
        );
        if !enabled || queue || !keyed || is_terminal(ids) {
            return None;
        }
        selectable_graphemes(payloads)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(content: &str) -> Vec<(String, Vec<u8>)> {
        vec![(
            "text/plain;charset=utf-8".to_string(),
            content.as_bytes().to_vec(),
        )]
    }

    fn state(on: bool) -> (tempfile_dir::Dir, DaemonState) {
        let dir = tempfile_dir::Dir::new();
        let mut config = clipmonger_core::Config::default();
        config.popup.paste_and_select = on;
        let store = clipmonger_core::Store::open(&dir.0).unwrap();
        (dir, DaemonState::with_config(store, config))
    }

    mod tempfile_dir {
        pub(super) struct Dir(pub(super) std::path::PathBuf);

        impl Dir {
            pub(super) fn new() -> Self {
                Self(std::env::temp_dir().join(format!("cm-select-{}", uuid::Uuid::now_v7())))
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn a_grapheme_cluster_is_one_press() {
        for (content, presses) in [
            ("abc", 3),
            ("a\r\nb\nc", 5),
            ("e\u{301}x", 2),
            ("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}!", 2),
            ("\u{1f1f8}\u{1f1f0}", 1),
            ("\tx", 2),
        ] {
            assert_eq!(
                selectable_graphemes(&text(content)),
                Some(presses),
                "{content:?}"
            );
        }
    }

    #[test]
    fn long_right_to_left_and_uncountable_text_is_left_alone() {
        assert_eq!(selectable_graphemes(&text(&"a".repeat(2000))), Some(2000));
        assert_eq!(selectable_graphemes(&text(&"a".repeat(2001))), None);
        for content in [
            "",
            "ab \u{5d0}",
            "\u{627}",
            "a\u{200f}",
            "a\u{202e}b",
            "a\u{2067}b",
            "\u{fb50}",
            "\u{1e900}",
            "a\0b",
            "a\u{1b}[0m",
            "\u{feff}a",
        ] {
            assert_eq!(selectable_graphemes(&text(content)), None, "{content:?}");
        }
        let marks = format!("a{}", "\u{301}".repeat(40_000));
        assert_eq!(selectable_graphemes(&text(&marks)), None);
    }

    #[test]
    fn anything_besides_plain_text_is_left_alone() {
        let mut rich = text("abc");
        rich.push(("text/html".to_string(), b"<b>abc</b>".to_vec()));
        assert_eq!(selectable_graphemes(&rich), None);
        for mime in ["text/uri-list", "image/png", "text/html"] {
            let only = vec![(mime.to_string(), b"file:///a".to_vec())];
            assert_eq!(selectable_graphemes(&only), None, "{mime}");
        }
        assert_eq!(selectable_graphemes(&[]), None);
    }

    #[test]
    fn only_a_keyed_paste_outside_terminals_and_the_queue_selects() {
        let (_dir, state) = state(true);
        let clip = text("abc");
        for method in [
            PasteMethod::CtrlV,
            PasteMethod::ShiftInsert,
            PasteMethod::Type,
        ] {
            assert_eq!(
                state.select_count(&clip, method, &["gedit"], false),
                Some(3)
            );
        }
        for method in [PasteMethod::CtrlShiftV, PasteMethod::None] {
            assert_eq!(state.select_count(&clip, method, &["gedit"], false), None);
        }
        let method = PasteMethod::ShiftInsert;
        assert_eq!(state.select_count(&clip, method, &["xterm"], false), None);
        assert_eq!(state.select_count(&clip, method, &["gedit"], true), None);
    }

    #[test]
    fn a_daemon_without_a_keying_backend_reports_selection_unavailable() {
        let (_dir, state) = state(true);
        let status = state.handle("status", &serde_json::json!({})).unwrap();
        assert_eq!(status["paste_select"], false);
    }

    #[test]
    fn nothing_is_selected_while_the_setting_is_off() {
        let (_dir, state) = state(false);
        assert_eq!(
            state.select_count(&text("abc"), PasteMethod::CtrlV, &["gedit"], false),
            None
        );
    }
}

#[cfg(all(test, linux_x11))]
mod x11_tests {
    use super::super::{DaemonState, PermanentX11Engine};
    use clipmonger_platform::paste_policy::PasteMethod;
    use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle, Result};
    use std::sync::{Arc, Mutex};

    /// What the engine was asked to select, and whether PRIMARY capture was
    /// held off while it delivered.
    type Seen = Arc<Mutex<Vec<(Option<usize>, bool)>>>;

    struct Engine {
        state: Arc<DaemonState>,
        count: Option<usize>,
        seen: Seen,
    }

    impl PermanentX11Engine for Engine {
        fn serving_health(&self) -> Result<bool> {
            Ok(true)
        }
        fn select_after_paste(&mut self, count: Option<usize>) {
            self.count = count;
        }
        fn deliver(&self, _: &PasteTarget, _: uuid::Uuid, _: &[(String, Vec<u8>)]) -> Result<()> {
            let held = self
                .state
                .self_writes
                .lock()
                .unwrap()
                .primary_capture_suppressed(u64::MAX);
            self.seen.lock().unwrap().push((self.count, held));
            Ok(())
        }
    }

    #[test]
    fn x11_delivery_asks_the_engine_to_select_and_holds_primary_capture() {
        let dir = std::env::temp_dir().join(format!("cm-select-x11-{}", uuid::Uuid::now_v7()));
        let mut config = clipmonger_core::Config::default();
        config.popup.paste_and_select = true;
        let store = clipmonger_core::Store::open(&dir).unwrap();
        let state = Arc::new(DaemonState::with_config(store, config));
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: 0,
        };
        let payloads = [("text/plain;charset=utf-8".to_string(), b"hello".to_vec())];
        let seen = Seen::default();
        for queue in [false, true] {
            let engine = Engine {
                state: Arc::clone(&state),
                count: None,
                seen: Arc::clone(&seen),
            };
            state
                .deliver_x11_resolved_with_factory(
                    uuid::Uuid::nil(),
                    &target,
                    &payloads,
                    PasteMethod::CtrlV,
                    queue,
                    move || Ok(Box::new(engine)),
                )
                .unwrap();
        }
        assert_eq!(*seen.lock().unwrap(), [(Some(5), true), (None, false)]);
        state.permanent_x11_engine.lock().unwrap().engine = None;
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
