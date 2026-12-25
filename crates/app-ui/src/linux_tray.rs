//! Linux tray menu model and ksni service.

use super::plugin_menu::{native_entries, Entry};
#[cfg(target_os = "linux")]
use super::push::Wake;
use super::strings;
use super::tray_logic::{
    entry_label, escape_mnemonic, icon_sizes, icon_state, menu_entries, menu_id_action, more_label,
    MenuEntry, PermanentsMenu, TrayAction, TrayInputs,
};
#[cfg(target_os = "linux")]
use clipmonger_core::i18n;

/// One clickable Linux tray menu item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxMenuItem {
    /// strings-module id.
    pub id: &'static str,
    /// Resolved label.
    pub label: String,
    /// Shell action on click.
    pub action: TrayAction,
}

/// One Linux tray menu row derived from `menu_entries`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxMenuRow {
    /// Clickable item.
    Item(LinuxMenuItem),
    /// Visual separator.
    Separator,
    /// The permanent clips, or one of their groups; the label is escaped.
    Submenu {
        /// Label.
        label: String,
        /// Rows inside.
        rows: Vec<LinuxMenuRow>,
    },
    /// One permanent clip or plugin entry; the label is escaped.
    Clip {
        /// Label.
        label: String,
        /// Shell action on click.
        action: TrayAction,
    },
    /// A disabled line.
    Note(String),
}

/// Map `menu_entries` output to Linux tray rows with resolved labels.
#[must_use]
pub fn linux_menu(inputs: &TrayInputs) -> Vec<LinuxMenuRow> {
    menu_entries(inputs)
        .into_iter()
        .map(|entry| match entry {
            MenuEntry::Separator => LinuxMenuRow::Separator,
            MenuEntry::Item(id) => LinuxMenuRow::Item(LinuxMenuItem {
                id,
                label: entry_label(id, inputs),
                action: action_for_id(id),
            }),
        })
        .collect()
}

/// [`linux_menu`] with the "Permanent clips" and "Plugins" submenus after
/// "Show popup".
#[must_use]
pub fn linux_menu_with(inputs: &TrayInputs, permanents: &PermanentsMenu) -> Vec<LinuxMenuRow> {
    let mut rows = linux_menu(inputs);
    let after_show = rows
        .iter()
        .position(|row| matches!(row, LinuxMenuRow::Item(item) if item.id == "tray.show"))
        .map_or(0, |at| at + 1);
    if !permanents.plugins.is_empty() {
        rows.insert(after_show, plugins_submenu(&permanents.plugins));
    }
    if permanents.groups.is_empty() {
        return rows;
    }
    let mut groups: Vec<LinuxMenuRow> = permanents
        .groups
        .iter()
        .map(|group| {
            let mut clips: Vec<LinuxMenuRow> = group
                .clips
                .iter()
                .map(|(id, label)| LinuxMenuRow::Clip {
                    label: escape_mnemonic(label, '_'),
                    action: if permanents.macros.contains(id) {
                        TrayAction::RunPermanent(*id)
                    } else {
                        TrayAction::CopyPermanent(*id)
                    },
                })
                .collect();
            if group.more > 0 {
                clips.push(LinuxMenuRow::Note(more_label(group.more)));
            }
            LinuxMenuRow::Submenu {
                label: escape_mnemonic(&group.label, '_'),
                rows: clips,
            }
        })
        .collect();
    if permanents.more > 0 {
        groups.push(LinuxMenuRow::Note(more_label(permanents.more)));
    }
    rows.insert(
        after_show,
        LinuxMenuRow::Submenu {
            label: strings::text("tray.permanents").to_string(),
            rows: groups,
        },
    );
    rows
}

fn plugins_submenu(entries: &[Entry]) -> LinuxMenuRow {
    let rows = entries
        .iter()
        .zip(native_entries(entries, '_'))
        .map(|(entry, (_, label))| LinuxMenuRow::Clip {
            label,
            action: TrayAction::PluginInvoke {
                plugin: entry.plugin.clone(),
                item: entry.item.clone(),
            },
        })
        .collect();
    LinuxMenuRow::Submenu {
        label: strings::text("tray.plugins").to_string(),
        rows,
    }
}

