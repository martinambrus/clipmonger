use super::*;
use clipmonger_platform::fakes::FakeTransfer;
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
use serde_json::json;

fn event(mime: &str, bytes: u64) -> CaptureEvent {
    CaptureEvent {
        ignored_app: false,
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
fn only_private_refusals_use_up_ignore_next_on_both_routes() {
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
            let preserved = reason != "private";
            assert_eq!(state.skip_next_armed(), preserved, "{report}: {reason}");
            assert_eq!(state.status_reply()["last_skip"]["reason"], reason);
            state.config.lock().unwrap().monitor.format_limits.clear();
            state.config.lock().unwrap().privacy.ignore_patterns.clear();
            assert_eq!(
                state.ingest_capture(
                    "test",
                    false,
                    &[("text/plain".into(), b"next ordinary copy".to_vec())]
                ),
                !preserved,
                "{report}: {reason}"
            );
            assert!(!state.skip_next_armed());
        }
    }
}

#[test]
fn oversize_recopies_bump_the_existing_stub_across_restart() {
    let (dir, state) = tests::fresh_state("t21-stub-dedupe");
    let entries = [OversizeEntry {
        mime: "image/png".into(),
        bytes_hint: Some(100),
    }];
    state.config.lock().unwrap().monitor.max_bytes = 8;
    let first = state
        .ingest_oversize_id("x11", &entries, 100, || Ok(42), true)
        .unwrap();
    let IngestOutcome::Stored(first) = first else {
        panic!("expected stub")
    };
    let cfg = state.config.lock().unwrap().clone();
    drop(state);
    let state = DaemonState::with_config(Store::open(&dir).unwrap(), cfg);
    let second = state
        .ingest_oversize_id("x11", &entries, 5000, || Ok(43), true)
        .unwrap();
    let IngestOutcome::Stored(second) = second else {
        panic!("expected recopy")
    };
    assert_eq!(first, second);
    let rows = state.handle("history.list", &json!({})).unwrap();
    assert_eq!(rows["clips"].as_array().unwrap().len(), 1);
    assert_eq!(rows["clips"][0]["last_used_ms"], 5000);
}

#[test]
fn oversize_report_retry_after_retention_failure_never_adds_a_second_stub() {
    let (dir, state) = tests::fresh_state("t21-stub-retry");
    assert!(state.ingest_capture(
        "test",
        false,
        &[("text/plain".into(), b"older row".to_vec())]
    ));
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.monitor.max_bytes = 8;
        cfg.history.max_items = 1;
    }
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_trim BEFORE DELETE ON clips BEGIN SELECT RAISE(FAIL, 'test retention failure'); END;").unwrap();
    let params = json!({"report_key":"lost-reply", "event": {"offers":[{"mime":"image/png","bytes_hint":100}]}});
    // The stub is stored whether or not the limits could be applied, so the
    // report is accepted, also when its reply was lost and it comes again.
    let accepted = || state.handle("capture.report", &params).unwrap()["accepted"] == true;
    let stubs = || -> i64 {
        db.query_row(
            "SELECT count(*) FROM clips WHERE bytes_total=0",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert!(accepted());
    assert!(accepted());
    assert_eq!(stubs(), 1);
    db.execute_batch("DROP TRIGGER refuse_trim").unwrap();
    assert!(accepted());
    assert_eq!(stubs(), 1);
}

#[test]
fn klipper_refill_after_rejected_read_guard_is_stored() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use clipmonger_platform::types::{Affinity, Error, PayloadMap, Result};
    use std::cell::Cell;

    struct GuardedTransfer {
        inner: FakeTransfer,
        reject: Cell<bool>,
        reads: Cell<usize>,
    }
    impl ClipboardTransfer for GuardedTransfer {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            self.inner.formats()
        }
        fn read(&self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            self.inner.read(mime, max_bytes)
        }
        fn write(&self, payload: &PayloadMap) -> Result<()> {
            self.inner.write(payload)
        }
        fn unchanged_indicator(&self) -> Option<String> {
            self.inner.unchanged_indicator()
        }
        fn capture_read_guard(&self, _: &CaptureEvent) -> Result<Option<String>> {
            if self.reject.replace(false) {
                Err(Error::CaptureChanged)
            } else {
                Ok(None)
            }
        }
    }

    let (_dir, state) = tests::fresh_state("klipper-after-rejected-guard");
    let payloads = vec![("text/plain".into(), b"only via klipper".to_vec())];
    let transfer = GuardedTransfer {
        inner: FakeTransfer::new(
            vec!["text/plain".into()],
            payloads.clone().into_iter().collect(),
            None,
        ),
        reject: Cell::new(true),
        reads: Cell::new(0),
    };
    let mut observed = event("text/plain", 16);
    observed.offers[0].bytes_hint = None;
    assert!(!state
        .capture_event("x11", &observed, &transfer, |_| {})
        .unwrap());
    assert_eq!(transfer.reads.get(), 0);
    assert_eq!(
        state.handle("history.list", &json!({})).unwrap()["clips"],
        json!([])
    );

    observed.offers.push(FormatOffer {
        mime: "x-os/application/x-kde-onlyReplaceEmpty".into(),
        bytes_hint: None,
    });
    assert!(state
        .capture_event("x11", &observed, &transfer, |_| {})
        .unwrap());
    assert_eq!(transfer.reads.get(), 1);
    let guard = state.store_read().unwrap();
    let store = guard.as_ref().unwrap();
    let clips = store.list_history(10, 0, false).unwrap();
    assert_eq!(clips.len(), 1);
    assert_eq!(store.get_clip(clips[0].id).unwrap().unwrap().1, payloads);
    drop(guard);
    assert!(!state
        .capture_event("x11", &observed, &transfer, |_| {})
        .unwrap());
    assert_eq!(transfer.reads.get(), 1);
}

