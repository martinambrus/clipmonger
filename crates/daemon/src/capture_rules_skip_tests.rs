//! Formats a rule leaves out.
use super::capture_rules_tests::*;
use super::*;
use clipmonger_platform::live::{LiveSelection, Replaced, Replacement};
use clipmonger_platform::traits::ClipboardTransfer as _;
use clipmonger_platform::types::CaptureEvent;
use serde_json::{json, Value};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\0picture";
const HTML: &[u8] = b"<b>rich</b>";

fn skip(app: &str, classes: &[&str]) -> Value {
    json!([{"app": app, "skip": classes}])
}

fn formats(state: &DaemonState) -> Vec<Vec<String>> {
    rows(state).into_iter().map(|clip| clip.formats).collect()
}

#[test]
fn skipped_formats_are_not_read_without_patterns() {
    let all: &[(&str, &[u8])] = &[
        (TEXT, b"words"),
        ("text/html", HTML),
        ("text/rtf", b"{rtf}"),
        ("image/png", PNG),
        ("text/uri-list", b"file:///tmp/a\n"),
    ];
    let (_dir, state) = state("unread", skip("editor", &["html", "rtf", "image", "files"]));
    let board = board(all);
    assert!(capture(&state, &event(&["editor"], all), &board));
    assert_eq!(*board.reads.borrow(), [TEXT]);
    assert_eq!(formats(&state), [[TEXT]]);
}

#[test]
fn a_pattern_is_tested_on_a_skipped_format_before_it_is_dropped() {
    let all: &[(&str, &[u8])] = &[(TEXT, b"words"), ("text/html", HTML), ("image/png", PNG)];
    for per_program in [false, true] {
        let (_dir, state) = state("pattern", skip("editor", &["html", "image"]));
        if per_program {
            set_rules(
                &state,
                json!([{"app": "editor", "skip": ["html", "image"], "ignore_patterns": ["rich"]}]),
            );
        } else {
            state.config.lock().unwrap().privacy.ignore_patterns = vec!["rich".into()];
        }
        let board = board(all);
        assert!(!capture(&state, &event(&["editor"], all), &board));
        assert_eq!(reason(&state), "pattern");
        // A picture is never tested, so it stays unread.
        assert_eq!(*board.reads.borrow(), [TEXT, "text/html"]);
        assert!(!report(&state, &gnome(&["editor"], all)));
        assert_eq!(reason(&state), "pattern");
        assert_eq!(rows(&state).len(), 0);
    }
    let (_dir, state) = state("pattern-passed", skip("editor", &["html", "image"]));
    state.config.lock().unwrap().privacy.ignore_patterns = vec!["absent".into()];
    assert!(copy(&state, &["editor"], all));
    let other: &[(&str, &[u8])] = &[
        (TEXT, b"more words"),
        ("text/html", HTML),
        ("image/png", PNG),
    ];
    assert!(report(&state, &gnome(&["editor"], other)));
    assert_eq!(formats(&state), [[TEXT], [TEXT]]);
}

#[test]
fn a_copy_with_nothing_left_is_refused() {
    let only: &[(&str, &[u8])] = &[("text/html", HTML), ("image/png", PNG)];
    for route in ["native", "gnome"] {
        for (app, armed) in [("editor", false), ("*", true)] {
            for pattern in [false, true] {
                let (_dir, state) =
                    state(&format!("nothing-{route}"), skip(app, &["html", "image"]));
                if pattern {
                    state.config.lock().unwrap().privacy.ignore_patterns = vec!["absent".into()];
                }
                state
                    .skip_next_copy
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                if route == "native" {
                    assert!(!copy(&state, &["editor"], only));
                } else {
                    assert!(!report(&state, &gnome(&["editor"], only)));
                    assert_eq!(state.status_reply()["clear_refused"], true);
                }
                assert_eq!(reason(&state), "rule", "{route} {app} {pattern}");
                assert_eq!(state.skip_next_armed(), armed);
                assert_eq!(rows(&state).len(), 0);
            }
        }
    }
}