/// Shell action for one menu string id of [`menu_entries`].
#[must_use]
pub fn action_for_id(id: &str) -> TrayAction {
    menu_id_action(id).unwrap_or(TrayAction::Quit)
}

/// The tray icon for `inputs` at every size, as `(edge, ARGB32 bytes)`, so the
/// panel can pick the one that fits.
#[must_use]
pub fn icon_pixmaps(inputs: &TrayInputs) -> Vec<(i32, Vec<u8>)> {
    icon_sizes(icon_state(inputs))
        .iter()
        .map(|(edge, rgba)| {
            let argb = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|[red, green, blue, alpha]| [*alpha, *red, *green, *blue])
                .collect();
            (i32::try_from(*edge).unwrap_or(i32::MAX), argb)
        })
        .collect()
}

/// ksni tray carrying a snapshot of the inputs at creation.
#[cfg(target_os = "linux")]
struct KsniTray {
    tx: std::sync::mpsc::Sender<TrayAction>,
    inputs: TrayInputs,
    permanents: PermanentsMenu,
    wake: Wake,
}

#[cfg(target_os = "linux")]
impl ksni::Tray for KsniTray {
    fn id(&self) -> String {
        "clipmonger".to_string()
    }

    fn title(&self) -> String {
        strings::text("tray.tooltip").to_string()
    }

    /// No tray host yet (or it went away): log it and keep waiting, so
    /// the icon appears once a panel or bar starts.
    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        eprintln!("tray: no tray host yet ({reason:?}); waiting for one");
        let _ = clipmonger_core::runtime_log::global_emit(
            clipmonger_core::runtime_log::Role::Ui,
            clipmonger_core::runtime_log::Severity::Warn,
            "tray.unavailable",
            &[("class", "tray_waiting"), ("origin", "linux")],
        );
        true
    }

    fn status(&self) -> ksni::Status {
        if !self.inputs.attached || self.inputs.degraded {
            ksni::Status::NeedsAttention
        } else {
            ksni::Status::Active
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        icon_pixmaps(&self.inputs)
            .into_iter()
            .map(|(edge, data)| ksni::Icon {
                width: edge,
                height: edge,
                data,
            })
            .collect()
    }

    /// Panels that honour `NeedsAttention` draw this one instead.
    fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon_pixmap()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: strings::text("tray.tooltip").to_string(),
            description: super::tray_logic::status_tip(&self.inputs),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayAction::Toggle);
        (self.wake)();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        self.items(linux_menu_with(&self.inputs, &self.permanents))
    }
}

#[cfg(target_os = "linux")]
impl KsniTray {
    fn items(&self, rows: Vec<LinuxMenuRow>) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{StandardItem, SubMenu};
        rows.into_iter()
            .map(|row| match row {
                LinuxMenuRow::Separator => ksni::MenuItem::Separator,
                LinuxMenuRow::Item(item) => self.clickable(item.label, item.action),
                LinuxMenuRow::Clip { label, action } => self.clickable(label, action),
                LinuxMenuRow::Submenu { label, rows } => ksni::MenuItem::SubMenu(SubMenu {
                    label,
                    submenu: self.items(rows),
                    ..Default::default()
                }),
                LinuxMenuRow::Note(label) => ksni::MenuItem::Standard(StandardItem {
                    label,
                    enabled: false,
                    ..Default::default()
                }),
            })
            .collect()
    }

    fn clickable(&self, label: String, action: TrayAction) -> ksni::MenuItem<Self> {
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        ksni::MenuItem::Standard(ksni::menu::StandardItem {
            label,
            activate: Box::new(move |_tray: &mut KsniTray| {
                let _ = tx.send(action.clone());
                wake();
            }),
            ..Default::default()
        })
    }
}

