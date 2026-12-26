//! `[[privacy.rules]]` on both capture routes.
use super::test_dir::TestDir;
use super::tests::fresh_state;
use super::*;
use clipmonger_platform::live::LiveSelection;
use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{Affinity, CaptureEvent, CaptureOrigin, FormatOffer, PayloadMap};
use serde_json::{json, Value};
use std::cell::RefCell;

pub(super) const TEXT: &str = "text/plain;charset=utf-8";
const REFILL: &str = "x-os/application/x-kde-onlyReplaceEmpty";

pub(super) fn state(name: &str, rules: Value) -> (TestDir, DaemonState) {
    let (dir, state) = fresh_state(&format!("rules-{name}"));
    set_rules(&state, rules);
    (dir, state)
}

pub(super) fn set_rules(state: &DaemonState, rules: Value) {
    state.config.lock().unwrap().privacy.rules = serde_json::from_value(rules).unwrap();
}

pub(super) fn store_nothing(app: &str) -> Value {
    json!([{"app": app, "store": false}])
}

/// A clipboard that records which formats were read.
#[derive(Default)]
pub(super) struct Board {
    data: Vec<(String, Vec<u8>)>,
    pub(super) reads: RefCell<Vec<String>>,
}

impl ClipboardTransfer for Board {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(self.data.iter().map(|(mime, _)| mime.clone()).collect())
    }
    fn read(&self, mime: &str, max: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        self.reads.borrow_mut().push(mime.to_string());
        let mut bytes = self
            .data
            .iter()
            .find(|(name, _)| name == mime)
            .map(|(_, bytes)| bytes.clone())
            .unwrap_or_default();
        bytes.truncate(usize::try_from(max).unwrap_or(usize::MAX));
        Ok(bytes)
    }
    fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

pub(super) fn event(apps: &[&str], formats: &[(&str, &[u8])]) -> CaptureEvent {
    CaptureEvent {
        ignored_app: false,
        source_apps: apps.iter().map(|app| (*app).to_string()).collect(),
        native_sequence: None,
        initial: false,
        selection_indicator: Some("owner-7".into()),
        offers: formats
            .iter()
            .map(|(mime, bytes)| FormatOffer {
                mime: (*mime).into(),
                bytes_hint: Some(bytes.len() as u64),
            })
            .collect(),
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
    }
}

pub(super) fn board(formats: &[(&str, &[u8])]) -> Board {
    Board {
        data: formats
            .iter()
            .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
            .collect(),
        reads: RefCell::default(),
    }
}

pub(super) fn capture(state: &DaemonState, event: &CaptureEvent, board: &Board) -> bool {
    state.capture_event("x11", event, board, |_| {}).unwrap()
}

/// A native copy from `apps`.
pub(super) fn copy(state: &DaemonState, apps: &[&str], formats: &[(&str, &[u8])]) -> bool {
    capture(state, &event(apps, formats), &board(formats))
}

pub(super) fn copy_text(state: &DaemonState, apps: &[&str], text: &str) -> bool {
    copy(state, apps, &[(TEXT, text.as_bytes())])
}

pub(super) fn gnome(apps: &[&str], formats: &[(&str, &[u8])]) -> Value {
    let payloads: serde_json::Map<String, Value> = formats
        .iter()
        .map(|(mime, bytes)| ((*mime).to_string(), json!(encode_thumbnail_png(bytes))))
        .collect();
    let offers: Vec<Value> = formats
        .iter()
        .map(|(mime, bytes)| json!({"mime": mime, "bytes_hint": bytes.len()}))
        .collect();
    json!({"token": "t1",
        "event": {"source_app": apps.first(), "source_apps": apps, "offers": offers},
        "payloads": payloads})
}

pub(super) fn report(state: &DaemonState, params: &Value) -> bool {
    state.handle("capture.report", params).unwrap()["accepted"]
        .as_bool()
        .unwrap()
}

pub(super) fn report_text(state: &DaemonState, apps: &[&str], text: &str) -> bool {
    report(state, &gnome(apps, &[(TEXT, text.as_bytes())]))
}

pub(super) fn rows(state: &DaemonState) -> Vec<clipmonger_core::model::Clip> {
    state
        .store
        .read()
        .unwrap()
        .as_ref()
        .unwrap()
        .list_history(20, 0, false)
        .unwrap()
}

