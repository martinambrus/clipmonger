//! The clipboard of GNOME Wayland, which only the Shell extension can reach.
//! It compares and writes in one turn of its own, so there is nothing to
//! read here: content is named by the tokens the extension handed out.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use clipmonger_platform::live::{LiveClipboard, LiveSelection, Replaced, Replacement};
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, Error, Result};
use serde_json::{json, Value};

use crate::DaemonState;

pub(super) struct ExtensionLive<'a> {
    state: &'a DaemonState,
    written: Mutex<Option<String>>,
}

impl<'a> ExtensionLive<'a> {
    pub(super) fn new(state: &'a DaemonState) -> Self {
        Self {
            state,
            written: Mutex::new(None),
        }
    }
}

impl LiveClipboard for ExtensionLive<'_> {
    /// `None` without a listening extension: the clipboard stays as it is.
    fn open(&self, deadline: Instant) -> Result<Option<Box<dyn LiveSelection + '_>>> {
        if !self.state.extension_clears() {
            return Ok(None);
        }
        Ok(Some(Box::new(Selection {
            live: self,
            token: None,
            deadline,
            event: CaptureEvent {
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: Vec::new(),
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
                ignored_app: false,
            },
        })))
    }

    fn written_token(&self) -> Option<String> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Selection<'a> {
    live: &'a ExtensionLive<'a>,
    token: Option<String>,
    deadline: Instant,
    event: CaptureEvent,
}

impl LiveSelection for Selection<'_> {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }

    fn read(&mut self, _mime: &str, _max_bytes: u64) -> Result<Vec<u8>> {
        Err(Error::Unsupported("only the extension can read".into()))
    }

    fn recall(&mut self, token: &str) -> bool {
        self.token = Some(token.to_string());
        true
    }

    fn replace_if_unchanged(self: Box<Self>, with: Replacement<'_>) -> Replaced {
        let Some(token) = self.token else {
            return Replaced::Unknown;
        };
        let mut params = json!({ "token": token });
        if let Replacement::Content(payloads) = with {
            let Some((mime, bytes)) = crate::popup::assist_payload(payloads) else {
                return Replaced::Unknown;
            };
            params["mime"] = Value::from(mime);
            params["data_b64"] = Value::from(crate::encode_thumbnail_png(bytes));
        }
        let Some(answer) = self
            .live
            .state
            .ask_extension_to_clear(params, self.deadline)
        else {
            return Replaced::Unknown;
        };
        match answer["result"].as_str() {
            Some("done") => {
                *self
                    .live
                    .written
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) =
                    answer["token"].as_str().map(str::to_string);
                Replaced::Done
            }
            Some("changed") => Replaced::Changed,
            _ => Replaced::Unknown,
        }
    }
}
