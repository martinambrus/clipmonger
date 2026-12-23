//! `privacy.only_listed_programs` on both capture routes.
use super::capture_rules_tests::*;
use serde_json::json;

#[test]
fn only_listed_programs_are_stored_and_ignore_next_stays_armed() {
    for route in ["native", "gnome"] {
        for only_listed in [true, false] {
            let (_dir, state) = state(&format!("allow-{route}"), json!([{"app": "editor"}]));
            state.config.lock().unwrap().privacy.only_listed_programs = only_listed;
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let send = |apps: &[&str], text: &str| {
                if route == "native" {
                    copy_text(&state, apps, text)
                } else {
                    report_text(&state, apps, text)
                }
            };
            if only_listed {
                for (apps, text) in [(&["other"][..], "one"), (&[][..], "two")] {
                    assert!(!send(apps, text), "{route}");
                    assert_eq!(reason(&state), "allow_list");
                    assert!(state.skip_next_armed(), "{route}");
                }
                // The next listed copy is the one Ignore next waits for.
                assert!(!send(&["editor"], "three"));
                assert_eq!(reason(&state), "skip_next");
                assert!(send(&["editor"], "four"));
                // The text refused last is what a keeper can offer again.
                assert!(!send(&["editor"], "two"), "a re-offer of a refused text");
            } else {
                assert!(!send(&["other"], "one"));
                assert_eq!(reason(&state), "skip_next");
                assert!(send(&[], "two"));
            }
        }
    }
}

#[test]
fn a_second_unlisted_window_refuses_the_report() {
    for only_listed in [true, false] {
        let (_dir, state) = state("allow-windows", json!([{"app": "editor"}]));
        state.config.lock().unwrap().privacy.only_listed_programs = only_listed;
        let mut params = gnome(&["editor", "other"], &[(TEXT, b"text")]);
        params["event"]["source_windows"] = json!([["editor"], ["other"]]);
        assert_eq!(report(&state, &params), !only_listed);
    }
}
