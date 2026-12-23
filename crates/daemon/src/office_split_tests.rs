use super::*;
use serde_json::json;

pub(super) const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\0rendering";

pub(super) fn report(app: Option<&str>, text: &[u8]) -> Value {
    json!({"event": {"source_app": app, "offers": [
        {"mime":"x-os/Embed Source"}, {"mime":"text/plain"},
        {"mime":"text/html"}, {"mime":"image/png"}
    ]}, "payloads": {
        "text/plain": encode_thumbnail_png(text),
        "text/html": encode_thumbnail_png(b"<b>slide</b>"),
        "image/png": encode_thumbnail_png(PNG)
    }})
}

pub(super) fn configure(state: &DaemonState, apps: &[&str]) {
    apply_config_key(
        &mut state.config.lock().unwrap(),
        "monitor.office_picture_split",
        &json!(apps),
    )
    .unwrap();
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

#[test]
fn office_split_report_stores_picture_first_text_last_and_source() {
    let (_dir, state) = tests::fresh_state("office-split-report");
    configure(&state, &["POWERPNT.desktop"]);
    assert_eq!(
        state
            .handle_capture(&report(Some("powerpnt"), b"slide"))
            .unwrap()["accepted"],
        true
    );
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
    assert_eq!(clips[0].search_text, "slide");
    assert_eq!(clips[1].formats, ["image/png"]);
    assert!(clips[0].last_used_ms > clips[1].last_used_ms);
    assert_eq!(clips[0].source_app.as_deref(), Some("powerpnt"));
    assert_eq!(clips[1].source_app.as_deref(), Some("powerpnt"));
    let store = state.store.read().unwrap();
    let (_, picture) = store
        .as_ref()
        .unwrap()
        .get_clip(clips[1].id)
        .unwrap()
        .unwrap();
    assert_eq!(picture, [("image/png".into(), PNG.to_vec())]);
}

#[test]
fn office_split_report_repeated_copy_dedupes_and_keeps_text_newest() {
    let (_dir, state) = tests::fresh_state("office-split-repeat");
    configure(&state, &["powerpnt"]);
    let copy = report(Some("powerpnt.desktop"), b"slide");
    state.handle_capture(&copy).unwrap();
    let first = rows(&state);
    assert_eq!(first.len(), 2);
    for _ in 0..3 {
        let store = state.store_read().unwrap();
        for clip in &first {
            store.as_ref().unwrap().bump_clip(clip.id, 123).unwrap();
        }
        drop(store);
        state.note_skip("app");
        // Model a later copy outside the clipboard bridge's merge window.
        #[cfg(linux_wayland)]
        {
            *state.merger.lock().unwrap() = clipmonger_backend_wayland::merge::Merger::new(2000);
        }
        assert_eq!(state.handle_capture(&copy).unwrap()["accepted"], true);
        let clips = rows(&state);
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].id, first[0].id);
        assert_eq!(clips[1].id, first[1].id);
        assert!(clips[0].last_used_ms > clips[1].last_used_ms);
        assert!(clips[1].last_used_ms > 123);
        assert!(state.last_skip.lock().unwrap().is_none());
    }
}

#[test]
fn office_split_report_nonmatching_or_unknown_program_keeps_existing_capture() {
    for app in [Some("winword"), None] {
        let (_dir, state) = tests::fresh_state("office-split-unmatched");
        configure(&state, &["powerpnt"]);
        state.handle_capture(&report(app, b"slide")).unwrap();
        let clips = rows(&state);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
    }
}

#[test]
fn office_split_report_default_is_off() {
    let (_dir, state) = tests::fresh_state("office-split-default");
    state
        .handle_capture(&report(Some("powerpnt"), b"slide"))
        .unwrap();
    let clips = rows(&state);
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
}

#[test]
fn office_split_report_blank_text_has_one_picture_capture() {
    let (_dir, state) = tests::fresh_state("office-split-blank");
    configure(&state, &["powerpnt"]);
    state
        .handle_capture(&report(Some("powerpnt"), b" \r\n"))
        .unwrap();
    let clips = rows(&state);
    assert_eq!(clips.len(), 1);
    assert!(clips[0].formats.contains(&"image/png".into()));
}

