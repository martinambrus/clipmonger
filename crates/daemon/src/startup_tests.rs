use super::test_dir::TestDir;
use super::*;
use serde_json::json;

fn state(name: &str) -> (TestDir, DaemonState) {
    let path = std::env::temp_dir().join(format!("t11-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let store = Store::open(&path).unwrap();
    (TestDir(path), DaemonState::new(store))
}

fn seed(state: &DaemonState, count: usize) {
    let store = state.store_read().unwrap();
    for i in 0..count {
        let payloads = [(
            "text/plain".into(),
            format!("synthetic startup {i}").into_bytes(),
        )];
        assert!(matches!(
            store_payloads(
                store.as_ref().unwrap(),
                "gnome",
                false,
                &payloads,
                i64::try_from(i).unwrap() + 1
            )
            .0,
            StoreDecision::Stored(_)
        ));
    }
}

fn report(state: &DaemonState, initial: bool, encoded: &str) -> Value {
    state
        .handle(
            "capture.report",
            &json!({
                "event": {
                    "clip": new_id(), "origin": "Clipboard", "sensitive": false, "initial": initial,
                    "offers": [{"mime": "text/plain", "bytes_hint": 19}]
                },
                "payloads": {"text/plain": encoded}
            }),
        )
        .unwrap()
}

fn rows(state: &DaemonState) -> Value {
    state
        .handle("history.list", &json!({"limit": 500}))
        .unwrap()
}

#[test]
fn t11_initial_capture_matches_any_age_without_reordering() {
    for count in [2, 105] {
        let (_path, state) = state(&format!("any-age-{count}"));
        seed(&state, count);
        let before = rows(&state);
        assert_eq!(
            report(&state, true, "c3ludGhldGljIHN0YXJ0dXAgMA==")["accepted"],
            false
        );
        assert_eq!(
            rows(&state),
            before,
            "initial observation must preserve every row and timestamp"
        );
    }
}

struct OversizeTransfer(bool);
impl clipmonger_platform::traits::ClipboardTransfer for OversizeTransfer {
    const AFFINITY: clipmonger_platform::types::Affinity =
        clipmonger_platform::types::Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(vec!["text/plain".into()])
    }
    fn read(&self, _: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        if self.0 {
            Err(clipmonger_platform::types::Error::ReadLimit(
                "synthetic limit".into(),
            ))
        } else {
            Ok(vec![b'x'; 64])
        }
    }
    fn write(
        &self,
        _: &clipmonger_platform::types::PayloadMap,
    ) -> clipmonger_platform::types::Result<()> {
        unreachable!()
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

fn oversize_observation(state: &DaemonState, origin: &str, initial: bool, mode: u8) -> bool {
    use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
    let hint = (mode == 0).then_some(64);
    if origin == "gnome" {
        state
            .handle(
                "capture.report",
                &json!({"event": {
                    "clip": new_id(), "origin": "Clipboard", "sensitive": false,
                    "initial": initial, "truncated": ["text/plain"],
                    "offers": [{"mime": "text/plain", "bytes_hint": hint}]
                }}),
            )
            .unwrap()["accepted"]
            .as_bool()
            .unwrap()
    } else {
        state
            .capture_event(
                origin,
                &CaptureEvent {
                    ignored_app: false,
                    source_apps: Vec::new(),
                    native_sequence: None,
                    initial,
                    selection_indicator: None,
                    offers: vec![FormatOffer {
                        mime: "text/plain".into(),
                        bytes_hint: hint,
                    }],
                    origin: CaptureOrigin::Clipboard,
                    sensitive: false,
                },
                &OversizeTransfer(mode == 2),
                |_| {},
            )
            .unwrap()
    }
}

#[test]
fn fix1_oversize_startup_preserves_history_and_ignore_next_on_every_route() {
    for origin in ["x11", "wayland", "windows", "macos", "gnome"] {
        for mode in 0..3 {
            let (path, mut state) = state(&format!("oversize-{origin}-{mode}"));
            state.caps = CapsAggregator::for_desktop(false);
            state.config.lock().unwrap().monitor.max_bytes = 8;
            assert!(
                oversize_observation(&state, origin, true, mode),
                "new oversize startup content: {origin}/{mode}"
            );
            seed(&state, 105);
            let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
            conn.execute("UPDATE clips SET last_used_ms=0 WHERE bytes_total=0", [])
                .unwrap();
            let config = state.config.lock().unwrap().clone();
            drop(state);
            let mut state = DaemonState::with_config(Store::open(&path).unwrap(), config);
            state.caps = CapsAggregator::for_desktop(false);
            state.config.lock().unwrap().monitor.max_bytes = 16;
            let before = rows(&state);
            state
                .handle("monitor.set", &json!({"skip_next": true}))
                .unwrap();
            assert!(!oversize_observation(&state, origin, true, mode));
            assert!(
                state.skip_next_armed(),
                "known oversize startup consumes Ignore next: {origin}/{mode}"
            );
            assert_eq!(rows(&state), before);
            state
                .handle("monitor.set", &json!({"skip_next": false}))
                .unwrap();
            assert!(
                oversize_observation(&state, origin, false, mode),
                "later same-route oversize copies are stored"
            );
            assert_ne!(rows(&state), before);
        }
    }
}

#[test]
fn fix1_oversize_identity_uses_all_formats_and_ignores_order_and_limit() {
    let entries = [
        OversizeEntry {
            mime: "text/plain".into(),
            bytes_hint: Some(64),
        },
        OversizeEntry {
            mime: "image/png".into(),
            bytes_hint: None,
        },
    ];
    assert_eq!(
        oversize_identity(&entries),
        oversize_identity(&[entries[1].clone(), entries[0].clone()])
    );
    let (path, state) = state("legacy-stub");
    let store = state.store_read().unwrap();
    let store = store.as_ref().unwrap();
    let preview = stub_preview(&entries, 8, false, false);
    let id = store_stub(
        store,
        "gnome",
        &entries,
        8,
        1,
        clipmonger_core::entropy::random_u64,
        false,
        None,
    )
    .unwrap();
    // Profiles from 0.5.0 identify stubs by their bounded label.
    assert!(
        matches_startup_stub(store, &entries, 16).unwrap(),
        "new stub identities do not depend on the byte limit"
    );
    let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
    conn.execute(
        "UPDATE clips SET content_hash=?2 WHERE id=?1",
        rusqlite::params![id.to_string(), fnv_hex(preview.as_bytes())],
    )
    .unwrap();
    assert!(store
        .contains_stub(
            &oversize_identity(&entries),
            Some(&fnv_hex(preview.as_bytes())),
            &preview
        )
        .unwrap());
    let different = [OversizeEntry {
        mime: "text/plain".into(),
        bytes_hint: Some(65),
    }];
    let other_preview = stub_preview(&different, 8, false, false);
    assert!(!store
        .contains_stub(
            &oversize_identity(&different),
            Some(&fnv_hex(other_preview.as_bytes())),
            &other_preview
        )
        .unwrap());
}

#[test]
fn t11_initial_new_content_is_stored_and_later_recopies_bump() {
    let (_path, state) = state("new-and-recopy");
    seed(&state, 2);
    assert_eq!(
        report(&state, true, "bmV3IHN5bnRoZXRpYyBjb250ZW50")["accepted"],
        true
    );
    let before = rows(&state);
    assert_eq!(
        report(&state, false, "c3ludGhldGljIHN0YXJ0dXAgMA==")["accepted"],
        true
    );
    assert_ne!(rows(&state), before);
}

#[cfg(linux_x11)]
fn x11_observation(state: &DaemonState) -> bool {
    use clipmonger_platform::{
        fakes::FakeTransfer,
        types::{CaptureEvent, CaptureOrigin, FormatOffer},
    };
    let transfer = FakeTransfer::new(
        vec!["text/plain".into()],
        [("text/plain".into(), b"synthetic route content".to_vec())]
            .into_iter()
            .collect(),
        None,
    );
    state
        .capture_event(
            "x11",
            &CaptureEvent {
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
                sensitive: false,
            },
            &transfer,
            |_| {},
        )
        .unwrap()
}

#[cfg(linux_x11)]
#[test]
fn t11_gnome_capture_is_suppressed_before_backend_registration() {
    let (_path, mut state) = state("gnome-gap");
    state.caps = CapsAggregator::for_desktop(true);
    state.wayland_session = true;
    state.x11_session = false;
    state.begin_capture_setup();
    assert!(
        !x11_observation(&state),
        "GNOME startup cannot depend on Wayland backend registration or extension Hello"
    );
    assert_eq!(rows(&state)["clips"].as_array().unwrap().len(), 0);
}

#[cfg(linux_x11)]
#[test]
fn t11_failed_wayland_monitor_keeps_gnome_capture_paused() {
    let (_path, mut state) = state("failed-wayland");
    state.caps = CapsAggregator::for_desktop(true);
    state.wayland_session = true;
    state.x11_session = false;
    state
        .capture_routes_started
        .store(true, std::sync::atomic::Ordering::SeqCst);
    state.register_backend(
        "wayland",
        clipmonger_backend_x11::caps::caps_for(false, false),
    );
    state.set_monitor_available("wayland", false);
    assert!(
        !x11_observation(&state),
        "GNOME without the extension must remain paused"
    );
}

fn observe_payloads(
    state: &DaemonState,
    origin: &str,
    initial: bool,
    sensitive: bool,
    payloads: &[(String, Vec<u8>)],
) -> bool {
    observe_payloads_with_hints(state, origin, initial, sensitive, payloads, false)
}

fn observe_payloads_with_hints(
    state: &DaemonState,
    origin: &str,
    initial: bool,
    sensitive: bool,
    payloads: &[(String, Vec<u8>)],
    hinted: bool,
) -> bool {
    use clipmonger_platform::{
        fakes::FakeTransfer,
        types::{CaptureEvent, CaptureOrigin, FormatOffer},
    };
    let transfer = FakeTransfer::new(
        payloads.iter().map(|(mime, _)| mime.clone()).collect(),
        payloads.iter().cloned().collect(),
        None,
    );
    state
        .capture_event(
            origin,
            &CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial,
                selection_indicator: None,
                offers: payloads
                    .iter()
                    .map(|(mime, bytes)| FormatOffer {
                        mime: mime.clone(),
                        bytes_hint: hinted.then_some(bytes.len() as u64),
                    })
                    .collect(),
                origin: CaptureOrigin::Clipboard,
                sensitive,
            },
            &transfer,
            |_| {},
        )
        .unwrap()
}

#[test]
fn t11_initial_native_routes_preserve_old_history_and_ignore_next() {
    for origin in ["x11", "wayland", "windows", "macos"] {
        let (_path, mut state) = state(&format!("native-{origin}"));
        state.caps = CapsAggregator::for_desktop(false);
        seed(&state, 105);
        let before = rows(&state);
        state
            .handle("monitor.set", &json!({"skip_next": true}))
            .unwrap();
        let payloads = [("text/plain".into(), b"synthetic startup 0".to_vec())];
        assert!(!observe_payloads(&state, origin, true, false, &payloads));
        assert_eq!(rows(&state), before);
        assert!(state.skip_next_armed(), "a startup no-op is not a new copy");
        let new_payloads = [("text/plain".into(), b"new synthetic clipboard".to_vec())];
        assert!(!observe_payloads(
            &state,
            origin,
            true,
            false,
            &new_payloads
        ));
        assert!(!state.skip_next_armed());
        assert_eq!(rows(&state)["clips"].as_array().unwrap().len(), 105);
        state
            .handle("monitor.set", &json!({"skip_next": true}))
            .unwrap();
        assert!(!observe_payloads(&state, origin, false, false, &payloads));
        assert!(!state.skip_next_armed());
        assert!(observe_payloads(&state, origin, false, false, &payloads));
        assert_ne!(rows(&state), before, "later user copies still bump history");
    }
}

#[test]
fn t11_startup_uses_canonical_normalization() {
    let (_path, state) = state("canonical-and-private");
    let original = [("text/plain".into(), b"synthetic\nnormalized".to_vec())];
    assert!(matches!(
        store_payloads(
            state.store_read().unwrap().as_ref().unwrap(),
            "gnome",
            false,
            &original,
            1
        )
        .0,
        StoreDecision::Stored(_)
    ));
    let before = rows(&state);
    let normalized = [("text/plain".into(), b"synthetic\r\nnormalized\0".to_vec())];
    assert!(!observe_payloads(
        &state,
        "wayland",
        true,
        false,
        &normalized
    ));
    assert_eq!(rows(&state), before);
}

#[cfg(linux_x11)]
#[test]
fn t11_gnome_stays_paused_across_extension_connections() {
    let (_path, mut state) = state("extension-connections");
    state.caps = CapsAggregator::for_desktop(true);
    state.wayland_session = true;
    state.x11_session = false;
    state.begin_capture_setup();
    for connected in [false, true, false, true] {
        state.set_extension_connected(connected);
        assert!(!x11_observation(&state));
        assert_eq!(rows(&state)["clips"], json!([]));
        if !connected {
            assert!(state.caps_snapshot()["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|note| note == "capture paused: the GNOME extension is off"));
        }
    }
}

#[cfg(linux_x11)]
#[test]
fn t11_real_x11_and_other_wayland_keep_the_registered_route_rule() {
    for (wayland, registered) in [(false, false), (false, true), (true, false), (true, true)] {
        let (_path, mut state) = state(&format!("route-{wayland}-{registered}"));
        state.caps = CapsAggregator::for_desktop(false);
        state.wayland_session = wayland;
        state.x11_session = !wayland;
        state.begin_capture_setup();
        if registered {
            state.register_backend(
                "wayland",
                clipmonger_backend_x11::caps::caps_for(false, false),
            );
            state.set_monitor_available("wayland", false);
        }
        assert_eq!(x11_observation(&state), !wayland || !registered);
        if wayland && !registered {
            state.set_extension_connected(true);
            assert!(!x11_observation(&state));
        }
    }
}

#[test]
fn t11_existing_duplicate_rows_survive_restart_unchanged() {
    let (path, state) = state("existing-duplicates");
    seed(&state, 105);
    let payloads = [("text/plain".into(), b"synthetic startup 0".to_vec())];
    assert!(matches!(
        store_payloads(
            state.store_read().unwrap().as_ref().unwrap(),
            "x11",
            false,
            &payloads,
            106
        )
        .0,
        StoreDecision::Stored(_)
    ));
    let before = rows(&state);
    assert_eq!(before["clips"].as_array().unwrap().len(), 106);
    drop(state);
    let state = DaemonState::new(Store::open(&path).unwrap());
    assert_eq!(
        rows(&state),
        before,
        "opening the store must not migrate duplicate rows"
    );
    assert!(!observe_payloads(&state, "wayland", true, false, &payloads));
    assert_eq!(
        rows(&state),
        before,
        "the startup read must preserve both duplicate rows"
    );
}
#[cfg(linux_x11)]
#[test]
fn t11_desktop_environment_alone_does_not_reserve_library_capture() {
    let (_path, mut state) = state("embedded-capture");
    state.caps = CapsAggregator::for_desktop(true);
    state.wayland_session = true;
    state.x11_session = false;
    assert!(x11_observation(&state));
}
#[test]
fn t11_initial_legacy_capture_matches_beyond_the_dedupe_window() {
    let (path, state) = state("legacy-startup");
    seed(&state, 105);
    let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
    assert_eq!(
        conn.execute(
            "UPDATE clips SET content_hash='0123456789abcdef' WHERE last_used_ms=1",
            []
        )
        .unwrap(),
        1
    );
    drop(conn);
    let before = rows(&state);
    assert_eq!(
        report(&state, true, "c3ludGhldGljIHN0YXJ0dXAgMA==")["accepted"],
        false
    );
    assert_eq!(
        rows(&state),
        before,
        "legacy identities must remain unchanged after startup matching"
    );
}

#[test]
fn fix1_incomplete_legacy_stub_labels_do_not_match_different_startup_metadata() {
    let (path, state) = state("incomplete-legacy-stub");
    let guard = state.store_read().unwrap();
    let store = guard.as_ref().unwrap();
    for long_mime in [false, true] {
        let entries = if long_mime {
            vec![OversizeEntry {
                mime: format!("application/x-{}", "a".repeat(180)),
                bytes_hint: Some(64),
            }]
        } else {
            ["text/plain", "text/html", "image/png", "text/uri-list"]
                .into_iter()
                .map(|mime| OversizeEntry {
                    mime: mime.into(),
                    bytes_hint: Some(64),
                })
                .collect()
        };
        let preview = stub_preview(&entries, 8, false, false);
        let id = store_stub(
            store,
            "gnome",
            &entries,
            8,
            1,
            clipmonger_core::entropy::random_u64,
            false,
            None,
        )
        .unwrap();
        assert!(
            matches_startup_stub(store, &entries, 8).unwrap(),
            "complete identities also match four-format and long-MIME stubs"
        );
        let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
        conn.execute(
            "UPDATE clips SET content_hash=?2 WHERE id=?1",
            rusqlite::params![id.to_string(), fnv_hex(preview.as_bytes())],
        )
        .unwrap();
        if !long_mime {
            assert!(
                !matches_startup_stub(store, &entries[..3], 8).unwrap(),
                "a three-format label cannot prove the old stub had no fourth format"
            );
        }
        let mut different = entries.clone();
        different.last_mut().unwrap().bytes_hint = Some(65);
        assert_eq!(
            stub_preview(&different, 8, false, false),
            preview,
            "legacy labels omit the distinguishing metadata"
        );
        assert!(
            !matches_startup_stub(store, &different, 8).unwrap(),
            "a distinct startup item must still be stored"
        );
    }
}

fn privacy_count(path: &std::path::Path) -> u64 {
    rusqlite::Connection::open(path.join("clipstore.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT COALESCE((SELECT v FROM meta WHERE k='privacy_skips'), '0')",
            [],
            |row| {
                let value: String = row.get(0)?;
                Ok(value.parse().unwrap())
            },
        )
        .unwrap()
}

#[test]
fn t15_initial_sensitive_preserves_ignore_next_and_privacy_status() {
    for origin in ["x11", "wayland", "windows", "macos", "gnome"] {
        let (path, mut state) = state(&format!("t15-sensitive-{origin}"));
        state.caps = CapsAggregator::for_desktop(false);
        state
            .handle("monitor.set", &json!({"skip_next": true}))
            .unwrap();
        state.note_skip("previous");
        let before = state.status_reply()["last_skip"].clone();
        for initial in [true, true, false] {
            if origin == "gnome" {
                assert_eq!(
                    state
                        .handle(
                            "capture.report",
                            &json!({
                                "event": {"sensitive": true, "initial": initial}
                            })
                        )
                        .unwrap()["accepted"],
                    false
                );
            } else {
                assert!(!observe_payloads(
                    &state,
                    origin,
                    initial,
                    true,
                    &[("text/plain".into(), b"synthetic private".to_vec())]
                ));
            }
            assert_eq!(state.skip_next_armed(), initial, "origin={origin}");
            assert_eq!(privacy_count(&path), u64::from(!initial), "origin={origin}");
            if initial {
                assert_eq!(state.status_reply()["last_skip"], before, "origin={origin}");
            } else {
                assert_eq!(state.status_reply()["last_skip"]["reason"], "private");
            }
            assert_eq!(rows(&state)["clips"], json!([]));
        }
    }
}

fn check_initial_policy_skips(policy: &str) {
    for origin in ["x11", "wayland", "windows", "macos", "gnome", "direct"] {
        let (path, mut state) = state(&format!("t15-policy-{origin}-{policy}"));
        state.caps = CapsAggregator::for_desktop(false);
        let (mime, bytes) = match policy {
            "blank" => ("text/plain", b" \t".as_slice()),
            "strict" | "strict-oversize" => ("image/png", b"\x89PNG\r\n\x1a\n".as_slice()),
            _ => ("text/plain", b"synthetic blocked".as_slice()),
        };
        {
            let mut cfg = state.config.lock().unwrap();
            match policy {
                "format" => {
                    cfg.monitor.format_limits.insert("text".into(), 1);
                }
                "pattern" => cfg.privacy.ignore_patterns = vec!["synthetic".into()],
                "strict" => cfg.privacy.strict = true,
                "strict-oversize" => {
                    cfg.privacy.strict = true;
                    cfg.monitor.max_bytes = 1;
                }
                "short" if origin == "windows" => cfg.monitor.min_len = 100,
                "short" => continue,
                _ => {}
            }
        }
        if origin == "direct" && policy.starts_with("strict") {
            continue;
        }
        state.note_skip("previous");
        let before = state.status_reply()["last_skip"].clone();
        for initial in [true, true, false] {
            let payloads = [(mime.into(), bytes.to_vec())];
            let accepted = if origin == "gnome" {
                let mut encoded = std::collections::BTreeMap::new();
                encoded.insert(mime, encode_thumbnail_png(bytes));
                state
                    .handle(
                        "capture.report",
                        &json!({"event": {
                        "clip": new_id(), "sensitive": false, "initial": initial,
                        "offers": [{"mime": mime, "bytes_hint": bytes.len()}]
                    }, "payloads": encoded}),
                    )
                    .unwrap()["accepted"]
                    .as_bool()
                    .unwrap()
            } else if origin == "direct" {
                matches!(
                    state
                        .ingest_capture_with(
                            "windows",
                            false,
                            &payloads,
                            true,
                            CaptureExtras {
                                initial,
                                ..CaptureExtras::default()
                            }
                        )
                        .unwrap(),
                    IngestOutcome::Stored(_)
                )
            } else {
                observe_payloads_with_hints(&state, origin, initial, false, &payloads, true)
            };
            assert!(!accepted, "{origin}/{policy}");
            if initial {
                assert_eq!(
                    state.status_reply()["last_skip"],
                    before,
                    "{origin}/{policy}"
                );
                assert_eq!(privacy_count(&path), 0, "{origin}/{policy}");
            } else {
                assert_ne!(
                    state.status_reply()["last_skip"],
                    before,
                    "{origin}/{policy}"
                );
                assert_eq!(
                    privacy_count(&path),
                    u64::from(policy == "pattern" || policy.starts_with("strict")),
                    "{origin}/{policy}"
                );
            }
        }
    }
}

#[test]
fn t15_initial_policy_blank() {
    check_initial_policy_skips("blank");
}

#[test]
fn t15_initial_policy_format() {
    check_initial_policy_skips("format");
}

#[test]
fn t15_initial_policy_pattern() {
    check_initial_policy_skips("pattern");
}

#[test]
fn t15_initial_policy_strict() {
    check_initial_policy_skips("strict");
}

#[test]
fn t15_initial_policy_strict_oversize() {
    check_initial_policy_skips("strict-oversize");
}

#[test]
fn t15_initial_policy_short() {
    check_initial_policy_skips("short");
}

#[test]
fn t24_initial_new_content_consumes_ignore_next() {
    for origin in ["x11", "wayland", "windows", "macos", "gnome"] {
        let (_path, mut state) = state(&format!("t15-new-ignore-{origin}"));
        state.caps = CapsAggregator::for_desktop(false);
        state
            .handle("monitor.set", &json!({"skip_next": true}))
            .unwrap();
        let payloads = [("text/plain".into(), b"synthetic new startup".to_vec())];
        let accepted = if origin == "gnome" {
            report(&state, true, &encode_thumbnail_png(&payloads[0].1))["accepted"]
                .as_bool()
                .unwrap()
        } else {
            observe_payloads(&state, origin, true, false, &payloads)
        };
        assert!(!accepted, "{origin}");
        assert!(!state.skip_next_armed(), "{origin}");
        state
            .handle("monitor.set", &json!({"skip_next": true}))
            .unwrap();
        state.config.lock().unwrap().monitor.max_bytes = 8;
        assert!(!oversize_observation(&state, origin, true, 0), "{origin}");
        assert!(!state.skip_next_armed(), "{origin}");
        state
            .handle("monitor.set", &json!({"skip_next": true}))
            .unwrap();
        assert!(!oversize_observation(&state, origin, true, 0), "{origin}");
        assert!(
            state.skip_next_armed(),
            "a skipped oversize startup copy is a no-op: {origin}"
        );
    }
}

#[test]
fn t15_deleted_startup_payloads_stay_deleted_but_recopies_are_stored() {
    let (path, state) = state("t15-deleted-canonical");
    seed(&state, 1);
    let id = rows(&state)["clips"][0]["id"].as_str().unwrap().to_string();
    state
        .handle("history.delete", &json!({"clip": id}))
        .unwrap();
    let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
    let retained: (i64, i64) = conn.query_row(
        "SELECT removed, (SELECT count(*) FROM clip_payloads WHERE clip_id=?1) FROM clips WHERE id=?1", [&id],
        |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!(
        retained,
        (1, 0),
        "deletion keeps the identity and drops the payload"
    );
    drop(conn);
    drop(state);
    let state = DaemonState::new(Store::open(&path).unwrap());
    for _ in 0..2 {
        assert_eq!(
            report(&state, true, "c3ludGhldGljIHN0YXJ0dXAgMA==")["accepted"],
            false
        );
        assert_eq!(rows(&state)["clips"], json!([]));
    }
    assert_eq!(
        report(&state, false, "c3ludGhldGljIHN0YXJ0dXAgMA==")["accepted"],
        true
    );
    assert_ne!(rows(&state)["clips"][0]["id"], id);
}

#[test]
fn t15_deleted_legacy_hash_does_not_match_startup_payloads() {
    let (path, state) = state("t15-deleted-legacy");
    seed(&state, 1);
    let id = rows(&state)["clips"][0]["id"].as_str().unwrap().to_string();
    state
        .handle("history.delete", &json!({"clip": id}))
        .unwrap();
    let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
    conn.execute(
        "UPDATE clips SET content_hash='0123456789abcdef' WHERE id=?1",
        [&id],
    )
    .unwrap();
    drop(conn);
    drop(state);
    let state = DaemonState::new(Store::open(&path).unwrap());
    // Only canonical hashes can match removed rows without scanning their payloads.
    assert_eq!(
        report(&state, true, "c3ludGhldGljIHN0YXJ0dXAgMA==")["accepted"],
        true
    );
    assert_ne!(rows(&state)["clips"][0]["id"], id);
}

#[test]
fn t15_deleted_startup_stub_stays_deleted_until_explicit_recopy() {
    let (path, state) = state("t15-deleted-stub");
    state.config.lock().unwrap().monitor.max_bytes = 8;
    assert!(oversize_observation(&state, "gnome", true, 0));
    let id = rows(&state)["clips"][0]["id"].as_str().unwrap().to_string();
    state
        .handle("history.delete", &json!({"clip": id}))
        .unwrap();
    let cfg = state.config.lock().unwrap().clone();
    drop(state);
    let state = DaemonState::with_config(Store::open(&path).unwrap(), cfg);
    assert!(!oversize_observation(&state, "gnome", true, 0));
    assert_eq!(rows(&state)["clips"], json!([]));
    assert!(oversize_observation(&state, "gnome", false, 0));
}

#[test]
fn t15_purged_content_has_no_startup_identity_to_match() {
    let (_path, state) = state("t15-purged");
    seed(&state, 1);
    let id = rows(&state)["clips"][0]["id"].as_str().unwrap().to_string();
    state
        .handle("history.delete", &json!({"clip": id}))
        .unwrap();
    state.handle("history.purge_removed", &json!({})).unwrap();
    assert_eq!(
        report(&state, true, "c3ludGhldGljIHN0YXJ0dXAgMA==")["accepted"],
        true
    );
}

#[test]
fn a_failed_purge_is_reported_like_a_failed_clear() {
    let (path, state) = state("purge-error");
    seed(&state, 1);
    let id = rows(&state)["clips"][0]["id"].as_str().unwrap().to_string();
    state
        .handle("history.delete", &json!({"clip": id}))
        .unwrap();
    let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER no_delete BEFORE DELETE ON clips BEGIN SELECT RAISE(ABORT,'refused'); END;",
    )
    .unwrap();
    let purge = state
        .handle("history.purge_removed", &json!({}))
        .unwrap_err();
    let clear = state.handle("history.clear", &json!({})).unwrap_err();
    assert_eq!(purge.code, clear.code);
    assert_eq!(purge.message, clear.message);
}

#[cfg(linux_x11)]
#[test]
fn t15_session_routes_agree_in_child() {
    let Ok(case) = std::env::var("CLIPMONGER_T15_SESSION_CASE") else {
        return;
    };
    let (_path, mut state) = state("t15-session-child");
    state.caps = CapsAggregator::for_desktop(false);
    state.register_backend(
        "wayland",
        clipmonger_backend_x11::caps::caps_for(false, false),
    );
    for started in [false, true] {
        if started {
            state.begin_capture_setup();
        }
        assert_eq!(
            state.xwayland_mirror("x11"),
            !x11_session(),
            "capture and paste disagree after capture setup={started}"
        );
    }
    println!("T15_SESSION_CASE_DONE {case}");
}

#[cfg(linux_x11)]
fn assert_session_child_ran(output: &std::process::Output, case: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "child failed: {stdout} {stderr}");
    assert!(
        stdout.contains("test result: ok. 1 passed;"),
        "child did not run its test: {stdout} {stderr}"
    );
    assert!(
        stdout.contains(&format!("T15_SESSION_CASE_DONE {case}\n")),
        "child did not finish its case {case}: {stdout} {stderr}"
    );
}

#[cfg(linux_x11)]
#[test]
#[should_panic(expected = "child did not run its test")]
fn t15_session_matrix_rejects_a_missing_child_test() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "startup_tests::nonexistent_session_child"])
        .output()
        .unwrap();
    assert_session_child_ran(&output, "1");
}

#[cfg(linux_x11)]
#[test]
#[should_panic(expected = "child did not finish its case")]
fn t15_session_matrix_rejects_a_missing_case_environment() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "startup_tests::t15_session_routes_agree_in_child",
            "--nocapture",
        ])
        .env_remove("CLIPMONGER_T15_SESSION_CASE")
        .output()
        .unwrap();
    assert_session_child_ran(&output, "1");
}

