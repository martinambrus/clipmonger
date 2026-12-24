//! T-204 determinism, T-206 suppression, T-207 guarded restore, T-208 revalidation.

use clipmonger_platform::fakes::{FakeHotkeys, FakeMonitor};
use clipmonger_platform::paste_policy::{
    guarded_restore_decision, validate_target, SuppressionRegistry, SUPPRESSION_TTL_MS,
};
use clipmonger_platform::traits::{ClipboardMonitor, HotkeyManager};
use clipmonger_platform::types::{
    AppId, CaptureEvent, CaptureOrigin, FormatOffer, HotkeyId, PasteTarget, PlatformHandle,
};

// T-204: same script twice -> identical event sequence.
fn script() -> Vec<Vec<CaptureEvent>> {
    vec![
        vec![CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".to_string(),
                bytes_hint: Some(5),
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        }],
        vec![],
        vec![CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![],
            origin: CaptureOrigin::Primary,
            sensitive: true,
        }],
    ]
}

#[test]
fn t204_same_script_twice_identical_seq() {
    let run = |mut m: FakeMonitor| {
        let mut out = Vec::new();
        for _ in 0..3 {
            out.push(m.poll(std::time::Duration::from_millis(0)).unwrap());
        }
        out
    };
    let a = run(FakeMonitor::new(script()));
    let b = run(FakeMonitor::new(script()));
    assert_eq!(a, b);
}

#[test]
fn t204_hotkey_script_deterministic() {
    let run = |mut h: FakeHotkeys| {
        (0..2)
            .map(|_| h.poll(std::time::Duration::from_millis(0)).unwrap())
            .collect::<Vec<_>>()
    };
    let mk = || FakeHotkeys::new(vec![vec![HotkeyId(1)], vec![HotkeyId(1), HotkeyId(2)]]);
    assert_eq!(run(mk()), run(mk()));
}

// T-206 cells.
#[test]
fn t206_exact_match_suppressed_once() {
    let mut reg = SuppressionRegistry::new();
    reg.register("h1".to_string(), Some("s1".to_string()), 1000);
    assert!(reg.should_suppress("h1", Some("s1"), 1500));
    // Consume-once: second identical event is captured normally.
    assert!(!reg.should_suppress("h1", Some("s1"), 1500));
    assert_eq!(reg.suppressed_count(), 1);
}

#[test]
fn t206_racing_copy_captured() {
    let mut reg = SuppressionRegistry::new();
    reg.register("h1".to_string(), Some("s1".to_string()), 1000);
    // Genuine user copy racing our write: different hash -> captured.
    assert!(!reg.should_suppress("user-hash", Some("s9"), 1200));
    // Same hash but changed pre-state (user copy replaced ours) -> captured.
    assert!(!reg.should_suppress("h1", Some("s2"), 1200));
    // Our own event still suppresses after the race.
    assert!(reg.should_suppress("h1", Some("s1"), 1200));
}

#[test]
fn t206_ttl_expiry() {
    let mut reg = SuppressionRegistry::new();
    reg.register("h1".to_string(), None, 1000);
    assert!(!reg.should_suppress("h1", None, 1000 + SUPPRESSION_TTL_MS + 1));
    assert_eq!(reg.suppressed_count(), 0);
}

#[test]
fn t206_dual_registry_sharing() {
    // One registry shared by two monitors (X11 + Wayland): either consults it.
    let mut reg = SuppressionRegistry::new();
    reg.register("h1".to_string(), Some("s1".to_string()), 5000);
    assert!(reg.should_suppress("h1", Some("s1"), 5100)); // monitor A
    assert!(!reg.should_suppress("h1", Some("s1"), 5100)); // monitor B sees nothing left
}

#[test]
fn t206_sequence_peek_matches_only_completed_writes_and_does_not_consume() {
    let mut reg = SuppressionRegistry::new();
    let id = reg.register_pending("h1".to_string(), 1000);
    assert!(
        !reg.expects_sequence("42", 1001),
        "pending write has no sequence yet"
    );
    reg.finalize_pending(id, "42".to_string());
    assert!(reg.expects_sequence("42", 1001));
    assert!(!reg.expects_sequence("43", 1001));
    assert!(!reg.expects_sequence("42", 1000 + SUPPRESSION_TTL_MS));
    // Peeking leaves the capture-boundary suppression intact.
    assert!(reg.should_suppress("h1", Some("42"), 1002));
    assert!(!reg.expects_sequence("42", 1002));
}