pub(super) fn reason(state: &DaemonState) -> Value {
    state.status_reply()["last_skip"]["reason"].clone()
}

fn clear_offered(state: &DaemonState) -> bool {
    state.status_reply()["clear_refused"] == true
}

fn arm(state: &DaemonState) {
    state
        .skip_next_copy
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A registered native clipboard, so that a refusal can offer to empty it.
struct NoBoard;

impl clipmonger_platform::live::LiveClipboard for NoBoard {
    fn open(
        &self,
        _: std::time::Instant,
    ) -> clipmonger_platform::types::Result<Option<Box<dyn LiveSelection + '_>>> {
        Ok(None)
    }
}

#[test]
fn a_native_copy_from_a_store_nothing_program_is_refused() {
    for ruled in [true, false] {
        let rules = if ruled {
            store_nothing("vault")
        } else {
            json!([])
        };
        let (_dir, state) = state("native", rules);
        state.set_live_clipboard("x11", std::sync::Arc::new(NoBoard));
        let formats: &[(&str, &[u8])] = &[(TEXT, b"pw"), ("text/html", b"<b>pw</b>")];
        let board = board(formats);
        assert_eq!(capture(&state, &event(&["Vault"], formats), &board), !ruled);
        assert_eq!(rows(&state).len(), usize::from(!ruled));
        if ruled {
            assert_eq!(reason(&state), "rule");
            assert!(clear_offered(&state));
            // Only the text, for the hash that stops a re-offer.
            assert_eq!(*board.reads.borrow(), [TEXT]);
        }
    }
}

#[test]
fn a_reported_copy_from_a_store_nothing_program_is_refused() {
    for ruled in [true, false] {
        let rules = if ruled {
            store_nothing("vault")
        } else {
            json!([])
        };
        let (_dir, state) = state("gnome", rules);
        assert_eq!(report_text(&state, &["vault.desktop"], "pw"), !ruled);
        assert_eq!(rows(&state).len(), usize::from(!ruled));
        if ruled {
            assert_eq!(reason(&state), "rule");
            assert!(clear_offered(&state));
        }
    }
}

#[test]
fn a_keeper_offering_a_refused_text_again_is_not_stored() {
    for route in ["native", "gnome"] {
        let (_dir, state) = state(&format!("keeper-{route}"), store_nothing("vault"));
        if route == "native" {
            assert!(!copy_text(&state, &["vault"], "pw"));
            assert!(!copy_text(&state, &["keeper"], "pw"));
            assert!(copy_text(&state, &["keeper"], "other"));
        } else {
            assert!(!report_text(&state, &["vault"], "pw"));
            assert!(!report_text(&state, &["keeper"], "pw"));
            assert!(report_text(&state, &["keeper"], "other"));
        }
        assert_eq!(rows(&state).len(), 1, "{route}");
    }
}

#[test]
fn a_refused_text_uploaded_as_a_blob_is_remembered() {
    let (_dir, state) = state("blob", store_nothing("vault"));
    state
        .handle(
            "blob.put",
            &json!({"clip":"c1","mime":TEXT,"seq":0,"eof":true,"data_b64":encode_thumbnail_png(b"pw")}),
        )
        .unwrap();
    assert!(!report(
        &state,
        &json!({"event": {"clip": "c1", "source_app": "vault",
            "offers": [{"mime": TEXT, "blob": true}]}})
    ));
    assert_eq!(state.uploads().len(), 0);
    assert!(!report_text(&state, &["keeper"], "pw"));
}

#[test]
fn a_klipper_refill_of_a_refused_copy_is_not_stored() {
    let (_dir, state) = state("refill", store_nothing("vault"));
    assert!(!copy_text(&state, &["vault"], "pw"));
    let formats: &[(&str, &[u8])] = &[(TEXT, b"older"), (REFILL, b"")];
    assert!(!copy(&state, &["plasmashell"], formats));
    assert_eq!(rows(&state).len(), 0);
    assert_eq!(reason(&state), "rule");
}