#[test]
fn office_split_report_image_class_limit_does_not_block_text() {
    let (_dir, state) = tests::fresh_state("office-split-image-limit");
    configure(&state, &["powerpnt"]);
    state
        .config
        .lock()
        .unwrap()
        .monitor
        .format_limits
        .insert("image".into(), 1);
    state
        .handle_capture(&report(Some("powerpnt"), b"slide"))
        .unwrap();
    let clips = rows(&state);
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
}

#[test]
fn office_split_report_oversize_picture_drops_without_losing_text() {
    let (_dir, state) = tests::fresh_state("office-split-oversize");
    configure(&state, &["powerpnt"]);
    state.config.lock().unwrap().monitor.max_bytes = 16;
    let mut copy = report(Some("powerpnt"), b"slide");
    copy["event"]["offers"][3]["bytes_hint"] = json!(100);
    copy["event"]["truncated"] = json!(["image/png"]);
    copy["payloads"]
        .as_object_mut()
        .unwrap()
        .remove("image/png");
    for _ in 0..3 {
        state.handle_capture(&copy).unwrap();
        let clips = rows(&state);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
        assert_eq!(clips[0].search_text, "slide");
    }
}

#[test]
fn office_split_report_privacy_and_skip_next_cover_both_entries() {
    for pattern in [false, true] {
        let (_dir, state) = tests::fresh_state("office-split-privacy");
        configure(&state, &["powerpnt"]);
        if pattern {
            state.config.lock().unwrap().privacy.ignore_patterns = vec!["slide".into()];
        } else {
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        state
            .handle_capture(&report(Some("powerpnt"), b"slide"))
            .unwrap();
        assert_eq!(rows(&state), Vec::new());
    }
}

fn native_copy(
    state: &DaemonState,
    program: Option<&str>,
    text: &[u8],
    picture: Option<&[u8]>,
    picture_hint: Option<u64>,
) -> bool {
    use clipmonger_platform::fakes::FakeTransfer;
    use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
    let mut payloads = vec![
        ("text/plain".to_string(), text.to_vec()),
        ("text/html".to_string(), b"<b>slide</b>".to_vec()),
    ];
    if let Some(picture) = picture {
        payloads.push(("image/png".into(), picture.to_vec()));
    }
    let transfer = FakeTransfer::new(
        payloads.iter().map(|(mime, _)| mime.clone()).collect(),
        payloads.into_iter().collect(),
        Some("stable".into()),
    );
    let event = CaptureEvent {
        ignored_app: false,
        source_apps: program.into_iter().map(str::to_string).collect(),
        native_sequence: None,
        initial: false,
        selection_indicator: Some("stable".into()),
        offers: ["text/plain", "text/html", "image/png", "x-os/Embed Source"]
            .iter()
            .map(|mime| FormatOffer {
                mime: (*mime).into(),
                bytes_hint: if *mime == "image/png" {
                    picture_hint
                } else {
                    None
                },
            })
            .collect(),
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
    };
    state
        .capture_event("x11", &event, &transfer, |_| {})
        .unwrap()
}

#[test]
fn office_split_native_on_order_payloads_source_and_dedupe() {
    let (_dir, state) = tests::fresh_state("office-split-native-on");
    configure(&state, &["SOFFICE"]);
    for _ in 0..3 {
        native_copy(&state, Some("soffice.exe"), b"slide", Some(PNG), None);
        let clips = rows(&state);
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
        assert_eq!(clips[1].formats, ["image/png"]);
        assert!(clips[0].last_used_ms > clips[1].last_used_ms);
        assert_eq!(clips[0].source_app.as_deref(), Some("soffice.exe"));
        assert_eq!(clips[1].source_app.as_deref(), Some("soffice.exe"));
    }
}

#[test]
fn office_split_native_default_off_nonmatch_unknown_and_blank() {
    for (name, configured, program, text, image) in [
        (
            "default",
            false,
            Some("soffice"),
            b"slide".as_slice(),
            false,
        ),
        (
            "nonmatch",
            true,
            Some("winword"),
            b"slide".as_slice(),
            false,
        ),
        ("unknown", true, None, b"slide".as_slice(), false),
        ("blank", true, Some("soffice"), b" \r\n\0".as_slice(), true),
    ] {
        let (_dir, state) = tests::fresh_state(&format!("office-split-native-{name}"));
        if configured {
            configure(&state, &["soffice"]);
        }
        assert!(native_copy(&state, program, text, Some(PNG), None));
        let clips = rows(&state);
        assert_eq!(clips.len(), 1, "{name}");
        assert_eq!(
            clips[0].formats,
            if image {
                vec!["text/plain", "text/html", "image/png"]
            } else {
                vec!["text/plain", "text/html"]
            },
            "{name}"
        );
    }
}

#[test]
fn office_split_native_picture_limit_failure_and_oversize_keep_text() {
    for (name, limit, picture, hint) in [
        ("limit", 1, Some(PNG), None),
        ("failure", 0, None, None),
        ("oversize", 0, Some(PNG), Some(100)),
    ] {
        let mut captures = Vec::new();
        for split in [false, true] {
            let (_dir, state) = tests::fresh_state(&format!("office-split-native-{name}-{split}"));
            if split {
                configure(&state, &["soffice"]);
            }
            {
                let mut cfg = state.config.lock().unwrap();
                cfg.monitor.max_bytes = 32;
                cfg.monitor.format_limits.insert("image".into(), limit);
            }
            let before = now_ms();
            assert!(native_copy(
                &state,
                Some("soffice"),
                b"slide",
                picture,
                hint
            ));
            let clips = rows(&state);
            assert_eq!(clips.len(), 1, "{name}");
            let clip = &clips[0];
            assert_eq!(clip.search_text, "slide", "{name}");
            assert_eq!(clip.formats, ["text/plain", "text/html"], "{name}");
            assert_eq!(clip.source_app.as_deref(), Some("soffice"), "{name}");
            assert!(clip.created_ms >= before && clip.created_ms <= now_ms());
            let timing = (
                clip.last_used_ms - clip.created_ms,
                clip.rev.wall_ms - clip.created_ms,
            );
            assert_eq!(timing, (0, 0), "{name}");
            let guard = state.store.read().unwrap();
            let (_, payloads) = guard.as_ref().unwrap().get_clip(clip.id).unwrap().unwrap();
            let mut fields = serde_json::to_value(clip).unwrap();
            for key in ["id", "created_ms", "last_used_ms", "rev"] {
                fields.as_object_mut().unwrap().remove(key);
            }
            captures.push((fields, payloads, timing));
        }
        assert_eq!(captures[0], captures[1], "{name}");
    }
}

#[test]
fn office_split_native_privacy_skip_and_picture_retention() {
    for pattern in [false, true] {
        let (_dir, state) = tests::fresh_state("office-split-native-private");
        configure(&state, &["soffice"]);
        if pattern {
            state.config.lock().unwrap().privacy.ignore_patterns = vec!["slide".into()];
        } else {
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        assert!(!native_copy(
            &state,
            Some("soffice"),
            b"slide",
            Some(PNG),
            None
        ));
        assert_eq!(rows(&state), Vec::new());
    }
    let (_dir, state) = tests::fresh_state("office-split-native-retention");
    configure(&state, &["soffice"]);
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.history.max_images = 1;
        cfg.history.max_items = 1;
    }
    native_copy(&state, Some("soffice"), b"slide", Some(PNG), None);
    let other_png = [PNG, b"different"].concat();
    native_copy(&state, Some("soffice"), b"other", Some(&other_png), None);
    let clips = rows(&state);
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].search_text, "other");
    assert_eq!(clips[1].formats, ["image/png"]);
}

