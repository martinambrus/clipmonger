use super::*;
use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{
    Affinity, CaptureEvent, CaptureOrigin, Error, FormatOffer, PayloadMap,
};
use std::cell::{Cell, RefCell};

struct ProbeTransfer {
    image_reads: Cell<usize>,
    indicator_queries: Cell<usize>,
    changed: Cell<bool>,
    change_on: &'static str,
    failure: RefCell<Option<Error>>,
    missing_indicator: bool,
    /// A password takes the clipboard while the picture is read.
    marked_on_picture: bool,
}
impl ProbeTransfer {
    fn new(change_on: &'static str, failure: Option<Error>) -> Self {
        Self {
            image_reads: Cell::new(0),
            indicator_queries: Cell::new(0),
            changed: Cell::new(false),
            change_on,
            failure: RefCell::new(failure),
            missing_indicator: false,
            marked_on_picture: false,
        }
    }
}
impl ClipboardTransfer for ProbeTransfer {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(vec![])
    }
    fn read(&self, mime: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        if self.change_on == mime {
            self.changed.set(true);
        }
        if mime == "image/png" {
            self.image_reads.set(self.image_reads.get() + 1);
            if let Some(error) = self.failure.borrow_mut().take() {
                return Err(error);
            }
            Ok(PNG.to_vec())
        } else {
            Ok(b"slide".to_vec())
        }
    }
    fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        self.capture_indicator(CaptureOrigin::Clipboard)
    }
    fn capture_indicator(&self, selection: CaptureOrigin) -> Option<String> {
        self.indicator_queries.set(self.indicator_queries.get() + 1);
        (!self.missing_indicator)
            .then(|| format!("{selection:?}:owner:10-ts:{}", self.changed.get()))
    }
    fn capture_marked_secret(&self, _: &CaptureEvent) -> bool {
        self.marked_on_picture && self.image_reads.get() > 0
    }
}
fn probe_event() -> CaptureEvent {
    CaptureEvent {
        ignored_app: false,
        source_apps: vec!["soffice.bin".into()],
        native_sequence: None,
        initial: false,
        selection_indicator: Some("Clipboard:owner:10-ts:false".into()),
        offers: ["text/plain", "image/png", "x-os/Embed Source"]
            .map(|mime| FormatOffer {
                mime: mime.into(),
                bytes_hint: None,
            })
            .to_vec(),
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
    }
}

#[test]
fn office_split_initial_known_text_never_reads_picture_or_consumes_ignore_next() {
    for origin in ["x11", "windows"] {
        for armed in [false, true] {
            let (_dir, state) = tests::fresh_state("office-split-initial-known");
            configure(&state, &["soffice"]);
            assert!(matches!(
                state
                    .ingest_capture_id(
                        origin,
                        false,
                        &[("text/plain".into(), b"slide".to_vec())],
                        false
                    )
                    .unwrap(),
                IngestOutcome::Stored(_)
            ));
            let before = rows(&state);
            state
                .skip_next_copy
                .store(armed, std::sync::atomic::Ordering::SeqCst);
            let transfer = ProbeTransfer::new("", None);
            let mut event = probe_event();
            event.initial = true;
            assert!(!state
                .capture_event(origin, &event, &transfer, |_| {})
                .unwrap());
            assert_eq!(rows(&state), before, "{origin}: armed={armed}");
            assert_eq!(transfer.image_reads.get(), 0, "{origin}: armed={armed}");
            assert_eq!(
                transfer.indicator_queries.get(),
                0,
                "{origin}: armed={armed}"
            );
            assert_eq!(state.skip_next_armed(), armed, "{origin}");
        }
    }
}