#[test]
fn a_klipper_refill_of_a_stored_copy_is_not_judged_by_the_rules() {
    let (_dir, state) = state("refill-read", store_nothing("plasmashell"));
    assert!(copy_text(&state, &["editor"], "kept"));
    let formats: &[(&str, &[u8])] = &[(TEXT, b"kept"), (REFILL, b"")];
    assert!(!copy(&state, &["plasmashell"], formats));
    assert_eq!(reason(&state), Value::Null);
}

#[test]
fn only_a_rule_naming_the_program_uses_up_ignore_next() {
    for route in ["native", "gnome"] {
        for (app, armed) in [("vault", false), ("*", true)] {
            let (_dir, state) = state(&format!("next-{route}"), store_nothing(app));
            arm(&state);
            if route == "native" {
                assert!(!copy_text(&state, &["vault"], "pw"));
            } else {
                assert!(!report_text(&state, &["vault"], "pw"));
            }
            assert_eq!(reason(&state), "rule");
            assert_eq!(state.skip_next_armed(), armed, "{route} {app}");
        }
    }
}

#[test]
fn a_refused_oversize_copy_leaves_no_stub() {
    for ruled in [true, false] {
        let rules = if ruled {
            store_nothing("vault")
        } else {
            json!([])
        };
        let (_dir, state) = state("oversize", rules.clone());
        state.config.lock().unwrap().monitor.max_bytes = 4;
        copy(&state, &["vault"], &[("image/png", &[0; 64])]);
        assert_eq!(rows(&state).len(), usize::from(!ruled), "native");
        let (_dir, state) = self::state("oversize-gnome", rules);
        state.config.lock().unwrap().monitor.max_bytes = 4;
        report(
            &state,
            &json!({"event": {"source_app": "vault", "truncated": ["image/png"],
                "offers": [{"mime": "image/png", "bytes_hint": 64}]}}),
        );
        assert_eq!(rows(&state).len(), usize::from(!ruled), "gnome");
    }
}

#[test]
fn a_refused_selection_keeps_the_clipboard_note_and_secret() {
    let (_dir, state) = state("primary", store_nothing("vault"));
    let mut private = event(&["editor"], &[(TEXT, b"secret")]);
    private.sensitive = true;
    assert!(!capture(&state, &private, &board(&[(TEXT, b"secret")])));
    let mut selection = event(&["vault"], &[(TEXT, b"selected")]);
    selection.origin = CaptureOrigin::Primary;
    arm(&state);
    assert!(!capture(&state, &selection, &board(&[(TEXT, b"selected")])));
    assert_eq!(reason(&state), "private");
    assert!(state.skip_next_armed());
    state
        .skip_next_copy
        .store(false, std::sync::atomic::Ordering::SeqCst);
    for text in ["secret", "selected"] {
        assert!(!copy_text(&state, &["keeper"], text), "{text}");
    }
    assert_eq!(rows(&state).len(), 0);
}

#[test]
fn a_refused_copy_does_not_forget_an_earlier_secret() {
    let (_dir, state) = state("two-secrets", store_nothing("vault"));
    let mut private = event(&["editor"], &[(TEXT, b"secret")]);
    private.sensitive = true;
    assert!(!capture(&state, &private, &board(&[(TEXT, b"secret")])));
    assert!(!copy_text(&state, &["vault"], "ruled"));
    assert!(!copy_text(&state, &["keeper"], "secret"));
    assert!(!copy_text(&state, &["keeper"], "ruled"));
    assert_eq!(rows(&state).len(), 0);
}

#[cfg(linux_x11)]
#[test]
fn the_x11_mirror_of_a_wayland_session_is_dropped_before_the_rules() {
    let (_dir, mut state) = state("mirror", store_nothing("*"));
    state.x11_session = false;
    state.wayland_session = true;
    state
        .capture_routes_started
        .store(true, std::sync::atomic::Ordering::SeqCst);
    state.set_extension_connected(true);
    let board = board(&[(TEXT, b"mirrored")]);
    assert!(!capture(
        &state,
        &event(&[], &[(TEXT, b"mirrored")]),
        &board
    ));
    assert_eq!(reason(&state), Value::Null);
    assert_eq!(board.reads.borrow().len(), 0);
}

