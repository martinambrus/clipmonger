//! What a plugin and the plugin list are shown: each reply is built field by
//! field, so that nothing else of a clip goes out with it.

use std::collections::HashMap;

use clipmonger_core::model::Clip;
use clipmonger_ipc::proto::IpcError;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::DaemonState;

const MAX_MIMES: usize = 32;
const MAX_MIME: usize = 128;
const MAX_PREVIEW: usize = 1024;
/// Escaped, this much text still fits on the line.
const MAX_TEXT: usize = 128 << 10;
const MAX_ITEMS: usize = 8;
const MAX_ITEM_ID: usize = 32;
const MAX_LABEL: usize = 60;

fn mimes(clip: &Clip) -> Vec<&str> {
    clip.formats
        .iter()
        .filter(|mime| mime.len() <= MAX_MIME)
        .take(MAX_MIMES)
        .map(String::as_str)
        .collect()
}

fn entry(clip: &Clip) -> Value {
    json!({"id": clip.id, "created_ms": clip.created_ms, "pinned": clip.pinned,
           "mimes": mimes(clip)})
}

pub(super) fn listed(clip: &Clip) -> Value {
    let mut view = entry(clip);
    // An imported preview need not be short, and fifty share a line.
    view["preview"] = clip
        .preview
        .chars()
        .take(MAX_PREVIEW)
        .collect::<String>()
        .into();
    view
}

pub(super) fn fetched(clip: &Clip, payloads: &[(String, Vec<u8>)]) -> Value {
    let mut view = entry(clip);
    if let Some(mut text) = clipmonger_core::plain_text::plain_text(payloads) {
        let mut end = text.len().min(MAX_TEXT);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end < text.len() {
            text.truncate(end);
            view["text_cut"] = true.into();
        }
        view["text"] = text.into();
    }
    view
}

/// Build an event, distinguishing a missing clip from a history or capture
/// pause so the caller can keep unavailable ids for later. Only a plugin
/// that may read clips is told their types (`with_types`).
pub(super) fn captured(
    state: &DaemonState,
    id: uuid::Uuid,
    with_types: bool,
) -> Result<Option<Value>, IpcError> {
    if state.capture_paused()? {
        return Err(IpcError::new(
            "unavailable",
            "capture delivery paused".into(),
        ));
    }
    let Some((clip, _)) = state.with_store(|store| {
        #[cfg(test)]
        state
            .plugins
            .capture_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        store
            .get_clip_text(id)
            .map_err(|e| clipmonger_ipc::proto::IpcError::new(e.code(), e.to_string()))
    })?
    else {
        return Ok(None);
    };
    Ok((!clip.removed).then(|| {
        let mut event = json!({"id": clip.id, "created_ms": clip.created_ms});
        if with_types {
            event["mimes"] = json!(mimes(&clip));
        }
        event
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Place {
    Clip,
    Tray,
}

/// A menu item that a running plugin added.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    pub(super) id: String,
    pub(super) place: Place,
    label: String,
    #[serde(default)]
    label_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contribution {
    items: Vec<Item>,
}

fn name_like(text: &str) -> bool {
    (1..=MAX_ITEM_ID).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// The items of `ui.contribute`, all of them valid or none.
pub(super) fn contributed(params: Value) -> Option<Vec<Item>> {
    let items = serde_json::from_value::<Contribution>(params).ok()?.items;
    let valid = |(at, item): (usize, &Item)| {
        name_like(&item.id)
            && !items[..at].iter().any(|other| other.id == item.id)
            && !item.label.is_empty()
            && clipmonger_core::plugin::plain(&item.label, MAX_LABEL) == item.label
            && item.label_key.as_deref().is_none_or(name_like)
    };
    (items.len() <= MAX_ITEMS && items.iter().enumerate().all(valid)).then_some(items)
}

/// The items in the language of `texts`, the plugin `id`'s own.
pub(super) fn items(id: &str, items: &[Item], texts: &HashMap<String, String>) -> Value {
    items
        .iter()
        .map(|item| {
            let translated = item
                .label_key
                .as_ref()
                .and_then(|key| texts.get(&format!("{id}.{key}")))
                .map(|text| clipmonger_core::plugin::plain(text, MAX_LABEL));
            let place = match item.place {
                Place::Clip => "clip",
                Place::Tray => "tray",
            };
            json!({"id": item.id, "place": place,
                   "label": translated.as_ref().unwrap_or(&item.label)})
        })
        .collect()
}