#[test]
fn changing_x11_owner_or_timestamp_discards_multiformat_capture() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use clipmonger_platform::types::{Affinity, PayloadMap, Result};
    use std::cell::Cell;
    struct Changing {
        read: Cell<bool>,
        after: &'static str,
    }
    impl ClipboardTransfer for Changing {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn read(&self, mime: &str, _: u64) -> Result<Vec<u8>> {
            self.read.set(true);
            Ok(if mime == "text/plain" {
                b"copy A".to_vec()
            } else {
                b"<b>copy B</b>".to_vec()
            })
        }
        fn write(&self, _: &PayloadMap) -> Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
        fn capture_read_guard(&self, event: &CaptureEvent) -> Result<Option<String>> {
            self.capture_event_indicator(event)
                .map(Some)
                .ok_or(clipmonger_platform::types::Error::CaptureChanged)
        }
        fn capture_indicator(&self, _: CaptureOrigin) -> Option<String> {
            Some(
                if self.read.get() {
                    self.after
                } else {
                    "owner:10-ts:1"
                }
                .into(),
            )
        }
    }
    for after in ["owner:11-ts:1", "owner:10-ts:2"] {
        let (_dir, state) = tests::fresh_state(&format!("t21-sequence-{after}"));
        let transfer = Changing {
            read: Cell::new(false),
            after,
        };
        let mut observed = event("text/plain", 6);
        observed.selection_indicator = Some("owner:10-ts:1".into());
        observed.offers.push(FormatOffer {
            mime: "text/html".into(),
            bytes_hint: None,
        });
        assert!(!state
            .capture_event("x11", &observed, &transfer, |_| {})
            .unwrap());
        assert_eq!(
            state.handle("history.list", &json!({})).unwrap()["clips"],
            json!([])
        );
    }
}

#[test]
fn a_copy_that_cannot_be_checked_after_the_read_is_not_stored() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use clipmonger_platform::types::{Affinity, Error, PayloadMap, Result};
    struct Unverified;
    impl ClipboardTransfer for Unverified {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            Ok(vec!["text/plain".into()])
        }
        fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            Ok(b"replaced".to_vec())
        }
        fn write(&self, _: &PayloadMap) -> Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
        fn capture_read_guard(&self, _: &CaptureEvent) -> Result<Option<String>> {
            Ok(Some("owner:10-ts:1".into()))
        }
        fn capture_read_guard_after(&self, _: &CaptureEvent, _: &str) -> Result<Option<String>> {
            Err(Error::Unavailable("unverified".into()))
        }
    }
    let (_dir, state) = tests::fresh_state("unverified-after-read");
    assert!(!state
        .capture_event("x11", &event("text/plain", 8), &Unverified, |_| {})
        .unwrap());
    assert_eq!(
        state.handle("history.list", &json!({})).unwrap()["clips"],
        json!([])
    );
}

#[test]
fn a_copy_marked_as_a_password_once_read_is_not_stored() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use clipmonger_platform::types::{Affinity, PayloadMap, Result};
    struct Marked {
        text: &'static str,
        marked: bool,
    }
    impl ClipboardTransfer for Marked {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            Ok(vec!["text/plain".into()])
        }
        fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            Ok(self.text.into())
        }
        fn write(&self, _: &PayloadMap) -> Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
        fn capture_marked_secret(&self, _: &CaptureEvent) -> bool {
            self.marked
        }
    }
    let (_dir, state) = tests::fresh_state("marked-after-read");
    let capture = |text, marked, sensitive| {
        let mut observed = event("text/plain", 6);
        observed.sensitive = sensitive;
        state
            .capture_event("x11", &observed, &Marked { text, marked }, |_| {})
            .unwrap()
    };
    let history = || state.handle("history.list", &json!({})).unwrap()["clips"].clone();
    assert!(capture("normal", false, false));
    let before = history();
    assert!(!capture("secret", true, false));
    assert_eq!(history(), before);
    let refused = state.plain_paste_payloads().unwrap_err();
    assert!(
        refused.message.contains("the latest copy was not stored"),
        "{}",
        refused.message
    );
    // A copy reported as sensitive is refused, and counted, as before.
    assert!(!capture("secret", true, true));
    assert_eq!(state.status_reply()["last_skip"]["reason"], "private");
    assert_eq!(history(), before);
}