#[test]
fn office_split_config_roundtrip_and_typed_set() {
    let (_dir, state) = tests::fresh_state("office-split-config");
    assert_eq!(
        serde_json::to_value(clipmonger_core::Config::default()).unwrap()["monitor"]
            ["office_picture_split"],
        json!([])
    );
    configure(&state, &["powerpnt", "winword", "soffice"]);
    let cfg = state.config.lock().unwrap().clone();
    let loaded: clipmonger_core::Config =
        serde_json::from_value(serde_json::to_value(&cfg).unwrap()).unwrap();
    assert_eq!(loaded, cfg);
    assert!(apply_config_key(
        &mut state.config.lock().unwrap(),
        "monitor.office_picture_split",
        &json!(17)
    )
    .is_err());
}

#[test]
fn office_split_report_matches_alternate_identity_and_honors_ignores() {
    for ignored in [false, true] {
        let (_dir, state) = tests::fresh_state("office-split-identities");
        configure(&state, &["soffice"]);
        if ignored {
            state.config.lock().unwrap().monitor.ignores = vec!["soffice.desktop".into()];
        }
        let mut copy = report(None, b"slide");
        copy["event"]["source_apps"] = json!(["org.libreoffice", "SOFFICE.desktop"]);
        state.handle_capture(&copy).unwrap();
        assert_eq!(rows(&state).len(), if ignored { 0 } else { 2 });
    }
}

