//! The clipboard bar's model: what it shows and when it reads it again.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use clipmonger_core::store::CompactHit;
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;
use uuid::Uuid;

use crate::bar_layout::{clamp_items, clamp_opacity, Edge};
use crate::config_model::ConfigDoc;
use crate::ipc_bridge::{is_transport_error, UiCmd};
use crate::popup::CompactRow;

/// How long a message stays inside the bar.
pub const MESSAGE_FOR: Duration = Duration::from_secs(4);

/// A Wayland session: no program may dock a window there or keep it on top.
#[must_use]
pub fn wayland_session() -> bool {
    cfg!(target_os = "linux")
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
}

/// The `[bar]` settings, clamped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub items: usize,
    pub edge: Edge,
    pub monitor: String,
    pub opacity: u8,
}

impl Settings {
    #[must_use]
    pub fn from_doc(doc: &ConfigDoc) -> Self {
        let number = |key, default| doc.get(key).and_then(Value::as_u64).unwrap_or(default);
        let text = |key| doc.get(key).and_then(Value::as_str).unwrap_or_default();
        Self {
            enabled: doc.get("bar.enabled").and_then(Value::as_bool) == Some(true),
            items: clamp_items(number("bar.items", 5)),
            edge: Edge::parse(text("bar.edge")),
            monitor: text("bar.monitor").to_string(),
            opacity: clamp_opacity(number("bar.opacity", 100)),
        }
    }
}

/// What the runner needs to keep the window right. Compared as a whole: any
/// difference makes it apply and repaint.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    /// Chips wanted.
    pub chips: usize,
    pub edge: Edge,
    pub monitor: String,
    pub opacity: u8,
    pub font_scale: f32,
    /// Kept out of screen capture.
    pub protect: bool,
    pub paused: bool,
    /// The width in points the buttons' words need.
    pub button: f32,
    /// Counts changes of the content.
    pub revision: u64,
}

/// What the bar shows.
#[derive(Debug, Default)]
// Separate facts about the service and the read, not a state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct Bar {
    /// False where a window cannot be docked (Wayland).
    available: bool,
    settings: Settings,
    rows: Vec<CompactRow>,
    /// Rows have been read since the bar was turned on or the service lost.
    loaded: bool,
    reachable: bool,
    pending: bool,
    wanted: bool,
    owner: u64,
    generation: u64,
    /// Deleted while a read was out: its reply may still name them.
    deleted: HashSet<Uuid>,
    message: Option<(String, Instant)>,
    revision: u64,
}

impl Bar {
    #[must_use]
    pub fn new(available: bool) -> Self {
        Self {
            available,
            reachable: true,
            owner: clipmonger_core::entropy::random_u64().unwrap_or(1),
            ..Self::default()
        }
    }

    /// Turned on in the settings, where that can be done.
    #[must_use]
    pub fn on(&self) -> bool {
        self.available && self.settings.enabled
    }

