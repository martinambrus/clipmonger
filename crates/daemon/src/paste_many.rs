//! Several history clips in one call: pasted as one text, or deleted.
use super::{DaemonState, IpcError, Value};
use clipmonger_core::config::PasteSeparator;

fn refused(message: &str) -> IpcError {
    IpcError::new("unavailable", format!("paste.execute: {message}"))
}

fn separator_text(separator: PasteSeparator) -> &'static str {
    // Matches the line ends a file list is given in.
    let (line, blank) = if cfg!(windows) {
        ("\r\n", "\r\n\r\n")
    } else {
        ("\n", "\n\n")
    };
    match separator {
        PasteSeparator::Newline => line,
        PasteSeparator::BlankLine => blank,
        PasteSeparator::Space => " ",
        PasteSeparator::Tab => "\t",
        PasteSeparator::Comma => ",",
        PasteSeparator::Nothing => "",
    }
}

impl DaemonState {
    /// The clips a `clips` param names, in its order; `None` for one that is
    /// gone.
    pub(super) fn requested_clips(&self, ids: &Value) -> Result<Vec<Option<uuid::Uuid>>, IpcError> {
        let invalid = || IpcError::new("bad_params", "clips must list clip ids".to_string());
        ids.as_array()
            .filter(|list| !list.is_empty())
            .ok_or_else(invalid)?
            .iter()
            .map(|id| self.find_clip(id.as_str().ok_or_else(invalid)?))
            .collect()
    }

    /// The plain texts of the `clips` list joined by the configured
    /// separator, as the one payload to paste. Nothing is stored.
    pub(super) fn joined_payloads(&self, ids: &Value) -> Result<Vec<(String, Vec<u8>)>, IpcError> {
        let (separator, max_bytes) = self
            .config
            .lock()
            .map(|config| (config.popup.paste_separator, config.monitor.max_bytes))
            .map_err(|_| IpcError::new("internal", "config poisoned".to_string()))?;
        let separator = separator_text(separator);
        let ids = self.requested_clips(ids)?;
        let store = self.store_read()?;
        let store = store
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
        let mut joined = String::new();
        for (index, id) in ids.into_iter().enumerate() {
            let gone = || refused("a selected clip no longer exists");
            let (_, payloads) = store
                .get_clip(id.ok_or_else(gone)?)
                .map_err(|e| IpcError::new("backend", e.to_string()))?
                .filter(|(clip, _)| !clip.removed)
                .ok_or_else(gone)?;
            let text = clipmonger_core::plain_text::plain_text(&payloads)
                .ok_or_else(|| refused("a picture has no text and cannot be pasted together"))?;
            if index > 0 {
                joined.push_str(separator);
            }
            joined.push_str(&text);
            // Checked as it grows, so a long list cannot pile up first.
            if joined.len() as u64 > max_bytes {
                return Err(refused(
                    "the selected clips are too large to paste together",
                ));
            }
        }
        Ok(vec![(
            "text/plain;charset=utf-8".to_string(),
            joined.into_bytes(),
        )])
    }

    /// Erase every listed clip, as one `history.delete` each would.
    pub(super) fn delete_clips(&self, ids: &Value) -> Result<Value, IpcError> {
        // All ids are checked before the first one is erased.
        let found = self.requested_clips(ids)?;
        let found: Vec<_> = found.into_iter().flatten().collect();
        let live = self.live_clips(&found);
        // One clipboard step for the whole list.
        let ((), clipboard) = self.removing(Some(&found), || {
            let store = self.store_read()?;
            let store = store
                .as_ref()
                .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
            for id in &found {
                store
                    .soft_delete(*id)
                    .map_err(|e| IpcError::new("backend", e.to_string()))?;
            }
            Ok(())
        })?;
        self.notify_history_deleted(&live);
        Ok(serde_json::json!({"deleted": true, "clipboard": clipboard}))
    }
}
