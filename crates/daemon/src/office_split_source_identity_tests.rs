use super::*;

#[test]
fn office_split_report_invalid_alternate_identity_does_not_reject_capture() {
    for invalid in [json!(17), json!("bad\nidentity"), json!("x".repeat(257))] {
        let (_dir, state) = tests::fresh_state("office-split-invalid-id");
        configure(&state, &["soffice.bin"]);
        let mut copy = report(None, b"slide");
        copy["event"]["source_apps"] = json!([invalid, "soffice.bin"]);
        assert_eq!(state.handle_capture(&copy).unwrap()["accepted"], true);
        assert_eq!(rows(&state).len(), 2);
    }
}

#[test]
fn office_split_report_valid_alternate_identities_still_enforce_exclusions() {
    for denylist in [false, true] {
        let (_dir, state) = tests::fresh_state("office-split-alternate-exclusions");
        {
            let mut cfg = state.config.lock().unwrap();
            if denylist {
                cfg.privacy.denylist = vec!["blocked".into()];
            } else {
                cfg.monitor.ignores = vec!["blocked".into()];
            }
        }
        let mut copy = report(Some("unrelated"), b"slide");
        copy["event"]["source_apps"] = json!(["bad\nidentity", "blocked.desktop"]);
        assert_eq!(state.handle_capture(&copy).unwrap()["accepted"], false);
        assert_eq!(rows(&state), Vec::new());
    }
}

#[test]
fn office_split_invalid_source_identities_are_logged_once_per_process() {
    if !runtime_log_child(concat!(
        module_path!(),
        "::office_split_invalid_source_identities_are_logged_once_per_process"
    )) {
        return;
    }
    let (dir, state) = tests::fresh_state("office-split-invalid-id-log");
    clipmonger_core::runtime_log::init_global(&dir, clipmonger_core::runtime_log::Role::Daemon)
        .unwrap();
    configure(&state, &["soffice.bin"]);
    for invalid in [json!(17), json!("bad\nidentity"), json!("x".repeat(257))] {
        let mut copy = report(None, b"slide");
        copy["event"]["source_apps"] = json!([invalid, false, "soffice.bin"]);
        state.handle_capture(&copy).unwrap();
    }
    assert_eq!(rows(&state).len(), 2);
    let log = std::fs::read_to_string(dir.join("logs/daemon.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("capture.invalid_source_identity"))
            .count(),
        1,
        "{log}"
    );
    assert!(!log.contains("bad"), "{log}");
    assert!(!log.contains("slide"), "{log}");
}