#[cfg(target_os = "linux")]
type KsniHandle = ksni::blocking::Handle<KsniTray>;

/// Linux tray service handle: clicks arrive on the channel.
#[cfg(target_os = "linux")]
pub struct LinuxTray {
    rx: std::sync::mpsc::Receiver<TrayAction>,
    ready: std::sync::mpsc::Receiver<Option<KsniHandle>>,
    handle: Option<KsniHandle>,
    degraded_reported: bool,
    /// Inputs the tray shows, and the latest the app reported.
    shown: TrayInputs,
    wanted: TrayInputs,
    /// The language generation of the labels the tray shows.
    language: u64,
    /// The latest permanents, and whether the tray has yet to get them.
    permanents: PermanentsMenu,
    permanents_pending: bool,
}

#[cfg(target_os = "linux")]
impl LinuxTray {
    /// Spawn the ksni service on a dedicated thread; never blocks the caller.
    /// `wake` runs after every queued click, so that a host asleep in its event
    /// loop calls [`LinuxTray::poll`].
    #[must_use]
    pub fn spawn(inputs: &TrayInputs, wake: Wake) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let (ready_tx, ready) = std::sync::mpsc::channel();
        let snapshot = *inputs;
        // Read first: a change while the service starts is then applied.
        let language = i18n::generation();
        std::thread::spawn(move || {
            use ksni::blocking::TrayMethods as _;
            let tray = KsniTray {
                tx,
                inputs: snapshot,
                permanents: PermanentsMenu::default(),
                wake,
            };
            // A tray host (waybar, a panel) may start after us at login:
            // keep the item and register once a watcher appears.
            let _ = ready_tx.send(tray.assume_sni_available(true).spawn().ok());
        });
        Self {
            rx,
            ready,
            handle: None,
            degraded_reported: false,
            shown: snapshot,
            wanted: snapshot,
            language,
            permanents: PermanentsMenu::default(),
            permanents_pending: false,
        }
    }

    /// Show `inputs` (pause/resume label, paused tint, tooltip) and the
    /// permanent clips; applied once the service is up, and only when they
    /// changed.
    pub fn show(&mut self, inputs: TrayInputs, permanents: &PermanentsMenu) {
        self.wanted = inputs;
        if *permanents != self.permanents {
            self.permanents.clone_from(permanents);
            self.permanents_pending = true;
        }
        self.apply();
    }

    /// Whether the tray has yet to be given what it should show.
    #[must_use]
    pub fn is_stale(&self) -> bool {
        self.wanted != self.shown || self.permanents_pending || i18n::generation() != self.language
    }

    fn apply(&mut self) {
        if !self.is_stale() {
            return;
        }
        if let Some(handle) = &self.handle {
            let wanted = self.wanted;
            let permanents = &self.permanents;
            let language = i18n::generation();
            let updated = handle.update(|tray| {
                tray.inputs = wanted;
                tray.permanents.clone_from(permanents);
            });
            if updated.is_some() {
                self.shown = wanted;
                self.language = language;
                self.permanents_pending = false;
            }
        }
    }

    /// Settle creation and drain clicked actions.
    pub fn poll(&mut self) -> Vec<TrayAction> {
        if self.handle.is_none() && !self.degraded_reported {
            match self.ready.try_recv() {
                Ok(Some(handle)) => {
                    self.handle = Some(handle);
                    self.apply();
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.degraded_reported = true;
                    eprintln!(
                        "tray unavailable on Linux in this build: degraded, window still opens"
                    );
                    let _ = clipmonger_core::runtime_log::global_emit(
                        clipmonger_core::runtime_log::Role::Ui,
                        clipmonger_core::runtime_log::Severity::Warn,
                        "tray.unavailable",
                        &[("class", "tray_unavailable"), ("origin", "linux")],
                    );
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut out = Vec::new();
        while let Ok(action) = self.rx.try_recv() {
            out.push(action);
        }
        out
    }
}
