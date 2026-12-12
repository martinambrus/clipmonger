use super::dispatch_delivery;
#[cfg(linux_x11)]
use super::{DaemonState, PermanentX11Engine, Store};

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
            write(payloads, &mut || {
                self.0.lock().unwrap().push(payloads.to_vec());
                Ok(())
            })
        }
    }
    let path = std::env::temp_dir().join(format!("cli-copy-{}", uuid::Uuid::now_v7()));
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
    assert_eq!(
        *writes.lock().unwrap(),
        vec![payloads.to_vec(), payloads.to_vec()]
    );
}
