//! Popup trigger path (seg-02 §6, §9): every hotkey press and `popup.open`
//! request ends here. The daemon captures the paste target at the press,
//! mints the gesture for presses only, and pushes `ui.show_popup` to the
//! UI, starting the UI when none is subscribed.

use std::time::{Duration, Instant};

#[cfg(linux_wayland)]
use clipmonger_ipc::proto::methods::CLIPBOARD_CLEAR_TOPIC;
#[cfg(linux_wayland)]
use clipmonger_ipc::proto::methods::PASTE_ASSIST_TOPIC;
use clipmonger_ipc::proto::methods::{
    ShowPopupEvent, WindowRect, CAPS_CHANGED_TOPIC, CONFIG_CHANGED_TOPIC, HISTORY_CHANGED_TOPIC,
    PERMANENTS_CHANGED_TOPIC, PLUGINS_CHANGED_TOPIC, PLUGIN_CONFIRM_TOPIC, SHOW_POPUP_TOPIC,
};
use clipmonger_ipc::proto::methods::{MACRO_CONFIRM_TOPIC, MACRO_STATE_TOPIC, UI_OPEN_TOPIC};
use clipmonger_ipc::server::{EventHub, SubscriberInfo};
use clipmonger_platform::traits::HotkeyManager;
use clipmonger_platform::types::HotkeyId;

use crate::DaemonState;

#[cfg(linux_wayland)]
static EXTENSION_WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Starts the UI process; returns whether one was started.
pub type UiLauncher = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// What asked for the popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupSource {
    /// A hotkey press: captures the target and mints a gesture.
    Press,
    /// A `popup.open` request (tray, second UI instance): neither.
    Request,
    /// A `popup.open` request asking for the target (`clipmonger-cli
    /// show-popup`): captures the target like a press, never toggles and
    /// never mints a gesture.
    CliRequest,
    /// The right button held at this point: captures the target and mints a
    /// gesture like a press, never toggles, and the popup opens there.
    Hold(i32, i32),
}

/// Presses closer together than this are one press (key repeat, or the
/// extension and the portal both reporting one chord).
const PRESS_DEBOUNCE: Duration = Duration::from_millis(300);
/// While no UI subscribes, the daemon starts at most one per this window.
const SPAWN_INTERVAL: Duration = Duration::from_secs(10);
/// How long a paste waits for the GNOME extension's answer.
#[cfg(linux_wayland)]
const ASSIST_WAIT: Duration = Duration::from_secs(3);
/// Largest clip sent inline in the `paste.assist` push (base64 must fit
/// one IPC frame); larger ones are pulled with `paste.assist_chunk`.
#[cfg(linux_wayland)]
pub(crate) const ASSIST_INLINE_BYTES: usize = 512 * 1024;
/// Largest file list sent next to the payload (`files_b64`): with an
/// inline payload at [`ASSIST_INLINE_BYTES`], both in base64 still fit one
/// IPC line.
#[cfg(linux_wayland)]
const ASSIST_FILES_BYTES: usize = 64 * 1024;
/// Raw bytes per `paste.assist_chunk` reply (base64 fits one frame).
#[cfg(linux_wayland)]
pub(crate) const ASSIST_CHUNK_BYTES: usize = 256 * 1024;
/// Toast id telling the user to press Ctrl+V (the paste was not injected).
#[cfg(linux_wayland)]
pub(crate) const PRESS_CTRL_V_TOAST: &str = "paste.press_ctrl_v";

/// Trigger-path state kept by the daemon.
#[derive(Default)]
pub(crate) struct PopupTrigger {
    hub: Option<EventHub>,
    launcher: Option<UiLauncher>,
    last_press: Option<Instant>,
    last_spawn: Option<Instant>,
    /// Extension pastes waiting for `paste.assist_done`, by request id.
    assists: std::collections::HashMap<u64, std::sync::mpsc::Sender<serde_json::Value>>,
    /// Extension clipboard steps waiting for `clipboard.clear_done`.
    clears: std::collections::HashMap<u64, std::sync::mpsc::Sender<serde_json::Value>>,
    /// Stands in for the platform's window rectangle query.
    #[cfg(test)]
    window_rect: Option<crate::window_rect::Query>,
    /// Content hashes, as the extension reports them, of the last clip it
    /// pasted (the payload, and its file list when the extension may write
    /// that instead), and when: its capture of that write is not a new copy.
    #[cfg(linux_wayland)]
    last_assist: Option<(Vec<String>, Instant)>,
    /// Bytes of a chunked extension paste, served by `paste.assist_chunk`.
    #[cfg(linux_wayland)]
    assist_data: std::collections::HashMap<u64, std::sync::Arc<Vec<u8>>>,
    #[cfg(linux_wayland)]
    next_assist: u64,
}

/// Older popup clients registered their window even where its handle is null.
fn shows_macro_questions(params: &serde_json::Value) -> bool {
    params
        .get("macro_questions")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or_else(|| {
            params.get("popup_hwnd").is_some() || params.get("popup_x11_window").is_some()
        })
}

impl DaemonState {
    /// Drop the bytes of extension pastes.
    #[cfg(linux_wayland)]
    pub(crate) fn forget_assists(&self) {
        if let Ok(mut trigger) = self.popup.lock() {
            trigger.assist_data.clear();
            trigger.last_assist = None;
        }
    }

    /// Route popup events through `hub` (call once at startup).
    pub fn attach_event_hub(&self, hub: EventHub) {
        if let Ok(mut trigger) = self.popup.lock() {
            trigger.hub = Some(hub);
        }
    }

    /// Tell `config.changed` subscribers to re-read the config. Nothing is
    /// held while none is subscribed: a subscriber reads it on connect.
    pub(crate) fn notify_config_changed(&self) {
        self.publish_event(CONFIG_CHANGED_TOPIC);
    }

    /// Tell `history.changed` subscribers (the UI) a captured clip was
    /// stored. Nothing is held: the popup lists the history when it opens.
    pub(crate) fn notify_history_changed(&self) {
        self.publish_event(HISTORY_CHANGED_TOPIC);
    }

    /// Move a pasted or copied clip to the top and tell `history.changed`
    /// subscribers: the clipboard bar lists the newest clips first. An id
    /// that names no history clip changes nothing.
    pub(crate) fn bump_recency(&self, id: uuid::Uuid) {
        let moved = self.store_read().is_ok_and(|store| {
            store
                .as_ref()
                .is_some_and(|store| store.bump_clip(id, super::recency_ms()).unwrap_or(false))
        });
        if moved {
            self.notify_history_changed();
        }
    }

    /// Tell `history.changed` subscribers which clips were deleted, so that
    /// an open popup takes them out and keeps its place.
    pub(crate) fn notify_history_deleted(&self, ids: &[uuid::Uuid]) {
        if !ids.is_empty() {
            self.publish_event_with(HISTORY_CHANGED_TOPIC, serde_json::json!({ "deleted": ids }));
        }
    }

    /// Tell `permanents.changed` subscribers (the GNOME extension) to
    /// re-read the permanent clips and their hotkeys.
    pub(crate) fn notify_permanents_changed(&self) {
        self.save_side_list();
        self.publish_event(PERMANENTS_CHANGED_TOPIC);
    }

    /// Tell `caps.changed` subscribers (the UI) the popup-hotkey state
    /// changed, so a conflict banner appears or clears at once.
    pub(crate) fn notify_plugins_changed(&self) {
        self.publish_event(PLUGINS_CHANGED_TOPIC);
    }

    pub(crate) fn publish_plugin_question(&self, question: serde_json::Value) {
        self.publish_event_with(PLUGIN_CONFIRM_TOPIC, question);
    }

    pub(crate) fn notify_caps_changed(&self) {
        self.publish_event(CAPS_CHANGED_TOPIC);
    }

    /// Paste through the GNOME extension (GNOME Wayland): push the clip on
    /// `paste.assist` and wait for its `paste.assist_done`. `None` when no
    /// extension listens (the caller uses its own path). The extension
    /// writes the clip to the clipboard and presses Ctrl+V when the window
    /// focused at the popup press is in front again, else it toasts.
    #[cfg(linux_wayland)]
    pub(crate) fn paste_via_extension(
        &self,
        payloads: &[(String, Vec<u8>)],
    ) -> Option<Result<serde_json::Value, clipmonger_ipc::proto::IpcError>> {
        self.assist_via_extension(payloads, false)
    }

    #[cfg(linux_wayland)]
    pub(crate) fn copy_via_extension(
        &self,
        payloads: &[(String, Vec<u8>)],
    ) -> Option<Result<serde_json::Value, clipmonger_ipc::proto::IpcError>> {
        self.assist_via_extension(payloads, true)
    }

    #[cfg(linux_wayland)]
    fn assist_via_extension(
        &self,
        payloads: &[(String, Vec<u8>)],
        clipboard_only: bool,
    ) -> Option<Result<serde_json::Value, clipmonger_ipc::proto::IpcError>> {
        use clipmonger_ipc::proto::IpcError;
        let (mime, answer) = self.assist_exchange(payloads, clipboard_only, None, &mut || true)?;
        let operation = if clipboard_only {
            "copy"
        } else {
            "paste.execute"
        };
        let Some(answer) = answer else {
            return Some(Err(IpcError::new(
                "unavailable",
                format!("{operation}: the GNOME extension did not answer"),
            )));
        };
        if answer["ok"] != true {
            let why = answer
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(if clipboard_only {
                    "extension clipboard write failed"
                } else {
                    "extension paste failed"
                });
            return Some(Err(IpcError::new(
                "unavailable",
                format!("{operation}: {why}"),
            )));
        }
        Some(Ok(Self::assist_delivery_result(
            &answer,
            &mime,
            clipboard_only,
        )))
    }

    /// A macro's paste into the session window `window`: the extension's
    /// answer. It is told to stop once `keep_going` says no.
    #[cfg(linux_wayland)]
    pub(crate) fn macro_paste_via_extension(
        &self,
        payloads: &[(String, Vec<u8>)],
        window: u64,
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<serde_json::Value> {
        self.assist_exchange(payloads, false, Some(window), keep_going)?
            .1
    }

    /// Send a clip on `paste.assist` and wait for the answer; returns the
    /// format sent with it. `None` when nothing can be sent.
    #[cfg(linux_wayland)]
    fn assist_exchange(
        &self,
        payloads: &[(String, Vec<u8>)],
        clipboard_only: bool,
        session: Option<u64>,
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<(String, Option<serde_json::Value>)> {
        let hub = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.hub.clone())?;
        if hub.subscribers(PASTE_ASSIST_TOPIC).is_empty() {
            return None;
        }
        let (mime, bytes) = assist_payload(payloads)?;
        let files = (!clipboard_only)
            .then(|| assist_files(payloads, mime))
            .flatten();
        let chunked = bytes.len() > ASSIST_INLINE_BYTES;
        let (id, rx) = self.expect_assist(chunked.then_some(bytes))?;
        let mut params = serde_json::json!({"id": id, "mime": mime, "inject": !clipboard_only});
        if !clipboard_only {
            params["methods"] = self.extension_paste_rules();
            params["restore_primary"] = serde_json::Value::Bool(self.paste_budget().3);
        }
        if clipboard_only {
            params["clipboard_only"] = serde_json::Value::Bool(true);
        }
        if let Some(window) = session {
            params["op"] = serde_json::Value::from("paste");
            params["target"] = serde_json::Value::from(window);
        }
        if chunked {
            params["size"] = serde_json::Value::from(bytes.len());
            params["chunks"] = serde_json::Value::from(bytes.len().div_ceil(ASSIST_CHUNK_BYTES));
        } else {
            params["data_b64"] = serde_json::Value::from(crate::encode_thumbnail_png(bytes));
        }
        if let Some(files) = files {
            params["files_b64"] = serde_json::Value::from(crate::encode_thumbnail_png(files));
        }
        self.forget_last_capture();
        let delivered = hub.publish(PASTE_ASSIST_TOPIC, params) > 0;
        let wait = assist_wait(bytes.len()) + Duration::from_secs(2);
        let answer = match session {
            _ if !delivered => None,
            Some(window) => self.session_answer(&rx, &window.into(), wait, keep_going),
            None => rx.recv_timeout(wait).ok(),
        };
        self.forget_assist(id);
        // A macro's paste can fail after the clipboard was written.
        if let Some(answer) = answer.as_ref().filter(|answer| {
            answer["ok"] == true || (session.is_some() && answer["token"].is_string())
        }) {
            if let Some(token) = answer.get("token").and_then(serde_json::Value::as_str) {
                self.name_written(&[(mime.to_string(), bytes.to_vec())], token);
            }
            let files = files.filter(|_| answer["clipboard_only"] != true);
            let hashes = self.assist_capture_hashes(mime, bytes, files);
            self.warn_extension_outdated(answer, &EXTENSION_WARNED);
            if let Ok(mut trigger) = self.popup.lock() {
                trigger.last_assist = Some((hashes, Instant::now()));
            }
        }
        Some((mime.to_string(), answer))
    }

    /// A new request id and where its `paste.assist_done` will arrive.
    #[cfg(linux_wayland)]
    fn expect_assist(
        &self,
        chunks: Option<&[u8]>,
    ) -> Option<(u64, std::sync::mpsc::Receiver<serde_json::Value>)> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut trigger = self.popup.lock().ok()?;
        trigger.next_assist = trigger.next_assist.wrapping_add(1);
        let id = trigger.next_assist;
        trigger.assists.insert(id, tx);
        if let Some(bytes) = chunks {
            trigger
                .assist_data
                .insert(id, std::sync::Arc::new(bytes.to_vec()));
        }
        Some((id, rx))
    }

    #[cfg(linux_wayland)]
    fn forget_assist(&self, id: u64) {
        if let Ok(mut trigger) = self.popup.lock() {
            trigger.assists.remove(&id);
            trigger.assist_data.remove(&id);
        }
    }

    /// Ask the extension for the macro op in `params` (keys.ts) and wait for
    /// its answer. The session is told to stop once `keep_going` says no.
    #[cfg(linux_wayland)]
    pub(crate) fn macro_op(
        &self,
        mut params: serde_json::Value,
        wait: Duration,
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<serde_json::Value> {
        let hub = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.hub.clone())?;
        let (id, rx) = self.expect_assist(None)?;
        params["id"] = serde_json::Value::from(id);
        let window = params["target"].clone();
        let answer = if hub.publish(PASTE_ASSIST_TOPIC, params) > 0 {
            self.session_answer(&rx, &window, wait, keep_going)
        } else {
            self.tell_macro("stop", &window);
            None
        };
        self.forget_assist(id);
        answer
    }

    /// The answer to a request of the macro session `window`, which is told
    /// to stop once `keep_going` says no or none comes.
    #[cfg(linux_wayland)]
    fn session_answer(
        &self,
        rx: &std::sync::mpsc::Receiver<serde_json::Value>,
        window: &serde_json::Value,
        wait: Duration,
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<serde_json::Value> {
        use std::sync::mpsc::RecvTimeoutError;
        let deadline = Instant::now() + wait;
        let mut stopping = false;
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(done) => return Some(done),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if !stopping && !keep_going() {
                stopping = true;
                self.tell_macro("stop", window);
            }
        }
        self.tell_macro("stop", window);
        None
    }

    /// A macro op whose answer nobody waits for.
    #[cfg(linux_wayland)]
    pub(crate) fn tell_macro(&self, op: &str, window: &serde_json::Value) {
        if window.is_null() {
            return;
        }
        let Some((id, _)) = self.expect_assist(None) else {
            return;
        };
        self.forget_assist(id);
        self.publish_event_with(
            PASTE_ASSIST_TOPIC,
            serde_json::json!({"id": id, "op": op, "target": window}),
        );
    }