#[cfg(any(linux_x11, linux_wayland, macos_backend))] // no tracked writes elsewhere
#[test]
fn our_own_paste_into_a_refused_program_is_not_a_refusal() {
    let (_dir, state) = state("own-paste", store_nothing("vault"));
    let payloads = vec![(TEXT.to_string(), b"pasted".to_vec())];
    state
        .self_write_with(&payloads, None, "x11", || Ok::<(), ()>(()))
        .unwrap();
    assert!(!copy_text(&state, &["vault"], "pasted"));
    assert_eq!(reason(&state), Value::Null);
    assert!(copy_text(&state, &["editor"], "pasted"));
}

#[cfg(any(linux_x11, linux_wayland, macos_backend))] // no tracked writes elsewhere
#[test]
fn another_copy_while_our_write_is_pending_is_still_refused() {
    let (_dir, state) = state("pending", store_nothing("vault"));
    let payloads = vec![(TEXT.to_string(), b"pasted".to_vec())];
    state
        .self_write_with(&payloads, None, "x11", || Ok::<(), ()>(()))
        .unwrap();
    state.config.lock().unwrap().monitor.max_bytes = 4;
    copy(&state, &["vault"], &[("image/png", &[0; 64])]);
    assert_eq!(rows(&state).len(), 0);
    assert_eq!(reason(&state), "rule");
}

#[test]
fn rules_never_allow_what_something_else_refuses() {
    let allow = json!([{"app": "vault"}, {"app": "*"}]);
    let (_dir, state) = state("precedence", allow);
    let mut denied = event(&["vault"], &[(TEXT, b"one")]);
    denied.sensitive = true;
    denied.ignored_app = true;
    assert!(!capture(&state, &denied, &board(&[(TEXT, b"one")])));
    assert_eq!(reason(&state), "app");
    let mut private = event(&["vault"], &[(TEXT, b"two")]);
    private.sensitive = true;
    assert!(!capture(&state, &private, &board(&[(TEXT, b"two")])));
    assert_eq!(reason(&state), "private");
    state.config.lock().unwrap().privacy.denylist = vec!["vault".into()];
    assert!(!report_text(&state, &["vault"], "three"));
    assert_eq!(reason(&state), "app");
    state.config.lock().unwrap().privacy.ignore_patterns = vec!["four".into()];
    assert!(!copy_text(&state, &["editor"], "four"));
    assert_eq!(reason(&state), "pattern");
    state.config.lock().unwrap().privacy.strict = true;
    assert!(!copy(&state, &["editor"], &[("image/png", b"picture")]));
    assert_eq!(reason(&state), "strict");
    assert_eq!(rows(&state).len(), 0);
}

#[test]
fn command_line_add_is_not_subject_to_rules() {
    let (_dir, state) = state("cli", store_nothing("*"));
    assert!(!copy_text(&state, &["editor"], "added by hand"));
    state
        .handle(
            "blob.put",
            &json!({"clip":"u","mime":TEXT,"seq":0,"eof":true,"data_b64":encode_thumbnail_png(b"added by hand")}),
        )
        .unwrap();
    state
        .handle("history.add", &json!({"upload":"u","mime":TEXT,"bytes":13}))
        .unwrap();
    assert_eq!(rows(&state).len(), 1);
}

