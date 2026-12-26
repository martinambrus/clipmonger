//! Daemon pushes for the UI (seg-02 §9): a dedicated connection subscribed
//! to `ui.show_popup` and the change topics, reconnecting with backoff while
//! the daemon is away and restarting a daemon that crashed.

use std::sync::mpsc::Sender;
use std::sync::Arc;

use clipmonger_ipc::client::Client;
use clipmonger_ipc::proto::methods::{
    ShowPopupEvent, CAPS_CHANGED_TOPIC, CONFIG_CHANGED_TOPIC, ENCRYPTION_CHANGED_TOPIC,
    HISTORY_CHANGED_TOPIC, MACRO_CONFIRM_TOPIC, MACRO_STATE_TOPIC, PERMANENTS_CHANGED_TOPIC,
    PLUGINS_CHANGED_TOPIC, PLUGIN_CONFIRM_TOPIC, SHOW_POPUP_TOPIC, UI_NOTICE_TOPIC, UI_OPEN_TOPIC,
};
use serde_json::Value;

use crate::ipc_bridge::UiEvent;
use crate::lifecycle::next_backoff;

/// Wakes the shell after an event was queued (egui repaint, Win32 message).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Topics the listener subscribes to. A daemon that answers `unknown_topic`
/// is asked for fewer of them, by the steps of [`OLDER`].
const TOPICS: &[&str] = &[
    SHOW_POPUP_TOPIC,
    HISTORY_CHANGED_TOPIC,
    CAPS_CHANGED_TOPIC,
    PERMANENTS_CHANGED_TOPIC,
    CONFIG_CHANGED_TOPIC,
    MACRO_CONFIRM_TOPIC,
    MACRO_STATE_TOPIC,
    UI_OPEN_TOPIC,
    UI_NOTICE_TOPIC,
    PLUGINS_CHANGED_TOPIC,
    PLUGIN_CONFIRM_TOPIC,
    ENCRYPTION_CHANGED_TOPIC,
];
/// How many of [`TOPICS`] a daemon without plugins knows.
const BEFORE_PLUGINS: usize = 9;
/// How many of [`TOPICS`] older daemons know: without encryption, without
/// plugins, without failure notices, without macros, without the change topics.
const OLDER: [usize; 5] = [11, BEFORE_PLUGINS, 8, 5, 1];

/// The shell event for one pushed frame, if the UI handles that topic.
#[must_use]
pub fn push_event(topic: &str, params: Value) -> Option<UiEvent> {
    match topic {
        SHOW_POPUP_TOPIC => serde_json::from_value::<ShowPopupEvent>(params)
            .ok()
            .map(UiEvent::ShowPopup),
        HISTORY_CHANGED_TOPIC => Some(
            // Deleted clips are only taken out of the lists: listing again
            // would lose the open set and the selection.
            params
                .get("deleted")
                .and_then(|ids| serde_json::from_value(ids.clone()).ok())
                .map_or(UiEvent::HistoryChanged, UiEvent::DeletedMany),
        ),
        CAPS_CHANGED_TOPIC => Some(UiEvent::CapsChanged),
        PERMANENTS_CHANGED_TOPIC => Some(UiEvent::PermanentsChanged),
        CONFIG_CHANGED_TOPIC => Some(UiEvent::ConfigChanged),
        MACRO_CONFIRM_TOPIC => Some(UiEvent::MacroConfirm(params)),
        MACRO_STATE_TOPIC => Some(UiEvent::MacroState(params)),
        UI_OPEN_TOPIC => Some(UiEvent::UiOpen(params)),
        ENCRYPTION_CHANGED_TOPIC => Some(UiEvent::EncryptionChanged),
        UI_NOTICE_TOPIC => match params.get("kind")?.as_str()? {
            "capture" => Some(UiEvent::Notice("notice.capture")),
            "store" => Some(UiEvent::Notice("notice.store")),
            _ => None,
        },
        PLUGINS_CHANGED_TOPIC => Some(UiEvent::PluginsChanged),
        PLUGIN_CONFIRM_TOPIC => Some(UiEvent::PluginConfirm(params)),
        _ => None,
    }
}

/// Listen for pushes on a thread of its own. `connect` opens a fresh daemon
/// connection; `restart` runs each time no daemon answers (it decides whether
/// to start one); `extra` travels with the subscription (the popup window).
/// Ends when the shell is gone or another instance owns the popup.
pub fn spawn_listener(
    connect: impl Fn() -> Option<Client> + Send + 'static,
    restart: impl Fn() + Send + 'static,
    extra: Value,
    events: Sender<UiEvent>,
    wake: Wake,
) {
    std::thread::spawn(move || {
        let mut attempt = 0_u32;
        let mut topics = TOPICS;
        loop {
            let Some(client) = connect() else {
                restart();
                std::thread::sleep(next_backoff(attempt));
                attempt = attempt.saturating_add(1);
                continue;
            };
            match client.subscribe(topics, extra.clone()) {
                Ok(mut stream) => {
                    attempt = 0;
                    // Changes made while nothing listened were not pushed.
                    // The configuration file may have been edited while the
                    // daemon was away.
                    if topics.len() > 1 {
                        let plugins =
                            (topics.len() > BEFORE_PLUGINS).then_some(UiEvent::PluginsChanged);
                        for event in [UiEvent::PermanentsChanged, UiEvent::ConfigChanged]
                            .into_iter()
                            .chain(plugins)
                        {
                            if events.send(event).is_err() {
                                return;
                            }
                            wake();
                        }
                    }
                    while let Ok((topic, params)) = stream.next_event() {
                        if let Some(event) = push_event(&topic, params) {
                            if events.send(event).is_err() {
                                return;
                            }
                            wake();
                        }
                    }
                    if events.send(UiEvent::Disconnected).is_err() {
                        return;
                    }
                    wake();
                }
                Err(e) if e.code == "already_subscribed" => {
                    let _ = events.send(UiEvent::AnotherInstance);
                    wake();
                    return;
                }
                Err(e) if e.code == "unknown_topic" && topics.len() > 1 => {
                    let known = OLDER.into_iter().find(|known| *known < topics.len());
                    topics = &TOPICS[..known.unwrap_or(1)];
                    continue;
                }
                Err(_) => {}
            }
            std::thread::sleep(next_backoff(attempt));
            attempt = attempt.saturating_add(1);
        }
    });
}