#[test]
fn retained_wayland_offer_rechecks_privacy_and_never_uses_live_reads() {
    use clipmonger_platform::traits::{CaptureSnapshot, ClipboardTransfer};
    use clipmonger_platform::types::{Affinity, PayloadMap, Result};
    struct Offered(bool);
    impl ClipboardTransfer for Offered {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            unreachable!()
        }
        fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            panic!("live selection read")
        }
        fn write(&self, _: &PayloadMap) -> Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
        fn capture_snapshot(&self, observed: &CaptureEvent) -> Result<Option<CaptureSnapshot>> {
            let mut observed = observed.clone();
            observed.sensitive = self.0;
            Ok(Some(CaptureSnapshot::new(observed, |mime, _| {
                Ok(if mime == "text/plain" {
                    b"copy A".to_vec()
                } else {
                    b"<b>copy A</b>".to_vec()
                })
            })))
        }
    }
    for (private, refill) in [(false, false), (true, false), (false, true)] {
        let (_dir, state) = tests::fresh_state(&format!("t21-retained-{private}-{refill}"));
        let mut observed = event("text/plain", 6);
        observed.offers.push(FormatOffer {
            mime: "text/html".into(),
            bytes_hint: None,
        });
        if refill {
            observed.offers.push(FormatOffer {
                mime: "application/x-kde-onlyReplaceEmpty".into(),
                bytes_hint: None,
            });
            state
                .last_capture_read
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        assert_eq!(
            state
                .capture_event("wayland", &observed, &Offered(private), |_| {})
                .unwrap(),
            !private
        );
        let rows = state.handle("history.list", &json!({})).unwrap();
        if private {
            assert_eq!(rows["clips"], json!([]));
        } else {
            assert_eq!(rows["clips"][0]["formats"].as_array().unwrap().len(), 2);
        }
    }
}

#[test]
fn large_target_lists_keep_prioritized_formats_and_ignore_long_names() {
    for count in [40, 300] {
        let (_dir, state) = tests::fresh_state(&format!("t21-many-targets-{count}"));
        let mut names: Vec<_> = (0..count)
            .map(|i| format!("application/x-extra-{i}"))
            .collect();
        names.splice(
            35..35,
            [
                format!("application/{}", "x".repeat(130)),
                "image/png".into(),
                "text/plain".into(),
            ],
        );
        state.config.lock().unwrap().monitor.formats = names.clone();
        let transfer = FakeTransfer::new(
            names.clone(),
            names
                .iter()
                .map(|mime| {
                    (
                        mime.clone(),
                        if mime == "image/png" {
                            b"\x89PNG\r\n\x1a\nimage".to_vec()
                        } else {
                            b"kept".to_vec()
                        },
                    )
                })
                .collect(),
            None,
        );
        let mut observed = event("text/plain", 4);
        observed.offers = names
            .into_iter()
            .map(|mime| FormatOffer {
                mime,
                bytes_hint: None,
            })
            .collect();
        assert!(state
            .capture_event("x11", &observed, &transfer, |_| {})
            .unwrap());
        let rows = state.handle("history.list", &json!({})).unwrap();
        let formats = rows["clips"][0]["formats"].as_array().unwrap();
        assert_eq!(formats.len(), 32);
        assert!(formats.contains(&json!("text/plain")));
        assert!(formats.contains(&json!("image/png")));
        assert_eq!(formats[0], "text/plain");
        assert_eq!(formats[1], "image/png");
        assert_eq!(formats[2], "application/x-extra-0");
        assert_eq!(formats[31], "application/x-extra-29");
        assert!(!formats
            .iter()
            .any(|mime| mime.as_str().unwrap().len() > 128));
    }
}

#[test]
fn windows_read_exclusion_uses_up_ignore_next_and_a_changed_clipboard_does_not() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use clipmonger_platform::types::{Affinity, Error, PayloadMap, Result};
    struct Rejected(bool);
    impl ClipboardTransfer for Rejected {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            Err(if self.0 {
                Error::CaptureExcluded
            } else {
                Error::CaptureChanged
            })
        }
        fn write(&self, _: &PayloadMap) -> Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
    }
    for excluded in [true, false] {
        let (_dir, state) = tests::fresh_state(&format!("t21-windows-read-policy-{excluded}"));
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut observed = event("text/plain", 6);
        observed.native_sequence = Some(42);
        assert!(!state
            .capture_event("windows", &observed, &Rejected(excluded), |_| {})
            .unwrap());
        assert_eq!(state.skip_next_armed(), !excluded);
        if excluded {
            assert_eq!(state.status_reply()["last_skip"]["reason"], "private");
        }
        assert_eq!(
            state
                .last_capture_read
                .load(std::sync::atomic::Ordering::SeqCst),
            excluded,
            "privacy refusals suppress refills; selection changes leave the copy unread"
        );
    }
}

