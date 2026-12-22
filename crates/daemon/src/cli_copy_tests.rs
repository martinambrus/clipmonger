use super::dispatch_delivery;
#[cfg(linux_x11)]
use super::{DaemonState, PermanentX11Engine, Store};
use crate::test_dir::TestDir;

#[test]
fn clipboard_delivery_never_enters_paste_or_restore_path() {
    let copied = std::cell::Cell::new(0);
    let result = dispatch_delivery(
        &serde_json::json!({"deliver":"clipboard", "target":"invalid", "picked_ms":0}),
        || {
            copied.set(copied.get() + 1);
            Ok(serde_json::json!({"copied":true}))
        },
        || panic!("paste path captures focus, sends a key and schedules restore"),
    )
    .unwrap();
    assert_eq!(copied.get(), 1);
    assert_eq!(result["copied"], true);
    assert!(dispatch_delivery(
        &serde_json::json!({"deliver":"typo"}),
        || panic!(),
        || panic!()
    )
    .is_err());
}

#[cfg(linux_x11)]
#[test]
fn copy_x11_uses_retained_engine_without_key_or_restore() {
    use clipmonger_platform::types::{PasteTarget, Result};
    use std::sync::{Arc, Mutex};
    struct Engine(Arc<Mutex<Vec<clipmonger_platform::types::PayloadMap>>>);
    impl PermanentX11Engine for Engine {
        fn serving_health(&self) -> Result<bool> {
            Ok(true)
        }
        fn deliver(&self, _: &PasteTarget, _: uuid::Uuid, _: &[(String, Vec<u8>)]) -> Result<()> {
            panic!("copy must never send paste keys or restore the old clipboard")
        }
        fn copy(
            &self,
            payloads: &[(String, Vec<u8>)],
            write: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
        ) -> Result<()> {
            write(false, payloads, &mut || {
                self.0.lock().unwrap().push(payloads.to_vec());
                Ok(())
            })
        }
    }
    let path = TestDir(std::env::temp_dir().join(format!("cli-copy-{}", uuid::Uuid::now_v7())));
    let state = DaemonState::new(Store::open(&path).unwrap());
    let writes = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&writes);
    let payloads = [
        ("text/plain".to_string(), b"copied".to_vec()),
        ("text/html".to_string(), b"<b>copied</b>".to_vec()),
    ];
    state
        .copy_x11_with_factory(&payloads, || Ok(Box::new(Engine(observed))))
        .unwrap();
    state
        .copy_x11_with_factory(&payloads, || panic!("daemon retains the selection owner"))
        .unwrap();
    let projected = DaemonState::x11_projection(&payloads);
    let hash = clipmonger_core::hash::content_hash(&projected);
    assert!(state.self_writes.lock().unwrap().should_suppress_from(
        &hash,
        None,
        state.self_write_now(),
        Some("x11")
    ));
    assert_eq!(
        *writes.lock().unwrap(),
        vec![payloads.to_vec(), payloads.to_vec()]
    );
}

#[test]
fn successful_copy_bumps_recency_and_failure_preserves_it() {
    let path = TestDir(std::env::temp_dir().join(format!("copy-recency-{}", uuid::Uuid::now_v7())));
    let state = super::DaemonState::new(super::Store::open(&path).unwrap());
    let super::IngestOutcome::Stored(id) = state
        .ingest_capture_id(
            "clipmonger-cli",
            false,
            &[("text/plain".into(), b"old".to_vec())],
            false,
        )
        .unwrap()
    else {
        panic!("clip must be stored");
    };
    state
        .ingest_capture_id(
            "clipmonger-cli",
            false,
            &[("text/plain".into(), b"new".to_vec())],
            false,
        )
        .unwrap();
    state
        .with_store(|store| {
            store
                .bump_clip(id, 1)
                .map_err(|error| super::IpcError::new(error.code(), error.to_string()))
        })
        .unwrap();
    let latest = state
        .handle("history.list", &serde_json::json!({}))
        .unwrap();
    let other = uuid::Uuid::parse_str(latest["clips"][0]["id"].as_str().unwrap()).unwrap();
    state
        .with_store(|store| {
            store
                .bump_clip(other, 2)
                .map_err(|error| super::IpcError::new(error.code(), error.to_string()))
        })
        .unwrap();
    let clip = clipmonger_platform::types::ClipRef(id);
    state
        .copy_clip_with(clip, || {
            Ok(serde_json::json!({"copied":true,"format":"text/plain"}))
        })
        .unwrap();
    let latest = state
        .handle("history.list", &serde_json::json!({}))
        .unwrap();
    assert_eq!(latest["clips"][0]["id"], id.to_string());
    state
        .with_store(|store| {
            store
                .bump_clip(id, 1)
                .map_err(|error| super::IpcError::new(error.code(), error.to_string()))
        })
        .unwrap();
    assert!(state
        .copy_clip_with(clip, || Err(super::IpcError::new(
            "unavailable",
            "copy failed".into()
        )))
        .is_err());
    let latest = state
        .handle("history.list", &serde_json::json!({}))
        .unwrap();
    assert_ne!(latest["clips"][0]["id"], id.to_string());
}

#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend
))]
#[test]
fn clipboard_delivery_routes_through_public_handlers_headless() {
    let path = TestDir(std::env::temp_dir().join(format!("copy-routing-{}", uuid::Uuid::now_v7())));
    let state = super::DaemonState::new(super::Store::open(&path).unwrap());
    let super::IngestOutcome::Stored(id) = state
        .ingest_capture_id(
            "clipmonger-cli",
            false,
            &[("text/plain".into(), b"routing".to_vec())],
            false,
        )
        .unwrap()
    else {
        panic!("clip must be stored");
    };
    let permanent = state
        .handle(
            "permanent.from_clip",
            &serde_json::json!({"clip":id,"group":"test","name":"copy"}),
        )
        .unwrap();
    for (method, params) in [
        (
            "paste.execute",
            serde_json::json!({"clip":id,"deliver":"clipboard"}),
        ),
        (
            "permanent.exec",
            serde_json::json!({"id":permanent["permanent"]["id"],"deliver":"clipboard"}),
        ),
    ] {
        let error = state.handle(method, &params).unwrap_err();
        assert_eq!(error.code, "unavailable");
        assert_eq!(
            error.message,
            "copy unavailable: no clipboard write backend is running"
        );
    }
}