#[test]
fn a_program_pattern_applies_to_that_program_only() {
    let rules = json!([{"app": "editor", "ignore_patterns": ["token-[0-9]+"]}]);
    let (_dir, state) = state("patterns", rules);
    let html: &[(&str, &[u8])] = &[(TEXT, b"plain"), ("text/html", b"<b>token-1</b>")];
    assert!(!copy(&state, &["editor"], html));
    assert_eq!(reason(&state), "pattern");
    assert!(!report_text(&state, &["editor.desktop"], "token-2"));
    assert!(copy_text(&state, &["terminal"], "token-3"));
    assert!(report_text(&state, &["terminal"], "token-4"));
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn a_report_judges_each_window_on_its_own() {
    let rules = json!([{"app": "editor"}, {"app": "vault", "store": false}]);
    let (_dir, state) = state("windows", rules);
    let mut params = gnome(&["editor", "vault"], &[(TEXT, b"pw")]);
    params["event"]["source_windows"] = json!([["editor"], ["vault"]]);
    assert!(!report(&state, &params));
    assert_eq!(reason(&state), "rule");
    // Without the field every identity counts as one window's.
    let mut params = gnome(&["editor", "vault"], &[(TEXT, b"one window")]);
    assert!(report(&state, &params));
    // A malformed field never fails the report.
    for (n, windows) in [
        json!(3),
        json!([]),
        json!([7]),
        Value::Array(vec![json!([7]); 40]),
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("odd {n}");
        params = gnome(&["editor"], &[(TEXT, text.as_bytes())]);
        params["event"]["source_windows"] = windows;
        assert!(report(&state, &params), "{n}");
    }
}

/// Wayland names no content, so emptying a refused copy compares its text.
#[test]
fn a_wayland_copy_refused_for_every_program_can_be_cleared() {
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
        fn replace_if_unchanged(
            self: Box<Self>,
            _: clipmonger_platform::live::Replacement<'_>,
        ) -> clipmonger_platform::live::Replaced {
            clipmonger_platform::live::Replaced::Done
        }
    }
    struct Keeps(&'static str);
    impl clipmonger_platform::live::LiveClipboard for Keeps {
        fn open(
            &self,
            _: std::time::Instant,
        ) -> clipmonger_platform::types::Result<Option<Box<dyn LiveSelection + '_>>> {
            let formats: &[(&str, &[u8])] = &[(TEXT, self.0.as_bytes())];
            Ok(Some(Box::new(Held(event(&[], formats), board(formats)))))
        }
    }
    for (held, outcome) in [("pw", "emptied"), ("newer", "changed")] {
        let (_dir, state) = state("wayland-clear", store_nothing("*"));
        state.set_live_clipboard("wayland", std::sync::Arc::new(Keeps(held)));
        let formats: &[(&str, &[u8])] = &[(TEXT, b"pw")];
        assert!(!state
            .capture_event("wayland", &event(&[], formats), &board(formats), |_| {})
            .unwrap());
        assert!(clear_offered(&state));
        let reply = state.handle("clipboard.clear_refused", &json!({})).unwrap();
        assert_eq!(reply["clipboard"], outcome);
    }
}

#[test]
fn saving_another_setting_keeps_broken_rules_as_written() {
    let broken = json!([{"app": "vault", "store": "no", "note": [1]}, "text", {"app": 7}]);
    let (dir, state) = state("config-set", broken.clone());
    state.set_profile_dir(&dir);
    state
        .handle(
            "config.set",
            &json!({"key": "privacy.strict", "value": false}),
        )
        .unwrap();
    let saved = clipmonger_core::Config::load(&dir.join("config.toml")).unwrap();
    assert_eq!(serde_json::to_value(&saved.privacy.rules).unwrap(), broken);
    assert!(!copy_text(&state, &["vault"], "pw"));
    assert_eq!(reason(&state), "rule");
}

#[test]
fn a_text_refused_by_a_rule_pattern_stays_out_when_offered_again() {
    // A clipboard keeper offers the copy again and names no program.
    let rules = json!([{"app": "vault", "skip": ["html"], "ignore_patterns": ["tok-"]}]);
    let plain: &[(&str, &[u8])] = &[(TEXT, b"tok-123")];
    let in_html: &[(&str, &[u8])] = &[(TEXT, b"link"), ("text/html", b"<a href=tok-1>link</a>")];
    for (n, formats) in [plain, in_html].into_iter().enumerate() {
        for route in ["native", "gnome"] {
            let (_dir, state) = state(&format!("rule-keeper-{route}-{n}"), rules.clone());
            for apps in [&["vault"][..], &[]] {
                if route == "native" {
                    copy(&state, apps, formats);
                } else {
                    report(&state, &gnome(apps, formats));
                }
            }
            assert!(rows(&state).is_empty(), "{route} {n}");
        }
    }
}

#[test]
fn unreadable_source_windows_do_not_lift_a_rule() {
    let junk = [
        json!([[1]]),
        json!([[]]),
        json!([[null]]),
        json!([["a\u{1}"]]),
    ];
    for (n, windows) in junk.into_iter().enumerate() {
        let (_dir, state) = state(&format!("junk-windows-{n}"), store_nothing("vault"));
        let mut params = gnome(&["vault"], &[(TEXT, b"pw")]);
        params["event"]["source_windows"] = windows.clone();
        assert!(!report(&state, &params), "source_windows={windows}");
    }
}

