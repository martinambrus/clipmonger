use super::*;
use clipmonger_platform::fakes::FakeTransfer;
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
use serde_json::json;

fn event(mime: &str, bytes: u64) -> CaptureEvent {
    CaptureEvent {
        source_apps: vec![],
        native_sequence: None,
        initial: false,
        selection_indicator: None,
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
        offers: vec![FormatOffer {
            mime: mime.into(),
            bytes_hint: Some(bytes),
        }],
    }
}

#[test]
fn privacy_blank_and_limit_refusals_preserve_ignore_next_on_both_routes() {
    for report in [false, true] {
        for reason in ["private", "strict", "pattern", "blank", "format_limit"] {
            let (_dir, state) = tests::fresh_state(&format!("t21-ignore-{report}-{reason}"));
            let (mime, bytes) = if reason == "strict" {
                ("image/png", b"picture".as_slice())
            } else if reason == "blank" {
                ("text/plain", b"  \n".as_slice())
            } else {
                ("text/plain", b"secret".as_slice())
            };
            {
                let mut cfg = state.config.lock().unwrap();
                cfg.privacy.strict = reason == "strict";
                if reason == "pattern" {
                    cfg.privacy.ignore_patterns = vec!["secret".into()];
                }
                if reason == "format_limit" {
                    cfg.monitor.format_limits.insert("text".into(), 2);
                }
            }
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let mut observed = event(mime, bytes.len() as u64);
            observed.sensitive = reason == "private";
            if report {
                assert_eq!(state.handle("capture.report", &json!({"event": {
                    "sensitive": observed.sensitive, "offers": [{"mime":mime,"bytes_hint":bytes.len()}]
                }, "payloads": {mime: encode_thumbnail_png(bytes)}})).unwrap()["accepted"], false);
            } else {
                let transfer = FakeTransfer::new(
                    vec![mime.into()],
                    [(mime.into(), bytes.to_vec())].into_iter().collect(),
                    None,
                );
                assert!(!state
                    .capture_event("x11", &observed, &transfer, |_| {})
                    .unwrap());
            }
            assert!(state.skip_next_armed(), "{report}: {reason}");
            assert_eq!(state.status_reply()["last_skip"]["reason"], reason);
            state.config.lock().unwrap().monitor.format_limits.clear();
            state.config.lock().unwrap().privacy.ignore_patterns.clear();
            assert!(!state.ingest_capture(
                "test",
                false,
                &[("text/plain".into(), b"next ordinary copy".to_vec())]
            ));
            assert!(!state.skip_next_armed());
        }
    }
}
