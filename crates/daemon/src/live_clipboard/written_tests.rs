//! The record of our latest write, without a clipboard or a display.

use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
use serde_json::json;

use super::OnClipboard;
use crate::tests::fresh_state;
use crate::DaemonState;

const OURS: &str = "written by us";
const SECRET: &str = "refused secret";

fn text(value: &str) -> Vec<(String, Vec<u8>)> {
    vec![("text/plain;charset=utf-8".to_string(), value.into())]
}

/// What the consumers would get.
fn offered(state: &DaemonState) -> String {
    match state.on_clipboard(true).unwrap() {
        OnClipboard::MayNot => "<may not>".to_string(),
        OnClipboard::Nothing => "<nothing>".to_string(),
        OnClipboard::Holds { payloads, .. } => {
            clipmonger_core::plain_text::plain_text(&payloads).unwrap_or_default()
        }
    }
}

fn write(state: &DaemonState, value: &str, origin: &str) {
    state
        .self_write_with(&text(value), None, origin, || Ok::<_, ()>(()))
        .unwrap();
}

fn copy(state: &DaemonState, value: &str) -> uuid::Uuid {
    assert!(state
        .ingest_capture_checked("test", false, &text(value))
        .unwrap());
    state.clip_on_clipboard().unwrap().unwrap()
}

fn private_copy(state: &DaemonState) {
    let transfer = clipmonger_platform::fakes::FakeTransfer::new(
        vec!["text/plain".into()],
        text(SECRET).into_iter().collect(),
        None,
    );
    let event = CaptureEvent {
        ignored_app: false,
        source_apps: Vec::new(),
        native_sequence: None,
        initial: false,
        selection_indicator: None,
        offers: vec![FormatOffer {
            mime: "text/plain".into(),
            bytes_hint: None,
        }],
        origin: CaptureOrigin::Clipboard,
        sensitive: true,
    };
    assert!(!state
        .capture_event("x11", &event, &transfer, |_| {})
        .unwrap());
}

fn set_paused(state: &DaemonState, paused: bool) {
    *state.monitoring_paused.lock().unwrap() = paused;
}

/// The extension's report of a copy.
fn report(state: &DaemonState) {
    state
        .handle(
            "capture.report",
            &json!({
                "event": {"sensitive": false},
                "payloads": {"text/plain;charset=utf-8": "cGF1c2Vk"},
                "token": "1",
            }),
        )
        .unwrap();
}

#[test]
fn a_selection_write_leaves_the_record_of_the_clipboard() {
    let (_dir, state) = fresh_state("written-primary");
    write(&state, OURS, "x11");
    write(&state, "selection", "x11-primary");
    assert_eq!(offered(&state), OURS);
    write(&state, "selection", "wayland-primary");
    assert_eq!(offered(&state), OURS);
}

#[test]
fn a_failed_write_offers_nothing() {
    let (_dir, state) = fresh_state("written-failed");
    copy(&state, "stored");
    assert_eq!(offered(&state), "stored");
    state
        .self_write_with(&text(OURS), None, "x11", || Err::<(), ()>(()))
        .unwrap_err();
    assert_eq!(offered(&state), "<may not>");
}