#[test]
fn t206_hash_only_when_no_prestate() {
    let mut reg = SuppressionRegistry::new();
    reg.register("h1".to_string(), None, 1000);
    assert!(reg.should_suppress("h1", Some("anything"), 1500));
}

// T-207: 4-cell AND truth table.
#[test]
fn t207_guarded_restore_and_table() {
    assert!(guarded_restore_decision(true, true));
    assert!(!guarded_restore_decision(true, false));
    assert!(!guarded_restore_decision(false, true));
    assert!(!guarded_restore_decision(false, false));
}

// T-208 cells.
fn target(app: &str, handle: PlatformHandle) -> PasteTarget {
    PasteTarget {
        app: AppId {
            exe: app.to_string(),
            title_hash: 7,
        },
        window_title_hash: 7,
        handle,
        captured_ms: 100,
    }
}

#[test]
fn t208_same_ok() {
    let t = target("notepad.exe", PlatformHandle::WinHwnd(42));
    assert!(validate_target(
        &t,
        Some(&target("notepad.exe", PlatformHandle::WinHwnd(42)))
    )
    .is_ok());
}

#[test]
fn t208_stale_app_and_handle() {
    let captured = target("a.exe", PlatformHandle::WinHwnd(1));
    assert!(validate_target(
        &captured,
        Some(&target("b.exe", PlatformHandle::WinHwnd(1)))
    )
    .is_err());
    assert!(validate_target(
        &captured,
        Some(&target("a.exe", PlatformHandle::WinHwnd(2)))
    )
    .is_err());
    let mut moved = target("a.exe", PlatformHandle::WinHwnd(1));
    moved.window_title_hash = 99;
    assert!(validate_target(&captured, Some(&moved)).is_err());
}

#[test]
fn t208_dead_target() {
    let captured = target("a.exe", PlatformHandle::Opaque("x".to_string()));
    assert!(validate_target(&captured, None).is_err());
}

#[test]
fn failed_equal_write_must_not_cancel_other_expectation() {
    let mut reg = SuppressionRegistry::new();
    let failed = reg.register_tracked("same".into(), None, 1000);
    reg.register_tracked("same".into(), None, 1000);
    reg.cancel_tracked(failed);
    assert!(reg.should_suppress("same", None, 1001));
    assert!(!reg.should_suppress("same", None, 1001));
}

#[test]
fn pending_write_matches_only_its_final_sequence() {
    let mut reg = SuppressionRegistry::new();
    let id = reg.register_pending("same".into(), 1000);
    assert!(!reg.should_suppress("same", Some("42"), 1001));
    reg.finalize_pending(id, "42".into());
    assert!(!reg.should_suppress("same", Some("41"), 1002));
    assert!(!reg.should_suppress("different", Some("42"), 1002));
    assert!(reg.should_suppress("same", Some("42"), 1002));
    assert!(!reg.should_suppress("same", Some("42"), 1002));
}

#[test]
fn bridged_write_drops_one_other_backend_observation() {
    for (first, other) in [("x11", "wayland"), ("wayland", "x11")] {
        let mut reg = SuppressionRegistry::new();
        reg.register_bridged("whole".into(), 1000);
        assert!(reg.should_suppress_from("whole", None, 1001, Some(first)));
        assert!(reg.should_suppress_from("whole", None, 1002, Some(other)));
        assert!(!reg.should_suppress_from("whole", None, 1003, Some(other)));
        assert_eq!(reg.suppressed_count(), 2);
    }
}

#[test]
fn bridged_distinct_full_representations_work_in_both_orders() {
    for (first_origin, first_hash, second_origin, second_hash) in
        [("x11", "x", "wayland", "w"), ("wayland", "w", "x11", "x")]
    {
        let mut reg = SuppressionRegistry::new();
        reg.register_bridged_variants("x".into(), Some("w".into()), 1000);
        assert!(reg.should_suppress_from(first_hash, None, 1001, Some(first_origin)));
        assert!(reg.should_suppress_from(second_hash, None, 1002, Some(second_origin)));
    }
}

#[test]
fn bridged_companion_does_not_hide_a_new_copy_or_survive_failure() {
    let mut reg = SuppressionRegistry::new();
    let id = reg.register_bridged("whole".into(), 1000);
    assert!(reg.should_suppress_from("whole", None, 1001, Some("x11")));
    assert!(!reg.should_suppress_from("whole", None, 1002, Some("x11")));
    assert!(!reg.should_suppress_from("whole", None, 1003, Some("wayland")));
    let id2 = reg.register_bridged("whole".into(), 1010);
    assert!(reg.should_suppress_from("whole", None, 1011, Some("x11")));
    reg.cancel_tracked(id2);
    assert!(!reg.should_suppress_from("whole", None, 1012, Some("wayland")));
    reg.cancel_tracked(id);
    reg.register_bridged("whole".into(), 1020);
    assert!(reg.should_suppress_from("whole", None, 1021, Some("x11")));
    assert!(!reg.should_suppress_from("different", None, 1022, Some("wayland")));
    assert!(!reg.should_suppress_from("whole", None, 1023, Some("wayland")));
}

