//! Several clips pasted as one text, and several deleted in one call.
use super::tests::fresh_state;
use super::*;
use serde_json::json;

fn store_clip(state: &DaemonState, mime: &str, bytes: &[u8]) -> uuid::Uuid {
    let IngestOutcome::Stored(id) = state
        .ingest_capture_id("test", false, &[(mime.to_string(), bytes.to_vec())], false)
        .unwrap()
    else {
        panic!("stored clip")
    };
    id
}

fn text_clip(state: &DaemonState, text: &str) -> uuid::Uuid {
    store_clip(state, "text/plain;charset=utf-8", text.as_bytes())
}

/// The one payload a multi-clip paste hands to delivery.
fn joined(state: &DaemonState, ids: &[uuid::Uuid]) -> String {
    let mut got = None;
    state
        .paste_execute_with(&json!({"clips": ids}), |clip, payloads| {
            assert_eq!(payloads.len(), 1);
            assert_eq!(payloads[0].0, "text/plain;charset=utf-8");
            got = Some(String::from_utf8(payloads[0].1.clone()).unwrap());
            state.copy_clip_with(clip, || Ok(json!({"copied": true})))
        })
        .unwrap();
    got.unwrap()
}

fn listed(state: &DaemonState) -> Vec<String> {
    let history = state.handle("history.list", &json!({})).unwrap();
    history["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|clip| clip["id"].as_str().unwrap().to_string())
        .collect()
}

fn refused(state: &DaemonState, ids: &[uuid::Uuid]) -> String {
    state
        .paste_execute_with(&json!({"clips": ids}), |_, _| {
            panic!("a refused paste must not reach the clipboard")
        })
        .unwrap_err()
        .message
}

fn line_end() -> &'static str {
    if cfg!(windows) {
        "\r\n"
    } else {
        "\n"
    }
}

fn set_popup(state: &DaemonState, key: &str, value: &str) {
    let config = serde_json::from_value(json!({"popup": {key: value}})).unwrap();
    state.set_config(config);
}

#[test]
fn clips_join_in_the_given_order_and_history_stays_as_it_was() {
    let (_dir, state) = fresh_state("paste-many-order");
    let a = text_clip(&state, "alpha");
    let b = text_clip(&state, "beta");
    let c = text_clip(&state, "gamma");
    let before = listed(&state);
    assert_eq!(
        joined(&state, &[c, a, b]),
        ["gamma", "alpha", "beta"].join(line_end())
    );
    assert_eq!(listed(&state), before, "nothing stored, nothing moved");
}

#[test]
fn each_separator_setting_is_applied() {
    let (_dir, state) = fresh_state("paste-many-separator");
    let a = text_clip(&state, "a");
    let b = text_clip(&state, "b");
    let blank = line_end().repeat(2);
    for (name, separator) in [
        ("newline", line_end()),
        ("blank_line", blank.as_str()),
        ("space", " "),
        ("tab", "\t"),
        ("comma", ","),
        ("nothing", ""),
    ] {
        set_popup(&state, "paste_separator", name);
        assert_eq!(joined(&state, &[a, b]), format!("a{separator}b"), "{name}");
    }
}

#[test]
fn a_file_list_joins_as_its_paths() {
    let (_dir, state) = fresh_state("paste-many-files");
    let files = store_clip(
        &state,
        "text/uri-list",
        b"file:///tmp/one.txt\r\nfile:///tmp/two.txt\r\n",
    );
    let note = text_clip(&state, "note");
    let paths = if cfg!(windows) {
        ["\\tmp\\one.txt", "\\tmp\\two.txt"]
    } else {
        ["/tmp/one.txt", "/tmp/two.txt"]
    };
    assert_eq!(
        joined(&state, &[files, note]),
        [paths[0], paths[1], "note"].join(line_end())
    );
}

#[test]
fn a_gone_a_picture_or_an_oversized_join_is_refused_before_the_clipboard() {
    let (_dir, state) = fresh_state("paste-many-refused");
    let a = text_clip(&state, "aaaaaa");
    let b = text_clip(&state, "bbbbbb");
    let picture = store_clip(&state, "image/png", &[0x89, b'P', b'N', b'G']);
    let gone = text_clip(&state, "gone");
    state
        .handle("history.delete", &json!({"clip": gone}))
        .unwrap();
    let message = refused(&state, &[a, gone]);
    assert!(message.contains("no longer"), "{message}");
    let message = refused(&state, &[a, uuid::Uuid::now_v7()]);
    assert!(message.contains("no longer"), "{message}");
    let message = refused(&state, &[a, picture]);
    assert!(message.contains("picture"), "{message}");
    let config = serde_json::from_value(json!({"monitor": {"max_bytes": 10}})).unwrap();
    state.set_config(config);
    let message = refused(&state, &[a, b]);
    assert!(message.contains("too large"), "{message}");
}

#[test]
fn one_call_deletes_every_listed_clip() {
    let (_dir, state) = fresh_state("delete-many");
    let a = text_clip(&state, "a");
    let b = text_clip(&state, "b");
    let c = text_clip(&state, "c");
    let reply = state
        .handle("history.delete", &json!({"clips": [a, c]}))
        .unwrap();
    assert_eq!(reply["deleted"], true);
    assert_eq!(listed(&state), [b.to_string()]);
}

#[cfg(linux_x11)]
#[test]
fn restore_clipboard_puts_the_old_value_back_after_a_joined_paste() {
    use crate::primary_paste_tests::{private_server, scratch_window};
    use clipmonger_backend_x11::{X11Paste, X11Transfer};
    use clipmonger_platform::paste_policy::PasteMethod;
    use clipmonger_platform::traits::ClipboardTransfer as _;
    use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle};

    let Some((_server, display)) = private_server() else {
        return;
    };
    let (_conn, window) = scratch_window(&display);
    let (_dir, state) = fresh_state("paste-many-restore");
    let a = text_clip(&state, "alpha");
    let b = text_clip(&state, "beta");
    let config = serde_json::from_value(json!({"popup": {"restore_clipboard": true}})).unwrap();
    state.set_config(config);
    let clipboard = X11Transfer::connect(Some(&display)).unwrap();
    let old = vec![(
        "text/plain;charset=utf-8".to_string(),
        b"old value".to_vec(),
    )];
    clipboard.write(&old).unwrap();
    let target = PasteTarget {
        app: AppId {
            exe: "editor".into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: PlatformHandle::X11Window(u64::from(window)),
        captured_ms: now_ms(),
    };
    let mut delivered = false;
    state
        .paste_execute_with(&json!({"clips": [a, b]}), |clip, payloads| {
            state
                .deliver_x11_resolved_with_factory(
                    clip.0,
                    &target,
                    payloads,
                    PasteMethod::CtrlV,
                    false,
                    || Ok(Box::new(X11Paste::connect(Some(&display))?)),
                )
                .unwrap();
            delivered = true;
            Ok(json!({"pasted": true}))
        })
        .unwrap();
    assert!(delivered);
    let now = X11Transfer::connect(Some(&display))
        .unwrap()
        .read("text/plain;charset=utf-8", 1024)
        .unwrap();
    assert_eq!(now, b"old value");
}
