//! The source program kept with a clip, and whether captures carry one.
use super::capture_rules_tests::*;
use serde_json::json;

fn sources(state: &super::DaemonState) -> Vec<Option<String>> {
    rows(state)
        .into_iter()
        .map(|clip| clip.source_app)
        .collect()
}

#[test]
fn a_stored_clip_names_the_program_it_came_from() {
    for strict in [false, true] {
        let (_dir, state) = state("source", json!([]));
        state.config.lock().unwrap().privacy.strict = strict;
        let named = |name: &str| (!strict).then(|| name.to_string());
        assert!(copy_text(&state, &["org.editor", "editor"], "native"));
        assert_eq!(sources(&state)[0], named("org.editor"));
        assert!(copy_text(&state, &[r"C:\Apps\Note.exe"], "windows"));
        assert_eq!(sources(&state)[0], named("Note.exe"));
        let mut params = gnome(&["first", "second"], &[(TEXT, b"report")]);
        assert!(report(&state, &params));
        assert_eq!(sources(&state)[0], named("first"));
        params = gnome(&["first", "second"], &[(TEXT, b"no primary id")]);
        params["event"]["source_app"] = json!(null);
        assert!(report(&state, &params));
        assert_eq!(sources(&state)[0], named("first"));
        state.config.lock().unwrap().monitor.max_bytes = 4;
        assert!(copy(&state, &["viewer"], &[(TEXT, &[b'x'; 64])]));
        assert_eq!(sources(&state)[0], named("viewer"));
        report(
            &state,
            &json!({"event": {"source_app": "gimp", "truncated": ["text/plain"],
                "offers": [{"mime": "text/plain", "bytes_hint": 128}]}}),
        );
        assert_eq!(sources(&state)[0], named("gimp"));
    }
}

#[test]
fn status_says_whether_captures_carry_a_program() {
    let (_dir, state) = state("capability", json!([]));
    #[cfg(linux_x11)]
    let state = {
        let mut state = state;
        state.x11_session = false;
        state
    };
    assert_eq!(state.status_reply()["capture_program"], false);
    state.set_extension_connected(true);
    assert_eq!(state.status_reply()["capture_program"], true);
    state.set_extension_connected(false);
    assert_eq!(state.status_reply()["capture_program"], false);
}