    /// `None` without a connected extension, else whether it takes the macro
    /// ops.
    #[cfg(linux_wayland)]
    pub(crate) fn extension_macro_ops(&self) -> Option<bool> {
        let hub = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.hub.clone())?;
        let extensions = hub.subscribers(PASTE_ASSIST_TOPIC);
        (!extensions.is_empty()).then(|| {
            extensions
                .iter()
                .all(|extension| extension.params["keys"] == 1)
        })
    }

    #[cfg(linux_wayland)]
    fn assist_delivery_result(
        answer: &serde_json::Value,
        mime: &str,
        clipboard_only: bool,
    ) -> serde_json::Value {
        if clipboard_only {
            return serde_json::json!({"copied":true,"format":mime});
        }
        if answer
            .get("method_unsupported")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            super::paste_methods::warn_type_unsupported();
        }
        if answer
            .get("clipboard_only")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            return serde_json::json!({"copied":true,"format":mime,"toast":"paste.manual"});
        }
        let injected = answer
            .get("injected")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let mut result = serde_json::json!({"pasted": true, "injected": injected});
        if injected {
            if let Some(program) = answer["programs"][0].as_str().filter(|id| !id.is_empty()) {
                result["program"] = serde_json::Value::from(program);
            }
        }
        if !injected {
            result["toast"] = serde_json::Value::from(PRESS_CTRL_V_TOAST);
        }
        result
    }

    #[cfg(linux_wayland)]
    fn assist_capture_hashes(&self, mime: &str, bytes: &[u8], files: Option<&[u8]>) -> Vec<String> {
        let cfg = self.config.lock().ok();
        let hash = |mime: &str, bytes: &[u8]| {
            if cfg
                .as_ref()
                .is_some_and(|cfg| cfg.monitor.exceeds_format_limit(mime, bytes.len() as u64))
            {
                let mime = if super::capture::plain_text(mime) {
                    "text/plain"
                } else {
                    mime
                };
                super::oversize_identity(&[super::OversizeEntry {
                    mime: mime.into(),
                    bytes_hint: Some(bytes.len() as u64),
                }])
            } else {
                assist_report_hash(mime, bytes)
            }
        };
        let mut hashes = vec![hash(mime, bytes)];
        hashes.extend(files.map(|files| hash("text/uri-list", files)));
        hashes
    }

    /// The extension's `paste.assist_chunk {id, seq}`: chunk `seq` of a
    /// chunked paste still in flight, as `{data_b64}`.
    #[cfg(linux_wayland)]
    pub(crate) fn assist_chunk(
        &self,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, clipmonger_ipc::proto::IpcError> {
        use clipmonger_ipc::proto::IpcError;
        let unknown = || IpcError::new("backend", "paste.assist_chunk: no such paste".to_string());
        let id = params
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(unknown)?;
        let seq = params
            .get("seq")
            .and_then(serde_json::Value::as_u64)
            .and_then(|seq| usize::try_from(seq).ok())
            .ok_or_else(unknown)?;
        let data = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.assist_data.get(&id).cloned())
            .ok_or_else(unknown)?;
        let chunk = assist_chunk_slice(&data, seq).ok_or_else(unknown)?;
        Ok(serde_json::json!({"data_b64": crate::encode_thumbnail_png(chunk)}))
    }

    /// Whether an extension report of `payloads` is the extension reading
    /// back the clip it just pasted (one-shot, [`ASSIST_ECHO_WINDOW`]).
    #[cfg(linux_wayland)]
    pub(crate) fn assist_echo(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        self.assist_echo_hash(&clipmonger_core::hash::content_hash(payloads))
    }

    #[cfg(linux_wayland)]
    pub(crate) fn assist_echo_hash(&self, hash: &str) -> bool {
        let Ok(mut trigger) = self.popup.lock() else {
            return false;
        };
        let echo = trigger.last_assist.as_ref().is_some_and(|(hashes, at)| {
            at.elapsed() < ASSIST_ECHO_WINDOW && hashes.iter().any(|expected| expected == hash)
        });
        if echo {
            trigger.last_assist = None;
        }
        echo
    }

    #[cfg(linux_wayland)]
    pub(crate) fn forget_assist_echo(&self) {
        if let Ok(mut trigger) = self.popup.lock() {
            trigger.last_assist = None;
        }
    }

    /// Whether a connected extension says which program is in front.
    #[cfg(linux_wayland)]
    pub(crate) fn extension_names_programs(&self) -> bool {
        self.popup.lock().is_ok_and(|trigger| {
            trigger.hub.as_ref().is_some_and(|hub| {
                hub.subscribers(PASTE_ASSIST_TOPIC)
                    .iter()
                    .any(|extension| extension.params["programs"] == true)
            })
        })
    }

    /// The extension's `paste.assist_done`: hand it to the waiting paste.
    pub(crate) fn assist_done(&self, params: &serde_json::Value) -> serde_json::Value {
        let waiting = params
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .and_then(|id| self.popup.lock().ok()?.assists.remove(&id));
        let known = waiting.is_some_and(|tx| tx.send(params.clone()).is_ok());
        serde_json::json!({"ok": known})
    }

    /// Whether an extension listens for `clipboard.clear_if`.
    #[cfg(linux_wayland)]
    pub(crate) fn extension_clears(&self) -> bool {
        self.popup.lock().is_ok_and(|trigger| {
            trigger
                .hub
                .as_ref()
                .is_some_and(|hub| !hub.subscribers(CLIPBOARD_CLEAR_TOPIC).is_empty())
        })
    }

    /// Push `params` on `clipboard.clear_if` and wait until `deadline` for
    /// the answer.
    #[cfg(linux_wayland)]
    pub(crate) fn ask_extension_to_clear(
        &self,
        mut params: serde_json::Value,
        deadline: Instant,
    ) -> Option<serde_json::Value> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (hub, id) = {
            let mut trigger = self.popup.lock().ok()?;
            let hub = trigger.hub.clone()?;
            trigger.next_assist = trigger.next_assist.wrapping_add(1);
            let id = trigger.next_assist;
            trigger.clears.insert(id, tx);
            (hub, id)
        };
        params["id"] = serde_json::Value::from(id);
        let answer = (hub.publish(CLIPBOARD_CLEAR_TOPIC, params) > 0)
            .then(|| {
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok()
            })
            .flatten();
        if let Ok(mut trigger) = self.popup.lock() {
            trigger.clears.remove(&id);
        }
        answer
    }

    /// The extension's `clipboard.clear_done`.
    pub(crate) fn clear_done(&self, params: &serde_json::Value) -> serde_json::Value {
        let waiting = params
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .and_then(|id| self.popup.lock().ok()?.clears.remove(&id));
        let known = waiting.is_some_and(|tx| tx.send(params.clone()).is_ok());
        serde_json::json!({"ok": known})
    }

    /// A failure must be heard, so it starts a UI when none listens.
    pub(crate) fn publish_macro_state(&self, state: serde_json::Value) {
        if state["state"] == "failed" {
            self.publish_to_ui(MACRO_STATE_TOPIC, state);
        } else {
            self.publish_event_with(MACRO_STATE_TOPIC, state);
        }
    }

    pub(crate) fn publish_ui_open(&self, window: serde_json::Value) {
        self.publish_to_ui(UI_OPEN_TOPIC, window);
    }

    /// Starts the UI like the popup when none listens, and holds the event
    /// for it.
    fn publish_to_ui(&self, topic: &str, event: serde_json::Value) {
        let hub = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.hub.clone());
        if hub.is_some_and(|hub| hub.publish_or_hold(topic, event) == 0) {
            self.spawn_ui();
        }
    }

    /// Ask the UI about a program, starting it like the popup when none
    /// listens; whether one has the question already.
    pub(crate) fn publish_confirm(&self, question: serde_json::Value) -> bool {
        let hub = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.hub.clone());
        let shown = hub.is_some_and(|hub| {
            hub.publish_or_hold_for(MACRO_CONFIRM_TOPIC, question, shows_macro_questions) > 0
        });
        if !shown {
            self.spawn_ui();
        }
        shown
    }

    /// The question is over: a UI that starts now must not get it.
    pub(crate) fn drop_confirm(&self) {
        let hub = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.hub.clone());
        if let Some(hub) = hub {
            hub.drop_held(MACRO_CONFIRM_TOPIC);
        }
    }

    pub(crate) fn confirm_listened(&self) -> bool {
        self.popup.lock().is_ok_and(|trigger| {
            trigger.hub.as_ref().is_some_and(|hub| {
                hub.subscribers(MACRO_CONFIRM_TOPIC)
                    .iter()
                    .any(|sub| shows_macro_questions(&sub.params))
            })
        })
    }

    /// Publish an empty event on `topic` to its current subscribers.
    fn publish_event(&self, topic: &str) {
        self.publish_event_with(topic, serde_json::json!({}));
    }

    /// Returns how many subscribers got it.
    pub(crate) fn publish_event_with(&self, topic: &str, params: serde_json::Value) -> usize {
        let hub = self
            .popup
            .lock()
            .ok()
            .and_then(|trigger| trigger.hub.clone());
        hub.map_or(0, |hub| hub.publish(topic, params))
    }

    /// Start the UI with `launcher` when a popup is wanted and no UI is
    /// subscribed.
    pub fn set_ui_launcher(&self, launcher: UiLauncher) {
        if let Ok(mut trigger) = self.popup.lock() {
            trigger.launcher = Some(launcher);
        }
    }

    /// Show the popup for `source`; returns whether a running UI got it.
    pub fn trigger_popup(&self, source: PopupSource) -> bool {
        self.trigger_popup_with(
            source,
            Instant::now(),
            press_target,
            &mut clipmonger_core::entropy::random_u64,
        )
    }

    /// Show the popup for a held right button at `at`. `refused` is the window
    /// under the pointer when it could not be brought to the front.
    #[cfg(windows)]
    pub(crate) fn trigger_hold_popup(&self, at: (i32, i32), refused: Option<i64>) -> bool {
        self.trigger_hold_popup_with(
            at,
            refused,
            press_target,
            &mut clipmonger_core::entropy::random_u64,
        )
    }

    // Only Windows has a hold; the rest runs under the tests everywhere.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn trigger_hold_popup_with<F, C: Into<Press>>(
        &self,
        (x, y): (i32, i32),
        refused: Option<i64>,
        capture: impl FnOnce(Option<&SubscriberInfo>) -> C,
        draw: &mut F,
    ) -> bool
    where
        F: FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
    {
        self.trigger_popup_with(
            PopupSource::Hold(x, y),
            Instant::now(),
            |ui| match refused {
                // The window in front is another one, and nothing may be
                // pasted there. The paste tries the held one again.
                Some(window) => Press::from((Some(window.cast_unsigned()), false)),
                None => capture(ui).into(),
            },
            draw,
        )
    }

    /// The GNOME extension's press report. `focused_popup_pid` is the
    /// process of the focused Shell window titled like the popup; when it is
    /// the subscribed UI, the popup is in front and the press hides it
    /// (`toggle`, as on Windows and X11). `program` names the focused window.
    // `press_target` returns a plain pair on the platforms without X11.
    #[allow(clippy::useless_conversion)]
    pub fn trigger_extension_press(
        &self,
        focused_popup_pid: Option<u32>,
        program: Option<String>,
    ) -> bool {
        self.trigger_popup_with(
            PopupSource::Press,
            Instant::now(),
            |ui| {
                let mut press = extension_press_decision(ui, focused_popup_pid)
                    .map_or_else(|| Press::from(press_target(ui)), Press::from);
                press.extension_program = program;
                press
            },
            &mut clipmonger_core::entropy::random_u64,
        )
    }

    /// Show a popup for a hotkey carrying optional platform activation metadata.
    pub fn trigger_popup_activation(
        &self,
        activation: clipmonger_platform::types::HotkeyActivation,
    ) -> bool {
        self.trigger_popup_with_activation(
            PopupSource::Press,
            Instant::now(),
            press_target,
            &mut clipmonger_core::entropy::random_u64,
            activation,
        )
    }

    fn trigger_popup_with<F, C: Into<Press>>(
        &self,
        source: PopupSource,
        now: Instant,
        capture: impl FnOnce(Option<&SubscriberInfo>) -> C,
        draw: &mut F,
    ) -> bool
    where
        F: FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
    {
        self.trigger_popup_with_activation(
            source,
            now,
            capture,
            draw,
            clipmonger_platform::types::HotkeyActivation::default(),
        )
    }

    fn trigger_popup_with_activation<F, C: Into<Press>>(
        &self,
        source: PopupSource,
        now: Instant,
        capture: impl FnOnce(Option<&SubscriberInfo>) -> C,
        draw: &mut F,
        activation: clipmonger_platform::types::HotkeyActivation,
    ) -> bool
    where
        F: FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
    {
        let hub = {
            let Ok(mut trigger) = self.popup.lock() else {
                return false;
            };
            if source == PopupSource::Press {
                if trigger
                    .last_press
                    .is_some_and(|at| now.duration_since(at) < PRESS_DEBOUNCE)
                {
                    return false;
                }
                trigger.last_press = Some(now);
            }
            trigger.hub.clone()
        };
        self.cancel_paste_grants();
        let Some(hub) = hub else {
            return false;
        };
        let ui = hub.subscribers(SHOW_POPUP_TOPIC).into_iter().next();
        let press = match source {
            PopupSource::Press => capture(ui.as_ref()).into(),
            PopupSource::Request => Press::default(),
            // The popup in front is no target; the request only raises it.
            PopupSource::CliRequest | PopupSource::Hold(..) => Press {
                toggle: false,
                ..capture(ui.as_ref()).into()
            },
        };
        let Press {
            target,
            toggle,
            program,
            extension_program,
        } = press;
        let group = if toggle || source == PopupSource::Request || !self.auto_switch_on() {
            None
        } else {
            let program = self.program_of_press(target, program, extension_program);
            self.auto_switch_group(program.as_deref())
        };
        // A hotkey or a held button is the user's own input, a request is not.
        let pressed = matches!(source, PopupSource::Press | PopupSource::Hold(..));
        let gesture = if pressed && !toggle {
            let at_ms = crate::now_ms();
            if let Ok(token) = self.mint_gesture_token_with(target, at_ms, draw) {
                Some(token)
            } else {
                crate::daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "popup.gesture_failed",
                    &[("class", "entropy_unavailable")],
                );
                eprintln!("daemon: gesture entropy unavailable");
                None
            }
        } else {
            None
        };
        if !toggle {
            let ui = hub.subscribers(SHOW_POPUP_TOPIC).into_iter().next();
            activate_popup(ui.as_ref(), pressed);
        }
        let target_rect = target
            .filter(|_| !toggle)
            .and_then(|target| self.rect_to_open_over(target));
        let event = ShowPopupEvent {
            source: if pressed { "hotkey" } else { "request" }.to_string(),
            toggle,
            target,
            gesture,
            x11_time: activation.x11_time,
            activation_token: activation.activation_token,
            group,
            target_rect,
            at: match source {
                PopupSource::Hold(x, y) => Some((x, y)),
                _ => None,
            },
        };
        let params = serde_json::to_value(&event).unwrap_or_default();
        let delivered = hub.publish_or_hold(SHOW_POPUP_TOPIC, params) > 0;
        if !delivered {
            self.spawn_ui();
        }
        // After the popup is on its way: the program may be slow to answer.
        self.note_popup_window(target.filter(|_| !toggle));
        delivered
    }

    /// The target's rectangle, for a popup placed over that window.
    fn rect_to_open_over(&self, target: u64) -> Option<WindowRect> {
        if self.config.lock().ok()?.popup.placement != "program" {
            return None;
        }
        #[cfg(test)]
        if let Some(query) = self.popup.lock().ok()?.window_rect {
            return query(target);
        }
        crate::window_rect::of_target(target)
    }

    /// Start the UI unless one was started within [`SPAWN_INTERVAL`].
    fn spawn_ui(&self) {
        let launcher = {
            let Ok(mut trigger) = self.popup.lock() else {
                return;
            };
            let now = Instant::now();
            if trigger
                .last_spawn
                .is_some_and(|at| now.duration_since(at) < SPAWN_INTERVAL)
            {
                return;
            }
            trigger.last_spawn = Some(now);
            trigger.launcher.clone()
        };
        if let Some(launch) = launcher {
            if !launch() {
                crate::daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "popup.spawn_failed",
                    &[("class", "launcher_unavailable")],
                );
                eprintln!("daemon: could not start the UI for the popup");
            }
        }
    }
}

/// A refused popup chord is tried again after this long (its holder may
/// let go).
const CHORD_RETRY: Duration = Duration::from_secs(5);

/// What caps must show for the popup chord.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChordStatus {
    /// The configured chord is registered.
    Held,
    /// The configured chord was refused (why); the previous chord, if any,
    /// stays registered.
    Refused(String),
}

/// Popup chord registration that follows `popup.hotkey` without a restart.
#[derive(Default)]
pub struct PopupChord {
    held: Option<String>,
    refused: Option<(String, Instant)>,
}

impl PopupChord {
    /// Register `wanted` as hotkey 1 when it changed, or when its refusal
    /// is due for a retry. Returns the status when caps must change.
    pub fn sync<H: HotkeyManager>(
        &mut self,
        hotkeys: &mut H,
        wanted: &str,
        now: Instant,
    ) -> Option<ChordStatus> {
        if self.held.as_deref() == Some(wanted) {
            // Changed back to the held chord after a refused change.
            return self.refused.take().map(|_| ChordStatus::Held);
        }
        let retry = match &self.refused {
            Some((chord, at)) if chord == wanted => {
                if now.duration_since(*at) < CHORD_RETRY {
                    return None;
                }
                true
            }
            _ => false,
        };
        match hotkeys.register(HotkeyId(1), wanted) {
            Ok(()) => {
                self.held = Some(wanted.to_string());
                self.refused = None;
                Some(ChordStatus::Held)
            }
            Err(e) => {
                if !retry {
                    crate::daemon_runtime_emit(
                        clipmonger_core::runtime_log::Severity::Warn,
                        "hotkey.register_failed",
                        &[("class", crate::runtime_platform_class(&e))],
                    );
                }
                self.refused = Some((wanted.to_string(), now));
                (!retry).then(|| ChordStatus::Refused(format!("{wanted}: {e}")))
            }
        }
    }
}

/// Own a popup hotkey manager through factory, registration and poll
/// failures. Every replacement starts with fresh chord-registration state.
#[allow(clippy::too_many_arguments)]
pub fn run_hotkeys<H: HotkeyManager>(
    hotkeys: Option<H>,
    shutdown: &std::sync::atomic::AtomicBool,
    factory: impl FnMut() -> clipmonger_platform::types::Result<H>,
    wanted: impl FnMut() -> String,
    ready: impl FnMut(),
    publish: impl FnMut(ChordStatus),
    mut press: impl FnMut(),
    sleep: impl FnMut(Duration),
    permanents: Option<&DaemonState>,
    permanent_press: impl FnMut(uuid::Uuid, &str, &mut dyn FnMut() -> bool),
) {
    run_hotkeys_with_activation(
        hotkeys,
        shutdown,
        factory,
        wanted,
        ready,
        publish,
        |_| press(),
        sleep,
        permanents,
        permanent_press,
    );
}