#[test]
fn ordinary_capture_keeps_advertised_order_in_history_and_paste_payloads() {
    let (_dir, state) = tests::fresh_state("ordinary-format-order");
    let names = ["text/html", "text/rtf", "text/plain"];
    let transfer = FakeTransfer::new(
        names.iter().map(|mime| (*mime).into()).collect(),
        [
            ("text/html".into(), b"<b>hello</b>".to_vec()),
            ("text/rtf".into(), b"{\\rtf1 hello}".to_vec()),
            ("text/plain".into(), b"hello".to_vec()),
        ]
        .into_iter()
        .collect(),
        None,
    );
    let mut observed = event("text/plain", 5);
    observed.offers = names
        .iter()
        .map(|mime| FormatOffer {
            mime: (*mime).into(),
            bytes_hint: None,
        })
        .collect();
    assert!(state
        .capture_event("x11", &observed, &transfer, |_| {})
        .unwrap());
    let guard = state.store_read().unwrap();
    let store = guard.as_ref().unwrap();
    let clips = store.list_history(1, 0, false).unwrap();
    assert_eq!(clips[0].formats, names);
    let payloads = store.get_clip(clips[0].id).unwrap().unwrap().1;
    assert_eq!(
        payloads
            .iter()
            .map(|(mime, _)| mime.as_str())
            .collect::<Vec<_>>(),
        names
    );
}

#[test]
fn raw_offer_cap_is_applied_before_prioritization() {
    let mut observed = event("text/plain", 5);
    observed.offers = (0..256)
        .map(|i| FormatOffer {
            mime: format!("application/x-{i}"),
            bytes_hint: None,
        })
        .collect();
    observed.offers.push(FormatOffer {
        mime: "text/plain".into(),
        bytes_hint: None,
    });
    assert!(wanted_offers(&observed, &clipmonger_core::Config::default(), |_| true).is_empty());
}

#[test]
fn app_config_set_rejects_more_than_32_monitor_formats() {
    let (dir, state) = tests::fresh_state("monitor-formats-set-cap");
    *state.profile_dir.lock().unwrap() = dir.to_path_buf();
    let names = (0..33)
        .map(|i| format!("application/x-{i}"))
        .collect::<Vec<_>>();
    let before = state.config.lock().unwrap().monitor.formats.clone();
    let error = state
        .handle(
            "config.set",
            &json!({"key":"monitor.formats", "value":names}),
        )
        .unwrap_err();
    assert!(
        error
            .message
            .contains("monitor.formats accepts at most 32 formats"),
        "{error}"
    );
    assert_eq!(state.config.lock().unwrap().monitor.formats, before);
    assert!(!dir.join("config.toml").exists());
}

#[cfg(any(linux_wayland, linux_x11, macos_backend))]
#[test]
fn own_write_over_32_formats_suppresses_its_capped_capture() {
    let (_dir, state) = tests::fresh_state("many-format-own-write");
    let mut names = (0..40)
        .map(|i| format!("application/x-own-{i}"))
        .collect::<Vec<_>>();
    names.push("text/plain".into());
    state.config.lock().unwrap().monitor.formats = names.clone();
    let payloads = names
        .iter()
        .map(|mime| (mime.clone(), b"own copy".to_vec()))
        .collect::<Vec<_>>();
    let transfer = FakeTransfer::new(names.clone(), payloads.iter().cloned().collect(), None);
    let mut observed = event("text/plain", 8);
    observed.offers = names
        .into_iter()
        .map(|mime| FormatOffer {
            mime,
            bytes_hint: None,
        })
        .collect();
    state
        .self_write_with(&payloads, None, "x11", || Ok::<_, ()>(()))
        .unwrap();
    assert!(!state
        .capture_event("x11", &observed, &transfer, |_| {})
        .unwrap());
    assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
    assert_eq!(
        state.handle("history.list", &json!({})).unwrap()["clips"],
        json!([])
    );
    // Consuming that write must not hide a later real recopy.
    assert!(state
        .capture_event("x11", &observed, &transfer, |_| {})
        .unwrap());
}