#[test]
fn a_skipped_format_makes_no_stub_and_meets_no_limit() {
    let all: &[(&str, &[u8])] = &[(TEXT, b"hi"), ("image/png", &[0; 64])];
    for route in ["native", "gnome"] {
        for limit in [false, true] {
            let (_dir, state) = state(&format!("stub-{route}"), skip("editor", &["image"]));
            {
                let mut cfg = state.config.lock().unwrap();
                if limit {
                    cfg.monitor.format_limits.insert("image".into(), 4);
                } else {
                    cfg.monitor.max_bytes = 4;
                }
            }
            let only = &all[1..];
            if route == "native" {
                assert!(copy(&state, &["editor"], all));
                assert!(!copy(&state, &["editor"], only));
            } else {
                // Over the size limit the extension only names the format.
                let mut params = gnome(&["editor"], all);
                if !limit {
                    params["payloads"]
                        .as_object_mut()
                        .unwrap()
                        .remove("image/png");
                    params["event"]["truncated"] = json!(["image/png"]);
                }
                assert!(report(&state, &params));
                let mut params = gnome(&["editor"], only);
                params["event"]["truncated"] = json!(["image/png"]);
                params["payloads"] = json!({});
                assert!(!report(&state, &params));
            }
            assert_eq!(formats(&state), [[TEXT]], "{route} {limit}");
            assert_eq!(reason(&state), "rule", "{route} {limit}");
        }
    }
}

#[cfg(any(linux_x11, linux_wayland, macos_backend))] // no tracked writes elsewhere
#[test]
fn our_own_paste_into_a_skipping_program_is_not_stored_again() {
    let pasted: &[(&str, &[u8])] = &[(TEXT, b"words"), ("image/png", PNG)];
    let (_dir, state) = state("skip-own", skip("editor", &["image"]));
    let payloads: Vec<(String, Vec<u8>)> = pasted
        .iter()
        .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
        .collect();
    state
        .self_write_with(&payloads, None, "x11", || Ok::<(), ()>(()))
        .unwrap();
    assert!(!copy(&state, &["editor"], pasted));
    assert_eq!(rows(&state).len(), 0);
    assert_eq!(reason(&state), Value::Null);
}

/// The clipboard as a removal finds it: no token, only content.
struct Held(CaptureEvent, Board);

impl LiveSelection for Held {
    fn event(&self) -> &CaptureEvent {
        &self.0
    }
    fn read(&mut self, mime: &str, max: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        self.1.read(mime, max)
    }
    fn recall(&mut self, _: &str) -> bool {
        false
    }
    fn replace_if_unchanged(self: Box<Self>, _: Replacement<'_>) -> Replaced {
        Replaced::Done
    }
}

struct Keeps(Vec<(&'static str, &'static [u8])>);

impl clipmonger_platform::live::LiveClipboard for Keeps {
    fn open(
        &self,
        _: std::time::Instant,
    ) -> clipmonger_platform::types::Result<Option<Box<dyn LiveSelection + '_>>> {
        Ok(Some(Box::new(Held(event(&[], &self.0), board(&self.0)))))
    }
}

#[test]
fn a_deleted_clip_leaves_a_clipboard_that_holds_skipped_formats() {
    let held: Vec<(&'static str, &'static [u8])> = vec![(TEXT, b"words"), ("text/html", HTML)];
    let (_dir, state) = state("live", skip("*", &["html"]));
    assert!(copy(&state, &[], &held));
    let id = rows(&state)[0].id.to_string();
    // As after a restart: nothing recorded at capture names the content.
    state.live.forget_known();
    state.set_live_clipboard("x11", std::sync::Arc::new(Keeps(held)));
    let reply = state
        .handle("history.delete", &json!({"clip": id}))
        .unwrap();
    assert_eq!(reply["clipboard"], "emptied");
}