/// Own hotkeys and deliver popup activation metadata for each firing.
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "keep the single owner and recovery loop together"
)]
pub fn run_hotkeys_with_activation<H: HotkeyManager>(
    mut hotkeys: Option<H>,
    shutdown: &std::sync::atomic::AtomicBool,
    mut factory: impl FnMut() -> clipmonger_platform::types::Result<H>,
    mut wanted: impl FnMut() -> String,
    mut ready: impl FnMut(),
    mut publish: impl FnMut(ChordStatus),
    mut press: impl FnMut(clipmonger_platform::types::HotkeyActivation),
    mut sleep: impl FnMut(Duration),
    permanents: Option<&DaemonState>,
    mut permanent_press: impl FnMut(uuid::Uuid, &str, &mut dyn FnMut() -> bool),
) {
    use std::sync::atomic::Ordering;
    let mut chord = PopupChord::default();
    let mut last_status = None;
    let mut registration = None;
    let mut last_working: Option<String> = None;
    let mut delay = Duration::from_millis(100);
    let mut permanent_chords = PermanentChords::default();
    let mut last_bindings: Option<(String, Vec<(uuid::Uuid, String)>)> = None;
    // Log a failed start once per streak, not on every retry.
    let mut init_failing = false;
    while !shutdown.load(Ordering::Relaxed) {
        let mut report = |status: ChordStatus| {
            if last_status.as_ref() != Some(&status) {
                publish(status.clone());
                last_status = Some(status);
            }
        };
        if hotkeys.is_none() {
            match factory() {
                Ok(mut replacement) => {
                    init_failing = false;
                    if shutdown.load(Ordering::Relaxed) {
                        break;
                    }
                    // A refused configuration change may have kept an older
                    // working chord. Re-register that fallback on the new
                    // manager before trying the current configuration.
                    let fallback = last_working.clone();
                    if permanents.is_some() && last_bindings.is_some() {
                        // Drain the Windows process-wide event channel before
                        // binding any chord to a new logical owner. X11's new
                        // connection has its own empty event queue.
                        if let Err(error) = replacement.discard_pending() {
                            report(ChordStatus::Refused(error.to_string()));
                            drop(replacement);
                            sleep(delay);
                            delay = (delay * 2).min(Duration::from_secs(2));
                            continue;
                        }
                    }
                    chord = PopupChord::default();
                    permanent_chords = PermanentChords::default();
                    registration = fallback
                        .and_then(|held| chord.sync(&mut replacement, &held, Instant::now()));
                    hotkeys = Some(replacement);
                }
                Err(error) => {
                    if !init_failing {
                        crate::daemon_runtime_emit(
                            clipmonger_core::runtime_log::Severity::Warn,
                            "hotkey.init_failed",
                            &[("class", crate::runtime_platform_class(&error))],
                        );
                        init_failing = true;
                    }
                    report(ChordStatus::Refused(error.to_string()));
                    ready();
                    sleep(delay);
                    delay = (delay * 2).min(Duration::from_secs(2));
                    continue;
                }
            }
        }
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        let popup_wanted = wanted();
        let current = permanents.map(DaemonState::permanent_hotkeys);
        if current.as_ref().is_some_and(Result::is_err) {
            report(ChordStatus::Refused(
                "permanent hotkey list unavailable".into(),
            ));
            drop(hotkeys.take());
            sleep(delay);
            delay = (delay * 2).min(Duration::from_secs(2));
            continue;
        }
        if let Some(Ok(rows)) = &current {
            let bindings = (popup_wanted.clone(), rows.clone());
            if last_bindings.as_ref().is_some_and(|old| old != &bindings) {
                last_bindings = Some(bindings);
                drop(hotkeys.take());
                continue;
            }
            last_bindings = Some(bindings);
        }
        let Some(manager) = hotkeys.as_mut() else {
            continue;
        };
        if let Some(status) = chord.sync(manager, &popup_wanted, Instant::now()) {
            if matches!(&status, ChordStatus::Refused(_)) {
                report(status.clone());
            }
            registration = Some(status);
        }
        if let Some(held) = &chord.held {
            last_working = Some(held.clone());
        }
        let mut permanent_status = None;
        if let Some(current) = &current {
            permanent_status = Some(permanent_chords.sync(
                manager,
                current.as_deref(),
                chord.held.as_deref(),
                &popup_wanted,
                Instant::now(),
            ));
        }
        ready();
        if chord.held.is_none() && permanent_chords.held.is_empty() {
            // An initially refused registration is retried with a new owner;
            // a refused change keeps the previous working chord instead.
            drop(hotkeys.take());
            sleep(delay);
            delay = (delay * 2).min(Duration::from_secs(2));
            continue;
        }
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match manager.poll_events(Duration::from_millis(200)) {
            Ok(ids) => {
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(status) = &registration {
                    if matches!(status, ChordStatus::Refused(_)) {
                        report(status.clone());
                    } else if let Some(status) = &permanent_status {
                        report(status.clone());
                    } else {
                        report(status.clone());
                    }
                }
                delay = Duration::from_millis(100);
                let mut dispatched = false;
                let mut drain_error = None;
                let mut keep_owner = false;
                if let Some(event) = ids.iter().find(|event| event.id == HotkeyId(1)) {
                    press(event.activation.clone());
                    dispatched = permanents.is_some();
                }
                if !dispatched {
                    if let Some(state) = permanents {
                        for event in ids {
                            if let Some((clip, wanted)) = permanent_chords.held.get(&event.id) {
                                if state.permanent_hotkeys().is_ok_and(|rows| {
                                    rows.iter().any(|row| row.0 == *clip && row.1 == *wanted)
                                }) {
                                    // A queue press keeps its grab, so the
                                    // chord cannot reach the target while
                                    // its clip is pasted.
                                    keep_owner =
                                        *clip == crate::PASTE_QUEUE_ID && !is_paste_chord(wanted);
                                    let mut pause = || {
                                        if keep_owner {
                                            return true;
                                        }
                                        let Some(mut owner) = hotkeys.take() else {
                                            return false;
                                        };
                                        let result = owner.discard_pending();
                                        drop(owner);
                                        if let Err(error) = result {
                                            drain_error = Some(error);
                                            false
                                        } else {
                                            true
                                        }
                                    };
                                    permanent_press(*clip, wanted, &mut pause);
                                    dispatched = true;
                                    break;
                                }
                            }
                        }
                    }
                }
                if dispatched {
                    // Delivery can block while the foreground changes. Drop
                    // the rest of this batch and all events accumulated by
                    // this owner, then re-create it before accepting presses.
                    let mut owner = hotkeys.take();
                    if let Some(Err(error)) = owner.as_mut().map(H::discard_pending) {
                        drain_error = Some(error);
                    }
                    if keep_owner && drain_error.is_none() {
                        hotkeys = owner;
                    }
                    if let Some(error) = drain_error {
                        report(ChordStatus::Refused(error.to_string()));
                        sleep(delay);
                        delay = (delay * 2).min(Duration::from_secs(2));
                    }
                }
            }
            Err(error) => {
                crate::daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "hotkey.poll_failed",
                    &[
                        ("operation", "hotkey_poll"),
                        ("class", crate::runtime_platform_class(&error)),
                    ],
                );
                report(ChordStatus::Refused(error.to_string()));
                // Drop before waiting/constructing the replacement, including
                // its native window and registrations on the owning thread.
                drop(hotkeys.take());
                sleep(delay);
                delay = (delay * 2).min(Duration::from_secs(2));
            }
        }
    }
}

/// Whether a paste keystroke itself would fire `chord`: held grabbed, it
/// would swallow the paste.
fn is_paste_chord(chord: &str) -> bool {
    chord_key(chord).is_some_and(|(mods, key)| {
        (key == "v" && !mods.iter().any(|m| m == "alt")) || (key == "Insert" && mods == ["shift"])
    })
}

#[derive(Default)]
struct PermanentChords {
    held: std::collections::HashMap<HotkeyId, (uuid::Uuid, String)>,
    next: u32,
    failures: std::collections::HashMap<uuid::Uuid, Instant>,
}

fn chord_key(chord: &str) -> Option<(Vec<String>, String)> {
    let mut parsed = clipmonger_platform::chord::parse(chord).ok()?;
    parsed.mods.sort();
    Some((parsed.mods, parsed.key))
}

impl PermanentChords {
    fn sync<H: HotkeyManager>(
        &mut self,
        manager: &mut H,
        wanted: Result<&[(uuid::Uuid, String)], &clipmonger_ipc::proto::IpcError>,
        popup: Option<&str>,
        popup_wanted: &str,
        now: Instant,
    ) -> ChordStatus {
        let Ok(wanted) = wanted else {
            for id in self.held.keys().copied().collect::<Vec<_>>() {
                let _ = manager.unregister(id);
            }
            self.held.clear();
            return ChordStatus::Refused("permanent hotkey list unavailable".into());
        };
        let mut reserved = std::collections::HashSet::new();
        if let Some(key) = popup.and_then(chord_key) {
            reserved.insert(key);
        }
        if let Some(key) = chord_key(popup_wanted) {
            reserved.insert(key);
        }
        let mut selected = Vec::new();
        let mut failed = false;
        for (clip, chord) in wanted {
            if let Some(key) = chord_key(chord) {
                if reserved.insert(key) {
                    selected.push((*clip, chord.clone()));
                    continue;
                }
            }
            failed = true;
        }
        let removed: Vec<_> = self
            .held
            .iter()
            .filter(|(_, entry)| !selected.contains(entry))
            .map(|(id, _)| *id)
            .collect();
        for id in removed {
            if manager.unregister(id).is_err() {
                failed = true;
            }
            self.held.remove(&id);
        }
        self.failures
            .retain(|id, _| selected.iter().any(|entry| entry.0 == *id));
        for (clip, chord) in selected {
            if self
                .held
                .values()
                .any(|entry| entry.0 == clip && entry.1 == chord)
            {
                continue;
            }
            if self
                .failures
                .get(&clip)
                .is_some_and(|at| now.duration_since(*at) < CHORD_RETRY)
            {
                failed = true;
                continue;
            }
            let Some(next) = self.next.checked_add(1) else {
                failed = true;
                continue;
            };
            self.next = next.max(2);
            let id = HotkeyId(self.next);
            if manager.register(id, &chord).is_ok() {
                self.held.insert(id, (clip, chord));
                self.failures.remove(&clip);
            } else {
                self.failures.insert(clip, now);
                failed = true;
            }
        }
        if failed {
            ChordStatus::Refused(
                "permanent hotkey conflict, invalid chord, or registration failure".into(),
            )
        } else {
            ChordStatus::Held
        }
    }
}

/// What a popup press captured.
#[derive(Default)]
struct Press {
    target: Option<u64>,
    /// The popup is in front: hide it.
    toggle: bool,
    /// Program of the target, where capturing it read that.
    program: Option<String>,
    /// Program in front as the GNOME extension reported it.
    extension_program: Option<String>,
}

impl From<(Option<u64>, bool)> for Press {
    fn from((target, toggle): (Option<u64>, bool)) -> Self {
        Self {
            target,
            toggle,
            ..Self::default()
        }
    }
}

/// Paste target of a press, and whether the press should hide the popup
/// instead (the UI's popup is the window in front).
#[cfg(all(windows, feature = "backend-windows"))]
fn press_target(ui: Option<&SubscriberInfo>) -> (Option<u64>, bool) {
    let foreground = clipmonger_backend_windows::foreground_window_id();
    press_decision(
        foreground,
        foreground.and_then(clipmonger_backend_windows::hwnd_owner_pid),
        ui.and_then(|ui| ui.peer_pid),
        ui.and_then(registered_popup_hwnd),
    )
}

/// The press decision without the Win32 calls. The popup is in front only
/// when the foreground window is the popup window the UI registered, so any
/// other window of the UI (Settings) is an ordinary paste target. A UI that
/// registered no popup window is told apart by its process.
#[cfg(any(test, all(windows, feature = "backend-windows")))]
fn press_decision(
    foreground: Option<i64>,
    foreground_pid: Option<u32>,
    ui_pid: Option<u32>,
    popup_hwnd: Option<u64>,
) -> (Option<u64>, bool) {
    let Some(foreground) = foreground else {
        return (None, false);
    };
    let popup_in_front = match popup_hwnd {
        Some(popup) => foreground.cast_unsigned() == popup,
        None => ui_pid.is_some() && foreground_pid == ui_pid,
    };
    if popup_in_front {
        (None, true)
    } else {
        (Some(foreground.cast_unsigned()), false)
    }
}

/// The popup window the UI registered when it subscribed.
#[cfg(all(windows, feature = "backend-windows"))]
fn registered_popup_hwnd(ui: &SubscriberInfo) -> Option<u64> {
    ui.params
        .get("popup_hwnd")
        .and_then(serde_json::Value::as_u64)
}

/// `Some((None, true))` (hide) when the extension saw the subscribed UI's
/// popup focused; `None` leaves the decision to the platform capture.
fn extension_press_decision(
    ui: Option<&SubscriberInfo>,
    focused_popup_pid: Option<u32>,
) -> Option<(Option<u64>, bool)> {
    let ui_pid = ui.and_then(|ui| ui.peer_pid)?;
    (focused_popup_pid == Some(ui_pid)).then_some((None, true))
}

#[cfg(all(unix, any(test, linux_x11)))]
fn x11_press_decision(target: Option<u64>, popup: Option<u64>) -> (Option<u64>, bool) {
    if target.is_some() && target == popup {
        (None, true)
    } else {
        (target, false)
    }
}

#[cfg(all(unix, any(test, linux_x11)))]
fn x11_press_target_for_ui(
    target: Option<u64>,
    ui: Option<&SubscriberInfo>,
) -> (Option<u64>, bool) {
    let popup = ui
        .and_then(|ui| ui.params.get("popup_x11_window"))
        .and_then(serde_json::Value::as_u64);
    x11_press_decision(target, popup)
}

/// Paste target of a press, unless the registered X11 popup is foreground.
#[cfg(linux_x11)]
fn press_target(ui: Option<&SubscriberInfo>) -> Press {
    use clipmonger_platform::types::PlatformHandle;
    if std::env::var_os("DISPLAY").is_none() {
        return Press::default();
    }
    let captured = clipmonger_backend_x11::X11Foreground::connect(None)
        .and_then(|foreground| foreground.capture_target())
        .ok();
    let (target, program) = match captured.map(|target| (target.handle, target.app.exe)) {
        Some((PlatformHandle::X11Window(window), exe)) => (Some(window), Some(exe)),
        _ => (None, None),
    };
    Press {
        program,
        ..x11_press_target_for_ui(target, ui).into()
    }
}

/// macOS: the frontmost app (its pid) is the paste target; when that is
/// the UI itself the popup is in front and the press toggles it.
#[cfg(macos_backend)]
fn press_target(ui: Option<&SubscriberInfo>) -> (Option<u64>, bool) {
    let Some(pid) = clipmonger_backend_macos::MacForeground::focused_pid() else {
        return (None, false);
    };
    let pid = u32::try_from(pid).ok();
    if pid.is_some() && pid == ui.and_then(|ui| ui.peer_pid) {
        return (None, true);
    }
    (pid.map(u64::from), false)
}

/// No foreground target on this platform (Wayland, headless).
#[cfg(not(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend)))]
fn press_target(_ui: Option<&SubscriberInfo>) -> (Option<u64>, bool) {
    (None, false)
}

/// Windows: bring the UI's popup to the front right here, inside the press
/// handling. Only the process that received the hotkey may take the
/// foreground, and only until the next input (releasing the chord), so a
/// later activation by the UI itself would race the key release. A request
/// still tries (a second launch passes its foreground right on first) but
/// usually has no right, so only a failed press is reported.
#[cfg(all(windows, feature = "backend-windows"))]
fn activate_popup(ui: Option<&SubscriberInfo>, pressed: bool) {
    let Some(ui) = ui else {
        return;
    };
    if let (Some(hwnd), Some(pid)) = (registered_popup_hwnd(ui), ui.peer_pid) {
        report_popup_activation(
            clipmonger_backend_windows::show_owned_window(hwnd.cast_signed(), pid),
            pressed,
            |event, fields| {
                crate::daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    event,
                    fields,
                );
            },
        );
    }
}

#[cfg(any(test, all(windows, feature = "backend-windows")))]
fn report_popup_activation(ok: bool, pressed: bool, emit: impl FnOnce(&str, &[(&str, &str)])) {
    if !ok && pressed {
        emit("popup.activation_failed", &[("class", "unavailable")]);
    }
}

#[cfg(test)]
mod activation_report_tests {
    use super::report_popup_activation;

    #[test]
    fn failure_emits_only_fixed_metadata_and_success_is_silent() {
        let calls = std::cell::RefCell::new(Vec::new());
        report_popup_activation(false, true, |event, fields| {
            calls.borrow_mut().push((
                event.to_owned(),
                fields
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect::<Vec<_>>(),
            ));
        });
        report_popup_activation(true, true, |_, _| panic!("success must be silent"));
        report_popup_activation(false, false, |_, _| {
            panic!("a request without the foreground right must be silent")
        });
        assert_eq!(
            *calls.borrow(),
            vec![(
                "popup.activation_failed".to_owned(),
                vec![("class".to_owned(), "unavailable".to_owned())]
            )]
        );
    }
}

