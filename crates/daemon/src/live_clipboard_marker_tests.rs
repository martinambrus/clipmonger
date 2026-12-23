//! The capture of our own emptied clipboard is dropped before anything.
use super::tests::fresh_state;
use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{
    Affinity, CaptureEvent, CaptureOrigin, FormatOffer, PayloadMap, Result,
};
use serde_json::json;
use std::sync::atomic::Ordering;

struct Unreadable;

impl ClipboardTransfer for Unreadable {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> Result<Vec<String>> {
        panic!("listed")
    }
    fn read(&self, mime: &str, _: u64) -> Result<Vec<u8>> {
        panic!("read {mime}")
    }
    fn write(&self, _: &PayloadMap) -> Result<()> {
        panic!("written")
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

#[test]
fn a_cleared_clipboard_is_not_a_copy() {
    for marker in [
        "application/x-clipmonger-cleared",
        "x-os/application/x-clipmonger-cleared",
    ] {
        let (_dir, state) = fresh_state("live-marker");
        state.last_capture_read.store(false, Ordering::SeqCst);
        state
            .handle("monitor.set", &json!({"skip_next": true}))
            .unwrap();
        let event = CaptureEvent {
            source_apps: vec![],
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: ["text/plain;charset=utf-8", "text/plain", marker]
                .map(|mime| FormatOffer {
                    mime: mime.into(),
                    bytes_hint: None,
                })
                .to_vec(),
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
            ignored_app: false,
        };
        assert!(!state
            .capture_event("x11", &event, &Unreadable, |_| {})
            .unwrap());
        assert!(state.last_skip.lock().unwrap().is_none());
        assert!(state.skip_next_armed());
        assert!(!state.last_capture_read.load(Ordering::SeqCst));
    }
}