#[cfg(linux_x11)]
#[test]
#[should_panic(expected = "child did not finish its case")]
fn t15_session_matrix_rejects_a_different_case_marker() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "startup_tests::t15_session_routes_agree_in_child",
            "--nocapture",
        ])
        .env("CLIPMONGER_T15_SESSION_CASE", "different")
        .output()
        .unwrap();
    assert_session_child_ran(&output, "1");
}

#[cfg(linux_x11)]
#[test]
fn t15_session_routes_agree_for_display_environment_matrix() {
    for (case, display, wayland) in [
        ("neither", None, None),
        ("empty", Some(""), Some("")),
        ("x11", Some(":synthetic"), None),
        ("both", Some(":synthetic"), Some("wayland-synthetic")),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "startup_tests::t15_session_routes_agree_in_child",
                "--nocapture",
            ])
            .env("CLIPMONGER_T15_SESSION_CASE", case);
        for (name, value) in [("DISPLAY", display), ("WAYLAND_DISPLAY", wayland)] {
            if let Some(value) = value {
                child.env(name, value);
            } else {
                child.env_remove(name);
            }
        }
        let output = child.output().unwrap();
        assert_session_child_ran(&output, case);
    }
}

#[test]
fn t15_identityless_same_origin_oversize_reports_reuse_stub() {
    for origin in ["x11", "wayland", "windows", "macos", "gnome"] {
        for mode in 0..3 {
            let (_path, mut state) = state(&format!("t15-repeat-stub-{origin}-{mode}"));
            state.caps = CapsAggregator::for_desktop(false);
            state.config.lock().unwrap().monitor.max_bytes = 8;
            let observe = || {
                if origin == "gnome" {
                    state
                        .handle(
                            "capture.report",
                            &json!({"event": {
                                "clip": new_id(), "sensitive": false, "initial": false,
                                "truncated": ["text/plain"],
                                "offers": [{"mime": "text/plain", "bytes_hint": 64}]
                            }}),
                        )
                        .unwrap()["accepted"]
                        .as_bool()
                        .unwrap()
                } else {
                    oversize_observation(&state, origin, false, mode)
                }
            };
            assert!(observe());
            let before = rows(&state);
            assert!(observe(), "origin={origin}/{mode}");
            let after = rows(&state);
            assert_eq!(after["clips"][0]["id"], before["clips"][0]["id"]);
            assert!(
                after["clips"][0]["last_used_ms"].as_i64()
                    >= before["clips"][0]["last_used_ms"].as_i64()
            );
            assert_eq!(after["clips"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn t15_same_origin_oversize_copy_identifiers_reuse_the_metadata_stub() {
    use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
    for origin in ["windows", "macos", "x11"] {
        let (_path, mut state) = state(&format!("t15-stub-identity-{origin}"));
        state.caps = CapsAggregator::for_desktop(false);
        state.config.lock().unwrap().monitor.max_bytes = 8;
        for (copy, accepted) in [(1, true), (1, false), (2, true), (2, false)] {
            let actual = state
                .capture_event(
                    origin,
                    &CaptureEvent {
                        ignored_app: false,
                        source_apps: Vec::new(),
                        native_sequence: (origin != "x11").then_some(copy),
                        selection_indicator: (origin == "x11").then(|| format!("selection-{copy}")),
                        initial: false,
                        offers: vec![FormatOffer {
                            mime: "text/plain".into(),
                            bytes_hint: Some(64),
                        }],
                        origin: CaptureOrigin::Clipboard,
                        sensitive: false,
                    },
                    &OversizeTransfer(false),
                    |_| {},
                )
                .unwrap();
            assert_eq!(actual, accepted, "{origin}/{copy}");
        }
        assert_eq!(rows(&state)["clips"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn t15_same_origin_oversize_changed_metadata_or_mimes_writes_two_stubs() {
    for (case, mime, bytes) in [("metadata", "text/plain", 65), ("mimes", "text/html", 64)] {
        for origin in ["windows", "macos", "x11"] {
            let (_path, mut state) = state(&format!("t15-stub-{case}-{origin}"));
            state.caps = CapsAggregator::for_desktop(false);
            state.config.lock().unwrap().monitor.max_bytes = 8;
            assert!(identified_oversize_observation(
                &state,
                origin,
                Some(1),
                "text/plain",
                64
            ));
            assert!(
                identified_oversize_observation(&state, origin, Some(1), mime, bytes),
                "{case}/{origin}"
            );
            assert_eq!(
                rows(&state)["clips"].as_array().unwrap().len(),
                2,
                "{case}/{origin}"
            );
        }
    }
}

#[test]
fn t15_same_origin_oversize_mixed_identity_presence_reuses_stub() {
    for (case, first, second) in [("first", Some(1), None), ("second", None, Some(1))] {
        for origin in ["windows", "macos", "x11"] {
            let (_path, mut state) = state(&format!("t15-stub-mixed-{case}-{origin}"));
            state.caps = CapsAggregator::for_desktop(false);
            state.config.lock().unwrap().monitor.max_bytes = 8;
            assert!(identified_oversize_observation(
                &state,
                origin,
                first,
                "text/plain",
                64
            ));
            assert!(
                identified_oversize_observation(&state, origin, second, "text/plain", 64),
                "{case}/{origin}"
            );
            assert_eq!(
                rows(&state)["clips"].as_array().unwrap().len(),
                1,
                "{case}/{origin}"
            );
        }
    }
}

fn identified_oversize_observation(
    state: &DaemonState,
    origin: &str,
    copy: Option<u32>,
    mime: &str,
    bytes: u64,
) -> bool {
    use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
    state
        .capture_event(
            origin,
            &CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: if origin == "x11" { None } else { copy },
                selection_indicator: if origin == "x11" {
                    copy.map(|copy| format!("selection-{copy}"))
                } else {
                    None
                },
                initial: false,
                offers: vec![FormatOffer {
                    mime: mime.into(),
                    bytes_hint: Some(bytes),
                }],
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
            },
            &OversizeTransfer(false),
            |_| {},
        )
        .unwrap()
}

#[test]
fn t15_same_origin_oversize_after_normal_copy_is_new() {
    let (_path, state) = state("t15-stub-after-normal");
    state.config.lock().unwrap().monitor.max_bytes = 8;
    assert!(oversize_observation(&state, "windows", false, 0));
    assert!(observe_payloads(
        &state,
        "windows",
        false,
        false,
        &[("text/plain".into(), b"normal".to_vec())]
    ));
    assert!(oversize_observation(&state, "windows", false, 0));
    assert_eq!(rows(&state)["clips"].as_array().unwrap().len(), 2);
}

fn assert_read_exclusion_state(
    path: &std::path::Path,
    state: &DaemonState,
    initial: bool,
    before: &Value,
) {
    assert_eq!(state.skip_next_armed(), initial);
    assert_eq!(privacy_count(path), 1 + u64::from(!initial));
    if initial {
        assert_eq!(&state.status_reply()["last_skip"], before);
    } else {
        assert_eq!(state.status_reply()["last_skip"]["reason"], "private");
    }
    assert_eq!(rows(state)["clips"], json!([]));
}

#[test]
fn t15_read_time_excluded_deferred_preserves_initial_state() {
    for origin in ["x11", "wayland"] {
        for initial in [true, false] {
            let (path, mut state) = state(&format!("read-excluded-deferred-{origin}-{initial}"));
            state.caps = CapsAggregator::for_desktop(false);
            state
                .handle("monitor.set", &json!({"skip_next": initial}))
                .unwrap();
            state
                .with_store(|store| {
                    store
                        .record_privacy_skip()
                        .map_err(|e| IpcError::new(e.code(), e.to_string()))
                })
                .unwrap();
            state.note_skip("previous");
            let before = state.status_reply()["last_skip"].clone();
            let reads = std::cell::Cell::new(0);
            let outcome = state
                .ingest_capture_with(
                    origin,
                    false,
                    &[("text/plain".into(), b"safe text before exclusion".to_vec())],
                    true,
                    CaptureExtras {
                        initial,
                        deferred: Some(Box::new(|| {
                            reads.set(reads.get() + 1);
                            Err(clipmonger_platform::types::Error::CaptureExcluded)
                        })),
                        ..CaptureExtras::default()
                    },
                )
                .unwrap();
            assert!(matches!(outcome, IngestOutcome::Skipped("private")));
            assert_eq!(reads.get(), 1, "deferred read must run");
            assert_read_exclusion_state(&path, &state, initial, &before);
        }
    }
}

struct ExcludedReadTransfer(std::cell::Cell<usize>);
impl clipmonger_platform::traits::ClipboardTransfer for ExcludedReadTransfer {
    const AFFINITY: clipmonger_platform::types::Affinity =
        clipmonger_platform::types::Affinity::Worker;
    fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
        Ok(vec!["text/plain".into(), "text/html".into()])
    }
    fn read(&self, mime: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
        self.0.set(self.0.get() + 1);
        if mime == "text/plain" {
            Ok(b"safe text before exclusion".to_vec())
        } else {
            Err(clipmonger_platform::types::Error::CaptureExcluded)
        }
    }
    fn write(
        &self,
        _: &clipmonger_platform::types::PayloadMap,
    ) -> clipmonger_platform::types::Result<()> {
        unreachable!()
    }
    fn unchanged_indicator(&self) -> Option<String> {
        None
    }
}

#[test]
fn t15_read_time_excluded_windows_preserves_initial_state_and_discards_prior_reads() {
    use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
    for initial in [true, false] {
        for hinted in [false, true] {
            let (path, state) = state(&format!("read-excluded-windows-{initial}-{hinted}"));
            state
                .handle("monitor.set", &json!({"skip_next": initial}))
                .unwrap();
            state
                .with_store(|store| {
                    store
                        .record_privacy_skip()
                        .map_err(|e| IpcError::new(e.code(), e.to_string()))
                })
                .unwrap();
            state.note_skip("previous");
            let before = state.status_reply()["last_skip"].clone();
            let transfer = ExcludedReadTransfer(std::cell::Cell::new(0));
            let accepted = state
                .capture_event(
                    "windows",
                    &CaptureEvent {
                        ignored_app: false,
                        source_apps: Vec::new(),
                        native_sequence: Some(1),
                        selection_indicator: None,
                        initial,
                        sensitive: false,
                        origin: CaptureOrigin::Clipboard,
                        offers: ["text/plain", "text/html"]
                            .into_iter()
                            .map(|mime| FormatOffer {
                                mime: mime.into(),
                                bytes_hint: hinted.then_some(25),
                            })
                            .collect(),
                    },
                    &transfer,
                    |_| {},
                )
                .unwrap();
            assert!(!accepted);
            assert_eq!(
                transfer.0.get(),
                2,
                "exclusion follows a successful text read"
            );
            assert_read_exclusion_state(&path, &state, initial, &before);
        }
    }
}

#[test]
fn round1_oversize_skip_identity_expires_without_consuming_ignore_next() {
    let (_path, state) = state("round1-oversize-expiry");
    state.config.lock().unwrap().monitor.max_bytes = 8;
    state
        .handle("monitor.set", &json!({"skip_next": true}))
        .unwrap();
    assert!(!oversize_observation(&state, "gnome", true, 0));
    assert!(!state.skip_next_armed());
    state
        .handle("monitor.set", &json!({"skip_next": true}))
        .unwrap();
    assert!(!oversize_observation(&state, "gnome", true, 0));
    assert!(
        state.skip_next_armed(),
        "a live skipped identity consumes no copy"
    );
    state
        .capture_skips
        .lock()
        .unwrap()
        .forget_expired(std::time::Instant::now() + std::time::Duration::from_secs(3600));
    assert!(!oversize_observation(&state, "gnome", true, 0));
    assert!(
        !state.skip_next_armed(),
        "expired identity must consume the new skip"
    );
    state
        .capture_skips
        .lock()
        .unwrap()
        .forget_expired(std::time::Instant::now() + std::time::Duration::from_secs(3600));
    assert!(oversize_observation(&state, "gnome", true, 0));
}

/// Text, preview, search data and an external blob all carry a marker.
const T25_MARKERS: [&str; 2] = ["QzvDaemonHeadMk", "HmfDaemonTailMk"];

fn t25_store(state: &DaemonState, text: String, at: i64) -> String {
    let store = state.store_read().unwrap();
    let payloads = [("text/plain".into(), text.into_bytes())];
    let StoreDecision::Stored(id) =
        store_payloads(store.as_ref().unwrap(), "gnome", false, &payloads, at).0
    else {
        panic!("clip not stored")
    };
    id.to_string()
}

fn t25_victim(state: &DaemonState) -> String {
    let filler = ".".repeat(300 * 1024);
    let [head, tail] = T25_MARKERS;
    t25_store(state, format!("{head} {filler}{tail}"), 1_000)
}

fn t25_deleted(name: &str) -> (TestDir, DaemonState, String) {
    let (path, state) = state(name);
    let id = t25_victim(&state);
    assert_eq!(
        state
            .handle("history.delete", &json!({"clip": id}))
            .unwrap(),
        json!({"deleted": true, "clipboard": "unknown"})
    );
    (path, state, id)
}

fn t25_sql(path: &std::path::Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap()
}

fn t25_leftovers(path: &std::path::Path) -> Vec<String> {
    let mut files = vec![
        path.join("clipstore.sqlite3"),
        path.join("clipstore.sqlite3-wal"),
    ];
    let mut dirs = vec![path.join("blobs")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    let mut found = Vec::new();
    for file in files {
        let Ok(data) = std::fs::read(&file) else {
            assert!(!file.exists(), "unreadable {}", file.display());
            continue;
        };
        for marker in T25_MARKERS {
            let lower = marker.to_ascii_lowercase();
            if [marker, lower.as_str()]
                .iter()
                .any(|form| data.windows(form.len()).any(|w| w == form.as_bytes()))
            {
                let name = file.file_name().unwrap().to_string_lossy();
                found.push(format!("{marker} in {name}"));
            }
        }
    }
    found
}

#[test]
fn t25_get_of_a_deleted_clip_is_null() {
    let (path, state, id) = t25_deleted("t25-get");
    assert_eq!(
        state.handle("history.get", &json!({"clip": id})).unwrap(),
        json!({"clip": null})
    );
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn t25_paste_of_a_deleted_clip_is_unknown_and_delivers_nothing() {
    let (path, state, id) = t25_deleted("t25-paste");
    let mut delivered = false;
    let result = state.paste_execute_with(&json!({"clip": id}), |_, _| {
        delivered = true;
        Ok(json!({}))
    });
    assert!(!delivered, "a deleted clip reached delivery");
    let error = result.expect_err("paste of a deleted clip");
    assert!(error.message.contains("unknown clip"), "{}", error.message);
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn t25_permanent_from_a_deleted_clip_is_not_found() {
    let (path, state, id) = t25_deleted("t25-permanent");
    let error = state
        .handle(
            "permanent.from_clip",
            &json!({"clip": id, "group": "t25", "name": "gone"}),
        )
        .expect_err("permanent from a deleted clip");
    assert_eq!(error.code, "not_found", "{}", error.message);
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn t25_pin_of_a_deleted_clip_leaves_the_tombstone() {
    let (path, state, id) = t25_deleted("t25-pin");
    assert_eq!(
        state.handle("history.pin", &json!({"clip": id})).unwrap(),
        json!({"pinned": false})
    );
    let row: (i64, i64, i64, i64) = t25_sql(&path)
        .query_row(
            "SELECT removed, pinned, (SELECT count(*) FROM clips_fts WHERE clip_id=?1), \
             (SELECT count(*) FROM tombstones WHERE clip_id=?1) FROM clips WHERE id=?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (1, 0, 0, 1),
        "removed, pinned, search rows, tombstones"
    );
    assert_eq!(t25_leftovers(&path), Vec::<String>::new());
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn t25_second_delete_keeps_the_first_deletion_time() {
    let (path, state, id) = t25_deleted("t25-again");
    let conn = t25_sql(&path);
    assert_eq!(
        conn.execute(
            "UPDATE tombstones SET deleted_ms=12345 WHERE clip_id=?1",
            [&id]
        )
        .expect("tombstones table"),
        1
    );
    assert_eq!(
        state
            .handle("history.delete", &json!({"clip": id}))
            .unwrap(),
        json!({"deleted": true, "clipboard": "kept"})
    );
    let stamp: i64 = conn
        .query_row(
            "SELECT deleted_ms FROM tombstones WHERE clip_id=?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stamp, 12345);
    drop(conn);
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn t25_delete_under_a_live_search_cursor_erases_after_cancel() {
    let (path, state) = state("t25-cursor");
    let id = t25_victim(&state);
    for i in 0..4 {
        t25_store(&state, format!("other clip {i}"), 2_000 + i);
    }
    t25_sql(&path)
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_clips_compact_history \
             ON clips(removed, last_used_ms DESC, id DESC); \
             CREATE INDEX IF NOT EXISTS idx_compact_payload_clip ON clip_payloads(clip_id)",
        )
        .unwrap();
    let found = t25_leftovers(&path);
    for marker in T25_MARKERS {
        assert!(
            found.iter().any(|f| f.starts_with(marker)),
            "control: {marker} is on disk before the delete"
        );
    }
    let mut params = json!({
        "owner": 7, "generation": 9, "query": "",
        "byte_budget": 1, "candidate_budget": 1, "row_budget": 1
    });
    let first = state.handle("history.compact", &params).unwrap();
    assert_eq!(first["done"], false);
    let cursor = first["cursor"].clone();

    assert_eq!(
        state
            .handle("history.delete", &json!({"clip": id}))
            .unwrap(),
        json!({"deleted": true, "clipboard": "unknown"})
    );
    params["cursor"] = cursor.clone();
    params["byte_budget"] = json!(65536);
    let next = state
        .handle("history.compact", &params)
        .expect("the cursor survives a delete");
    assert_eq!(next["done"], false);
    assert_eq!(
        state
            .handle(
                "history.compact.cancel",
                &json!({"owner": 7, "generation": 10, "query": "", "cursor": cursor}),
            )
            .unwrap()["cancelled"],
        true
    );
    assert_eq!(t25_leftovers(&path), Vec::<String>::new());
    drop(state);
    std::fs::remove_dir_all(path).unwrap();
}