#[test]
fn office_split_initial_oversize_picture_beside_known_text_keeps_ignore_next() {
    for origin in ["x11", "windows"] {
        let (_dir, state) = tests::fresh_state("office-split-initial-big-picture");
        configure(&state, &["soffice"]);
        state.config.lock().unwrap().monitor.max_bytes = 16;
        state
            .ingest_capture_id(
                origin,
                false,
                &[("text/plain".into(), b"slide".to_vec())],
                false,
            )
            .unwrap();
        let before = rows(&state);
        assert_eq!(before.len(), 1, "{origin}");
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let transfer = ProbeTransfer::new("", None);
        let mut event = probe_event();
        event.initial = true;
        event.offers[1].bytes_hint = Some(1000);
        assert!(!state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(rows(&state), before, "{origin}");
        assert_eq!(transfer.image_reads.get(), 0, "{origin}");
        assert!(state.skip_next_armed(), "{origin}");
    }
}

#[test]
fn office_split_initial_oversize_known_text_keeps_ignore_next() {
    for origin in ["x11", "windows"] {
        // Oversize by the owner's size hint, then only once the text is read.
        for (hint, max_bytes) in [(Some(1000), 16), (None, 4)] {
            let (_dir, state) = tests::fresh_state("office-split-initial-big-text");
            configure(&state, &["soffice"]);
            state.config.lock().unwrap().monitor.max_bytes = max_bytes;
            let transfer = ProbeTransfer::new("", None);
            let mut event = probe_event();
            event.offers[0].bytes_hint = hint;
            assert!(state
                .capture_event(origin, &event, &transfer, |_| {})
                .unwrap());
            let before = rows(&state);
            assert_eq!(before.len(), 1, "{origin}: {hint:?}");
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
            event.initial = true;
            assert!(!state
                .capture_event(origin, &event, &transfer, |_| {})
                .unwrap());
            assert_eq!(rows(&state), before, "{origin}: {hint:?}");
            assert_eq!(transfer.image_reads.get(), 0, "{origin}: {hint:?}");
            assert!(state.skip_next_armed(), "{origin}: {hint:?}");
        }
    }
}

#[test]
fn office_split_initial_new_text_stores_pair_and_repeat_preserves_ignore_next() {
    for origin in ["x11", "windows"] {
        let (_dir, state) = tests::fresh_state("office-split-initial-new");
        configure(&state, &["soffice"]);
        let transfer = ProbeTransfer::new("", None);
        let mut event = probe_event();
        event.initial = true;
        assert!(state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap());
        let before = rows(&state);
        assert_eq!(before.len(), 2, "{origin}");
        assert_eq!(before[0].formats, ["text/plain"]);
        assert_eq!(before[0].search_text, "slide");
        assert_eq!(before[1].formats, ["image/png"]);
        assert!(before[0].last_used_ms > before[1].last_used_ms);
        assert_eq!(transfer.image_reads.get(), 1);
        let queries = transfer.indicator_queries.get();
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(rows(&state), before);
        assert!(state.skip_next_armed(), "{origin}");
        assert_eq!(transfer.image_reads.get(), 1);
        assert_eq!(transfer.indicator_queries.get(), queries);
    }
}

#[test]
fn office_split_gates_rejected_text_never_reads_picture() {
    for gate in [
        "skip",
        "pattern",
        "sensitive-echo",
        "self-write",
        "short",
        "sensitive",
        "strict",
    ] {
        let (_dir, state) = tests::fresh_state(&format!("office-split-gate-{gate}"));
        configure(&state, &["soffice"]);
        let transfer = ProbeTransfer::new("", None);
        let mut event = probe_event();
        let text = vec![("text/plain".into(), b"slide".to_vec())];
        match gate {
            "skip" => state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst),
            "pattern" => {
                state.config.lock().unwrap().privacy.ignore_patterns = vec!["slide".into()];
            }
            "sensitive-echo" => state.remember_sensitive_selection(
                &transfer,
                clipmonger_platform::types::CaptureOrigin::Clipboard,
            ),
            "self-write" => state.self_writes.lock().unwrap().register(
                clipmonger_core::hash::content_hash(&text),
                None,
                state.self_write_now(),
            ),
            "short" => state.config.lock().unwrap().monitor.min_len = 20,
            "strict" => state.config.lock().unwrap().privacy.strict = true,
            _ => event.sensitive = true,
        }
        let origin = if gate == "short" { "windows" } else { "x11" };
        let accepted = state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap();
        assert_eq!(transfer.image_reads.get(), 0, "{gate}");
        assert_eq!(transfer.indicator_queries.get(), 0, "{gate}");
        assert_eq!(accepted, gate == "strict", "{gate}");
    }
}

#[test]
fn office_split_gates_changed_selection_discards_picture_keeps_text() {
    for change_on in ["text/plain", "image/png"] {
        let (_dir, state) = tests::fresh_state(&format!("office-split-changed-x11-{change_on}"));
        configure(&state, &["soffice"]);
        let transfer = ProbeTransfer::new(change_on, None);
        assert!(state
            .capture_event("x11", &probe_event(), &transfer, |_| {})
            .unwrap());
        let clips = rows(&state);
        assert_eq!(clips.len(), 1, "{change_on}");
        assert_eq!(clips[0].formats, ["text/plain"]);
        assert_eq!(clips[0].source_app.as_deref(), Some("soffice.bin"));
    }
}