#[test]
fn skipped_events_never_build_a_wayland_snapshot() {
    use clipmonger_platform::traits::{CaptureSnapshot, ClipboardTransfer};
    use clipmonger_platform::types::{Affinity, PayloadMap, Result};
    struct NoSnapshot(bool);
    impl ClipboardTransfer for NoSnapshot {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> Result<Vec<String>> {
            unreachable!()
        }
        fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            assert!(self.0, "skipped event was read");
            Err(clipmonger_platform::types::Error::Unavailable(
                "no sensitive text".into(),
            ))
        }
        fn write(&self, _: &PayloadMap) -> Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
        fn capture_snapshot(&self, _: &CaptureEvent) -> Result<Option<CaptureSnapshot>> {
            panic!("skipped event created a compositor connection");
        }
    }
    for reason in ["primary", "strict", "paused", "sensitive", "refill"] {
        let (_dir, state) = tests::fresh_state(&format!("early-snapshot-{reason}"));
        let mut observed = event("text/plain", 5);
        if reason == "primary" {
            observed.origin = CaptureOrigin::Primary;
            state.self_writes.lock().unwrap().begin_primary_window();
        } else if reason == "strict" {
            state.config.lock().unwrap().privacy.strict = true;
            observed.offers[0].mime = "image/png".into();
        } else if reason == "paused" {
            *state.monitoring_paused.lock().unwrap() = true;
        } else if reason == "sensitive" {
            observed.sensitive = true;
        } else {
            observed.offers.push(FormatOffer {
                mime: "application/x-kde-onlyReplaceEmpty".into(),
                bytes_hint: None,
            });
            state
                .last_capture_read
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        assert!(
            !state
                .capture_event(
                    "wayland",
                    &observed,
                    &NoSnapshot(reason == "sensitive"),
                    |_| {}
                )
                .unwrap(),
            "{reason}"
        );
    }
}

#[test]
fn exactly_32_wanted_formats_keep_the_advertised_order() {
    let mut names = (0..31)
        .map(|i| format!("application/x-{i}"))
        .collect::<Vec<_>>();
    names.push("text/plain".into());
    let mut cfg = clipmonger_core::Config::default();
    cfg.monitor.formats = names.clone();
    let mut observed = event("text/plain", 5);
    observed.offers = names
        .iter()
        .map(|mime| FormatOffer {
            mime: mime.clone(),
            bytes_hint: None,
        })
        .collect();
    assert_eq!(
        wanted_offers(&observed, &cfg, |_| true)
            .into_iter()
            .map(|entry| entry.mime)
            .collect::<Vec<_>>(),
        names
    );
}

struct LimitedWindowsTransfer;
impl clipmonger_platform::traits::ClipboardTransfer for LimitedWindowsTransfer {
    const AFFINITY: clipmonger_platform::types::Affinity =
        clipmonger_platform::types::Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        unreachable!()
    }
    fn read(&self, mime: &str, limit: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        assert!(["text/plain", "text/rtf"].contains(&mime));
        assert_eq!(limit, 4);
        Err(clipmonger_platform::types::Error::ReadLimit(
            "class cap".into(),
        ))
    }
    fn write(
        &self,
        _: &clipmonger_platform::types::PayloadMap,
    ) -> clipmonger_platform::types::Result<()> {
        unreachable!()
    }
    fn unchanged_indicator(&self) -> Option<String> {
        Some("42".into())
    }
}

#[test]
fn windows_text_and_rtf_all_limited_echo_preserves_status_and_sequence() {
    for (sequence, echo) in [(42, true), (43, false)] {
        let (_dir, state) = tests::fresh_state(&format!("windows-limited-echo-{sequence}"));
        {
            let mut cfg = state.config.lock().unwrap();
            cfg.monitor.format_limits.insert("text".into(), 4);
            cfg.monitor.format_limits.insert("rtf".into(), 4);
        }
        let payloads = [
            ("text/plain".into(), b"plain text".to_vec()),
            ("text/rtf".into(), vec![b'x'; 61]),
        ];
        let hash = limited_payload_identity(&payloads);
        {
            let mut registry = state.self_writes.lock().unwrap();
            let id = registry.register_pending(hash.clone(), state.self_write_now());
            registry.register_hash_alias(id, hash, limited_mime_identity(&payloads));
            registry.finalize_pending(id, "42".into());
        }
        state.note_skip("private");
        let before = state.status_reply()["last_skip"].clone();
        let mut observed = event("text/plain", 10);
        observed.native_sequence = Some(sequence);
        observed.offers = payloads
            .iter()
            .map(|(mime, _)| FormatOffer {
                mime: mime.clone(),
                bytes_hint: None,
            })
            .collect();
        assert!(!state
            .capture_event("windows", &observed, &LimitedWindowsTransfer, |_| {})
            .unwrap());
        assert_eq!(
            state.self_writes.lock().unwrap().suppressed_count(),
            u64::from(echo)
        );
        if echo {
            assert_eq!(state.status_reply()["last_skip"], before);
        } else {
            assert_eq!(state.status_reply()["last_skip"]["reason"], "format_limit");
        }
        let rows = state.handle("history.list", &json!({})).unwrap();
        assert_eq!(rows["clips"].as_array().unwrap().len(), 0);
    }
}

