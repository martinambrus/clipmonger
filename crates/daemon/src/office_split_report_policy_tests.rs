use super::*;

#[test]
fn office_split_default_report_holds_back_office_picture() {
    for configured in [false, true] {
        let (_dir, state) = tests::fresh_state("office-split-report-holdback");
        if configured {
            configure(&state, &["unrelated"]);
        }
        state
            .handle_capture(&report(Some("soffice.bin"), b"slide"))
            .unwrap();
        let clips = rows(&state);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
        let payloads = state
            .store
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .get_clip(clips[0].id)
            .unwrap()
            .unwrap()
            .1;
        assert_eq!(
            payloads,
            [
                ("text/plain".into(), b"slide".to_vec()),
                ("text/html".into(), b"<b>slide</b>".to_vec())
            ]
        );
    }
}

#[test]
fn office_split_report_config_skew_keeps_text_with_oversize_image() {
    let (_dir, state) = tests::fresh_state("office-split-skew");
    state.config.lock().unwrap().monitor.max_bytes = 16;
    let mut copy = report(Some("powerpnt"), b"slide");
    copy["event"]["offers"][3]["bytes_hint"] = json!(100);
    copy["event"]["truncated"] = json!(["image/png"]);
    copy["payloads"]
        .as_object_mut()
        .unwrap()
        .remove("image/png");
    assert_eq!(state.handle_capture(&copy).unwrap()["accepted"], true);
    let clips = rows(&state);
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
    assert_eq!(clips[0].search_text, "slide");
}

#[test]
fn office_split_initial_gnome_report_skips_known_text_and_stores_new_pair() {
    for known in [false, true] {
        let (_dir, state) = tests::fresh_state("office-split-initial-gnome");
        configure(&state, &["powerpnt"]);
        if known {
            assert!(matches!(
                state
                    .ingest_capture_id(
                        "gnome",
                        false,
                        &[
                            ("text/plain".into(), b"slide".to_vec()),
                            ("text/html".into(), b"<b>slide</b>".to_vec()),
                        ],
                        false
                    )
                    .unwrap(),
                IngestOutcome::Stored(_)
            ));
        }
        let before = rows(&state);
        state
            .skip_next_copy
            .store(known, std::sync::atomic::Ordering::SeqCst);
        let mut copy = report(Some("powerpnt"), b"slide");
        copy["event"]["initial"] = json!(true);
        assert_eq!(
            state.handle("capture.report", &copy).unwrap()["accepted"],
            !known
        );
        if known {
            assert_eq!(rows(&state), before);
            assert!(state.skip_next_armed());
            state
                .skip_next_copy
                .store(false, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(
                state.handle("capture.report", &copy).unwrap()["accepted"],
                false
            );
            assert_eq!(rows(&state), before);
        } else {
            let clips = rows(&state);
            assert_eq!(clips.len(), 2);
            assert_eq!(clips[0].formats, ["text/plain", "text/html"]);
            assert_eq!(clips[0].search_text, "slide");
            assert_eq!(clips[1].formats, ["image/png"]);
            assert!(clips[0].last_used_ms > clips[1].last_used_ms);
        }
    }
}