#[test]
fn office_split_gates_skip_next_is_consumed_once() {
    let (_dir, state) = tests::fresh_state("office-split-skip-once");
    configure(&state, &["soffice"]);
    state
        .skip_next_copy
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let transfer = ProbeTransfer::new("", None);
    assert!(!state
        .capture_event("x11", &probe_event(), &transfer, |_| {})
        .unwrap());
    assert_eq!(transfer.image_reads.get(), 0);
    assert!(state
        .capture_event("x11", &probe_event(), &transfer, |_| {})
        .unwrap());
    assert_eq!(transfer.image_reads.get(), 1);
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn office_split_gates_pasted_text_and_picture_are_suppressed() {
    let (_dir, state) = tests::fresh_state("office-split-paste-echoes");
    configure(&state, &["soffice"]);
    let transfer = ProbeTransfer::new("", None);
    state
        .capture_event("x11", &probe_event(), &transfer, |_| {})
        .unwrap();
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    for clip in clips {
        let payloads = state
            .store
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .get_clip(clip.id)
            .unwrap()
            .unwrap()
            .1;
        state.self_writes.lock().unwrap().register(
            clipmonger_core::hash::content_hash(&payloads),
            None,
            state.self_write_now(),
        );
        let transfer = clipmonger_platform::fakes::FakeTransfer::new(
            vec![],
            payloads.clone().into_iter().collect(),
            None,
        );
        let mut event = probe_event();
        event.offers = payloads
            .iter()
            .map(|(mime, _)| FormatOffer {
                mime: mime.clone(),
                bytes_hint: None,
            })
            .collect();
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(rows(&state).len(), 2);
    }
    assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 2);
}

#[test]
fn office_split_gates_windows_read_policy_errors_discard_whole_capture() {
    for error in [Error::CaptureChanged, Error::CaptureExcluded] {
        let excluded = matches!(error, Error::CaptureExcluded);
        let (_dir, state) = tests::fresh_state("office-split-win-read-policy");
        configure(&state, &["soffice"]);
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let transfer = ProbeTransfer::new("", Some(error));
        let mut event = probe_event();
        event.native_sequence = Some(42);
        assert!(!state
            .capture_event("windows", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(rows(&state), Vec::new());
        assert_eq!(state.skip_next_armed(), !excluded);
    }
}

#[test]
fn office_split_gates_native_read_limit_and_oversize_never_stub() {
    for error in [
        None,
        Some(Error::ReadLimit("cap".into())),
        Some(Error::TooLarge("decoder".into())),
    ] {
        let (_dir, state) = tests::fresh_state("office-split-native-bounded");
        configure(&state, &["soffice"]);
        state.config.lock().unwrap().monitor.max_bytes = 16;
        let transfer = ProbeTransfer::new("", error);
        for _ in 0..2 {
            state
                .capture_event("x11", &probe_event(), &transfer, |_| {})
                .unwrap();
            let clips = rows(&state);
            assert_eq!(clips.len(), 1);
            assert_eq!(clips[0].formats, ["text/plain"]);
        }
    }
}

#[test]
fn office_split_nonmatching_source_never_queries_or_reads_picture() {
    let (_dir, state) = tests::fresh_state("office-split-unmatched-native-reads");
    configure(&state, &["unrelated"]);
    let transfer = ProbeTransfer::new("", None);
    state
        .capture_event("x11", &probe_event(), &transfer, |_| {})
        .unwrap();
    assert_eq!(transfer.image_reads.get(), 0);
    assert_eq!(transfer.indicator_queries.get(), 0);
    assert_eq!(rows(&state)[0].formats, ["text/plain"]);
}

#[test]
fn office_split_primary_is_never_split() {
    for origin in ["x11", "wayland"] {
        let (_dir, state) = tests::fresh_state("office-split-primary-selection");
        configure(&state, &["soffice"]);
        let mut event = probe_event();
        event.origin = CaptureOrigin::Primary;
        let transfer = ProbeTransfer::new("", None);
        assert!(state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(transfer.image_reads.get(), 0);
        assert_eq!(transfer.indicator_queries.get(), 0);
        let clips = rows(&state);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].formats, ["text/plain"]);
        assert_eq!(clips[0].search_text, "slide");
    }
}

#[test]
fn office_split_unknown_selection_drops_picture_and_logs_once() {
    if !runtime_log_child(concat!(
        module_path!(),
        "::office_split_unknown_selection_drops_picture_and_logs_once"
    )) {
        return;
    }
    let (dir, state) = tests::fresh_state("office-split-no-indicator");
    clipmonger_core::runtime_log::init_global(&dir, clipmonger_core::runtime_log::Role::Daemon)
        .unwrap();
    configure(&state, &["soffice"]);
    let mut transfer = ProbeTransfer::new("", None);
    transfer.missing_indicator = true;
    for copy in 0..3 {
        let accepted = state
            .capture_event("x11", &probe_event(), &transfer, |_| {})
            .unwrap();
        if copy == 0 {
            assert!(accepted);
        }
    }
    let clips = rows(&state);
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].formats, ["text/plain"]);
    let log = std::fs::read_to_string(dir.join("logs/daemon.log")).unwrap();
    let events: Vec<_> = log
        .lines()
        .filter(|line| line.contains("capture.office_picture_skipped"))
        .collect();
    assert_eq!(events.len(), 1, "{log}");
    assert!(
        events[0].contains("selection_unavailable_or_changed"),
        "{log}"
    );
    assert!(!log.contains("slide"), "{log}");
    for change_on in ["text/plain", "image/png"] {
        let (_other_dir, other) = tests::fresh_state("office-split-changed-log");
        configure(&other, &["soffice"]);
        let transfer = ProbeTransfer::new(change_on, None);
        assert!(other
            .capture_event("x11", &probe_event(), &transfer, |_| {})
            .unwrap());
    }
    let log = std::fs::read_to_string(dir.join("logs/daemon.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("capture.office_picture_skipped"))
            .count(),
        2,
        "{log}"
    );
    assert!(log.contains("selection_changed"), "{log}");
    assert!(!log.contains("slide"), "{log}");
}