#[test]
fn wayland_read_deadline_discards_the_whole_copy_and_logs_once() {
    use clipmonger_platform::traits::ClipboardTransfer;
    use clipmonger_platform::types::{Affinity, Error, PayloadMap};
    struct StuckSource {
        good_text: bool,
        reads: std::cell::Cell<usize>,
    }
    impl ClipboardTransfer for StuckSource {
        const AFFINITY: Affinity = Affinity::Worker;
        fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
            unreachable!()
        }
        fn read(&self, mime: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            if self.good_text && mime == "text/plain" {
                Ok(b"complete text".to_vec())
            } else {
                Err(Error::Timeout(
                    "wayland clipboard read deadline exceeded".into(),
                ))
            }
        }
        fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
    }
    for good_text in [false, true] {
        let (_dir, state) = tests::fresh_state(&format!("wayland-deadline-{good_text}"));
        let transfer = StuckSource {
            good_text,
            reads: std::cell::Cell::new(0),
        };
        let mut observed = event("text/plain", 0);
        observed.offers = ["text/plain", "text/html", "text/rtf"]
            .into_iter()
            .map(|mime| FormatOffer {
                mime: mime.into(),
                bytes_hint: None,
            })
            .collect();
        let mut messages = Vec::new();
        assert!(!state
            .capture_event("wayland", &observed, &transfer, |message| messages
                .push(message.to_string()))
            .unwrap());
        assert_eq!(messages.len(), 1, "one failure message per copy");
        assert_eq!(transfer.reads.get(), if good_text { 2 } else { 1 });
        assert_eq!(
            state.handle("history.list", &json!({})).unwrap()["clips"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }
}

#[test]
fn klipper_refill_of_an_unreadable_private_copy_is_not_stored() {
    let (_dir, state) = tests::fresh_state("klipper-private-unread");
    state.note_capture_unread(false);
    let mut private = event("text/plain", 8);
    private.sensitive = true;
    let unreadable = FakeTransfer::new(vec![], std::collections::HashMap::default(), None);
    assert!(!state
        .capture_event("wayland", &private, &unreadable, |_| {})
        .unwrap());

    let mut refill = event("text/plain", 8);
    refill.offers.push(FormatOffer {
        mime: "application/x-kde-onlyReplaceEmpty".into(),
        bytes_hint: None,
    });
    let klipper = FakeTransfer::new(
        vec!["text/plain".into()],
        [("text/plain".into(), b"password".to_vec())]
            .into_iter()
            .collect(),
        None,
    );
    assert!(!state
        .capture_event("wayland", &refill, &klipper, |_| {})
        .unwrap());
    assert_eq!(
        state.handle("history.list", &json!({})).unwrap()["clips"],
        json!([])
    );
}

fn refuse_clip_inserts(dir: &std::path::Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_clip BEFORE INSERT ON clips BEGIN SELECT RAISE(FAIL, 'test store failure'); END;").unwrap();
    db
}

#[test]
fn klipper_refill_of_a_copy_that_failed_to_store_is_stored() {
    for oversize in [false, true] {
        let (dir, state) = tests::fresh_state(&format!("klipper-failed-store-{oversize}"));
        if oversize {
            state.config.lock().unwrap().monitor.max_bytes = 8;
        }
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            [("text/plain".into(), b"kept".to_vec())]
                .into_iter()
                .collect(),
            None,
        );
        let db = refuse_clip_inserts(&dir);
        let lost = event("text/plain", if oversize { 100 } else { 4 });
        assert!(state
            .capture_event("wayland", &lost, &transfer, |_| {})
            .is_err());
        db.execute_batch("DROP TRIGGER refuse_clip").unwrap();

        let mut refill = event("text/plain", 4);
        refill.offers.push(FormatOffer {
            mime: "application/x-kde-onlyReplaceEmpty".into(),
            bytes_hint: None,
        });
        assert!(
            state
                .capture_event("wayland", &refill, &transfer, |_| {})
                .unwrap(),
            "oversize={oversize}"
        );
    }
}

fn arm_ignore_next(state: &DaemonState) {
    state
        .handle("monitor.set", &json!({"skip_next": true}))
        .unwrap();
}

#[cfg(linux_wayland)]
fn text_copy(state: &DaemonState, origin: &str, mimes: &[&str], text: &str) -> bool {
    let payloads: Vec<_> = mimes
        .iter()
        .map(|mime| ((*mime).to_string(), text.as_bytes().to_vec()))
        .collect();
    state.ingest_capture(origin, false, &payloads)
}

