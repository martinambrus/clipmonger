//! `permanent-list` against a scripted daemon that answers in pages.

#![cfg(unix)]

mod support;

use serde_json::{json, Value};

#[test]
fn every_page_is_read_and_each_clip_named_once() {
    let first = json!({
        "permanents": [{"id": "a"}],
        "extra_hotkeys": [{"id": "plain", "hotkey": "p"}, {"id": "b", "hotkey": "b"}],
        "truncated": true,
        "next_offset": 1,
        "oversized": 0,
    });
    let second = json!({
        "permanents": [{"id": "b"}],
        "extra_hotkeys": [{"id": "plain", "hotkey": "p"}],
        "truncated": false,
        "next_offset": null,
        "oversized": 1,
    });
    let (output, requests) = support::run(
        &["permanent-list"],
        &[],
        vec![("permanent.list", first), ("permanent.list", second)],
    );
    assert!(output.status.success());
    assert_eq!(requests[2]["params"], json!({"offset": 1}));
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        reply,
        json!({
            "permanents": [{"id": "a"}, {"id": "b"}],
            "extra_hotkeys": [{"id": "plain", "hotkey": "p"}],
            "truncated": false,
            "next_offset": null,
            "oversized": 1,
        })
    );
}