#[test]
fn office_split_matching_selection_keeps_picture() {
    let (_dir, state) = tests::fresh_state("office-split-no-timestamp");
    configure(&state, &["soffice"]);
    let transfer = ProbeTransfer::new("", None);
    assert!(state
        .capture_event("x11", &probe_event(), &transfer, |_| {})
        .unwrap());
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[1].formats, ["image/png"]);
    assert_eq!(transfer.image_reads.get(), 1);
}

#[test]
fn office_split_password_taking_over_during_the_picture_read_drops_the_picture() {
    for origin in ["x11", "wayland", "windows", "macos"] {
        for marked in [true, false] {
            let (_dir, state) = tests::fresh_state("office-split-marked-picture");
            configure(&state, &["soffice"]);
            let mut transfer = ProbeTransfer::new("", None);
            transfer.marked_on_picture = marked;
            assert!(state
                .capture_event(origin, &probe_event(), &transfer, |_| {})
                .unwrap());
            assert_eq!(transfer.image_reads.get(), 1, "{origin}: marked={marked}");
            let formats: Vec<_> = rows(&state).into_iter().map(|clip| clip.formats).collect();
            let expected: &[&[&str]] = if marked {
                &[&["text/plain"]]
            } else {
                &[&["text/plain"], &["image/png"]]
            };
            assert_eq!(formats, expected, "{origin}: marked={marked}");
        }
    }
}

#[test]
fn office_split_a_copy_made_during_the_picture_read_drops_the_picture() {
    for origin in ["x11", "wayland", "macos"] {
        for change_on in ["image/png", ""] {
            let (_dir, state) = tests::fresh_state("office-split-changed-picture");
            configure(&state, &["soffice"]);
            let transfer = ProbeTransfer::new(change_on, None);
            assert!(state
                .capture_event(origin, &probe_event(), &transfer, |_| {})
                .unwrap());
            assert_eq!(transfer.image_reads.get(), 1, "{origin}: {change_on:?}");
            let kept = if change_on.is_empty() { 2 } else { 1 };
            assert_eq!(rows(&state).len(), kept, "{origin}: {change_on:?}");
        }
    }
}

#[test]
fn office_split_picture_read_does_not_hold_ingest_lock() {
    let (_dir, state) = tests::fresh_state("office-split-unlocked-read");
    let payloads = [("text/plain".into(), b"slide".to_vec())];
    let extras = CaptureExtras {
        deferred: Some(Box::new(|| {
            assert!(
                state.capture_ingest.try_lock().is_ok(),
                "transfer read held ingest lock"
            );
            Ok(OfficePicture::default())
        })),
        ..CaptureExtras::default()
    };
    state
        .ingest_capture_with("x11", false, &payloads, true, extras)
        .unwrap();
}