/// How long after an extension paste its read-back counts as the paste.
#[cfg(linux_wayland)]
const ASSIST_ECHO_WINDOW: Duration = Duration::from_secs(10);

/// The content hash of a pasted clip in the form the extension reports
/// it: text as `text/plain`, anything else under its own type.
#[cfg(linux_wayland)]
fn assist_report_hash(mime: &str, bytes: &[u8]) -> String {
    let reported = if mime.split(';').next().map(str::trim) == Some("text/plain") {
        "text/plain"
    } else {
        mime
    };
    clipmonger_core::hash::content_hash(&[(reported.to_string(), bytes.to_vec())])
}

/// How long a paste waits for the extension: the base wait plus a second
/// per started MiB it has to pull, at most 20 s.
#[cfg(linux_wayland)]
fn assist_wait(len: usize) -> Duration {
    let mib = u64::try_from(len.div_ceil(1024 * 1024)).unwrap_or(u64::MAX);
    (ASSIST_WAIT + Duration::from_secs(mib)).min(Duration::from_secs(20))
}

/// Chunk `seq` of `data`, `None` past the end.
#[cfg(linux_wayland)]
fn assist_chunk_slice(data: &[u8], seq: usize) -> Option<&[u8]> {
    data.chunks(ASSIST_CHUNK_BYTES).nth(seq)
}

/// The one payload the extension pastes (Shell's clipboard holds a single
/// format): text when the clip has it, then an image, then a file list,
/// else the first format. A browser image copy carries `text/html` (the
/// `<img>` tag) first; pasting that gave image editors no image. `None` for
/// an empty clip.
pub(super) fn assist_payload(payloads: &[(String, Vec<u8>)]) -> Option<(&str, &[u8])> {
    let base = |mime: &str| {
        mime.split(';')
            .next()
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    ["text/plain", "image/png", "text/uri-list"]
        .iter()
        .find_map(|wanted| payloads.iter().find(|(mime, _)| base(mime) == *wanted))
        .or_else(|| payloads.first())
        .map(|(mime, bytes)| (mime.as_str(), bytes.as_slice()))
}

/// The clip's file list (`text/uri-list`), sent next to a different
/// payload so the extension can paste files into a file manager: Shell's
/// clipboard holds one format, and a file manager cannot paste the paths
/// as text. Only lists up to [`ASSIST_FILES_BYTES`].
#[cfg(linux_wayland)]
fn assist_files<'a>(payloads: &'a [(String, Vec<u8>)], chosen: &str) -> Option<&'a [u8]> {
    if chosen.split(';').next().map(str::trim) == Some("text/uri-list") {
        return None;
    }
    payloads
        .iter()
        .find(|(mime, _)| mime.split(';').next().map(str::trim) == Some("text/uri-list"))
        .map(|(_, bytes)| bytes.as_slice())
        .filter(|bytes| !bytes.is_empty() && bytes.len() <= ASSIST_FILES_BYTES)
}