    /// Whether the window is to be seen.
    #[must_use]
    pub fn shown(&self) -> bool {
        self.on() && self.reachable && self.loaded
    }

    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    #[must_use]
    pub fn rows(&self) -> &[CompactRow] {
        &self.rows
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(text, _)| text.as_str())
    }

    #[must_use]
    pub fn message_until(&self) -> Option<Instant> {
        self.message.as_ref().map(|(_, until)| *until)
    }

    /// Apply the settings of a configuration reply.
    pub fn configure(&mut self, settings: Settings) {
        self.settings = settings;
        self.revision += 1;
        if !self.on() {
            self.clear();
            self.wanted = false;
            self.message = None;
        }
        // A reply from the service: it is there.
        self.reachable = true;
        self.refresh();
    }

    /// The history may have changed.
    pub fn refresh(&mut self) {
        self.wanted = self.on();
    }

    /// The read to send now, one at a time.
    pub fn command(&mut self) -> Option<UiCmd> {
        if !self.wanted || self.pending {
            return None;
        }
        self.wanted = false;
        self.pending = true;
        self.deleted.clear();
        self.generation += 1;
        Some(UiCmd::BarRows {
            owner: self.owner,
            generation: self.generation,
            items: self.settings.items,
        })
    }

    /// The reply to [`Self::command`].
    pub fn answered(&mut self, outcome: Result<Value, IpcError>) {
        self.pending = false;
        if !self.on() {
            return;
        }
        let body = match outcome {
            Ok(body) => body,
            Err(error) => {
                if is_transport_error(&error) {
                    self.offline();
                }
                return;
            }
        };
        let rows: Vec<CompactRow> = body["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| serde_json::from_value::<CompactHit>(row.clone()).ok())
            .filter_map(|hit| CompactRow::try_from(hit).ok())
            .filter(|row| !self.deleted.contains(&row.id))
            .take(self.settings.items)
            .collect();
        self.reachable = true;
        if !self.loaded || self.rows != rows {
            self.rows = rows;
            self.loaded = true;
            self.revision += 1;
        }
    }

    /// Clips were deleted: they go at once.
    pub fn forget(&mut self, ids: &[Uuid]) {
        if !self.on() {
            return;
        }
        self.rows.retain(|row| !ids.contains(&row.id));
        if self.pending {
            self.deleted.extend(ids);
        }
        self.revision += 1;
        self.refresh();
    }

    /// The service is unreachable: nothing of it stays on the screen.
    pub fn offline(&mut self) {
        self.reachable = false;
        self.message = None;
        self.clear();
    }

    /// The service answered again.
    pub fn online(&mut self) {
        if !self.reachable {
            self.reachable = true;
            self.refresh();
        }
    }

    /// The history was locked: no row of it stays, nor an error about one.
    pub fn forget_all(&mut self) {
        self.message = None;
        self.deleted.clear();
        self.clear();
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.loaded = false;
        self.revision += 1;
    }

    pub fn fail(&mut self, message: String, now: Instant) {
        self.message = Some((message, now + MESSAGE_FOR));
        self.revision += 1;
    }

    pub fn expire(&mut self, now: Instant) {
        if self.message_until().is_some_and(|until| now >= until) {
            self.message = None;
            self.revision += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn settings(items: usize) -> Settings {
        Settings {
            enabled: true,
            items,
            edge: Edge::Bottom,
            monitor: String::new(),
            opacity: 100,
        }
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn reply(ids: &[u128]) -> Value {
        let rows: Vec<Value> = ids
            .iter()
            .map(|n| {
                json!({"id": id(*n).to_string(), "pinned": false, "last_used_ms": 1,
                    "preview": format!("clip {n}"), "preview_truncated": false,
                    "kind": "text", "thumbnail_hash": null})
            })
            .collect();
        json!({ "rows": rows })
    }

    fn shown(bar: &Bar) -> Vec<Uuid> {
        bar.rows().iter().map(|row| row.id).collect()
    }

    fn loaded(ids: &[u128]) -> Bar {
        let mut bar = Bar::new(true);
        bar.configure(settings(3));
        assert!(bar.command().is_some(), "turning it on reads");
        bar.answered(Ok(reply(ids)));
        bar
    }

    #[test]
    fn settings_are_read_and_clamped() {
        let doc = ConfigDoc::from_snapshot(&json!({"config": {"bar": {"enabled": true,
            "items": 99, "edge": "sideways", "monitor": "DP-1", "opacity": 1}}}));
        assert_eq!(
            Settings::from_doc(&doc),
            Settings {
                enabled: true,
                items: 20,
                edge: Edge::Bottom,
                monitor: "DP-1".into(),
                opacity: 30,
            }
        );
    }

    #[test]
    fn off_or_unavailable_sends_nothing_and_shows_nothing() {
        for (available, enabled) in [(true, false), (false, true)] {
            let mut bar = Bar::new(available);
            bar.configure(Settings {
                enabled,
                ..settings(5)
            });
            bar.refresh();
            bar.online();
            assert!(bar.command().is_none(), "{available} {enabled}");
            assert!(!bar.shown());
        }
        // Turning it off drops what it held.
        let mut bar = loaded(&[1]);
        assert!(bar.shown());
        bar.configure(Settings::default());
        assert!(!bar.shown());
        assert_eq!(bar.rows(), []);
    }

    #[test]
    fn a_change_during_a_read_reads_again_after_it() {
        let mut bar = loaded(&[1]);
        bar.refresh();
        assert!(bar.command().is_some());
        bar.refresh();
        assert!(bar.command().is_none(), "one read at a time");
        bar.answered(Ok(reply(&[1])));
        assert!(bar.command().is_some());
    }

    #[test]
    fn deleted_clips_go_at_once_and_a_reply_on_its_way_does_not_bring_them_back() {
        let mut bar = loaded(&[1, 2]);
        bar.refresh();
        let _ = bar.command();
        bar.forget(&[id(1)]);
        assert_eq!(shown(&bar), [id(2)]);
        bar.answered(Ok(reply(&[1, 2])));
        assert_eq!(shown(&bar), [id(2)]);
        assert!(bar.command().is_some());
    }

    #[test]
    fn an_unreachable_service_clears_and_hides_until_it_answers() {
        let mut bar = loaded(&[1]);
        bar.offline();
        assert!(!bar.shown());
        assert_eq!(bar.rows(), []);
        bar.online();
        assert!(bar.command().is_some());
        bar.answered(Ok(reply(&[1])));
        assert!(bar.shown());
        bar.refresh();
        let _ = bar.command();
        bar.answered(Err(IpcError::new("connection_closed", "gone".into())));
        assert!(!bar.shown(), "a lost connection hides it too");
    }

    #[test]
    fn a_titled_clip_is_labelled_by_its_title() {
        let mut bar = Bar::new(true);
        bar.configure(settings(1));
        let _ = bar.command();
        let mut body = reply(&[1]);
        body["rows"][0]["title"] = json!("Office address");
        bar.answered(Ok(body));
        let labels: Vec<String> = bar
            .rows()
            .iter()
            .map(|row| row.display_label(80, 1).0)
            .collect();
        assert_eq!(labels, ["Office address"]);
    }

    #[test]
    fn a_message_goes_away_after_a_few_seconds() {
        let mut bar = loaded(&[1]);
        let now = Instant::now();
        bar.fail("no".into(), now);
        bar.expire(now + MESSAGE_FOR / 2);
        assert_eq!(bar.message(), Some("no"));
        bar.expire(now + MESSAGE_FOR);
        assert_eq!(bar.message(), None);
    }
}