#[test]
fn denylisted_program_report_uses_up_ignore_next_unless_initial() {
    let (_dir, state) = tests::fresh_state("ignore-next-app");
    state.config.lock().unwrap().privacy.denylist = vec!["keepassxc".into()];
    arm_ignore_next(&state);
    for initial in [true, false] {
        assert_eq!(
            state
                .handle(
                    "capture.report",
                    &json!({"event": {"source_app": "keepassxc", "initial": initial,
                        "offers": [{"mime": "text/plain"}]}})
                )
                .unwrap()["accepted"],
            false
        );
        assert_eq!(state.skip_next_armed(), initial);
    }
    assert_eq!(state.status_reply()["last_skip"]["reason"], "app");
}

/// Pins behaviour the refusal rule must not change.
#[test]
fn paused_and_script_refusals_leave_ignore_next_armed() {
    let (_dir, state) = tests::fresh_state("ignore-next-paused");
    arm_ignore_next(&state);
    state.config.lock().unwrap().privacy.strict = true;
    let entries = [OversizeEntry {
        mime: "image/png".into(),
        bytes_hint: Some(1),
    }];
    state
        .ingest_oversize_id("x11", &entries, 1, || Ok(1), false)
        .unwrap();
    assert!(state.skip_next_armed(), "a script add is not a copy");
    *state.monitoring_paused.lock().unwrap() = true;
    let mut private = event("text/plain", 6);
    private.sensitive = true;
    let transfer = FakeTransfer::new(vec![], std::collections::HashMap::default(), None);
    assert!(!state
        .capture_event("x11", &private, &transfer, |_| {})
        .unwrap());
    assert!(state.skip_next_armed(), "paused");
}

#[cfg(linux_wayland)]
#[test]
fn a_bridged_duplicate_does_not_use_up_ignore_next() {
    let (_dir, state) = tests::fresh_state("ignore-next-duplicate");
    assert!(text_copy(&state, "wayland", &["text/plain"], "first"));
    assert!(text_copy(&state, "wayland", &["text/plain"], "second"));
    arm_ignore_next(&state);
    assert!(!text_copy(&state, "gnome", &["text/plain"], "first"));
    assert!(state.skip_next_armed());
}

#[cfg(linux_wayland)]
#[test]
fn the_other_bridge_does_not_store_a_skipped_copy() {
    let plain: &[&str] = &["text/plain"];
    let richer: &[&str] = &["text/plain", "text/plain;charset=utf-8"];
    for (first, second, second_mimes) in [("wayland", "x11", plain), ("x11", "wayland", richer)] {
        let (_dir, state) = tests::fresh_state(&format!("ignore-next-bridge-{first}"));
        arm_ignore_next(&state);
        assert!(!text_copy(&state, first, plain, "secret note"));
        assert!(!state.skip_next_armed());
        assert!(!text_copy(&state, second, second_mimes, "secret note"));
        assert_eq!(
            state.handle("history.list", &json!({})).unwrap()["clips"],
            json!([]),
            "{first} then {second}"
        );
    }
}

#[test]
fn the_other_bridge_stores_a_copy_that_failed_to_store() {
    let (dir, state) = tests::fresh_state("bridge-after-failed-store");
    let payloads = [("text/plain".to_string(), b"retried".to_vec())];
    let db = refuse_clip_inserts(&dir);
    assert!(state
        .ingest_capture_checked("wayland", false, &payloads)
        .is_err());
    db.execute_batch("DROP TRIGGER refuse_clip").unwrap();
    assert!(state
        .ingest_capture_checked("x11", false, &payloads)
        .unwrap());
}

fn huge_entries(mime: &str, bytes: u64) -> [OversizeEntry; 1] {
    [OversizeEntry {
        mime: mime.into(),
        bytes_hint: Some(bytes),
    }]
}

fn report_oversize(
    state: &DaemonState,
    origin: &str,
    entries: &[OversizeEntry],
    at: i64,
) -> IngestOutcome {
    state
        .ingest_oversize_id(origin, entries, at, || Ok(42), true)
        .unwrap()
}

fn history_len(state: &DaemonState) -> usize {
    state.handle("history.list", &json!({})).unwrap()["clips"]
        .as_array()
        .unwrap()
        .len()
}

#[test]
fn the_other_bridge_does_not_store_a_stub_of_a_skipped_oversize_copy() {
    let (_dir, state) = tests::fresh_state("ignore-next-oversize-bridge");
    state.config.lock().unwrap().monitor.max_bytes = 8;
    arm_ignore_next(&state);
    let skipped = huge_entries("image/png", 100);
    assert!(matches!(
        report_oversize(&state, "x11", &skipped, 1_000),
        IngestOutcome::Skipped("skip_next")
    ));
    assert!(matches!(
        report_oversize(&state, "wayland", &skipped, 1_100),
        IngestOutcome::Skipped("duplicate monitor observation")
    ));
    assert_eq!(history_len(&state), 0);
    assert!(matches!(
        report_oversize(&state, "x11", &huge_entries("image/png", 200), 1_200),
        IngestOutcome::Stored(_)
    ));
    assert_eq!(history_len(&state), 1);
}