#[test]
fn office_split_panic_in_one_ingest_does_not_break_next() {
    let (_dir, state) = tests::fresh_state("office-split-poison-recovery");
    let payloads = [("text/plain".into(), b"slide".to_vec())];
    *state.capture_store_hook.lock().unwrap() = Some(Box::new(|| panic!("injected store panic")));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = state.ingest_capture_with("x11", false, &payloads, true, CaptureExtras::default());
    }));
    assert!(panic.is_err());
    assert!(
        state.capture_ingest.is_poisoned(),
        "panic inside store_capture_pair must poison the ingest lock"
    );
    let next = [("text/plain".into(), b"next copy".to_vec())];
    assert!(state.ingest_capture_checked("x11", false, &next).unwrap());
    assert_eq!(rows(&state).len(), 1);
}

#[test]
fn office_split_guard_uses_the_event_selection() {
    let (_dir, state) = tests::fresh_state("office-split-origin-guard");
    let mut event = probe_event();
    event.origin = CaptureOrigin::Primary;
    event.selection_indicator = Some("Primary:owner:10-ts:false".into());
    let transfer = ProbeTransfer::new("", None);
    let monitor = state.config.lock().unwrap().monitor.clone();
    let rendering = [OversizeEntry {
        mime: "image/png".into(),
        bytes_hint: None,
    }];
    let mut log = |_: &str| {};
    let mut extras =
        office_split::deferred_picture("x11", &event, &transfer, &monitor, &rendering, &mut log);
    let picture = extras.deferred.take().unwrap()().unwrap();
    assert_eq!(picture.payloads, [("image/png".into(), PNG.to_vec())]);
    assert_eq!(transfer.indicator_queries.get(), 2);
}

#[test]
fn office_split_rechecks_config_after_picture_read() {
    for change in ["strict", "format-limit", "max-bytes", "split-list"] {
        let (_dir, state) = tests::fresh_state("office-split-live-config");
        configure(&state, &["soffice"]);
        let payloads = [("text/plain".into(), b"slide".to_vec())];
        let extras = CaptureExtras {
            source_app: Some("soffice"),
            deferred: Some(Box::new(|| {
                let mut cfg = state.config.lock().unwrap();
                match change {
                    "strict" => cfg.privacy.strict = true,
                    "format-limit" => {
                        cfg.monitor.format_limits.insert("image".into(), 1);
                    }
                    "max-bytes" => cfg.monitor.max_bytes = 16,
                    _ => cfg.monitor.office_picture_split = vec!["unrelated".into()],
                }
                Ok(OfficePicture {
                    payloads: vec![("image/png".into(), PNG.to_vec())],
                })
            })),
            ..CaptureExtras::default()
        };
        state
            .ingest_capture_with("x11", false, &payloads, true, extras)
            .unwrap();
        let clips = rows(&state);
        assert_eq!(clips.len(), 1, "{change}");
        assert_eq!(clips[0].formats, ["text/plain"], "{change}");
    }
}

#[test]
fn office_split_live_program_check_uses_all_source_identities() {
    let (_dir, state) = tests::fresh_state("office-split-live-identities");
    configure(&state, &["soffice"]);
    let extras = CaptureExtras {
        source_app: Some("unrelated"),
        source_apps: vec!["unrelated", "soffice"],
        picture: OfficePicture {
            payloads: vec![("image/png".into(), PNG.to_vec())],
        },
        ..CaptureExtras::default()
    };
    state
        .ingest_capture_with(
            "x11",
            false,
            &[("text/plain".into(), b"slide".to_vec())],
            true,
            extras,
        )
        .unwrap();
    assert_eq!(rows(&state).len(), 2);
}

#[test]
fn wayland_office_picture_deadline_discards_the_whole_copy() {
    let (_dir, state) = tests::fresh_state("wayland-office-deadline");
    state.config.lock().unwrap().monitor.office_picture_split = vec!["soffice.bin".into()];
    let transfer = ProbeTransfer::new("", Some(Error::Timeout("stalled source".into())));
    let mut messages = Vec::new();
    assert!(!state
        .capture_event("wayland", &probe_event(), &transfer, |message| messages
            .push(message.to_string()))
        .unwrap());
    assert_eq!(messages.len(), 1);
    assert_eq!(transfer.image_reads.get(), 1);
    assert_eq!(
        state.handle("history.list", &json!({})).unwrap()["clips"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}
