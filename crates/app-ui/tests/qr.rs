#![cfg(feature = "gui")]

use clipmonger_app_ui::qr::{encode, module_pixels};
use clipmonger_core::plain_text::plain_text;

#[test]
fn qr_selects_full_text_and_file_paths() {
    let payload = |mime: &str, text: &str| (mime.to_string(), text.as_bytes().to_vec());
    let full = format!("first line\n{}", "tail".repeat(100));
    assert_eq!(
        plain_text(&[
            payload("text/html", "<b>rich</b>"),
            payload("text/plain;charset=utf-8", &full)
        ]),
        Some(full)
    );
    let paths = plain_text(&[payload(
        "text/uri-list",
        "# comment\r\nfile:///tmp/My%20Notes.txt\r\nfile:///tmp/b\r\n",
    )])
    .unwrap();
    let expected = if cfg!(windows) {
        vec!["\\tmp\\My Notes.txt", "\\tmp\\b"]
    } else {
        vec!["/tmp/My Notes.txt", "/tmp/b"]
    };
    assert_eq!(paths.lines().collect::<Vec<_>>(), expected);
    assert_eq!(plain_text(&[("image/png".into(), vec![137, 80])]), None);
}

#[test]
fn qr_capacity_is_utf8_bytes_at_level_l() {
    for text in ["x".repeat(2953), format!("{}x", "é".repeat(1476))] {
        assert_eq!(text.len(), 2953);
        assert!(encode(&text).is_ok());
    }
    for text in ["x".repeat(2954), "é".repeat(1477), "1".repeat(2954)] {
        assert!(encode(&text).is_err());
    }
    assert!(encode("").is_err());
}

#[test]
#[allow(clippy::cast_precision_loss)]
fn qr_grid_is_nonempty_square_and_uses_physical_pixels() {
    let grid = encode("https://example.com/qr").unwrap();
    assert!(grid.width >= 21);
    assert_eq!(grid.modules.len(), grid.width * grid.width);
    assert!(grid.modules.iter().any(|dark| *dark));
    assert!(grid.modules.iter().any(|dark| !*dark));
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let pixels = module_pixels(grid.width, 400.0, scale).unwrap();
        assert!(pixels >= 3);
        assert!((pixels * (grid.width + 8)) as f32 <= 400.0 * scale);
    }
    assert_eq!(module_pixels(grid.width, 20.0, 1.0), None);
}

#[test]
fn qr_bridge_fetch_is_opt_in_and_preserves_reply_correlation() {
    use clipmonger_app_ui::ipc_bridge::{self, Bridge, UiCmd, UiEvent};
    use clipmonger_ipc::proto::IpcError;
    use serde_json::{json, Value};
    struct Refuse;
    impl ipc_bridge::Transport for Refuse {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
            assert_eq!(method, "history.get");
            assert_eq!(params["plain_text"], true);
            assert_eq!(
                params["plain_text_max_bytes"],
                clipmonger_app_ui::qr::MAX_BYTES
            );
            Err(IpcError::new("unavailable", "gone".into()))
        }
    }
    let id = uuid::Uuid::from_u128(42);
    let (cmds, events) = Bridge::spawn(Box::new(Refuse));
    cmds.send(UiCmd::QrText(id, 17)).unwrap();
    let event = events
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(matches!(event, UiEvent::QrText(clip, 17, Err(_)) if clip == id));
    assert_eq!(
        ipc_bridge::params_for(&UiCmd::QrText(id, 18)),
        json!({"clip":id,"plain_text":true,"plain_text_max_bytes":clipmonger_app_ui::qr::MAX_BYTES})
    );
    assert_eq!(
        ipc_bridge::params_for(&UiCmd::HistoryGet(id)),
        json!({"clip":id})
    );
}