#[test]
fn a_copy_made_while_we_write_wins() {
    let (_dir, state) = fresh_state("written-race");
    state
        .self_write_with(&text(OURS), None, "x11", || {
            copy(&state, "theirs");
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(offered(&state), "theirs");
    state
        .self_write_with(&text(OURS), None, "x11", || {
            private_copy(&state);
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(offered(&state), "<may not>");
}

#[test]
fn a_restore_never_counts_as_our_write() {
    for paused in [false, true] {
        let (_dir, state) = fresh_state("written-restore");
        if paused {
            set_paused(&state, true);
            report(&state);
            set_paused(&state, false);
        } else {
            private_copy(&state);
        }
        write(&state, OURS, "x11");
        assert_eq!(offered(&state), OURS);
        let back = if paused { "paused" } else { SECRET };
        state
            .restore_write(&text(back), true, || {
                state.self_write_with(&text(back), None, "x11", || {
                    assert_eq!(offered(&state), "<may not>");
                    Ok::<_, ()>(())
                })?;
                // Written, and not yet noted as restored.
                assert_eq!(offered(&state), "<may not>");
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(offered(&state), "<may not>", "paused={paused}");
    }
}

#[test]
fn a_restore_of_our_own_or_of_stored_content_is_offered() {
    let (_dir, state) = fresh_state("written-restored");
    copy(&state, "stored");
    write(&state, OURS, "x11");
    for back in ["stored", OURS] {
        state
            .restore_write(&text(back), true, || {
                write(&state, back, "x11");
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(offered(&state), back);
    }
}

#[test]
fn a_paste_of_several_clips_is_not_offered_once_one_is_removed() {
    let (_dir, state) = fresh_state("written-removed");
    let first = copy(&state, "first");
    let second = copy(&state, "second");
    let joined = text("first\nsecond");
    state.remember_written(&[first, second], &joined);
    write(&state, "first\nsecond", "x11");
    assert_eq!(offered(&state), "first\nsecond");
    state
        .handle("history.delete", &json!({"clip": first.to_string()}))
        .unwrap();
    assert_eq!(offered(&state), "<nothing>");
}

/// The extension reports no copies of ours, so any report while paused is
/// somebody else's.
#[test]
fn an_extension_report_while_paused_withholds_our_write() {
    let (_dir, state) = fresh_state("written-gnome-paused");
    write(&state, OURS, "gnome");
    set_paused(&state, true);
    assert_eq!(offered(&state), "<may not>");
    report(&state);
    set_paused(&state, false);
    assert_eq!(offered(&state), "<may not>");
}

#[cfg(linux_wayland)]
#[test]
fn the_extensions_write_is_known_once_it_says_so() {
    let (_dir, state) = fresh_state("written-gnome");
    // As the exchange with the extension begins it.
    state.forget_last_capture();
    assert_eq!(offered(&state), "<may not>");
    state.wrote_by_extension(&text(OURS));
    assert_eq!(offered(&state), OURS);
}

/// Someone's emptying of the clipboard, seen by a monitor; `left` is what it
/// lists afterwards.
fn emptied(state: &DaemonState, left: &[&str]) {
    let transfer = clipmonger_platform::fakes::FakeTransfer::new(
        left.iter().map(ToString::to_string).collect(),
        std::collections::HashMap::new(),
        None,
    );
    assert!(!state
        .capture_event("x11", &CaptureEvent::emptied(), &transfer, |_| {})
        .unwrap());
}

fn plain_paste(state: &DaemonState) -> String {
    match state.plain_paste_payloads() {
        Ok(payloads) => String::from_utf8(payloads[0].1.clone()).unwrap(),
        Err(error) => error.message,
    }
}

fn history(state: &DaemonState) -> serde_json::Value {
    state.handle("history.list", &json!({})).unwrap()["clips"].clone()
}

#[test]
fn an_emptied_clipboard_has_no_text_to_paste() {
    let (_dir, state) = fresh_state("written-emptied");
    copy(&state, "stored");
    write(&state, OURS, "x11");
    let before = history(&state);
    emptied(&state, &[]);
    assert_eq!(plain_paste(&state), "plain paste: no text to paste");
    assert_eq!(history(&state), before);
}

#[test]
fn a_late_word_of_emptying_leaves_our_write() {
    let (_dir, state) = fresh_state("written-emptied-late");
    state
        .self_write_with(&text(OURS), None, "x11", || {
            emptied(&state, &[]);
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(plain_paste(&state), OURS);
    emptied(&state, &["text/plain"]);
    assert_eq!(plain_paste(&state), OURS);
}

#[test]
fn the_extensions_word_that_there_is_nothing_to_take_is_followed() {
    for (nothing, initial, offered) in [
        ("emptied", false, "plain paste: no text to paste"),
        (
            "unsupported",
            false,
            "plain paste: the latest copy was not stored",
        ),
        ("emptied", true, OURS),
        ("unsupported", true, OURS),
    ] {
        let (_dir, state) = fresh_state("written-emptied-report");
        copy(&state, "stored");
        write(&state, OURS, "gnome");
        let before = history(&state);
        let reply = state
            .handle(
                "capture.report",
                &json!({"event": {"sensitive": false, "initial": initial, "nothing": nothing,
                    "offers": [], "truncated": []}, "payloads": {}}),
            )
            .unwrap();
        assert_eq!(reply["accepted"], false);
        assert_eq!(plain_paste(&state), offered, "{nothing} initial={initial}");
        assert_eq!(history(&state), before);
    }
}

#[test]
fn a_replaced_write_does_not_swallow_a_later_copy_of_its_text() {
    let (_dir, state) = fresh_state("written-replaced-echo");
    let capture = |value: &str| {
        let transfer = clipmonger_platform::fakes::FakeTransfer::new(
            vec!["text/plain;charset=utf-8".into()],
            text(value).into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            offers: vec![FormatOffer {
                mime: "text/plain;charset=utf-8".into(),
                bytes_hint: None,
            }],
            sensitive: false,
            ..CaptureEvent::emptied()
        };
        state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap()
    };
    write(&state, "replaced", "x11");
    write(&state, OURS, "x11");
    assert!(!capture(OURS), "our echo");
    assert!(capture("replaced"), "a copy of the user's");
}

/// We write while the copy is being read: what we wrote is newer. The second
/// round is a copy that history already holds.
#[test]
fn a_write_made_while_a_copy_is_read_stays_on_record() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use clipmonger_platform::types::{Affinity, PayloadMap, Result};
    struct Overwritten<'a>(&'a DaemonState);
    impl ClipboardTransfer for Overwritten<'_> {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            Ok(vec!["text/plain".into()])
        }
        fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            write(self.0, OURS, "x11");
            Ok(b"theirs".to_vec())
        }
        fn write(&self, _: &PayloadMap) -> Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
    }
    let (_dir, state) = fresh_state("written-during-capture");
    // History tells a re-offer by its fewer formats.
    for (mimes, stored) in [
        (&["text/plain", "text/html"][..], true),
        (&["text/plain"][..], false),
    ] {
        let event = CaptureEvent {
            offers: mimes
                .iter()
                .map(|mime| FormatOffer {
                    mime: (*mime).to_string(),
                    bytes_hint: None,
                })
                .collect(),
            sensitive: false,
            ..CaptureEvent::emptied()
        };
        let outcome = state.capture_event("x11", &event, &Overwritten(&state), |_| {});
        assert_eq!(outcome.unwrap(), stored);
        assert_eq!(offered(&state), OURS, "stored={stored}");
    }
    assert_eq!(history(&state).as_array().unwrap().len(), 1);
}

/// The extension's report of `value`, sent inline.
fn report_inline(state: &DaemonState, value: &str) {
    let reply = state
        .handle(
            "capture.report",
            &json!({
                "event": {"sensitive": false},
                "payloads": {"text/plain;charset=utf-8": crate::encode_thumbnail_png(value.as_bytes())},
            }),
        )
        .unwrap();
    assert_eq!(reply["accepted"], true);
}

#[test]
fn a_write_made_while_a_report_is_stored_stays_on_record() {
    let (_dir, state) = fresh_state("written-during-report");
    let state = std::sync::Arc::new(state);
    // The second round is a copy that history already holds.
    for round in 0..2 {
        let writer = std::sync::Arc::clone(&state);
        *state.capture_store_hook.lock().unwrap() =
            Some(Box::new(move || write(&writer, OURS, "gnome")));
        report_inline(&state, "theirs");
        assert!(state.capture_store_hook.lock().unwrap().is_none());
        assert_eq!(offered(&state), OURS, "round={round}");
        assert_eq!(history(&state).as_array().unwrap().len(), 1);
    }
    report_inline(&state, "theirs");
    assert_eq!(offered(&state), "theirs", "a later report wins");
}

#[test]
fn a_write_made_while_a_reports_blobs_upload_stays_on_record() {
    let put = |state: &DaemonState, mime: &str, seq: u64, eof: bool, part: &str| {
        state
            .handle(
                "blob.put",
                &json!({"clip": "upload", "mime": mime, "seq": seq, "eof": eof,
                    "data_b64": crate::encode_thumbnail_png(part.as_bytes())}),
            )
            .unwrap();
    };
    let report = |state: &DaemonState, mimes: &[&str]| {
        let offers: Vec<_> = mimes
            .iter()
            .map(|mime| json!({"mime": mime, "blob": true}))
            .collect();
        let reply = state
            .handle(
                "capture.report",
                &json!({"event": {"sensitive": false, "clip": "upload", "offers": offers},
                    "payloads": {}}),
            )
            .unwrap();
        assert_eq!(reply["accepted"], true);
    };
    let plain = "text/plain;charset=utf-8";

    // Between two chunks of one blob.
    let (_dir, state) = fresh_state("written-during-upload");
    put(&state, plain, 0, false, "the");
    write(&state, OURS, "gnome");
    put(&state, plain, 1, true, "irs");
    report(&state, &[plain]);
    assert_eq!(offered(&state), OURS);
    assert_eq!(history(&state).as_array().unwrap().len(), 1);

    // Between two blobs: the earlier one dates the copy.
    let (_dir, state) = fresh_state("written-between-uploads");
    put(&state, plain, 0, true, "theirs");
    write(&state, OURS, "gnome");
    put(&state, "text/html", 0, true, "<b>theirs</b>");
    report(&state, &[plain, "text/html"]);
    assert_eq!(offered(&state), OURS);

    // A write made before the upload is older than the copy.
    let (_dir, state) = fresh_state("written-before-upload");
    write(&state, OURS, "gnome");
    put(&state, plain, 0, true, "theirs");
    report(&state, &[plain]);
    assert_eq!(offered(&state), "theirs");
}
