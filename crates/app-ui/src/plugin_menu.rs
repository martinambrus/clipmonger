//! The entries that plugins add to the clip menu and the tray menu.

use clipmonger_ipc::proto::IpcError;
use uuid::Uuid;

use crate::plugin_panel::{line, Panel, Plugin, LABEL_CHARS};
use crate::strings;
use crate::tray_logic::{escape_mnemonic, TrayAction};

/// Most plugin entries in one menu.
pub const MENU_ITEMS: usize = 8;
/// Longest plugin name in an entry: less than in Settings, a menu is narrow.
const NAME_CHARS: usize = 32;
/// Start of a tray item's menu id; `<plugin>:<item>` follows.
const PREFIX: &str = "plugin:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub plugin: String,
    pub item: String,
    /// Safe to draw; not yet escaped for a menu toolkit.
    pub label: String,
}

/// An entry chosen in the menu of the history clip `clip`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub plugin: String,
    pub item: String,
    pub clip: Uuid,
}

/// "{plugin}: {label}", each part cut on its own so that neither can push
/// the other out.
#[must_use]
pub fn label(name: &str, label: &str) -> String {
    let label = line(label, LABEL_CHARS);
    // The name goes in last, so nothing in either is taken for a placeholder.
    strings::text("plugin.menu_entry")
        .split("{plugin}")
        .map(|part| part.replace("{label}", &label))
        .collect::<Vec<_>>()
        .join(&line(name, NAME_CHARS))
}

/// The entries of the menu at `place`: `clip` or `tray`.
#[must_use]
pub fn entries(panel: &Panel, place: &str) -> Vec<Entry> {
    panel
        .plugins
        .iter()
        .flat_map(|plugin| {
            plugin
                .items
                .iter()
                .filter(|item| item.place == place)
                .map(|item| Entry {
                    plugin: plugin.id.clone(),
                    item: item.id.clone(),
                    label: label(&plugin.name, &item.label),
                })
        })
        .take(MENU_ITEMS)
        .collect()
}

/// Menu id and label of each entry, for a toolkit that reads `marker` as the
/// sign of a mnemonic.
#[must_use]
pub fn native_entries(entries: &[Entry], marker: char) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|entry| {
            (
                format!("{PREFIX}{}:{}", entry.plugin, entry.item),
                escape_mnemonic(&entry.label, marker),
            )
        })
        .collect()
}

/// The action of a menu id that [`native_entries`] made.
#[must_use]
pub fn menu_action(id: &str) -> Option<TrayAction> {
    let (plugin, item) = id.strip_prefix(PREFIX)?.split_once(':')?;
    (!plugin.is_empty() && !item.is_empty()).then(|| TrayAction::PluginInvoke {
        plugin: plugin.to_string(),
        item: item.to_string(),
    })
}

/// What the user is told when the service refuses a chosen entry.
#[must_use]
pub fn failure(panel: &Panel, plugin: &str, error: &IpcError) -> String {
    let id = match error.code.as_str() {
        "unavailable" => "plugin.invoke_unavailable",
        "changed" => "plugin.invoke_changed",
        "busy" => "plugin.invoke_busy",
        "not_found" => "plugin.invoke_not_found",
        _ => "plugin.invoke_failed",
    };
    let name = panel
        .plugins
        .iter()
        .find(|known| known.id == plugin)
        .map_or_else(|| line(plugin, NAME_CHARS), Plugin::shown_name);
    strings::text(id).replace("{name}", &name)
}