#[test]
fn a_refused_text_over_the_keeper_limit_is_still_recognised() {
    let long = "x".repeat((1 << 20) + 1);
    let mut stored = Vec::new();
    for route in ["native", "gnome", "private"] {
        let (_dir, state) = state(&format!("long-{route}"), store_nothing("vault"));
        let again = match route {
            "gnome" => {
                assert!(!report_text(&state, &["vault"], &long));
                report_text(&state, &["keeper"], &long)
            }
            "native" => {
                assert!(!copy_text(&state, &["vault"], &long));
                copy_text(&state, &["keeper"], &long)
            }
            _ => {
                let formats: &[(&str, &[u8])] = &[(TEXT, long.as_bytes())];
                let mut private = event(&["editor"], formats);
                private.sensitive = true;
                assert!(!capture(&state, &private, &board(formats)));
                copy_text(&state, &["keeper"], &long)
            }
        };
        if again {
            stored.push(route);
        }
    }
    assert_eq!(stored, Vec::<&str>::new());
}

#[test]
fn a_refused_picture_does_not_forget_the_refused_text() {
    let picture: &[(&str, &[u8])] = &[("image/png", b"\x89PNG\r\n\x1a\n")];
    let mut stored = Vec::new();
    for route in ["native", "gnome", "private"] {
        let (_dir, state) = state(&format!("picture-{route}"), store_nothing("vault"));
        let again = match route {
            "gnome" => {
                assert!(!report_text(&state, &["vault"], "pw"));
                assert!(!report(&state, &gnome(&["vault"], picture)));
                report_text(&state, &["keeper"], "pw")
            }
            "native" => {
                assert!(!copy_text(&state, &["vault"], "pw"));
                assert!(!copy(&state, &["vault"], picture));
                copy_text(&state, &["keeper"], "pw")
            }
            _ => {
                for formats in [&[(TEXT, &b"pw"[..])][..], picture] {
                    let mut private = event(&["editor"], formats);
                    private.sensitive = true;
                    assert!(!capture(&state, &private, &board(formats)));
                }
                copy_text(&state, &["keeper"], "pw")
            }
        };
        if again {
            stored.push(route);
        }
    }
    assert_eq!(stored, Vec::<&str>::new());
}

/// GNOME: the offer to clear must name the latest report of the refused text,
/// not only the one that was first refused.
#[test]
fn a_refused_text_reported_again_offers_to_clear_it() {
    let (_dir, state) = state("offered-again", store_nothing("vault"));
    assert!(!report_text(&state, &["vault"], "pw"));
    assert!(report_text(&state, &["editor"], "other"));
    state.set_refused(None);
    assert!(!report_text(&state, &["keeper"], "pw"));
    assert!(clear_offered(&state));
}

#[cfg(any(linux_x11, linux_wayland, macos_backend))]
const NATIVE: &str = "x-os/text/_moz_htmlcontext";

#[cfg(any(linux_x11, linux_wayland, macos_backend))] // no tracked writes elsewhere
#[test]
fn our_own_write_of_a_native_format_is_recognised() {
    for (served, own) in [(&b"context"[..], true), (b"another", false)] {
        let (_dir, state) = state("own-native", json!([]));
        state
            .config
            .lock()
            .unwrap()
            .monitor
            .formats
            .push(NATIVE.into());
        let written = vec![
            (TEXT.to_string(), b"pasted".to_vec()),
            (NATIVE.to_string(), b"context".to_vec()),
        ];
        arm(&state);
        state
            .self_write_with(&written, None, "x11", || Ok::<(), ()>(()))
            .unwrap();
        assert!(!copy(
            &state,
            &["editor"],
            &[(TEXT, b"pasted"), (NATIVE, served)]
        ));
        // A copy with other native bytes is the user's, which Ignore next skips.
        assert_eq!(state.skip_next_armed(), own, "{own}");
    }
}