/// Elsewhere the UI raises its own window when the push arrives.
#[cfg(not(all(windows, feature = "backend-windows")))]
fn activate_popup(_ui: Option<&SubscriberInfo>, _pressed: bool) {}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    use clipmonger_ipc::client::{Client, EventStream};
    use clipmonger_ipc::proto::methods::{
        ShowPopupEvent, WindowRect, CAPS_CHANGED_TOPIC, CONFIG_CHANGED_TOPIC,
        HISTORY_CHANGED_TOPIC, PASTE_ASSIST_TOPIC, PERMANENTS_CHANGED_TOPIC, SHOW_POPUP_TOPIC,
    };
    use clipmonger_ipc::server::{EventHub, ServeOptions, Server, TopicRule};
    use serde_json::json;

    use super::{PopupSource, PRESS_DEBOUNCE};
    use crate::test_dir::TestDir;
    use crate::{now_ms, DaemonState};

    const TOKEN: &str = "popup-token";

    /// A served socket path, which takes its profile folder with it.
    struct Socket(std::path::PathBuf, #[allow(dead_code)] TestDir);

    impl std::ops::Deref for Socket {
        type Target = std::path::Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for Socket {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    /// Daemon state with a hub served on a fresh socket, plus a counting
    /// launcher standing in for the UI.
    async fn served(tag: &str) -> (Arc<DaemonState>, Socket, Arc<AtomicUsize>) {
        let dir = std::env::temp_dir().join(format!("cm-popup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = Arc::new(DaemonState::new(store));
        let hub = EventHub::new(vec![
            TopicRule {
                topic: SHOW_POPUP_TOPIC.to_string(),
                exclusive: true,
            },
            TopicRule {
                topic: CONFIG_CHANGED_TOPIC.to_string(),
                exclusive: false,
            },
            TopicRule {
                topic: HISTORY_CHANGED_TOPIC.to_string(),
                exclusive: false,
            },
            TopicRule {
                topic: CAPS_CHANGED_TOPIC.to_string(),
                exclusive: false,
            },
            TopicRule {
                topic: PASTE_ASSIST_TOPIC.to_string(),
                exclusive: false,
            },
            TopicRule {
                topic: PERMANENTS_CHANGED_TOPIC.to_string(),
                exclusive: false,
            },
            TopicRule {
                topic: clipmonger_ipc::proto::methods::CLIPBOARD_CLEAR_TOPIC.to_string(),
                exclusive: false,
            },
        ]);
        state.attach_event_hub(hub.clone());
        let launches = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&launches);
        state.set_ui_launcher(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        }));
        let sock = dir.join("p.sock");
        let handler_state = Arc::clone(&state);
        let handler: clipmonger_ipc::server::Handler =
            Arc::new(move |method, params| handler_state.handle(&method, &params));
        let options = ServeOptions {
            hub: Some(hub),
            ..ServeOptions::default()
        };
        let server = Server::bind_with(&sock, TOKEN.to_string(), handler, options)
            .await
            .expect("bind");
        std::mem::forget(server);
        (state, Socket(sock, TestDir(dir)), launches)
    }

    fn subscribe(sock: &std::path::Path) -> EventStream {
        Client::connect(sock, TOKEN)
            .expect("connect")
            .subscribe(&[SHOW_POPUP_TOPIC], json!({}))
            .expect("subscribe")
    }

    /// Next pushed show event within `limit` (the stream comes back).
    fn next_show(
        mut stream: EventStream,
        limit: Duration,
    ) -> Option<(EventStream, ShowPopupEvent)> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let got = stream.next_event();
            let _ = tx.send((stream, got));
        });
        match rx.recv_timeout(limit) {
            Ok((stream, Ok((_, params)))) => Some((
                stream,
                serde_json::from_value(params).expect("show payload"),
            )),
            _ => None,
        }
    }

    /// A pointer resting in the top left corner.
    struct Resting;

    impl crate::edge_trigger::Sampler for Resting {
        fn sample(&mut self) -> Option<clipmonger_platform::types::PointerSample> {
            Some(clipmonger_platform::types::PointerSample {
                monitors: vec![(0, 0, 1920, 1080)],
                ..Default::default()
            })
        }

        fn fullscreen(&mut self) -> bool {
            false
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_permanent_press_on_a_locked_history_opens_and_never_hides_the_popup() {
        let (state, sock, _) = served("locked-press").await;
        state.pretend_locked();
        let mut shows = subscribe(&sock);
        for _ in 0..2 {
            state.press_permanent(uuid::Uuid::from_u128(1), "ctrl+alt+k", "x11", &mut || true);
            let (next, show) = next_show(shows, Duration::from_secs(10)).expect("a popup");
            assert!(!show.toggle, "{show:?}");
            shows = next;
            std::thread::sleep(PRESS_DEBOUNCE);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pointer_resting_in_the_corner_requests_the_popup_once() {
        let (state, sock, _) = served("edge-trigger").await;
        let stream = subscribe(&sock);
        let opened = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&opened);
        let fired = Arc::new(AtomicUsize::new(0));
        let in_thread = Arc::clone(&fired);
        state.start_edge_trigger_with(
            Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Some(Box::new(Resting))
            }),
            move |state| {
                in_thread.fetch_add(1, Ordering::SeqCst);
                let mut draw = || -> Result<u64, clipmonger_core::entropy::Error> {
                    panic!("the screen edge draws no gesture")
                };
                state.trigger_popup_with(
                    PopupSource::CliRequest,
                    Instant::now(),
                    |_| (Some(0x77), false),
                    &mut draw,
                );
            },
        );
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            opened.load(Ordering::SeqCst),
            0,
            "off: the pointer is not read"
        );
        let mut config = clipmonger_core::Config::default();
        config.popup.edge_trigger = "top_left".into();
        config.popup.edge_delay_ms = 100;
        state.set_config(config);
        let (stream, show) = next_show(stream, Duration::from_secs(5)).expect("show");
        assert_eq!(
            (show.source.as_str(), show.target, show.gesture, show.toggle),
            ("request", Some(0x77), None, false)
        );
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(fired.load(Ordering::SeqCst), 1, "once per visit");
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        // Off and on again: the pointer is read again at once.
        let mut config = clipmonger_core::Config::default();
        state.set_config(config.clone());
        std::thread::sleep(Duration::from_millis(100));
        config.popup.edge_trigger = "top_left".into();
        config.popup.edge_delay_ms = 100;
        state.set_config(config);
        let (stream, _) = next_show(stream, Duration::from_secs(2)).expect("show");
        drop(stream);
        assert_eq!(fired.load(Ordering::SeqCst), 2);
        assert_eq!(opened.load(Ordering::SeqCst), 2);
    }

    /// What the right-hold trigger did with its hook and windows.
    #[cfg(feature = "backend-windows")]
    #[derive(Default)]
    struct HoldFake {
        log: std::sync::Mutex<Vec<String>>,
        hook: std::sync::Mutex<Option<HoldEvents>>,
        refuse: std::sync::atomic::AtomicBool,
    }

    #[cfg(feature = "backend-windows")]
    use clipmonger_backend_windows::right_hold::Fronted;

    #[cfg(feature = "backend-windows")]
    type HoldEvents = Box<dyn Fn(clipmonger_backend_windows::right_hold::Event) + Send>;

    #[cfg(feature = "backend-windows")]
    impl HoldFake {
        fn note(&self, line: String) {
            self.log.lock().expect("log").push(line);
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().expect("log").clone()
        }

        /// Wait for `lines` entries.
        fn wait(&self, lines: usize) -> Vec<String> {
            let until = Instant::now() + Duration::from_secs(5);
            while self.log().len() < lines && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            self.log()
        }

        /// What the hook thread reports.
        fn report(&self, event: clipmonger_backend_windows::right_hold::Event) {
            (self.hook.lock().expect("hook").as_ref().expect("installed"))(event);
        }

        fn start(self: &Arc<Self>, state: &Arc<DaemonState>) {
            self.start_fronting(state, Fronted::InFront);
        }

        /// Every window the trigger brings forward ends up as `fronted`.
        fn start_fronting(self: &Arc<Self>, state: &Arc<DaemonState>, fronted: Fronted) {
            struct Installed(Arc<HoldFake>);
            impl Drop for Installed {
                fn drop(&mut self) {
                    self.0.note("drop".into());
                }
            }
            let (hook, front, fired) = (Arc::clone(self), Arc::clone(self), Arc::clone(self));
            state.start_right_hold_with(
                Box::new(move |delay, events| {
                    hook.note(format!("install {}", delay.as_millis()));
                    if hook.refuse.load(Ordering::SeqCst) {
                        return Err("refused");
                    }
                    *hook.hook.lock().expect("hook") = Some(events);
                    Ok(Box::new(Installed(Arc::clone(&hook))))
                }),
                Box::new(move |window| {
                    front.note(format!("front {window}"));
                    fronted
                }),
                move |state, (x, y), refused| {
                    fired.note(format!("open {x},{y}"));
                    state.trigger_hold_popup_with(
                        (x, y),
                        refused,
                        |_| (Some(0x77), false),
                        &mut || Ok(5),
                    );
                },
            );
        }
    }

    #[cfg(feature = "backend-windows")]
    fn right_hold_config(enabled: bool, delay_ms: u32) -> clipmonger_core::Config {
        let mut config = clipmonger_core::Config::default();
        config.popup.right_hold = enabled;
        config.popup.right_hold_delay_ms = delay_ms;
        config
    }

    #[cfg(feature = "backend-windows")]
    fn held(window: Option<i64>) -> clipmonger_backend_windows::right_hold::Event {
        use clipmonger_backend_windows::right_hold::{Event, Held};
        Event::Held(Held {
            x: -40,
            y: 300,
            window,
        })
    }

    #[cfg(feature = "backend-windows")]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hook_is_installed_only_while_the_setting_is_on() {
        let (state, _sock, _) = served("right-hold-hook").await;
        let fake = Arc::new(HoldFake::default());
        fake.start(&state);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(fake.log(), Vec::<String>::new(), "off: no hook");
        state.set_config(right_hold_config(true, 400));
        // The same settings again, then another delay.
        state.set_config(right_hold_config(true, 400));
        state.set_config(right_hold_config(true, 50));
        state.set_config(right_hold_config(true, 9000));
        state.set_config(right_hold_config(false, 9000));
        state.set_config(right_hold_config(true, 400));
        fake.wait(9);
        state.stop_right_hold();
        state.set_config(right_hold_config(true, 700));
        assert_eq!(
            fake.log(),
            [
                "install 400",
                "drop",
                "install 200",
                "drop",
                "install 2000",
                "drop",
                "install 400",
                "drop",
            ]
        );
    }

    #[cfg(feature = "backend-windows")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_hook_is_not_tried_again_until_the_setting_changes() {
        let (state, _sock, _) = served("right-hold-refused").await;
        let fake = Arc::new(HoldFake::default());
        fake.refuse.store(true, Ordering::SeqCst);
        // On before the trigger starts, as at a daemon start.
        state.set_config(right_hold_config(true, 400));
        fake.start(&state);
        state.set_config(right_hold_config(true, 400));
        state.set_config(right_hold_config(true, 500));
        fake.wait(2);
        state.stop_right_hold();
        assert_eq!(fake.log(), ["install 400", "install 500"]);
    }

    #[cfg(feature = "backend-windows")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_button_opens_the_popup_there_for_the_window_under_it() {
        let (state, sock, _) = served("right-hold-open").await;
        let stream = subscribe(&sock);
        let fake = Arc::new(HoldFake::default());
        fake.start(&state);
        state.set_config(right_hold_config(true, 400));
        fake.wait(1);
        fake.report(held(Some(0x77)));
        let (stream, show) = next_show(stream, Duration::from_secs(5)).expect("show");
        assert_eq!(
            (show.source.as_str(), show.at, show.target, show.toggle),
            ("hotkey", Some((-40, 300)), Some(0x77), false)
        );
        assert_eq!(show.gesture, Some(5));
        // No window known: nothing to bring forward, and a second hold
        // right after opens again.
        fake.report(held(None));
        let (stream, show) = next_show(stream, Duration::from_secs(5)).expect("show");
        assert_eq!(show.at, Some((-40, 300)));
        drop(stream);
        assert_eq!(
            fake.log(),
            ["install 400", "front 119", "open -40,300", "open -40,300"]
        );
        state.stop_right_hold();
        assert_eq!(fake.log().last().map(String::as_str), Some("drop"));
    }

    /// Hold over window 0x88 while the capture would answer 0x77, and give
    /// the paste target the popup was shown with.
    #[cfg(feature = "backend-windows")]
    async fn target_of_a_hold(name: &str, fronted: Fronted) -> Option<u64> {
        let (state, sock, _) = served(name).await;
        let stream = subscribe(&sock);
        let fake = Arc::new(HoldFake::default());
        fake.start_fronting(&state, fronted);
        state.set_config(right_hold_config(true, 400));
        fake.wait(1);
        fake.report(held(Some(0x88)));
        let (_stream, show) = next_show(stream, Duration::from_secs(5)).expect("show");
        assert_eq!(show.at, Some((-40, 300)));
        state.stop_right_hold();
        show.target
    }

    #[cfg(feature = "backend-windows")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_that_stays_behind_is_still_the_paste_target() {
        assert_eq!(
            target_of_a_hold("right-hold-behind", Fronted::Refused).await,
            Some(0x88)
        );
    }

    #[cfg(feature = "backend-windows")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hold_over_the_desktop_pastes_into_the_window_in_front() {
        assert_eq!(
            target_of_a_hold("right-hold-shell", Fronted::Shell).await,
            Some(0x77)
        );
    }

    #[cfg(feature = "backend-windows")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hold_never_hides_the_popup_in_front() {
        let (state, sock, _) = served("right-hold-toggle").await;
        let stream = subscribe(&sock);
        state.trigger_popup_with(
            PopupSource::Hold(1, 2),
            Instant::now(),
            |_| (None, true),
            &mut || Ok(6),
        );
        let (_stream, show) = next_show(stream, Duration::from_secs(5)).expect("show");
        assert!(!show.toggle);
        assert_eq!(show.at, Some((1, 2)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn request_without_ui_is_held_starts_one_ui_and_reaches_it() {
        let (state, sock, launches) = served("held").await;
        let answer = state.handle("popup.open", &json!({})).expect("popup.open");
        assert_eq!(answer, json!({"delivered": false}));
        assert!(!state.trigger_popup(PopupSource::Request));
        assert_eq!(
            launches.load(Ordering::SeqCst),
            1,
            "requests while the UI starts launch it once"
        );
        let (_stream, show) =
            next_show(subscribe(&sock), Duration::from_secs(2)).expect("held show arrives");
        assert_eq!(show.source, "request");
        assert_eq!(
            (show.gesture, show.target, show.toggle),
            (None, None, false)
        );
        assert!(
            state.trigger_popup(PopupSource::Request),
            "the UI is there now"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_a_macro_asks_for_without_a_ui_starts_one() {
        let (state, _sock, launches) = served("ui-open").await;
        state.publish_ui_open(json!({"window": "settings"}));
        assert_eq!(launches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn config_set_pushes_config_changed_to_every_subscriber() {
        let (state, sock, _) = served("config-changed").await;
        let profile = TestDir(
            std::env::temp_dir().join(format!("cm-popup-config-changed-{}", std::process::id())),
        );
        state.set_profile_dir(&profile);
        let streams: Vec<EventStream> = (0..2)
            .map(|_| {
                Client::connect(&sock, TOKEN)
                    .expect("connect")
                    .subscribe(&[CONFIG_CHANGED_TOPIC], json!({}))
                    .expect("config.changed is not exclusive")
            })
            .collect();
        state
            .handle(
                "config.set",
                &json!({"key": "popup.hotkey", "value": "ctrl+alt+j"}),
            )
            .expect("config.set");
        for mut stream in streams {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            });
            let method = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("config.changed arrives")
                .expect("event");
            assert_eq!(method, CONFIG_CHANGED_TOPIC);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn press_mints_a_target_bound_gesture_and_requests_never_do() {
        let (state, sock, _) = served("gesture").await;
        let stream = subscribe(&sock);
        assert!(state.trigger_popup(PopupSource::Press));
        let (stream, press) = next_show(stream, Duration::from_secs(2)).expect("press show");
        assert_eq!(press.source, "hotkey");
        let gesture = press.gesture.expect("a press carries a gesture");
        assert!(
            state.consume_gesture_token(gesture, now_ms(), press.target),
            "the pushed gesture spends for the captured target"
        );
        std::thread::sleep(PRESS_DEBOUNCE);
        assert!(state.trigger_popup(PopupSource::Request));
        let (_stream, request) = next_show(stream, Duration::from_secs(2)).expect("request show");
        assert_eq!(
            (request.source.as_str(), request.gesture),
            ("request", None)
        );
    }

    #[test]
    fn extension_press_hides_only_the_subscribed_ui_popup() {
        let ui = clipmonger_ipc::server::SubscriberInfo {
            peer_pid: Some(41),
            params: json!({}),
        };
        assert_eq!(
            super::extension_press_decision(Some(&ui), Some(41)),
            Some((None, true))
        );
        assert_eq!(super::extension_press_decision(Some(&ui), Some(42)), None);
        assert_eq!(super::extension_press_decision(Some(&ui), None), None);
        assert_eq!(super::extension_press_decision(None, Some(41)), None);
        let unknown = clipmonger_ipc::server::SubscriberInfo {
            peer_pid: None,
            params: json!({}),
        };
        assert_eq!(super::extension_press_decision(Some(&unknown), None), None);
    }

    /// A fake extension: answer every `paste.assist` with `answer(params)`.
    #[cfg(linux_wayland)]
    fn fake_extension(
        sock: &std::path::Path,
        answer: impl Fn(&serde_json::Value) -> Option<serde_json::Value> + Send + 'static,
    ) -> mpsc::Receiver<serde_json::Value> {
        let mut stream = Client::connect(sock, TOKEN)
            .expect("connect")
            .subscribe(&[PASTE_ASSIST_TOPIC], json!({}))
            .expect("paste.assist is not exclusive");
        let replier = Client::connect(sock, TOKEN).expect("reply connect");
        let (seen_tx, seen_rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((_, params)) = stream.next_event() {
                let _ = seen_tx.send(params.clone());
                if let Some(done) = answer(&params) {
                    let _ = replier.call("paste.assist_done", done);
                }
            }
        });
        seen_rx
    }

    /// A fake extension: answer every `clipboard.clear_if` with `result`.
    #[cfg(linux_wayland)]
    fn fake_clearer(
        state: &DaemonState,
        sock: &std::path::Path,
        result: &'static str,
    ) -> mpsc::Receiver<serde_json::Value> {
        let mut stream = Client::connect(sock, TOKEN)
            .expect("connect")
            .subscribe(&["clipboard.clear_if"], json!({}))
            .expect("clipboard.clear_if is not exclusive");
        let replier = Client::connect(sock, TOKEN).expect("reply connect");
        let (seen_tx, seen_rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((_, params)) = stream.next_event() {
                let _ = seen_tx.send(params.clone());
                let _ = replier.call(
                    "clipboard.clear_done",
                    json!({"id":params["id"],"result":result,"token":"e:9"}),
                );
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while state
            .popup
            .lock()
            .unwrap()
            .hub
            .as_ref()
            .unwrap()
            .subscribers("clipboard.clear_if")
            .is_empty()
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        seen_rx
    }

    /// The extension reports `text` under `token`; the new clip's id.
    #[cfg(linux_wayland)]
    fn report_text(state: &DaemonState, text: &str, token: &str) -> String {
        let data = crate::encode_thumbnail_png(text.as_bytes());
        let report =
            json!({"event":{"sensitive":false},"payloads":{"text/plain":data},"token":token});
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            true
        );
        let listed = state.handle("history.list", &json!({})).unwrap();
        listed["clips"][0]["id"].as_str().unwrap().to_string()
    }

    #[cfg(linux_wayland)]
    fn delete_clip(state: &DaemonState, id: &str) -> serde_json::Value {
        state
            .handle("history.delete", &json!({"clip": id}))
            .unwrap()["clipboard"]
            .clone()
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reported_clip_is_emptied_through_the_extension() {
        for (answer, expected) in [("done", "emptied"), ("changed", "kept")] {
            let (state, sock, _) = served("clear-if").await;
            let seen = fake_clearer(&state, &sock, answer);
            let id = report_text(&state, "reported", "e:4");
            assert_eq!(delete_clip(&state, &id), expected, "{answer}");
            let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(params["token"], "e:4");
            assert!(params.get("data_b64").is_none(), "emptied, nothing sent");
        }
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn without_a_listening_extension_the_clipboard_is_kept() {
        let (state, _sock, _) = served("clear-if-none").await;
        state.set_extension_connected(true);
        let id = report_text(&state, "reported", "e:4");
        assert_eq!(delete_clip(&state, &id), "kept");
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_extension_puts_the_next_clip_back() {
        let (state, sock, _) = served("clear-if-next").await;
        state.config.lock().unwrap().popup.put_back_after_delete = true;
        let seen = fake_clearer(&state, &sock, "done");
        let older = report_text(&state, "older", "e:1");
        let newest = report_text(&state, "newest", "e:2");
        assert_eq!(delete_clip(&state, &newest), "put_back");
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(params["data_b64"], crate::encode_thumbnail_png(b"older"));
        assert_eq!(delete_clip(&state, &older), "emptied");
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(params["token"], "e:9", "named by the reply to the put-back");
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_clip_copied_by_the_extension_is_emptied_with_it() {
        let (state, sock, _) = served("clear-if-copied").await;
        let _assist = fake_extension(&sock, |params| {
            Some(json!({"id":params["id"],"ok":true,"injected":false,"token":"e:7"}))
        });
        let seen = fake_clearer(&state, &sock, "done");
        let id = report_text(&state, "picked", "e:1");
        report_text(&state, "later", "e:2");
        state
            .handle(
                "paste.execute",
                &json!({"clip": id, "deliver": "clipboard"}),
            )
            .unwrap();
        assert_eq!(delete_clip(&state, &id), "emptied");
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(params["token"], "e:7");
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_copy_is_cleared_through_the_extension() {
        let (state, sock, _) = served("clear-refused").await;
        state.set_extension_connected(true);
        let report = json!({"event":{"sensitive":true},"payloads":{},"token":"e:3"});
        state.handle("capture.report", &report).unwrap();
        assert_eq!(state.status_reply()["clear_refused"], true);
        let clear =
            || state.handle("clipboard.clear_refused", &json!({})).unwrap()["clipboard"].clone();
        assert_eq!(clear(), "unknown", "nothing listens");
        let seen = fake_clearer(&state, &sock, "done");
        assert_eq!(clear(), "emptied");
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(params["token"], "e:3");
        assert_eq!(state.status_reply()["clear_refused"], false);
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn extension_copy_disables_input_and_chooses_primary_format() {
        let (state, sock, _) = served("copy-assist").await;
        let seen = fake_extension(&sock, |params| match params["mime"].as_str() {
            Some("application/x-timeout") => None,
            Some("application/x-error") => {
                Some(json!({"id":params["id"],"ok":false,"error":"write refused"}))
            }
            _ => Some(json!({"id":params["id"],"ok":true,"injected":false})),
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while state
            .popup
            .lock()
            .unwrap()
            .hub
            .as_ref()
            .unwrap()
            .subscribers(PASTE_ASSIST_TOPIC)
            .is_empty()
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let payloads = [("text/html".to_string(), b"<b>copied</b>".to_vec())];
        *state.last_captured.lock().unwrap() = Some((uuid::Uuid::nil(), Vec::new()));
        let result = state.copy_via_extension(&payloads).unwrap().unwrap();
        assert_eq!(result, json!({"copied":true,"format":"text/html"}));
        assert!(state.last_captured.lock().unwrap().is_none());
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(params["inject"], false);
        assert_eq!(params["clipboard_only"], true);
        assert_eq!(params["mime"], "text/html");
        assert!(
            state.assist_echo(&payloads),
            "self-copy suppression is reused"
        );
        for (multiple, expected) in [
            (
                vec![
                    payloads[0].clone(),
                    ("text/plain".into(), b"copied".to_vec()),
                ],
                "text/plain",
            ),
            (
                vec![payloads[0].clone(), ("image/png".into(), vec![1, 2])],
                "image/png",
            ),
            (
                vec![
                    ("text/uri-list".into(), b"file:///tmp/a".to_vec()),
                    ("text/plain".into(), b"/tmp/a".to_vec()),
                ],
                "text/plain",
            ),
        ] {
            let result = state.copy_via_extension(&multiple).unwrap().unwrap();
            assert_eq!(result, json!({"copied":true,"format":expected}));
            let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(params["mime"], expected);
            assert_eq!(params["inject"], false);
            assert_eq!(params["clipboard_only"], true);
            assert!(params.get("files_b64").is_none());
            let published = multiple.iter().find(|(mime, _)| mime == expected).unwrap();
            assert!(state.assist_echo(std::slice::from_ref(published)));
        }
        for (mime, reason) in [
            ("application/x-error", "write refused"),
            ("application/x-timeout", "did not answer"),
        ] {
            let error = state
                .copy_via_extension(&[(mime.into(), vec![1])])
                .unwrap()
                .unwrap_err();
            assert!(error.message.starts_with("copy:"), "{error}");
            assert!(error.message.contains(reason), "{error}");
        }
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn all_limited_extension_write_keeps_capture_status() {
        let (state, sock, _) = served("all-limited-assist").await;
        let seen = fake_extension(&sock, |params| Some(json!({"id":params["id"],"ok":true})));
        let deadline = Instant::now() + Duration::from_secs(5);
        while state
            .popup
            .lock()
            .unwrap()
            .hub
            .as_ref()
            .unwrap()
            .subscribers(PASTE_ASSIST_TOPIC)
            .is_empty()
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        state
            .config
            .lock()
            .unwrap()
            .monitor
            .format_limits
            .insert("text".into(), 4);
        state.note_skip("private");
        let payloads = [("text/plain".into(), b"stored value".to_vec())];
        for copy in [false, true] {
            let before = state.status_reply()["last_skip"].clone();
            if copy {
                state.copy_via_extension(&payloads)
            } else {
                state.paste_via_extension(&payloads)
            }
            .unwrap()
            .unwrap();
            seen.recv_timeout(Duration::from_secs(2)).unwrap();
            let report = json!({"event":{"clip":"echo","offers":[{"mime":"text/plain","bytes_hint":12}]},"payloads":{"text/plain":"c3RvcmVkIHZhbHVl"}});
            assert_eq!(
                state.handle("capture.report", &report).unwrap()["accepted"],
                false
            );
            assert_eq!(state.status_reply()["last_skip"], before);
            assert!(state.popup.lock().unwrap().last_assist.is_none());
            assert_eq!(
                state.handle("capture.report", &report).unwrap()["accepted"],
                false
            );
            assert_eq!(state.status_reply()["last_skip"]["reason"], "format_limit");
            state.note_skip("private");
        }
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn extension_receives_ordered_rules_and_reports_manual_delivery() {
        let (state, sock, _) = served("assist-method").await;
        let mut cfg = clipmonger_core::Config::default();
        cfg.popup.paste_chords = vec![
            clipmonger_core::config::PasteChord {
                app: "kitty".into(),
                chord: "none".into(),
            },
            clipmonger_core::config::PasteChord {
                app: "*".into(),
                chord: "type".into(),
            },
        ];
        state.set_config(cfg);
        let seen = fake_extension(&sock, |params| {
            Some(
                json!({"id":params["id"],"ok":true,"injected":false,"clipboard_only":true,"paste_methods":1}),
            )
        });
        let text = [
            ("text/plain".to_string(), b"manual".to_vec()),
            (
                "text/uri-list".to_string(),
                b"file:///tmp/manual\r\n".to_vec(),
            ),
        ];
        assert_eq!(
            state.paste_via_extension(&text).unwrap().unwrap(),
            json!({"copied":true,"format":"text/plain","toast":"paste.manual"})
        );
        assert!(
            !state.assist_echo(&text[1..]),
            "an unpublished file list is a real user copy"
        );
        assert!(
            state.assist_echo(&text[..1]),
            "only the published text is suppressed"
        );
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        let rules = params["methods"].as_array().unwrap();
        assert_eq!(rules[0], json!({"app":"kitty","chord":"none"}));
        assert_eq!(rules[1], json!({"app":"*","chord":"type"}));
        assert!(rules
            .iter()
            .any(|rule| rule == &json!({"app":"org.kde.konsole","chord":"ctrl+shift+v"})));
        let permanent = state
            .handle(
                "permanent.create",
                &json!({"group":"test","name":"manual","body":"hello"}),
            )
            .unwrap();
        let result = state
            .handle(
                "permanent.exec",
                &json!({"id":permanent["permanent"]["id"]}),
            )
            .unwrap();
        assert_eq!(result["toast"], "paste.manual");
        seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            state.copy_via_extension(&text).unwrap().unwrap(),
            json!({"copied":true,"format":"text/plain"})
        );
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(params.get("methods").is_none());
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn transformed_paste_delivers_text_keeps_original_bumps_and_suppresses_echo() {
        let (state, sock, _) = served("transformed-paste").await;
        let original = vec![
            ("text/html".to_string(), b"<b>straBe</b>".to_vec()),
            ("text/plain".to_string(), "straße ǆ".as_bytes().to_vec()),
        ];
        let crate::IngestOutcome::Stored(id) = state
            .ingest_capture_id("test", false, &original, false)
            .unwrap()
        else {
            panic!("stored original")
        };
        let crate::IngestOutcome::Stored(newer) = state
            .ingest_capture_id(
                "test",
                false,
                &[("text/plain".into(), b"newer".to_vec())],
                false,
            )
            .unwrap()
        else {
            panic!("stored newer")
        };
        {
            let store = state.store_read().unwrap();
            let store = store.as_ref().unwrap();
            store.bump_clip(newer, 2).unwrap();
            store.bump_clip(id, 1).unwrap();
        }
        let seen = fake_extension(&sock, |params| {
            Some(json!({"id":params["id"],"ok":true,"injected":true,"paste_methods":1}))
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while state
            .popup
            .lock()
            .unwrap()
            .hub
            .as_ref()
            .unwrap()
            .subscribers(PASTE_ASSIST_TOPIC)
            .is_empty()
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        state
            .handle("paste.execute", &json!({"clip":id,"transform":"upper"}))
            .unwrap();
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(params["mime"], "text/plain;charset=utf-8");
        let bytes = crate::b64_decode(params["data_b64"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, "STRASSE Ǆ".as_bytes());
        assert!(params.get("files_b64").is_none());
        let store = state.store_read().unwrap();
        assert_eq!(
            store.as_ref().unwrap().get_clip(id).unwrap().unwrap().1,
            original
        );
        drop(store);
        let history = state.handle("history.list", &json!({})).unwrap();
        assert_eq!(history["clips"][0]["id"], id.to_string());
        assert_eq!(history["clips"].as_array().unwrap().len(), 2);
        assert!(state.assist_echo(&[("text/plain".into(), bytes)]));
        for transform in [json!("unknown"), json!(false), json!(null)] {
            let error = state
                .handle("paste.execute", &json!({"clip":id,"transform":transform}))
                .unwrap_err();
            assert_eq!(error.code, "bad_params");
        }
        let crate::IngestOutcome::Stored(picture) = state
            .ingest_capture_id(
                "test",
                false,
                &[("image/png".into(), vec![0x89, b'P'])],
                false,
            )
            .unwrap()
        else {
            panic!("stored picture")
        };
        let error = state
            .handle(
                "paste.execute",
                &json!({"clip":picture,"transform":"plain"}),
            )
            .unwrap_err();
        assert_eq!(error.code, "invalid");
        assert_eq!(error.message, "no text to transform");
        state.handle("paste.execute", &json!({"clip":id})).unwrap();
        let params = seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(params["mime"], "text/plain");
        assert_eq!(
            crate::b64_decode(params["data_b64"].as_str().unwrap()).unwrap(),
            "straße ǆ".as_bytes()
        );
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn extension_paste_round_trips_and_reports_injection() {
        let (state, sock, _) = served("assist").await;
        let text = vec![
            ("text/html".to_string(), b"<b>hi</b>".to_vec()),
            (
                "text/plain;charset=utf-8".to_string(),
                "héllo".as_bytes().to_vec(),
            ),
        ];
        assert!(
            state.paste_via_extension(&text).is_none(),
            "no extension listens: the caller keeps its own path"
        );
        let seen = fake_extension(&sock, |params| {
            Some(json!({"id": params["id"], "ok": true, "injected": true}))
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while state
            .popup
            .lock()
            .unwrap()
            .hub
            .as_ref()
            .unwrap()
            .subscribers(PASTE_ASSIST_TOPIC)
            .is_empty()
        {
            assert!(Instant::now() < deadline, "extension subscribes");
            std::thread::sleep(Duration::from_millis(20));
        }
        let result = state
            .paste_via_extension(&text)
            .expect("the extension listens")
            .expect("pasted");
        assert_eq!(result, json!({"pasted": true, "injected": true}));
        let params = seen
            .recv_timeout(Duration::from_secs(2))
            .expect("assist pushed");
        assert_eq!(
            params["mime"], "text/plain;charset=utf-8",
            "text is preferred"
        );
        assert_eq!(params["inject"], true);
        assert_eq!(
            crate::b64_decode(params["data_b64"].as_str().unwrap()).unwrap(),
            "héllo".as_bytes()
        );
        // A clip too large for one frame is announced, then pulled in chunks.
        let big = vec![(
            "image/png".to_string(),
            vec![b'x'; super::ASSIST_INLINE_BYTES + 1],
        )];
        state
            .paste_via_extension(&big)
            .expect("listens")
            .expect("pasted");
        let params = seen
            .recv_timeout(Duration::from_secs(2))
            .expect("assist pushed");
        assert_eq!(params["size"], super::ASSIST_INLINE_BYTES + 1);
        assert_eq!(params["chunks"], 3);
        assert!(params.get("data_b64").is_none(), "{params}");
        assert!(
            state.popup.lock().unwrap().assist_data.is_empty(),
            "the bytes are dropped once the paste finished"
        );
    }

    #[cfg(linux_wayland)]
    #[test]
    fn the_extension_reading_back_its_paste_is_not_a_new_copy() {
        let dir =
            TestDir(std::env::temp_dir().join(format!("cm-assist-echo-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir);
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).expect("store"));
        let pasted = |mime: &str, bytes: &[u8]| {
            state.popup.lock().unwrap().last_assist =
                Some((vec![super::assist_report_hash(mime, bytes)], Instant::now()));
        };
        let png = (String::from("image/png"), b"\x89PNGdata".to_vec());
        pasted("image/png", &png.1);
        assert!(state.assist_echo(std::slice::from_ref(&png)));
        assert!(!state.assist_echo(std::slice::from_ref(&png)), "one-shot");
        pasted("text/plain;charset=utf-8", b"hi");
        assert!(
            state.assist_echo(&[("text/plain".to_string(), b"hi".to_vec())]),
            "the extension reports text as text/plain"
        );
        pasted("image/png", &png.1);
        assert!(!state.assist_echo(&[("image/png".to_string(), b"other".to_vec())]));
        state.popup.lock().unwrap().last_assist = Some((
            vec![super::assist_report_hash("image/png", &png.1)],
            Instant::now()
                .checked_sub(super::ASSIST_ECHO_WINDOW)
                .unwrap(),
        ));
        assert!(!state.assist_echo(std::slice::from_ref(&png)), "too late");
        state.popup.lock().unwrap().last_assist = Some((
            vec![
                super::assist_report_hash("text/plain", b"/a.png"),
                super::assist_report_hash("text/uri-list", b"file:///a.png\r\n"),
            ],
            Instant::now(),
        ));
        assert!(
            state.assist_echo(&[("text/uri-list".to_string(), b"file:///a.png\r\n".to_vec())]),
            "the file list the extension wrote instead"
        );
    }

    #[cfg(linux_wayland)]
    #[test]
    fn a_file_list_travels_next_to_its_text_payload() {
        let clip = vec![
            ("text/plain".to_string(), b"/a.png".to_vec()),
            ("text/uri-list".to_string(), b"file:///a.png\r\n".to_vec()),
        ];
        let (mime, _) = super::assist_payload(&clip).expect("payload");
        assert_eq!(mime, "text/plain");
        assert_eq!(
            super::assist_files(&clip, mime),
            Some(&b"file:///a.png\r\n"[..])
        );
        assert_eq!(
            super::assist_files(&clip, "text/uri-list"),
            None,
            "already the payload"
        );
        assert_eq!(
            super::assist_files(&clip[..1], "text/plain"),
            None,
            "no file list"
        );
        let huge = vec![(
            "text/uri-list".to_string(),
            vec![b'x'; super::ASSIST_FILES_BYTES + 1],
        )];
        assert_eq!(
            super::assist_files(&huge, "text/plain"),
            None,
            "too large to send along"
        );
    }

    #[cfg(linux_wayland)]
    #[test]
    fn large_extension_pastes_are_served_in_chunks_while_in_flight() {
        use super::{assist_chunk_slice, assist_wait, ASSIST_CHUNK_BYTES, ASSIST_WAIT};
        let data: Vec<u8> = (0..(ASSIST_CHUNK_BYTES * 2 + 10))
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        assert_eq!(
            assist_chunk_slice(&data, 0).unwrap().len(),
            ASSIST_CHUNK_BYTES
        );
        assert_eq!(
            assist_chunk_slice(&data, 2).unwrap(),
            &data[ASSIST_CHUNK_BYTES * 2..]
        );
        assert!(assist_chunk_slice(&data, 3).is_none());
        assert_eq!(assist_wait(100), ASSIST_WAIT + Duration::from_secs(1));
        assert_eq!(
            assist_wait(3 * 1024 * 1024),
            ASSIST_WAIT + Duration::from_secs(3)
        );
        assert_eq!(assist_wait(usize::MAX), Duration::from_secs(20));

        let dir =
            TestDir(std::env::temp_dir().join(format!("cm-assist-chunks-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir);
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).expect("store"));
        state
            .popup
            .lock()
            .unwrap()
            .assist_data
            .insert(7, std::sync::Arc::new(data.clone()));
        let chunk = state.assist_chunk(&json!({"id": 7, "seq": 1})).unwrap();
        let bytes = crate::b64_decode(chunk["data_b64"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, &data[ASSIST_CHUNK_BYTES..ASSIST_CHUNK_BYTES * 2]);
        assert!(
            state.assist_chunk(&json!({"id": 7, "seq": 3})).is_err(),
            "past the end"
        );
        assert!(
            state.assist_chunk(&json!({"id": 8, "seq": 0})).is_err(),
            "no such paste"
        );
    }

    #[cfg(linux_wayland)]
    #[test]
    fn extension_pastes_text_then_image_then_files_then_the_first_format() {
        let clip = |mimes: &[&str]| -> Vec<(String, Vec<u8>)> {
            mimes
                .iter()
                .map(|m| ((*m).to_string(), m.as_bytes().to_vec()))
                .collect()
        };
        let pick =
            |mimes: &[&str]| super::assist_payload(&clip(mimes)).map(|(mime, _)| mime.to_string());
        assert_eq!(
            pick(&["text/html", "image/png"]).as_deref(),
            Some("image/png"),
            "browser image"
        );
        assert_eq!(
            pick(&["text/html", "text/plain;charset=utf-8", "image/png"]).as_deref(),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            pick(&["text/html", "text/uri-list"]).as_deref(),
            Some("text/uri-list")
        );
        assert_eq!(pick(&["text/html"]).as_deref(), Some("text/html"));
        assert_eq!(pick(&[]), None);
    }

    #[cfg(linux_wayland)]
    #[tokio::test(flavor = "multi_thread")]
    async fn extension_paste_toasts_when_not_injected_and_times_out_without_answer() {
        let (state, sock, _) = served("assist-toast").await;
        let _seen = fake_extension(&sock, |params| {
            (params["mime"] == "text/plain")
                .then(|| json!({"id": params["id"], "ok": true, "injected": false}))
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while state
            .popup
            .lock()
            .unwrap()
            .hub
            .as_ref()
            .unwrap()
            .subscribers(PASTE_ASSIST_TOPIC)
            .is_empty()
        {
            assert!(Instant::now() < deadline, "extension subscribes");
            std::thread::sleep(Duration::from_millis(20));
        }
        let toast = state
            .paste_via_extension(&[("text/plain".to_string(), b"hi".to_vec())])
            .expect("listens")
            .expect("pasted");
        assert_eq!(
            toast,
            json!({"pasted": true, "injected": false, "toast": super::PRESS_CTRL_V_TOAST})
        );
        let silent = state
            .paste_via_extension(&[("image/png".to_string(), b"png".to_vec())])
            .expect("listens")
            .unwrap_err();
        assert!(silent.message.contains("did not answer"), "{silent:?}");
        assert_eq!(
            state.assist_done(&json!({"id": 999_999, "ok": true})),
            json!({"ok": false}),
            "an unknown id is not a waiting paste"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn permanent_changes_push_permanents_changed() {
        let (state, sock, _) = served("permanents-changed").await;
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[PERMANENTS_CHANGED_TOPIC], json!({}))
            .expect("permanents.changed is not exclusive");
        let created = state
            .handle(
                "permanent.create",
                &json!({"group": "Work", "name": "Sig", "hotkey": "ctrl+alt+1", "body": "hi"}),
            )
            .expect("create");
        let id = created["permanent"]["id"].as_str().unwrap().to_string();
        state.handle("permanent.list", &json!({})).expect("list");
        state
            .handle("permanent.delete", &json!({"id": id}))
            .expect("delete");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..3 {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            }
        });
        for which in ["create", "delete"] {
            let method = rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| panic!("{which} pushes permanents.changed"))
                .expect("event");
            assert_eq!(method, PERMANENTS_CHANGED_TOPIC, "{which}");
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "reading the list changes nothing"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn creating_a_group_pushes_permanents_changed_once() {
        let (state, sock, _) = served("group-changed").await;
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[PERMANENTS_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        for created in [true, false] {
            let reply = state
                .handle("permanent.group_create", &json!({"name": "Work"}))
                .expect("group");
            assert_eq!(reply["created"], created);
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            }
        });
        let method = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("a new group pushes permanents.changed")
            .expect("event");
        assert_eq!(method, PERMANENTS_CHANGED_TOPIC);
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "an existing group changes nothing"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_restore_pushes_permanents_changed() {
        let (state, sock, _) = served("restore-permanents").await;
        let dir = std::env::temp_dir().join(format!(
            "cm-popup-restore-permanents-{}",
            std::process::id()
        ));
        state.profile_dir.lock().expect("profile").clone_from(&dir);
        let dest = dir.join("backup.zip");
        state
            .handle("backup.create", &json!({"dest": dest.to_string_lossy()}))
            .expect("backup");
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[PERMANENTS_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        state
            .handle("backup.restore", &json!({"src": dest.to_string_lossy()}))
            .expect("restore");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(stream.next_event().map(|(method, _)| method));
        });
        let method = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("restore pushes permanents.changed")
            .expect("event");
        assert_eq!(method, PERMANENTS_CHANGED_TOPIC);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hotkey_state_changes_push_caps_changed() {
        let (state, sock, _) = served("caps-changed").await;
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[CAPS_CHANGED_TOPIC], json!({}))
            .expect("caps.changed is not exclusive");
        state.set_hotkey_status(
            "x11",
            &super::ChordStatus::Refused("ctrl+alt+k: denied: held".into()),
        );
        state.set_hotkey_status("x11", &super::ChordStatus::Held);
        state
            .handle(
                "hotkey.conflict",
                &json!({"chord": "super+v", "cleared": true}),
            )
            .expect("hotkey.conflict");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..3 {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            }
        });
        for which in ["refused", "held", "conflict cleared"] {
            let method = rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| panic!("{which} pushes caps.changed"))
                .expect("event");
            assert_eq!(method, CAPS_CHANGED_TOPIC, "{which}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_changed_pause_state_pushes_caps_changed() {
        let (state, sock, _) = served("pause-caps-changed").await;
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[CAPS_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        // Neither leaves the pause state as it was, so only the two real
        // changes may push.
        for params in [
            json!({"skip_next": true}),
            json!({"toggle": true}),
            json!({"state": "Paused"}),
            json!({"state": "On"}),
        ] {
            state.handle("monitor.set", &params).expect("monitor.set");
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..3 {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            }
        });
        for which in ["pause", "resume"] {
            let method = rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| panic!("{which} pushes caps.changed"))
                .expect("event");
            assert_eq!(method, CAPS_CHANGED_TOPIC, "{which}");
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "only a change of the pause state pushes"
        );
    }

    /// The history is listed newest first, and a paste moves its clip up.
    #[cfg(linux_x11)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_paste_that_moves_a_clip_up_pushes_history_changed() {
        let (state, sock, _) = served("paste-history").await;
        let chord = "ctrl+alt+q";
        state.config.lock().unwrap().popup.queue_hotkey = chord.to_string();
        let payload = |text: &str| vec![("text/plain".to_string(), text.as_bytes().to_vec())];
        assert!(state.ingest_capture("test", false, &payload("older")));
        assert!(state.ingest_capture("test", false, &payload("newer")));
        let list = |state: &DaemonState| state.handle("history.list", &json!({})).expect("list");
        let older = list(&state)["clips"][1]["id"].clone();
        state
            .handle("paste.queue_start", &json!({"clips": [older]}))
            .expect("queue");
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[HISTORY_CHANGED_TOPIC], json!({}))
            .expect("subscribe");

        state.press_x11_with(
            crate::PASTE_QUEUE_ID,
            chord,
            || {
                Ok(clipmonger_platform::types::PasteTarget {
                    app: clipmonger_platform::types::AppId {
                        exe: "editor".into(),
                        title_hash: 0,
                    },
                    window_title_hash: 0,
                    handle: clipmonger_platform::types::PlatformHandle::X11Window(7),
                    captured_ms: 0,
                })
            },
            &mut || true,
            || Ok(()),
            |_| true,
            |_, _, _| Ok(()),
        );

        assert_eq!(list(&state)["clips"][0]["id"], older, "the clip moved up");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(stream.next_event().map(|(method, _)| method));
        });
        let event = rx.recv_timeout(Duration::from_secs(2));
        assert_eq!(
            event.expect("an event").expect("event"),
            HISTORY_CHANGED_TOPIC
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pin_pushes_history_changed_and_an_unknown_clip_does_not() {
        let (state, sock, _) = served("pin-history").await;
        let payload = vec![("text/plain".to_string(), b"kept".to_vec())];
        assert!(state.ingest_capture("test", false, &payload));
        let clip =
            state.handle("history.list", &json!({})).expect("list")["clips"][0]["id"].clone();
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[HISTORY_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((method, _)) = stream.next_event() {
                if tx.send(method).is_err() {
                    break;
                }
            }
        });
        let pin = |clip: serde_json::Value| {
            state
                .handle("history.pin", &json!({"clip": clip, "pinned": true}))
                .expect("pin")
        };

        pin(json!(uuid::Uuid::from_u128(1).to_string()));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        pin(clip);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).expect("an event"),
            HISTORY_CHANGED_TOPIC
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stored_capture_pushes_history_changed_once() {
        let (state, sock, _) = served("history-changed").await;
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[HISTORY_CHANGED_TOPIC], json!({}))
            .expect("history.changed is not exclusive");
        let payload = |text: &str| vec![("text/plain".to_string(), text.as_bytes().to_vec())];
        assert!(state.ingest_capture("test", false, &payload("first")));
        assert!(
            !state.ingest_capture("test", true, &payload("secret")),
            "a sensitive capture stores nothing"
        );
        assert!(state.ingest_capture("test", false, &payload("second")));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..3 {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            }
        });
        let next = || rx.recv_timeout(Duration::from_secs(2));
        assert_eq!(
            next().expect("first event").expect("event"),
            HISTORY_CHANGED_TOPIC
        );
        assert_eq!(
            next().expect("second event").expect("event"),
            HISTORY_CHANGED_TOPIC
        );
        assert!(
            next().is_err(),
            "one event per stored clip, none for the skip"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn owner_exit_subset_does_not_push_history_changed() {
        let (state, sock, _) = served("owner-exit-history-event").await;
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[HISTORY_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        let rich = vec![
            ("text/plain".into(), b"office selection".to_vec()),
            ("text/html".into(), b"<b>office selection</b>".to_vec()),
            ("text/rtf".into(), b"{\\rtf1 office selection}".to_vec()),
        ];
        assert!(state.ingest_capture("gnome", false, &rich));
        state.note_skip("app");
        state.ingest_capture(
            "gnome",
            false,
            &[(
                "text/plain;charset=utf-8".into(),
                b"office selection".to_vec(),
            )],
        );
        assert!(state.last_skip.lock().unwrap().is_none());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            }
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap(),
            HISTORY_CHANGED_TOPIC
        );
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_err(),
            "the owner-exit fallback must not announce a history change"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn owner_exit_identical_recopy_pushes_history_changed() {
        let (state, sock, _) = served("owner-exit-identical-event").await;
        let mut stream = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[HISTORY_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        let payloads = [("text/plain".into(), b"same copy".to_vec())];
        assert!(state.ingest_capture("gnome", false, &payloads));
        state.note_skip("app");
        // Model a later copy outside the clipboard bridge's merge window.
        #[cfg(linux_wayland)]
        {
            *state.merger.lock().unwrap() = clipmonger_backend_wayland::merge::Merger::new(2000);
        }
        assert!(state.ingest_capture("gnome", false, &payloads));
        assert!(state.last_skip.lock().unwrap().is_none());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..3 {
                let _ = tx.send(stream.next_event().map(|(method, _)| method));
            }
        });
        for _ in 0..2 {
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap(),
                HISTORY_CHANGED_TOPIC
            );
        }
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_err(),
            "one event per stored dedupe"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn extension_press_with_the_ui_popup_focused_pushes_toggle() {
        let (state, sock, _) = served("ext-toggle").await;
        let stream = subscribe(&sock);
        let ui_pid = std::process::id();
        state
            .handle(
                "hotkey.fired",
                &json!({"id": 1, "focused_popup_pid": ui_pid}),
            )
            .expect("hotkey.fired");
        let (stream, hide) = next_show(stream, Duration::from_secs(2)).expect("press show");
        assert!(hide.toggle, "the UI's own popup in front hides it");
        std::thread::sleep(PRESS_DEBOUNCE);
        state
            .handle(
                "hotkey.fired",
                &json!({"id": 1, "focused_popup_pid": ui_pid + 1}),
            )
            .expect("hotkey.fired");
        let (_stream, show) = next_show(stream, Duration::from_secs(2)).expect("press show");
        assert!(
            !show.toggle,
            "another process's window never hides the popup"
        );
    }

    #[test]
    fn x11_popup_toggles_without_capturing_it_and_settings_remains_target() {
        assert_eq!(super::x11_press_decision(Some(21), Some(21)), (None, true));
        assert_eq!(
            super::x11_press_decision(Some(22), Some(21)),
            (Some(22), false)
        );
        assert_eq!(super::x11_press_decision(Some(22), None), (Some(22), false));
        assert_eq!(super::x11_press_decision(None, Some(21)), (None, false));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn registered_x11_popup_toggles_through_subscriber_without_gesture() {
        let (state, sock, _) = served("x11-popup-toggle").await;
        let stream = Client::connect(&sock, TOKEN)
            .unwrap()
            .subscribe(&[SHOW_POPUP_TOPIC], json!({"popup_x11_window": 21}))
            .unwrap();
        let now = Instant::now();
        let mut draw = || Ok(321);
        assert!(state.trigger_popup_with(
            PopupSource::Press,
            now,
            |ui| super::x11_press_target_for_ui(Some(21), ui),
            &mut draw
        ));
        let (stream, toggle) = next_show(stream, Duration::from_secs(2)).unwrap();
        assert_eq!(
            (toggle.toggle, toggle.target, toggle.gesture),
            (true, None, None)
        );
        assert!(state.trigger_popup_with(
            PopupSource::Press,
            now + PRESS_DEBOUNCE,
            |ui| super::x11_press_target_for_ui(Some(22), ui),
            &mut draw
        ));
        let (_, settings) = next_show(stream, Duration::from_secs(2)).unwrap();
        assert_eq!(
            (settings.toggle, settings.target, settings.gesture),
            (false, Some(22), Some(321))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn press_activation_metadata_reaches_the_subscriber() {
        let (state, sock, _) = served("activation-metadata").await;
        let stream = subscribe(&sock);
        assert!(
            state.trigger_popup_activation(clipmonger_platform::types::HotkeyActivation {
                x11_time: Some(12345),
                activation_token: Some("token-from-compositor".into()),
            })
        );
        let (_, event) = next_show(stream, Duration::from_secs(2)).expect("show");
        assert_eq!(event.x11_time, Some(12345));
        assert_eq!(
            event.activation_token.as_deref(),
            Some("token-from-compositor")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn presses_inside_the_debounce_are_one_press() {
        let (state, sock, _) = served("debounce").await;
        let stream = subscribe(&sock);
        assert!(state.trigger_popup(PopupSource::Press));
        assert!(
            !state.trigger_popup(PopupSource::Press),
            "a second report of the same press is dropped"
        );
        let (stream, _) = next_show(stream, Duration::from_secs(2)).expect("one show");
        assert!(
            next_show(stream, Duration::from_millis(300)).is_none(),
            "and no second show follows"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cli_request_captures_the_target_but_never_toggles_or_mints() {
        let (state, sock, _) = served("cli-request").await;
        let stream = subscribe(&sock);
        let now = Instant::now();
        let mut draw = || -> Result<u64, clipmonger_core::entropy::Error> {
            panic!("a CLI request draws no gesture")
        };
        assert!(state.trigger_popup_with(
            PopupSource::CliRequest,
            now,
            |_| (Some(0x77), false),
            &mut draw
        ));
        let (stream, open) = next_show(stream, Duration::from_secs(2)).expect("cli show");
        assert_eq!(
            (open.source.as_str(), open.target, open.gesture, open.toggle),
            ("request", Some(0x77), None, false)
        );
        assert!(state.trigger_popup_with(
            PopupSource::CliRequest,
            now,
            |_| (None, true),
            &mut draw
        ));
        let (_, raise) = next_show(stream, Duration::from_secs(2)).expect("raise show");
        assert_eq!(
            (raise.target, raise.gesture, raise.toggle),
            (None, None, false),
            "the popup in front is raised, not toggled, and is no target"
        );
        assert!(state.gesture_tokens.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_popup_notes_the_window_it_was_opened_over() {
        let (state, sock, _) = served("window-noted").await;
        let _stream = subscribe(&sock);
        let mut config = clipmonger_core::Config::default();
        config.plugins.enabled = true;
        state.set_config(config);
        let desk = state.fake_windows();
        desk.lock().expect("desk").insert(7, 1);
        let mut draw = || Ok(1);
        assert!(state.trigger_popup_with(
            PopupSource::CliRequest,
            Instant::now(),
            |_| (Some(7), false),
            &mut draw
        ));
        desk.lock().expect("desk").insert(7, 2);
        assert!(!state.popup_window_kept(7), "the window of the popup");
    }

    fn window_of(target: u64) -> Option<WindowRect> {
        let x = i32::try_from(target).ok()?;
        (x != 0x99).then_some(WindowRect {
            x,
            y: 2,
            w: 3,
            h: 4,
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn program_placement_pushes_the_window_rectangle_of_the_target() {
        let (state, sock, _) = served("window-rect").await;
        state.popup.lock().unwrap().window_rect = Some(window_of);
        let mut stream = subscribe(&sock);
        let mut now = Instant::now();
        let mut token = 0;
        let mut draw = || {
            token += 1;
            Ok(token)
        };
        let rect = |x| {
            Some(WindowRect {
                x,
                y: 2,
                w: 3,
                h: 4,
            })
        };
        for (mode, source, target, toggle, expected) in [
            ("program", PopupSource::Press, Some(0x77), false, rect(0x77)),
            (
                "program",
                PopupSource::CliRequest,
                Some(0x78),
                false,
                rect(0x78),
            ),
            ("program", PopupSource::Press, Some(0x77), true, None),
            ("program", PopupSource::Request, Some(0x77), false, None),
            ("program", PopupSource::Press, None, false, None),
            // The window has no usable rectangle.
            ("program", PopupSource::Press, Some(0x99), false, None),
            ("center", PopupSource::Press, Some(0x77), false, None),
            ("cursor", PopupSource::CliRequest, Some(0x77), false, None),
        ] {
            state.config.lock().unwrap().popup.placement = mode.to_string();
            now += PRESS_DEBOUNCE;
            state.trigger_popup_with(source, now, |_| (target, toggle), &mut draw);
            let (back, event) = next_show(stream, Duration::from_secs(2)).expect("show");
            stream = back;
            assert_eq!(
                event.target_rect, expected,
                "{mode} {source:?} {target:?} {toggle}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn popup_open_captures_only_when_asked() {
        let (state, sock, _) = served("cli-param").await;
        let stream = subscribe(&sock);
        let answer = state
            .handle("popup.open", &json!({"capture_target": false}))
            .expect("popup.open");
        assert_eq!(answer, json!({"delivered": true}));
        let (_, show) = next_show(stream, Duration::from_secs(2)).expect("show");
        assert_eq!(
            (show.source.as_str(), show.target, show.gesture),
            ("request", None, None)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn popup_entropy_decisions_use_the_production_path() {
        let (state, sock, _) = served("entropy-decisions").await;
        let stream = subscribe(&sock);
        let now = Instant::now();
        let mut draws = 0;
        let mut draw = || {
            draws += 1;
            Ok(123)
        };
        assert!(state.trigger_popup_with(
            PopupSource::Request,
            now,
            |_| -> (Option<u64>, bool) { panic!("request captures no target") },
            &mut draw
        ));
        let (stream, request) = next_show(stream, Duration::from_secs(2)).expect("request");
        assert_eq!(
            (request.gesture, request.target, request.toggle),
            (None, None, false)
        );
        assert!(state.trigger_popup_with(PopupSource::Press, now, |_| (None, true), &mut draw));
        let (stream, toggle) = next_show(stream, Duration::from_secs(2)).expect("toggle");
        assert_eq!(
            (toggle.gesture, toggle.target, toggle.toggle),
            (None, None, true)
        );
        assert!(!state.trigger_popup_with(
            PopupSource::Press,
            now,
            |_| -> (Option<u64>, bool) { panic!("debounced press captures no target") },
            &mut draw
        ));
        assert_eq!(
            draws, 0,
            "requests, toggles and debounced presses draw nothing"
        );
        assert!(state.gesture_tokens.lock().unwrap().is_empty());
        let mut failures = 0;
        assert!(state.trigger_popup_with(
            PopupSource::Press,
            now + PRESS_DEBOUNCE,
            |_| (Some(0x1234), false),
            &mut || {
                failures += 1;
                Err(clipmonger_core::entropy::Error::UNSUPPORTED)
            }
        ));
        let (stream, failure) =
            next_show(stream, Duration::from_secs(2)).expect("normal popup on entropy failure");
        assert_eq!(failures, 1);
        assert_eq!(
            (failure.gesture, failure.target, failure.toggle),
            (None, Some(0x1234), false)
        );
        assert!(
            !*state.elevation_refused.lock().unwrap(),
            "transient failure never latches refusal"
        );
        assert!(state.gesture_tokens.lock().unwrap().is_empty());
        assert!(state.trigger_popup_with(
            PopupSource::Press,
            now + PRESS_DEBOUNCE * 2,
            |_| (Some(0x5678), false),
            &mut || Ok(456)
        ));
        let (_, success) = next_show(stream, Duration::from_secs(2)).expect("success popup");
        assert_eq!(
            (success.gesture, success.target, success.toggle),
            (Some(456), Some(0x5678), false)
        );
        assert!(state.consume_gesture_token(456, crate::now_ms(), Some(0x5678)));
        assert!(!state.consume_gesture_token(456, crate::now_ms(), Some(0x5678)));
    }

    /// The id and chord the hotkey owners are told to bind for `chord`.
    fn bound_id(state: &DaemonState, chord: &str) -> uuid::Uuid {
        state
            .permanent_hotkeys()
            .expect("hotkeys")
            .into_iter()
            .find(|row| row.1 == chord)
            .map(|row| row.0)
            .expect("the chord is bound")
    }

    fn set_ignore_next_chord(state: &DaemonState, chord: &str) {
        state
            .handle(
                "config.set",
                &json!({"key": "popup.ignore_next_hotkey", "value": chord}),
            )
            .expect("config.set");
    }

    /// The next copy is not stored, the one after it is.
    fn assert_ignores_one_copy(state: &DaemonState, path: &str) {
        assert_eq!(
            state.handle("status", &json!({})).unwrap()["skip_next"],
            json!(true),
            "{path}: armed"
        );
        for (text, stored) in [("skipped", false), ("kept", true)] {
            let payloads = vec![(
                "text/plain;charset=utf-8".to_string(),
                format!("{path} {text}").into_bytes(),
            )];
            assert_eq!(
                state
                    .ingest_capture_checked("x11", false, &payloads)
                    .unwrap(),
                stored,
                "{path}: {text}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ignore_next_hotkey_is_listed_for_every_hotkey_owner() {
        let (state, sock, _launches) = served("ignore-next-list").await;
        state.set_profile_dir(sock.parent().expect("profile folder"));
        assert!(
            state.permanent_hotkeys().expect("hotkeys").is_empty(),
            "off by default"
        );
        set_ignore_next_chord(&state, "ctrl+alt+n");
        let id = bound_id(&state, "ctrl+alt+n");
        let listed = state.handle("permanent.list", &json!({})).unwrap();
        assert_eq!(
            listed["extra_hotkeys"],
            json!([{"id": id.to_string(), "hotkey": "ctrl+alt+n"}])
        );
        #[cfg(linux_wayland)]
        {
            let bindings = crate::portal::plan_bindings("", &state.portal_permanents());
            assert_eq!(bindings.len(), 1);
            assert_eq!(bindings[0].label, "Clipmonger: ignore next copy");
        }
        state
            .handle(
                "config.set",
                &json!({"key": "popup.plain_paste_hotkey", "value": "ctrl+alt+v"}),
            )
            .expect("config.set");
        assert_ne!(bound_id(&state, "ctrl+alt+v"), id);
        set_ignore_next_chord(&state, "ctrl+alt+m");
        assert_eq!(bound_id(&state, "ctrl+alt+m"), id, "a changed chord");
        set_ignore_next_chord(&state, "");
        assert_eq!(state.permanent_hotkeys().expect("hotkeys").len(), 1);
    }

    #[test]
    fn a_chord_the_paste_itself_types_is_not_held_grabbed() {
        for chord in ["ctrl+v", "ctrl+shift+v", "shift+insert"] {
            assert!(super::is_paste_chord(chord), "{chord}");
        }
        for chord in [
            "ctrl+alt+v",
            "ctrl+alt+q",
            "ctrl+insert",
            "ctrl+shift+insert",
        ] {
            assert!(!super::is_paste_chord(chord), "{chord}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_change_of_the_paste_queue_is_pushed() {
        let (state, sock, _launches) = served("queue-push").await;
        state.set_profile_dir(sock.parent().expect("profile folder"));
        state
            .ingest_capture_checked(
                "x11",
                false,
                &[("text/plain;charset=utf-8".to_string(), b"queued".to_vec())],
            )
            .unwrap();
        let history = state.handle("history.list", &json!({})).unwrap();
        let clip = history["clips"][0]["id"].clone();
        let mut events = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[CAPS_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((topic, _)) = events.next_event() {
                if tx.send(topic).is_err() {
                    break;
                }
            }
        });
        for (method, params) in [
            ("paste.queue_start", json!({"clips": [clip]})),
            ("history.delete", json!({"clip": clip})),
        ] {
            state.handle(method, &params).expect(method);
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).expect(method),
                CAPS_CHANGED_TOPIC
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_ignore_next_press_only_arms_ignore_next() {
        let (state, sock, _launches) = served("ignore-next-press").await;
        state.set_profile_dir(sock.parent().expect("profile folder"));
        set_ignore_next_chord(&state, "ctrl+alt+n");
        let id = bound_id(&state, "ctrl+alt+n");
        let mut events = Client::connect(&sock, TOKEN)
            .expect("connect")
            .subscribe(&[CAPS_CHANGED_TOPIC], json!({}))
            .expect("subscribe");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((topic, _)) = events.next_event() {
                if tx.send(topic).is_err() {
                    break;
                }
            }
        });
        let mut unused = || -> bool { panic!("an ignore-next press needs no paste target") };
        let no_target: &mut dyn FnMut() -> bool = &mut unused;

        state.press_permanent(id, "ctrl+alt+b", "x11", no_target);
        assert_eq!(
            state.handle("status", &json!({})).unwrap()["skip_next"],
            json!(false),
            "a press of a chord since changed is dropped"
        );

        state.press_permanent(id, "ctrl+alt+n", "x11", no_target);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).expect("pushed"),
            CAPS_CHANGED_TOPIC,
            "an open popup hears of it at once"
        );
        assert_ignores_one_copy(&state, "native");

        let reply = state
            .handle("permanent.exec", &json!({"id": id.to_string()}))
            .expect("permanent.exec");
        assert_eq!(reply, json!({"ok": true}));
        assert_ignores_one_copy(&state, "gnome");

        #[cfg(linux_wayland)]
        {
            state.press_permanent_portal(id, "ctrl+alt+n");
            assert_ignores_one_copy(&state, "portal");
        }

        set_ignore_next_chord(&state, "");
        state
            .handle("permanent.exec", &json!({"id": id.to_string()}))
            .expect_err("switched off");
    }
}

#[cfg(test)]
mod chord_tests {
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};

    use clipmonger_platform::traits::HotkeyManager;
    use clipmonger_platform::types::{Affinity, Error, HotkeyId, Result};

    use super::{ChordStatus, PermanentChords, PopupChord, CHORD_RETRY};

    /// Chords in `taken` belong to another app; a refused change keeps the
    /// held chord, like the Windows manager.
    #[derive(Default)]
    struct Keys {
        taken: HashSet<String>,
        held: HashMap<HotkeyId, String>,
        calls: usize,
    }

    impl HotkeyManager for Keys {
        const AFFINITY: Affinity = Affinity::Worker;

        fn register(&mut self, id: HotkeyId, chord: &str) -> Result<()> {
            self.calls += 1;
            if self.taken.contains(chord) {
                return Err(Error::Denied(format!("already registered ({chord})")));
            }
            self.held.insert(id, chord.to_string());
            Ok(())
        }

        fn unregister(&mut self, id: HotkeyId) -> Result<()> {
            self.held.remove(&id);
            Ok(())
        }

        fn poll(&mut self, _timeout: Duration) -> Result<Vec<HotkeyId>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn popup_chord_follows_config_and_keeps_the_old_chord_on_refusal() {
        let mut keys = Keys::default();
        keys.taken.insert("ctrl+alt+x".to_string());
        let mut chord = PopupChord::default();
        let start = Instant::now();

        assert_eq!(
            chord.sync(&mut keys, "ctrl+alt+h", start),
            Some(ChordStatus::Held)
        );
        assert_eq!(chord.sync(&mut keys, "ctrl+alt+h", start), None);
        assert_eq!(keys.calls, 1, "an unchanged chord is not registered again");

        let refused = chord.sync(&mut keys, "ctrl+alt+x", start);
        assert!(
            matches!(&refused, Some(ChordStatus::Refused(why)) if why.starts_with("ctrl+alt+x: ")),
            "{refused:?}"
        );
        assert_eq!(keys.held[&HotkeyId(1)], "ctrl+alt+h", "the old chord stays");
        assert_eq!(chord.sync(&mut keys, "ctrl+alt+x", start), None);
        assert_eq!(keys.calls, 2, "no retry before it is due");
        let due = start + CHORD_RETRY;
        assert_eq!(chord.sync(&mut keys, "ctrl+alt+x", due), None);
        assert_eq!(
            keys.calls, 3,
            "retried once due; still refused, caps unchanged"
        );

        assert_eq!(
            chord.sync(&mut keys, "ctrl+alt+h", due),
            Some(ChordStatus::Held),
            "back to the held chord clears the refusal"
        );
        assert_eq!(keys.calls, 3, "without registering it again");

        assert!(matches!(
            chord.sync(&mut keys, "ctrl+alt+x", due),
            Some(ChordStatus::Refused(_))
        ));
        keys.taken.clear();
        let later = due + CHORD_RETRY;
        assert_eq!(
            chord.sync(&mut keys, "ctrl+alt+x", later),
            Some(ChordStatus::Held),
            "a released chord is picked up on retry"
        );
        assert_eq!(keys.held[&HotkeyId(1)], "ctrl+alt+x");
    }

    #[test]
    fn permanent_registration_conflicts_retry_and_removal() {
        let mut keys = Keys::default();
        keys.taken.insert("ctrl+alt+j".into());
        let mut chords = PermanentChords::default();
        let a = uuid::Uuid::from_u128(1);
        let b = uuid::Uuid::from_u128(2);
        let now = Instant::now();
        let desired = vec![(a, "ctrl+alt+j".to_string()), (b, "ALT+CTRL+h".to_string())];
        assert!(matches!(
            chords.sync(
                &mut keys,
                Ok(&desired),
                Some("ctrl+alt+h"),
                "ctrl+alt+h",
                now
            ),
            ChordStatus::Refused(_)
        ));
        assert!(
            chords.held.is_empty(),
            "failed and popup-conflicting chords cannot fire"
        );
        assert_eq!(keys.calls, 1);
        keys.taken.clear();
        chords.sync(
            &mut keys,
            Ok(&desired),
            Some("ctrl+alt+h"),
            "ctrl+alt+h",
            now + CHORD_RETRY,
        );
        assert_eq!(chords.held.len(), 1);
        let old = *chords.held.keys().next().unwrap();
        assert_eq!(chords.held[&old].0, a);
        assert_eq!(keys.held.len(), 1);
        assert!(matches!(
            chords.sync(
                &mut keys,
                Ok(&[]),
                Some("ctrl+alt+h"),
                "ctrl+alt+h",
                now + CHORD_RETRY
            ),
            ChordStatus::Held
        ));
        assert!(keys.held.is_empty());
        assert!(chords.held.is_empty());
        chords.sync(
            &mut keys,
            Ok(&desired[..1]),
            Some("ctrl+alt+h"),
            "ctrl+alt+h",
            now + CHORD_RETRY,
        );
        assert!(
            !chords.held.contains_key(&old),
            "retired IDs must not be reused"
        );
    }
}

#[cfg(test)]
mod press_tests {
    use super::press_decision;

    const UI_PID: u32 = 100;
    const OTHER_PID: u32 = 200;
    const POPUP: u64 = 0x1234;
    const SETTINGS: u64 = 0x5678;
    const OTHER: u64 = 0x9abc;

    fn fg(hwnd: u64) -> i64 {
        hwnd.cast_signed()
    }

    #[test]
    fn registered_popup_in_front_toggles() {
        assert_eq!(
            press_decision(Some(fg(POPUP)), Some(UI_PID), Some(UI_PID), Some(POPUP)),
            (None, true)
        );
    }

    #[test]
    fn another_ui_window_in_front_is_a_normal_press_with_that_target() {
        assert_eq!(
            press_decision(Some(fg(SETTINGS)), Some(UI_PID), Some(UI_PID), Some(POPUP)),
            (Some(SETTINGS), false)
        );
    }

    #[test]
    fn foreign_window_in_front_is_a_normal_press_with_that_target() {
        assert_eq!(
            press_decision(Some(fg(OTHER)), Some(OTHER_PID), Some(UI_PID), Some(POPUP)),
            (Some(OTHER), false)
        );
    }

    #[test]
    fn without_a_registered_popup_the_ui_process_decides() {
        assert_eq!(
            press_decision(Some(fg(SETTINGS)), Some(UI_PID), Some(UI_PID), None),
            (None, true)
        );
        assert_eq!(
            press_decision(Some(fg(OTHER)), Some(OTHER_PID), Some(UI_PID), None),
            (Some(OTHER), false)
        );
        assert_eq!(
            press_decision(Some(fg(OTHER)), None, Some(UI_PID), None),
            (Some(OTHER), false),
            "an unknown owner is not the UI"
        );
        assert_eq!(
            press_decision(Some(fg(OTHER)), None, None, None),
            (Some(OTHER), false),
            "no UI subscribed: nothing to toggle"
        );
    }

    #[test]
    fn no_foreground_window_is_a_press_without_target() {
        assert_eq!(
            press_decision(None, None, Some(UI_PID), Some(POPUP)),
            (None, false)
        );
        assert_eq!(
            press_decision(None, None, Some(UI_PID), None),
            (None, false)
        );
    }
}

#[cfg(test)]
mod hotkey_recovery_tests {
    use super::*;
    use clipmonger_platform::types::{Affinity, Error, Result};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn popup_dispatch_uses_its_own_event_metadata_in_a_batch() {
        use clipmonger_platform::types::{HotkeyActivation, HotkeyEvent};
        struct Batched;
        impl HotkeyManager for Batched {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, _: HotkeyId, _: &str) -> Result<()> {
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                unreachable!()
            }
            fn poll_events(&mut self, _: Duration) -> Result<Vec<HotkeyEvent>> {
                Ok(vec![
                    HotkeyEvent {
                        id: HotkeyId(2),
                        activation: HotkeyActivation {
                            x11_time: Some(111),
                            ..HotkeyActivation::default()
                        },
                    },
                    HotkeyEvent {
                        id: HotkeyId(1),
                        activation: HotkeyActivation {
                            x11_time: Some(222),
                            ..HotkeyActivation::default()
                        },
                    },
                ])
            }
        }
        let stop = AtomicBool::new(false);
        let mut received = None;
        run_hotkeys_with_activation(
            Some(Batched),
            &stop,
            || Ok(Batched),
            || "ctrl+alt+h".into(),
            || {},
            |_| {},
            |activation| {
                received = activation.x11_time;
                stop.store(true, Ordering::SeqCst);
            },
            |_| {},
            None,
            |_, _, _| unreachable!(),
        );
        assert_eq!(received, Some(222));
    }

    /// Fires the first permanent chord on every poll and counts the drains.
    struct Repeating(Arc<AtomicUsize>);
    impl HotkeyManager for Repeating {
        const AFFINITY: Affinity = Affinity::Worker;
        fn register(&mut self, _: HotkeyId, _: &str) -> Result<()> {
            Ok(())
        }
        fn unregister(&mut self, _: HotkeyId) -> Result<()> {
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
            Ok(vec![HotkeyId(2)])
        }
        fn discard_pending(&mut self) -> Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Owners made and drains seen over two presses of the queue chord.
    fn two_queue_presses(tag: &str, chord: &str) -> (usize, usize) {
        let (dir, state) = crate::tests::fresh_state(tag);
        state.set_profile_dir(&dir.0);
        state
            .handle(
                "config.set",
                &serde_json::json!({"key": "popup.queue_hotkey", "value": chord}),
            )
            .expect("config.set");
        let stop = AtomicBool::new(false);
        let drains = Arc::new(AtomicUsize::new(0));
        let mut owners = 1;
        let mut presses = 0;
        let mut rounds = 0;
        run_hotkeys_with_activation(
            Some(Repeating(drains.clone())),
            &stop,
            || {
                owners += 1;
                Ok(Repeating(drains.clone()))
            },
            || "ctrl+alt+h".into(),
            // Ends the loop when the chord is not bound at all.
            || {
                rounds += 1;
                if rounds == 20 {
                    stop.store(true, Ordering::SeqCst);
                }
            },
            |_| {},
            |_| unreachable!(),
            |_| {},
            Some(&state),
            |id, _, pause| {
                assert_eq!(id, crate::PASTE_QUEUE_ID);
                assert!(pause(), "delivery may proceed");
                presses += 1;
                if presses == 2 {
                    stop.store(true, Ordering::SeqCst);
                }
            },
        );
        (owners, drains.load(Ordering::SeqCst))
    }

    /// A chord that stays grabbed cannot reach the target while its clip is
    /// pasted, and what was pressed meanwhile is dropped.
    #[test]
    fn a_queue_press_keeps_its_grab_and_drops_presses_made_meanwhile() {
        assert_eq!(two_queue_presses("queue-grab", "ctrl+alt+q"), (1, 2));
        // A paste chord as the queue chord would be swallowed by its own grab.
        let (owners, _) = two_queue_presses("queue-grab-paste", "ctrl+v");
        assert!(owners > 1, "{owners}");
    }

    struct Manager {
        held: bool,
        register_fails: bool,
        poll_fails: bool,
        live: Arc<AtomicUsize>,
        registered: Arc<AtomicUsize>,
    }
    impl Drop for Manager {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::SeqCst);
        }
    }
    impl HotkeyManager for Manager {
        const AFFINITY: Affinity = Affinity::Worker;
        fn register(&mut self, id: HotkeyId, chord: &str) -> Result<()> {
            assert_eq!(id, HotkeyId(1));
            assert_eq!(chord, "ctrl+alt+h");
            if self.register_fails {
                return Err(Error::Denied("registration conflict".into()));
            }
            self.held = true;
            self.registered.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn unregister(&mut self, _: HotkeyId) -> Result<()> {
            self.held = false;
            Ok(())
        }
        fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
            assert!(
                self.held,
                "recreated manager must actually register before polling"
            );
            if self.poll_fails {
                return Err(Error::Unavailable("manager exited".into()));
            }
            Ok(vec![HotkeyId(1)])
        }
    }

    #[test]
    fn factory_registration_poll_failure_recreate_and_shutdown_use_real_loop() {
        let stop = AtomicBool::new(false);
        let live = Arc::new(AtomicUsize::new(0));
        let registered = Arc::new(AtomicUsize::new(0));
        // Factory unavailable, refused initial registration, registered but
        // dead poll owner, then a fully working replacement.
        let mut script = VecDeque::from([
            None,
            Some((true, false)),
            Some((false, true)),
            Some((false, false)),
        ]);
        let mut statuses = Vec::new();
        let mut waits = Vec::new();
        let mut presses = 0;
        run_hotkeys(
            None,
            &stop,
            || {
                assert_eq!(
                    live.load(Ordering::SeqCst),
                    0,
                    "old native owner must drop before factory"
                );
                let Some((register_fails, poll_fails)) = script.pop_front().unwrap() else {
                    return Err(Error::Unavailable("factory unavailable".into()));
                };
                live.fetch_add(1, Ordering::SeqCst);
                Ok(Manager {
                    held: false,
                    register_fails,
                    poll_fails,
                    live: Arc::clone(&live),
                    registered: Arc::clone(&registered),
                })
            },
            || "ctrl+alt+h".to_string(),
            || {},
            |s| statuses.push(s),
            || {
                presses += 1;
                stop.store(true, Ordering::Relaxed);
            },
            |d| waits.push(d.as_millis()),
            None,
            |_, _, _| {},
        );
        assert_eq!(presses, 1);
        assert_eq!(registered.load(Ordering::SeqCst), 2);
        assert_eq!(live.load(Ordering::SeqCst), 0);
        assert_eq!(waits, [100, 200, 400]);
        assert!(matches!(statuses.first(), Some(ChordStatus::Refused(_))));
        assert_eq!(statuses.last(), Some(&ChordStatus::Held));
    }

    #[test]
    fn recreation_rebinds_previous_working_chord_after_refused_change() {
        use std::cell::Cell;
        use std::sync::Mutex;
        struct FallbackManager {
            dies: bool,
            polls: usize,
            held: bool,
            registrations: Arc<Mutex<Vec<String>>>,
        }
        impl HotkeyManager for FallbackManager {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, _: HotkeyId, chord: &str) -> Result<()> {
                self.registrations.lock().unwrap().push(chord.to_string());
                if chord == "ctrl+alt+j" {
                    return Err(Error::Denied("new chord occupied".into()));
                }
                self.held = true;
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                assert!(self.held, "fallback registration lost on replacement");
                self.polls += 1;
                if self.dies {
                    if self.polls == 1 {
                        return Ok(Vec::new());
                    }
                    return Err(Error::Unavailable("manager exited".into()));
                }
                Ok(vec![HotkeyId(1)])
            }
        }
        let stop = AtomicBool::new(false);
        let registrations = Arc::new(Mutex::new(Vec::new()));
        let reads = Cell::new(0);
        let mut attempts = 0;
        run_hotkeys(
            None,
            &stop,
            || {
                attempts += 1;
                Ok(FallbackManager {
                    dies: attempts == 1,
                    polls: 0,
                    held: false,
                    registrations: Arc::clone(&registrations),
                })
            },
            || {
                reads.set(reads.get() + 1);
                if reads.get() == 1 {
                    "ctrl+alt+h".into()
                } else {
                    "ctrl+alt+j".into()
                }
            },
            || {},
            |_| {},
            || stop.store(true, Ordering::Relaxed),
            |_| {},
            None,
            |_, _, _| {},
        );
        assert_eq!(attempts, 2);
        assert_eq!(
            *registrations.lock().unwrap(),
            ["ctrl+alt+h", "ctrl+alt+j", "ctrl+alt+h", "ctrl+alt+j"]
        );
    }

    #[test]
    fn stop_during_backoff_does_not_create_replacement() {
        let stop = AtomicBool::new(false);
        let mut attempts = 0;
        let mut slices = Vec::new();
        run_hotkeys::<Manager>(
            None,
            &stop,
            || {
                attempts += 1;
                Err(Error::Unavailable("factory unavailable".into()))
            },
            || "ctrl+alt+h".into(),
            || {},
            |_| {},
            || panic!("press after stop"),
            |delay| {
                crate::capture::sleep_interruptible(&stop, delay, |slice| {
                    slices.push(slice);
                    stop.store(true, Ordering::Relaxed);
                });
            },
            None,
            |_, _, _| {},
        );
        assert_eq!(attempts, 1);
        assert_eq!(slices, [Duration::from_millis(20)]);
    }
}

#[cfg(all(test, linux_wayland))]
mod limited_echo_tests {
    use super::*;

    #[test]
    fn all_limited_assist_distinguishes_reports_without_socket() {
        for (bytes, expired, echo) in [
            (b"stored value".as_slice(), false, true),
            (b"different sized value".as_slice(), false, false),
            (b"stored value".as_slice(), true, false),
        ] {
            let (_dir, state) =
                crate::tests::fresh_state(&format!("assist-limited-{expired}-{}", bytes.len()));
            state
                .config
                .lock()
                .unwrap()
                .monitor
                .format_limits
                .insert("text".into(), 4);
            let hashes = state.assist_capture_hashes("text/plain", b"stored value", None);
            state.popup.lock().unwrap().last_assist = Some((
                hashes,
                Instant::now()
                    .checked_sub(if expired {
                        Duration::from_secs(11)
                    } else {
                        Duration::ZERO
                    })
                    .unwrap(),
            ));
            state.note_skip("private");
            let report = serde_json::json!({"event":{"offers":[{"mime":"text/plain","bytes_hint":bytes.len()}]}, "payloads":{"text/plain":crate::encode_thumbnail_png(bytes)}});
            assert_eq!(
                state.handle("capture.report", &report).unwrap()["accepted"],
                false
            );
            assert_eq!(
                state.status_reply()["last_skip"]["reason"],
                if echo { "private" } else { "format_limit" }
            );
        }
    }
}