#[test]
fn office_split_report_private_strict_and_text_limit_do_not_keep_picture() {
    for mode in ["sensitive", "strict", "text-limit"] {
        let (_dir, state) = tests::fresh_state(&format!("office-split-{mode}"));
        configure(&state, &["powerpnt"]);
        let mut copy = report(Some("powerpnt"), b"slide");
        match mode {
            "sensitive" => copy["event"]["sensitive"] = json!(true),
            "strict" => state.config.lock().unwrap().privacy.strict = true,
            _ => {
                state
                    .config
                    .lock()
                    .unwrap()
                    .monitor
                    .format_limits
                    .insert("text".into(), 1);
            }
        }
        state.handle_capture(&copy).unwrap();
        let clips = rows(&state);
        if mode == "strict" {
            assert_eq!(clips.len(), 1);
            assert_eq!(clips[0].formats, ["text/plain"]);
            assert_eq!(clips[0].source_app, None);
        } else {
            assert_eq!(clips, Vec::new());
        }
    }
}

#[test]
fn office_split_ingest_rechecks_picture_class_limit_and_strict_privacy() {
    for strict in [false, true] {
        let (_dir, state) = tests::fresh_state("office-split-ingest-policy");
        {
            let mut cfg = state.config.lock().unwrap();
            cfg.privacy.strict = strict;
            if !strict {
                cfg.monitor.format_limits.insert("image".into(), 1);
            }
        }
        let extras = CaptureExtras {
            source_app: Some("powerpnt"),
            picture: OfficePicture {
                payloads: vec![("image/png".into(), PNG.to_vec())],
            },
            ..CaptureExtras::default()
        };
        let outcome = state
            .ingest_capture_with(
                "x11",
                false,
                &[("text/plain".into(), b"slide".to_vec())],
                true,
                extras,
            )
            .unwrap();
        assert!(matches!(outcome, IngestOutcome::Stored(_)));
        let clips = rows(&state);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].formats, ["text/plain"]);
    }
}

#[test]
fn office_split_ingest_rechecks_inline_picture_size_without_offer_hint() {
    let (_dir, state) = tests::fresh_state("office-split-inline-size");
    configure(&state, &["powerpnt"]);
    state.config.lock().unwrap().monitor.max_bytes = 16;
    state
        .handle_capture(&report(Some("powerpnt"), b"slide"))
        .unwrap();
    let clips = rows(&state);
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].search_text, "slide");
    assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
}

#[test]
fn office_split_nonmatching_report_preserves_existing_ignore_suffix_rules() {
    let (_dir, state) = tests::fresh_state("office-split-legacy-ignores");
    configure(&state, &["winword"]);
    state.config.lock().unwrap().monitor.ignores = vec!["powerpnt.exe".into()];
    assert_eq!(
        state
            .handle_capture(&report(Some("powerpnt"), b"slide"))
            .unwrap()["accepted"],
        true
    );
    assert_eq!(rows(&state).len(), 1);
}