#[test]
fn an_already_stored_oversize_copy_does_not_use_up_ignore_next() {
    let (_dir, state) = tests::fresh_state("ignore-next-oversize-duplicate");
    state.config.lock().unwrap().monitor.max_bytes = 8;
    let copy = huge_entries("image/png", 100);
    assert!(matches!(
        report_oversize(&state, "x11", &copy, 1_000),
        IngestOutcome::Stored(_)
    ));
    arm_ignore_next(&state);
    assert!(matches!(
        report_oversize(&state, "wayland", &copy, 1_100),
        IngestOutcome::Skipped("duplicate monitor observation")
    ));
    assert!(state.skip_next_armed());
    assert_eq!(history_len(&state), 1);
}

fn selection_copy(state: &DaemonState, mime: &str, bytes: &[u8], hint: u64) {
    let mut selection = event(mime, hint);
    selection.origin = CaptureOrigin::Primary;
    let transfer = FakeTransfer::new(
        vec![mime.into()],
        std::collections::HashMap::from([(mime.to_string(), bytes.to_vec())]),
        None,
    );
    state
        .capture_event("x11", &selection, &transfer, |_| {})
        .unwrap();
}

#[test]
fn a_mouse_selection_does_not_replace_the_last_clipboard_copy() {
    for oversize in [false, true] {
        let (_dir, state) = tests::fresh_state(&format!("primary-last-capture-{oversize}"));
        {
            let mut cfg = state.config.lock().unwrap();
            cfg.monitor.capture_primary = true;
            cfg.monitor.max_bytes = 64;
        }
        let copy = [
            ("text/plain".to_string(), b"copied".to_vec()),
            ("text/html".to_string(), b"<b>copied</b>".to_vec()),
        ];
        assert!(state.ingest_capture("x11", false, &copy));
        if oversize {
            selection_copy(&state, "text/plain", b"", 100);
        } else {
            selection_copy(&state, "text/plain", b"selected", 8);
        }
        let before = state.handle("history.list", &json!({})).unwrap()["clips"].clone();
        assert_eq!(before.as_array().unwrap().len(), 2, "oversize={oversize}");
        // A keeper re-offers the text alone after the owner exits.
        assert!(
            !state.ingest_capture("x11", false, &copy[..1]),
            "oversize={oversize}"
        );
        assert_eq!(
            state.handle("history.list", &json!({})).unwrap()["clips"],
            before,
            "oversize={oversize}"
        );
    }
}

/// The extension refuses a denylisted program's copy itself and only says so.
#[test]
fn an_extension_refusal_of_an_ignored_app_is_noted_as_app() {
    for initial in [true, false] {
        let (dir, state) = tests::fresh_state(&format!("extension-app-{initial}"));
        let skips = || -> String {
            rusqlite::Connection::open(dir.join("clipstore.sqlite3"))
                .unwrap()
                .query_row("SELECT v FROM meta WHERE k='privacy_skips'", [], |row| {
                    row.get(0)
                })
                .unwrap_or_else(|_| "0".into())
        };
        arm_ignore_next(&state);
        let reply = state
            .handle(
                "capture.report",
                &json!({"token": "t1", "payloads": {},
                    "event": {"source_app": null, "sensitive": true, "refused": "app",
                        "offers": [], "initial": initial}}),
            )
            .unwrap();
        assert_eq!(reply["accepted"], false);
        assert_eq!(state.skip_next_armed(), initial);
        let status = state.status_reply();
        let noted = if initial { json!(null) } else { json!("app") };
        assert_eq!(status["last_skip"]["reason"], noted);
        assert_eq!(status["clear_refused"] == true, !initial);
        assert_eq!(skips(), if initial { "0" } else { "1" });
        // The extension read the program's name but the daemon's list has it.
        state.config.lock().unwrap().monitor.ignores = vec!["vault".into()];
        let reply = state
            .handle(
                "capture.report",
                &json!({"token": "t2", "payloads": {},
                    "event": {"source_app": "vault", "offers": [], "initial": initial}}),
            )
            .unwrap();
        assert_eq!(reply["accepted"], false);
        assert_eq!(skips(), if initial { "0" } else { "2" });
    }
}

/// The extension reads the setting from here, as it does the denylist.
#[test]
fn config_get_tells_the_extension_about_unlisted_copies() {
    let (_dir, state) = tests::fresh_state("config-unlisted");
    let reply = state.handle("config.get", &json!({})).unwrap();
    assert_eq!(reply["config"]["privacy"]["skip_unlisted_types"], false);
}
