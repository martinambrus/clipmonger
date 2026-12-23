//! Script input shares the capture storage and policy helpers without GNOME routing.
use super::{
    capture, now_ms, recency_ms, report_source_ignored, short_windows_capture,
    trim_text_terminators, valid_capture_mime, DaemonState, IngestOutcome, IpcError, OversizeEntry,
    Value,
};
use clipmonger_core::config::FileFallback;

impl DaemonState {
    pub(super) fn handle_history_add(&self, params: &Value) -> Result<Value, IpcError> {
        let assembled = {
            let upload = params
                .get("upload")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mime = params
                .get("mime")
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.expire_uploads(now_ms());
            let mut blobs = self.uploads();
            // Claim before validation so every error drops the staged input.
            let assembled = blobs.remove(&(upload.to_string(), mime.to_string()));
            blobs.retain(|(owner, _), _| owner != upload);
            assembled
        };
        let mime = params
            .get("mime")
            .and_then(Value::as_str)
            .filter(|mime| valid_capture_mime(mime))
            .ok_or_else(|| {
                IpcError::new("bad_params", "history.add: valid mime required".into())
            })?;
        let size = params
            .get("bytes")
            .and_then(Value::as_u64)
            .filter(|size| *size > 0)
            .ok_or_else(|| {
                IpcError::new("bad_params", "history.add: nonempty input required".into())
            })?;
        let cfg = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".into()))?
            .clone();
        if self.capture_paused()? {
            return Err(refused(match cfg.file_fallback {
                Some(FileFallback::Nothing) => "config.toml cannot be read",
                _ => "monitoring paused",
            }));
        }
        if report_source_ignored(Some("clipmonger-cli"), &cfg) {
            return Err(refused("app"));
        }
        if !capture::wanted_format(mime, &cfg.monitor.formats) {
            return Err(refused("format disabled"));
        }
        if cfg.privacy.strict && !capture::plain_text(mime) {
            self.record_privacy_skip("strict", false, false)?;
            return Err(refused("strict privacy"));
        }
        if cfg.monitor.exceeds_format_limit(mime, size) {
            return Err(refused("format_limit"));
        }
        if size <= cfg.monitor.max_bytes && assembled.is_none() && params.get("upload").is_none() {
            let mut error = IpcError::new(
                "upload_required",
                "history.add: limits changed; retry with the complete input upload".into(),
            );
            error.retryable = true;
            return Err(error);
        }
        let outcome = if clipmonger_core::policy::needs_stub(size, cfg.monitor.max_bytes) {
            self.ingest_oversize_id(
                "clipmonger-cli",
                &[OversizeEntry {
                    mime: mime.into(),
                    bytes_hint: Some(size),
                }],
                recency_ms(),
                clipmonger_core::entropy::random_u64,
                false,
            )?
        } else {
            let bytes = assembled
                .filter(|asm| asm.done && asm.data.len() as u64 == size)
                .map(|asm| asm.data)
                .ok_or_else(|| {
                    IpcError::new(
                        "bad_params",
                        "history.add: finished upload with matching size required".into(),
                    )
                })?;
            let payloads = [(mime.to_string(), bytes)];
            let trimmed = trim_text_terminators(&payloads);
            if short_windows_capture("windows", cfg.monitor.min_len, &trimmed) {
                if self.blank_capture(&trimmed, false, false)? {
                    return Err(refused("blank"));
                }
                return Err(refused("short: below monitor.min_len"));
            }
            self.ingest_capture_id("clipmonger-cli", false, &payloads, false)?
        };
        let id = match outcome {
            IngestOutcome::Stored(id) => id,
            IngestOutcome::Skipped(reason) => return Err(refused(reason)),
        };
        Ok(serde_json::json!({"id":id}))
    }
}

fn refused(reason: &str) -> IpcError {
    // Script users read this; the other reasons are already words.
    let reason = match reason {
        "format_limit" => "over the size limit for this format",
        reason => reason,
    };
    IpcError::new("refused", format!("history.add: {reason}"))
}