#[test]
fn office_split_native_reuses_ignore_substrings_for_real_office_identities() {
    for (origin, identity) in [
        (
            "windows",
            r"C:\Program Files\LibreOffice\program\soffice.bin",
        ),
        ("x11", "libreoffice-writer"),
        ("macos", "org.libreoffice.script"),
    ] {
        let (_dir, state) = tests::fresh_state("office-split-route-matcher");
        configure(
            &state,
            &[
                "powerpnt",
                "winword",
                "soffice",
                "libreoffice",
                "soffice.bin",
            ],
        );
        let transfer = clipmonger_platform::fakes::FakeTransfer::new(
            vec![],
            [
                ("text/plain".into(), b"slide".to_vec()),
                ("image/png".into(), PNG.to_vec()),
            ]
            .into_iter()
            .collect(),
            Some("stable".into()),
        );
        let event = clipmonger_platform::types::CaptureEvent {
            ignored_app: false,
            source_apps: vec!["other".into(), identity.into()],
            native_sequence: None,
            initial: false,
            selection_indicator: Some("stable".into()),
            offers: ["text/plain", "image/png", "x-os/Embed Source"]
                .map(|mime| clipmonger_platform::types::FormatOffer {
                    mime: mime.into(),
                    bytes_hint: None,
                })
                .to_vec(),
            origin: clipmonger_platform::types::CaptureOrigin::Clipboard,
            sensitive: false,
        };
        assert!(state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(rows(&state).len(), 2, "{origin}: {identity}");
    }
}

#[test]
fn office_split_gnome_reuses_exact_desktop_ignore_matcher() {
    for (entry, identity) in [
        ("soffice", "soffice.bin"),
        ("soffice.bin", "soffice.bin"),
        (
            "org.libreoffice.LibreOffice",
            "org.libreoffice.LibreOffice.desktop",
        ),
    ] {
        let (_dir, state) = tests::fresh_state("office-split-gnome-matcher");
        configure(&state, &[entry]);
        let cfg = state.config.lock().unwrap().clone();
        let mut ignored_cfg = cfg;
        ignored_cfg.monitor.ignores = vec![entry.into()];
        let expected = report_source_ignored(Some(identity), &ignored_cfg);
        let mut copy = report(None, b"slide");
        copy["event"]["source_apps"] = json!(["unrelated", identity]);
        state.handle_capture(&copy).unwrap();
        assert_eq!(
            rows(&state).len(),
            if expected { 2 } else { 1 },
            "{entry}: {identity}"
        );
    }
}

#[test]
fn office_split_text_fields_match_unsplit_with_strict_or_missing_picture() {
    for strict in [false, true] {
        let mut captures = Vec::new();
        for split in [false, true] {
            let (_dir, state) =
                tests::fresh_state(&format!("office-split-text-fields-{strict}-{split}"));
            if split {
                configure(&state, &["powerpnt"]);
            }
            state.config.lock().unwrap().privacy.strict = strict;
            let mut copy = report(Some("powerpnt"), b"slide");
            copy["payloads"]
                .as_object_mut()
                .unwrap()
                .remove("image/png");
            copy["event"]["offers"].as_array_mut().unwrap().pop();
            let before = now_ms();
            state.handle_capture(&copy).unwrap();
            let clips = rows(&state);
            assert_eq!(clips.len(), 1);
            let clip = &clips[0];
            assert!(clip.created_ms >= before && clip.created_ms <= now_ms());
            assert_eq!(clip.created_ms, clip.last_used_ms);
            assert_eq!(clip.rev.wall_ms, clip.created_ms);
            let store = state.store.read().unwrap();
            let (_, payloads) = store.as_ref().unwrap().get_clip(clip.id).unwrap().unwrap();
            let mut fields = serde_json::to_value(clip).unwrap();
            for key in ["id", "created_ms", "last_used_ms", "rev"] {
                fields.as_object_mut().unwrap().remove(key);
            }
            captures.push((fields, payloads));
        }
        assert_eq!(captures[0], captures[1], "strict={strict}");
    }
}

#[path = "office_split_gates_tests.rs"]
mod gates;

#[path = "office_split_source_identity_tests.rs"]
mod source_identities;

#[path = "office_split_report_policy_tests.rs"]
mod report_policy;

pub(super) fn runtime_log_child(test: &str) -> bool {
    if std::env::var("CLIPMONGER_OFFICE_LOG_TEST").as_deref() == Ok(test) {
        return true;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            test.strip_prefix("clipmonger_daemon::").unwrap_or(test),
            "--nocapture",
        ])
        .env("CLIPMONGER_OFFICE_LOG_TEST", test)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
        "child ran no tests: {output:?}"
    );
    false
}

#[test]
fn office_split_native_source_policy_tracks_live_split_and_privacy() {
    let (_dir, state) = tests::fresh_state("office-split-source-policy");
    state.config.lock().unwrap().monitor.ignores = vec!["soffice".into()];
    assert!(!state.office_source_identity_needed());
    configure(&state, &["soffice"]);
    assert!(state.office_source_identity_needed());
    state.config.lock().unwrap().privacy.strict = true;
    assert!(!state.office_source_identity_needed());
    state.config.lock().unwrap().privacy.strict = false;
    configure(&state, &[]);
    assert!(!state.office_source_identity_needed());
}

#[cfg(linux_x11)]
#[path = "office_split_x11_tests.rs"]
mod x11;