#[test]
fn native_program_names_match_any_identity_by_substring() {
    use clipmonger_platform::paste_policy::program_matches;
    let programs = vec!["powerpnt".into(), "SOFFICE".into()];
    assert!(program_matches(&["unrelated", "POWERPNT.EXE"], &programs));
    assert!(program_matches(&[r"C:\Office\powerpnt.exe"], &programs));
    assert!(program_matches(&["soffice"], &programs));
    assert!(program_matches(&["powerpnt-helper"], &programs));
    assert!(!program_matches(&[], &programs));
    assert!(!program_matches(&[""], &[String::new()]));
}

#[test]
fn desktop_program_names_match_exactly_ignoring_case_and_desktop_suffix() {
    use clipmonger_platform::paste_policy::desktop_program_matches;
    for (identity, program, expected) in [
        ("LIBREOFFICE-CALC", "libreoffice-calc", true),
        ("libreoffice-calc.desktop", "LIBREOFFICE-CALC", true),
        ("libreoffice-calc", "libreoffice-calc.desktop", true),
        ("soffice.bin", "SOFFICE.BIN.desktop", true),
        ("libreoffice-calc", "libreoffice", false),
        ("soffice.bin", "soffice", false),
        ("soffice.bin-helper", "soffice.bin", false),
        ("other", "libreoffice-calc", false),
    ] {
        assert_eq!(
            desktop_program_matches(&[identity], &[program.into()]),
            expected,
            "{identity}: {program}"
        );
    }
    assert!(desktop_program_matches(
        &["other", "soffice.bin"],
        &["soffice.bin".into()]
    ));
    assert!(!desktop_program_matches(&[], &["soffice.bin".into()]));
}

#[test]
fn desktop_program_entries_without_a_name_match_nothing() {
    use clipmonger_platform::paste_policy::desktop_program_matches;
    for program in ["", "  ", ".desktop", " .DESKTOP "] {
        for identity in ["", "  ", ".desktop", "soffice.bin"] {
            assert!(
                !desktop_program_matches(&[identity], &[program.into()]),
                "{identity:?}: {program:?}"
            );
        }
    }
}

#[test]
fn a_write_matches_every_number_finishing_it_can_give() {
    for (number, ours) in [(9, false), (10, true), (12, true), (13, true), (14, false)] {
        let mut reg = SuppressionRegistry::new();
        let id = reg.register_pending("h".into(), 1000);
        reg.finalize_pending_span(id, 10, 3);
        let state = number.to_string();
        assert_eq!(reg.expects_sequence(&state, 1001), ours, "{number}");
        assert_eq!(
            reg.should_suppress("h", Some(&state), 1001),
            ours,
            "{number}"
        );
        assert!(
            !reg.should_suppress("h", Some(&state), 1001),
            "consumed once"
        );
    }
}

#[test]
fn a_restore_is_known_by_its_number_alone() {
    for (number, ours) in [(9, false), (10, true), (13, true), (14, false)] {
        let mut reg = SuppressionRegistry::new();
        let id = reg.register_restore(1000);
        let state = number.to_string();
        assert!(!reg.consume_restore(&state, 1001), "not numbered yet");
        reg.finalize_pending_span(id, 10, 3);
        assert_eq!(reg.expects_sequence(&state, 1001), ours, "{number}");
        assert_eq!(reg.consume_restore(&state, 1001), ours, "{number}");
        assert_eq!(reg.consume_restore(&state, 1001), ours, "{number} again");
        assert_eq!(reg.suppressed_count(), u64::from(ours), "counted once");
        assert_eq!(reg.pending_for("windows", 1001), !ours, "{number}");
        assert!(!reg.consume_restore(&state, 1000 + SUPPRESSION_TTL_MS));
    }
    // A write known by its content is left to the content check.
    let mut reg = SuppressionRegistry::new();
    let id = reg.register_pending("h".into(), 1000);
    reg.finalize_pending_span(id, 10, 0);
    assert!(!reg.consume_restore("10", 1001));
    assert!(reg.should_suppress("h", Some("10"), 1001));
}