/// The clipboard still holds the stored copy when only a mouse selection was
/// refused.
#[test]
fn a_refused_selection_does_not_block_plain_paste() {
    let (_dir, state) = state("selection-plain-paste", store_nothing("vault"));
    assert!(copy_text(&state, &["editor"], "stored"));
    let formats: &[(&str, &[u8])] = &[(TEXT, b"selected")];
    let mut selection = event(&["vault"], formats);
    selection.origin = CaptureOrigin::Primary;
    assert!(!capture(&state, &selection, &board(formats)));
    assert_eq!(reason(&state), "rule");
    let payloads = state.plain_paste_payloads().expect("plain paste");
    assert_eq!(payloads[0].1, b"stored");
}

#[test]
fn fix3_unknown_macos_copy_ignores_named_rules_shadowed_by_wildcard() {
    let (_dir, state) = state(
        "unknown-shadowed-wildcard",
        json!([
            {"app": "*", "store": true},
            {"app": "secret.editor", "store": false, "skip": ["image"], "ignore_patterns": ["copy"]}
        ]),
    );
    assert_unknown_copy_ignores_shadowed_restrictions(&state);
}

#[test]
fn fix3_unknown_macos_copy_ignores_later_rules_for_the_same_program() {
    let (_dir, state) = state(
        "unknown-shadowed-named",
        json!([
            {"app": "Secret.Editor", "store": true},
            {"app": "secret.editor", "store": false, "skip": ["image"], "ignore_patterns": ["copy"]}
        ]),
    );
    assert_unknown_copy_ignores_shadowed_restrictions(&state);
}

fn assert_unknown_copy_ignores_shadowed_restrictions(state: &DaemonState) {
    let formats = [(TEXT, b"copy".as_slice()), ("image/png", b"png".as_slice())];
    let rules = state
        .native_rules("macos", &event(&[], &formats), &board(&formats))
        .unwrap()
        .expect("shadowed refusal must not apply");
    assert!(!rules.skips("image/png"));
    assert_eq!(rules.patterns.len(), 0);
    assert!(state
        .capture_event("macos", &event(&[], &formats), &board(&formats), |_| {})
        .unwrap());
    assert_eq!(rows(state).len(), 1);
}

#[test]
fn fix3_unknown_macos_copy_obeys_an_effective_named_refusal() {
    let (_dir, state) = state("unknown-effective-named", store_nothing("secret.editor"));
    let formats = [(TEXT, b"copy".as_slice())];
    assert!(!state
        .capture_event("macos", &event(&[], &formats), &board(&formats), |_| {})
        .unwrap());
    assert_eq!(rows(&state).len(), 0);
}

#[test]
fn fix2_late_unknown_macos_copy_combines_named_skips_and_patterns() {
    let (_dir, state) = state(
        "late-unknown-filters",
        json!([
            {"app": "first.editor", "skip": ["image"]},
            {"app": "second.editor", "skip": ["html"], "ignore_patterns": ["secret"]}
        ]),
    );
    let formats = [
        (TEXT, b"ordinary".as_slice()),
        ("image/png", b"png".as_slice()),
        ("text/html", b"html".as_slice()),
    ];
    let rules = state
        .native_rules("macos", &event(&[], &formats), &board(&formats))
        .unwrap()
        .unwrap();
    assert!(rules.skips("image/png"));
    assert!(rules.skips("text/html"));
    let secret = [(TEXT.to_string(), b"secret".to_vec())];
    assert!(state.ignored_by_rule_pattern(&rules.patterns, &secret));
    let formats = [(TEXT, b"secret".as_slice())];
    assert!(!state
        .capture_event("macos", &event(&[], &formats), &board(&formats), |_| {})
        .unwrap());
    assert_eq!(rows(&state).len(), 0);
    let formats = [
        (TEXT, b"ordinary".as_slice()),
        ("image/png", b"png".as_slice()),
        ("text/html", b"html".as_slice()),
    ];
    let board = board(&formats);
    assert!(state
        .capture_event("macos", &event(&[], &formats), &board, |_| {})
        .unwrap());
    assert_eq!(
        rows(&state)
            .into_iter()
            .map(|clip| clip.formats)
            .collect::<Vec<_>>(),
        [[TEXT]]
    );
    assert!(!board.reads.borrow().iter().any(|mime| mime == "image/png"));
}
