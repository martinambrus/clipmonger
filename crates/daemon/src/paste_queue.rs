//! The paste queue: marked clips handed out one per hotkey press. It lives in
//! memory only.
use std::collections::VecDeque;
use std::sync::{MutexGuard, PoisonError};

use clipmonger_platform::types::ClipRef;

use super::{now_ms, with_pasteable_payloads, DaemonState, IpcError, Value, PASTE_QUEUE_ID};

/// A queue neither started nor pasted from for this long is dropped.
const IDLE_MS: i64 = 10 * 60 * 1000;

#[derive(Default)]
pub(super) struct PasteQueue {
    ids: VecDeque<uuid::Uuid>,
    used_ms: i64,
    /// Tells a queue started during a delivery from the one delivered from.
    started: u64,
    /// A delivery is running: further presses are dropped.
    busy: bool,
}

/// Holds the queue busy for one delivery, however it ends.
struct Delivery<'a>(&'a DaemonState);

impl Drop for Delivery<'_> {
    fn drop(&mut self) {
        self.0.queue().busy = false;
    }
}

fn unavailable(message: &str) -> IpcError {
    IpcError::new("unavailable", format!("paste queue: {message}"))
}

impl DaemonState {
    fn queue(&self) -> MutexGuard<'_, PasteQueue> {
        self.paste_queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn queue_hotkey(&self) -> String {
        self.config.lock().map_or_else(
            |_| String::new(),
            |config| config.popup.queue_hotkey.trim().to_string(),
        )
    }

    /// `paste.queue_start` and `paste.queue_cancel`.
    pub(super) fn handle_paste_queue(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Value, IpcError> {
        if method == "paste.queue_start" {
            return self.start_paste_queue(params.get("clips"));
        }
        self.end_paste_queue();
        Ok(serde_json::json!({"ok": true}))
    }

    /// A `history.*` method; a delete or clear also takes its clips out of
    /// the queue at once.
    pub(super) fn handle_queued_history(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Value, IpcError> {
        let result = self.handle_history(method, params);
        if matches!(method, "history.delete" | "history.clear") {
            self.refresh_paste_queue(now_ms());
        }
        result
    }

    /// The listed clips, in that order, replace the queue.
    fn start_paste_queue(&self, ids: Option<&Value>) -> Result<Value, IpcError> {
        let ids = self.requested_clips(ids.unwrap_or(&Value::Null))?;
        {
            let mut queue = self.queue();
            queue.ids = ids.into_iter().flatten().collect();
            queue.used_ms = now_ms();
            queue.started += 1;
        }
        self.notify_caps_changed();
        let remaining = self.refresh_paste_queue(now_ms());
        if remaining == 0 {
            return Err(unavailable("the selected clips no longer exist"));
        }
        Ok(serde_json::json!({"remaining": remaining}))
    }

    pub(super) fn end_paste_queue(&self) {
        let ended = !std::mem::take(&mut self.queue().ids).is_empty();
        if ended {
            self.notify_caps_changed();
        }
    }

    /// Drop an idle queue and clips deleted since they were queued; the
    /// number still waiting. A change is pushed to the UI.
    pub(super) fn refresh_paste_queue(&self, now: i64) -> usize {
        let (waiting, used_ms) = {
            let queue = self.queue();
            (queue.ids.clone(), queue.used_ms)
        };
        if waiting.is_empty() {
            return 0;
        }
        let idle = now.saturating_sub(used_ms) >= IDLE_MS;
        let gone: Vec<uuid::Uuid> = if idle {
            waiting.into_iter().collect()
        } else {
            // Kept while the store cannot say.
            self.store_read().map_or_else(
                |_| Vec::new(),
                |guard| {
                    guard.as_ref().map_or_else(Vec::new, |store| {
                        waiting
                            .into_iter()
                            .filter(|id| matches!(store.is_live_clip(*id), Ok(false)))
                            .collect()
                    })
                },
            )
        };
        let (remaining, changed) = {
            let mut queue = self.queue();
            let before = queue.ids.len();
            queue.ids.retain(|id| !gone.contains(id));
            (queue.ids.len(), queue.ids.len() != before)
        };
        if changed {
            self.notify_caps_changed();
        }
        remaining
    }

    /// Whether a press of the queue hotkey has something to paste now.
    pub(super) fn paste_queue_ready(&self) -> bool {
        self.refresh_paste_queue(now_ms()) > 0 && !self.queue().busy
    }

    /// [`Self::execute_permanent_with`] for any hotkey id: `deliver` also
    /// learns which history clip it pastes (none for the other ids).
    pub(super) fn execute_hotkey_with<T>(
        &self,
        id: uuid::Uuid,
        expected_chord: Option<&str>,
        deliver: impl FnOnce(ClipRef, &[(String, Vec<u8>)]) -> Result<T, IpcError>,
    ) -> Result<T, IpcError> {
        if id != PASTE_QUEUE_ID {
            return self.execute_permanent_with(id, expected_chord, |payloads| {
                deliver(ClipRef(id), payloads)
            });
        }
        let chord = self.queue_hotkey();
        if chord.is_empty() || expected_chord.is_some_and(|wanted| wanted != chord) {
            return Err(IpcError::new(
                "unavailable",
                "permanent hotkey changed".into(),
            ));
        }
        self.deliver_queued(deliver)
    }

    /// Hand the next clip to `deliver`; it leaves the queue once delivered.
    fn deliver_queued<T>(
        &self,
        deliver: impl FnOnce(ClipRef, &[(String, Vec<u8>)]) -> Result<T, IpcError>,
    ) -> Result<T, IpcError> {
        self.refresh_paste_queue(now_ms());
        let (id, started) = {
            let mut queue = self.queue();
            if queue.busy {
                return Err(unavailable("a paste is still running"));
            }
            let id = *queue.ids.front().ok_or_else(|| unavailable("empty"))?;
            queue.busy = true;
            queue.used_ms = now_ms();
            (id, queue.started)
        };
        let _delivery = Delivery(self);
        let (_, payloads) = self
            .store_read()?
            .as_ref()
            .ok_or_else(|| unavailable("store unavailable"))?
            .get_clip(id)
            .map_err(|e| IpcError::new("backend", e.to_string()))?
            .filter(|(clip, _)| !clip.removed)
            .ok_or_else(|| unavailable("the next clip no longer exists"))?;
        let result = with_pasteable_payloads(&payloads, || {
            self.remember_written(&[id], &payloads);
            deliver(ClipRef(id), &payloads)
        })?;
        {
            let mut queue = self.queue();
            if queue.started == started && queue.ids.front() == Some(&id) {
                queue.ids.pop_front();
                queue.used_ms = now_ms();
            }
        }
        self.notify_caps_changed();
        Ok(result)
    }
}
