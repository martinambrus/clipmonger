//! Clipboard delivery branches before any target capture, input or restore.
#[cfg(linux_wayland)]
use super::x11_session_or_absent;
#[cfg(all(windows, feature = "backend-windows"))]
use super::WindowsWriteObserver;
#[cfg(linux_x11)]
use super::{x11_session, PermanentX11Engine};
use super::{DaemonState, IpcError, Value};

pub(super) fn dispatch_delivery(
    params: &Value,
    copy: impl FnOnce() -> Result<Value, IpcError>,
    paste: impl FnOnce() -> Result<Value, IpcError>,
) -> Result<Value, IpcError> {
    match params.get("deliver") {
        None => paste(),
        Some(Value::String(mode)) if mode == "paste" => paste(),
        Some(Value::String(mode)) if mode == "clipboard" => copy(),
        _ => Err(IpcError::new(
            "bad_params",
            "deliver must be paste or clipboard".into(),
        )),
    }
}

/// Tell the user a copy is on the clipboard, for a caller that shows nothing
/// itself (the tray menu) and so asked with `notify`.
pub(super) fn notify_after_copy(
    params: &Value,
    result: Result<Value, IpcError>,
    notify: impl FnOnce(),
) -> Result<Value, IpcError> {
    if result.is_ok()
        && params.get("deliver").and_then(Value::as_str) == Some("clipboard")
        && params.get("notify").and_then(Value::as_bool) == Some(true)
    {
        notify();
    }
    result
}

impl DaemonState {
    pub(super) fn copy_clip_with(
        &self,
        clip: clipmonger_platform::types::ClipRef,
        copy: impl FnOnce() -> Result<Value, IpcError>,
    ) -> Result<Value, IpcError> {
        let result = copy()?;
        let _ = self.store_read().ok().and_then(|store| {
            store
                .as_ref()
                .and_then(|store| store.bump_clip(clip.0, super::recency_ms()).ok())
        });
        Ok(result)
    }

    #[allow(clippy::unused_self)]
    pub(super) fn copy_payloads(&self, payloads: &[(String, Vec<u8>)]) -> Result<Value, IpcError> {
        let copied = copy_result(payloads);
        #[cfg(all(windows, feature = "backend-windows"))]
        if self.caps.has_backend("windows") {
            let observer = WindowsWriteObserver(self);
            clipmonger_backend_windows::paste::ClipboardSwap::begin_with(
                payloads,
                false,
                Some(&observer),
            )
            .map_err(|error| copy_error(&error))?;
            return Ok(copied);
        }
        #[cfg(linux_x11)]
        if x11_session() && self.caps.has_backend("x11") {
            self.copy_x11_with_factory(payloads, || {
                Ok(Box::new(clipmonger_backend_x11::X11Paste::connect(None)?))
            })
            .map_err(|error| copy_error(&error))?;
            return Ok(copied);
        }
        #[cfg(linux_wayland)]
        {
            let has_data = self.caps.has_backend("wayland")
                && clipmonger_backend_wayland::probe_current().protocol
                    != clipmonger_backend_wayland::probe::Protocol::None;
            if has_data {
                let paste = clipmonger_backend_wayland::WlPaste::new(true);
                let offered = clipmonger_backend_wayland::transfer::with_text_twin(payloads);
                self.wayland_self_write(&offered, || paste.paste_payloads(&offered))
                    .map_err(|error| copy_error(&error))?;
                return Ok(copied);
            }
            if !x11_session_or_absent() {
                if let Some(result) = self.copy_via_extension(payloads) {
                    if result.is_ok() {
                        self.wrote_by_extension(payloads);
                    }
                    return result;
                }
            }
        }
        #[cfg(macos_backend)]
        if self.caps.has_backend("macos") {
            let transfer =
                clipmonger_backend_macos::MacTransfer::new().map_err(|error| copy_error(&error))?;
            self.self_write_with(payloads, None, "macos", || transfer.write_counted(payloads))
                .map_err(|error| copy_error(&error))?;
            return Ok(copied);
        }
        let _ = (payloads, copied);
        Err(IpcError::new(
            "unavailable",
            "copy unavailable: no clipboard write backend is running".into(),
        ))
    }

    #[cfg(linux_x11)]
    pub(super) fn copy_x11_with_factory(
        &self,
        payloads: &[(String, Vec<u8>)],
        factory: impl FnOnce() -> clipmonger_platform::types::Result<Box<dyn PermanentX11Engine>>,
    ) -> clipmonger_platform::types::Result<()> {
        let mut cache = self.permanent_x11_engine.lock().map_err(|_| {
            clipmonger_platform::types::Error::Unavailable(
                "X11 clipboard engine state unavailable".into(),
            )
        })?;
        if let Some(existing) = cache.engine.as_mut() {
            if !existing.serving_health()? {
                existing.close_dead_serving()?;
                cache.engine.take();
            }
        }
        if cache.engine.is_none() {
            cache.engine = Some(factory()?);
        }
        cache
            .engine
            .as_deref()
            .ok_or_else(|| {
                clipmonger_platform::types::Error::Unavailable(
                    "X11 clipboard engine unavailable".into(),
                )
            })?
            .copy(payloads, &mut |_, payload, write| {
                self.x11_self_write(payload, write)
            })
    }
}

#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend
))]
fn copy_error(error: &clipmonger_platform::types::Error) -> IpcError {
    IpcError::new("unavailable", format!("copy: {error}"))
}

fn copy_result(payloads: &[(String, Vec<u8>)]) -> Value {
    let (mime, _) = super::popup::assist_payload(payloads).expect("nonempty copy payloads");
    serde_json::to_value(clipmonger_ipc::proto::methods::CopyResult {
        copied: true,
        format: mime.to_string(),
    })
    .expect("plain fields serialize")
}
