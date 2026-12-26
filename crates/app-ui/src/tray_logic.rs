//! Tray state logic over the platform tray controller.

use std::collections::HashSet;

use clipmonger_core::model::{PermanentClip, PermanentKind};
use clipmonger_ipc::proto::methods::PermanentGroupInfo;
use clipmonger_platform::traits::TrayController;
use clipmonger_platform::types::{TrayEvent, TrayState};
use uuid::Uuid;

use crate::config_model::ExtensionUpdate;
use crate::macro_text::{name_prefix, visible_name};
use crate::permanents::needs_clip;
use crate::strings;

/// Local tray presentation state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrayUiState {
    /// Monitoring running, link healthy.
    #[default]
    Normal,
    /// Monitoring paused by the user.
    Paused,
    /// Daemon needs user attention.
    Attention,
}

/// The icon of one state at every generated size, as `(edge, straight RGBA)`
/// (`scripts/make-icons.py`), smallest first.
macro_rules! tray_icon_sizes {
    ($state:literal) => {
        [
            tray_icon_sizes!(@one $state, 16, "16"),
            tray_icon_sizes!(@one $state, 20, "20"),
            tray_icon_sizes!(@one $state, 22, "22"),
            tray_icon_sizes!(@one $state, 24, "24"),
            tray_icon_sizes!(@one $state, 32, "32"),
            tray_icon_sizes!(@one $state, 48, "48"),
        ]
    };
    (@one $state:literal, $edge:literal, $name:literal) => {
        (
            $edge,
            include_bytes!(concat!("../../../assets/icons/tray/", $state, "-", $name, ".rgba")).as_slice(),
        )
    };
}

/// Square RGBA tray images of one state as `(edge, bytes)`.
pub type TrayIconSizes = [(u32, &'static [u8]); 6];

const NORMAL_ICONS: TrayIconSizes = tray_icon_sizes!("normal");
const PAUSED_ICONS: TrayIconSizes = tray_icon_sizes!("paused");
const DEGRADED_ICONS: TrayIconSizes = tray_icon_sizes!("degraded");

/// The state the tray icon shows for `inputs`: a problem wins over paused.
#[must_use]
pub fn icon_state(inputs: &TrayInputs) -> TrayUiState {
    if !inputs.attached || inputs.degraded {
        TrayUiState::Attention
    } else if inputs.paused {
        TrayUiState::Paused
    } else {
        TrayUiState::Normal
    }
}

/// Every generated size of the tray icon for `state`.
#[must_use]
pub fn icon_sizes(state: TrayUiState) -> &'static TrayIconSizes {
    match state {
        TrayUiState::Normal => &NORMAL_ICONS,
        TrayUiState::Paused => &PAUSED_ICONS,
        TrayUiState::Attention => &DEGRADED_ICONS,
    }
}

/// The smallest tray image of `state` at least `wanted` pixels wide, or the
/// largest one, as `(edge, straight RGBA)`.
#[must_use]
pub fn icon_rgba(state: TrayUiState, wanted: u32) -> (u32, &'static [u8]) {
    let sizes = icon_sizes(state);
    sizes
        .iter()
        .find(|(edge, _)| *edge >= wanted)
        .copied()
        .unwrap_or(sizes[sizes.len() - 1])
}

/// Action the shell must run for one tray event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    /// Open the popup.
    OpenPopup,
    /// Left click on the tray icon: hide the popup when it is open, else open it.
    Toggle,
    /// Native button-down: toggle using the press time for the focus-loss guard.
    ToggleAt(std::time::Instant),
    /// Flip the monitoring-paused flag.
    TogglePause,
    /// Pause monitoring for one hour.
    PauseFor1h,
    /// Do not store the next copy.
    SkipNextCopy,
    /// Open the settings window.
    OpenConfig,
    /// Show the About view.
    About,
    /// Copy one permanent clip to the clipboard; the tray has no paste target.
    CopyPermanent(uuid::Uuid),
    /// Run one macro.
    RunPermanent(uuid::Uuid),
    /// Stop the running macro.
    StopMacro,
    /// Choose a plugin's tray entry.
    PluginInvoke { plugin: String, item: String },
    /// Empty the paste queue.
    CancelQueue,
    /// Lock the encrypted history.
    LockNow,
    /// Stop the daemon and exit.
    Quit,
}

/// One tray menu entry: a labelled item or a separator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuEntry {
    /// Item carrying a strings-module id.
    Item(&'static str),
    /// Visual separator.
    Separator,
}

impl Default for TrayInputs {
    fn default() -> Self {
        Self {
            paused: false,
            degraded: false,
            attached: true,
            queued: 0,
            extension_update: None,
            macro_running: false,
            lockable: false,
        }
    }
}

/// Menu entries for the current inputs (seg-09 S7 sole definition).
#[must_use]
pub fn menu_entries(inputs: &TrayInputs) -> Vec<MenuEntry> {
    let pause = if inputs.paused {
        "tray.resume"
    } else {
        "tray.pause"
    };
    let mut entries = vec![
        MenuEntry::Item("tray.show"),
        MenuEntry::Separator,
        MenuEntry::Item(pause),
        MenuEntry::Item("tray.pause_1h"),
        MenuEntry::Item("tray.skip_next"),
        MenuEntry::Separator,
        MenuEntry::Item("tray.config"),
        MenuEntry::Separator,
        MenuEntry::Item("tray.about"),
        MenuEntry::Item("tray.quit"),
    ];
    if inputs.queued > 0 {
        let after = entries
            .iter()
            .position(|entry| *entry == MenuEntry::Item("tray.skip_next"))
            .map_or(entries.len(), |at| at + 1);
        entries.insert(after, MenuEntry::Item("tray.cancel_queue"));
    }
    if inputs.lockable {
        let before = entries
            .iter()
            .position(|entry| *entry == MenuEntry::Item("tray.config"))
            .unwrap_or(entries.len());
        entries.insert(before, MenuEntry::Item("tray.lock"));
    }
    if inputs.macro_running {
        entries.insert(1, MenuEntry::Item("tray.stop_macro"));
    }
    if let Some(update) = inputs.extension_update {
        let after = entries
            .iter()
            .position(|entry| *entry == MenuEntry::Item("tray.config"))
            .map_or(entries.len(), |at| at + 1);
        entries.insert(after, MenuEntry::Item(update.text_id()));
    }
    entries
}

/// The label of one menu entry; the queue's carries its count, as not every
/// tray has a tooltip.
#[must_use]
pub fn entry_label(id: &str, inputs: &TrayInputs) -> String {
    if matches!(id, "tray.cancel_queue" | "popup.queue_left") {
        strings::counted(id, inputs.queued)
    } else {
        strings::text(id).to_string()
    }
}

/// Whether `label` is the queue's cancel entry, in whichever plural form.
fn is_cancel_queue(label: &str) -> bool {
    // A form may leave the number out, so small counts are tried as well.
    label
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|digits| digits.parse().ok())
        .chain(0..=101)
        .any(|count: usize| strings::counted("tray.cancel_queue", count) == label)
}

/// What the tooltip says besides the program's name: paused, the queue, and an
/// old GNOME extension.
#[must_use]
pub fn status_tip(inputs: &TrayInputs) -> String {
    let paused = inputs
        .paused
        .then(|| strings::text("tray.paused_tip").to_string());
    let queued = (inputs.queued > 0).then(|| entry_label("popup.queue_left", inputs));
    let update = inputs
        .extension_update
        .map(|update| strings::text(update.text_id()).to_string());
    [paused, queued, update]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether the tooltip must be written again; `relabel` says that the language
/// has changed.
#[must_use]
pub fn tip_changed(shown: &TrayInputs, now: &TrayInputs, relabel: bool) -> bool {
    now.paused != shown.paused
        || now.queued != shown.queued
        || now.extension_update != shown.extension_update
        || relabel
}

/// Most groups the "Permanent clips" submenu lists.
pub const MENU_GROUPS: usize = 20;
/// Most clips it lists per group.
pub const MENU_CLIPS: usize = 20;
/// Longest group or clip label, in characters.
pub const MENU_LABEL_CHARS: usize = 48;
/// Start of a clip item's menu id; the clip's own id follows.
pub const CLIP_MENU_PREFIX: &str = "permanent:";
/// The same for a macro, which is run and not copied.
pub const MACRO_MENU_PREFIX: &str = "macro:";

/// What the "Permanent clips" submenu lists; no submenu when `groups` is empty.
/// Labels are not yet escaped for a menu toolkit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermanentsMenu {
    /// Groups with at least one clip, in store order.
    pub groups: Vec<PermanentsGroup>,
    /// Groups left out for length.
    pub more: usize,
    /// Which of the listed clips are macros.
    pub macros: HashSet<Uuid>,
    /// What the "Plugins" submenu lists; no submenu when empty.
    pub plugins: Vec<crate::plugin_menu::Entry>,
}

/// One group submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermanentsGroup {
    /// Group name.
    pub label: String,
    /// Clip ids and names.
    pub clips: Vec<(Uuid, String)>,
    /// Clips left out for length.
    pub more: usize,
}

impl PermanentsMenu {
    /// Menu id of one listed clip.
    #[must_use]
    pub fn clip_menu_id(&self, id: Uuid) -> String {
        let prefix = if self.macros.contains(&id) {
            MACRO_MENU_PREFIX
        } else {
            CLIP_MENU_PREFIX
        };
        format!("{prefix}{id}")
    }
}

/// Whether the tray, which has no clicked clip, can use `clip`.
fn in_tray<S: std::hash::BuildHasher>(
    clip: &PermanentClip,
    omitted_need_clip: &HashSet<Uuid, S>,
) -> bool {
    match clip.kind {
        PermanentKind::Paste => true,
        PermanentKind::Macro => !needs_clip(clip, omitted_need_clip),
        PermanentKind::System => false,
    }
}

/// The submenu for the loaded permanents: what the popup's groups show, less
/// the empty groups and the clips the tray cannot use.
#[must_use]
pub fn permanents_menu<S: std::hash::BuildHasher>(
    groups: &[PermanentGroupInfo],
    clips: &[PermanentClip],
    omitted_need_clip: &HashSet<Uuid, S>,
) -> PermanentsMenu {
    let mut menu = PermanentsMenu::default();
    for group in groups.iter().filter(|group| !group.system) {
        let mut members = clips
            .iter()
            .filter(|clip| clip.group == group.name && in_tray(clip, omitted_need_clip))
            .peekable();
        if members.peek().is_none() {
            continue;
        }
        if menu.groups.len() == MENU_GROUPS {
            menu.more += 1;
            continue;
        }
        let shown = members
            .by_ref()
            .take(MENU_CLIPS)
            .map(|clip| {
                if clip.kind == PermanentKind::Macro {
                    menu.macros.insert(clip.id);
                }
                (clip.id, menu_label(&clip.name))
            })
            .collect();
        menu.groups.push(PermanentsGroup {
            label: menu_label(&group.name),
            clips: shown,
            more: members.count(),
        });
    }
    menu
}

/// `name` on one line, cut to [`MENU_LABEL_CHARS`].
fn menu_label(name: &str) -> String {
    let folded: String = name
        .replace("\r\n", " ")
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    // Written out before the cut, which is then made on what is shown.
    let line = visible_name(&folded);
    if line.chars().count() <= MENU_LABEL_CHARS {
        return line;
    }
    let mut cut = name_prefix(&line, MENU_LABEL_CHARS - 1).to_string();
    cut.push('…');
    cut
}

/// The disabled line that stands for `count` left-out entries.
#[must_use]
pub fn more_label(count: usize) -> String {
    strings::counted("tray.more", count)
}

/// `label` with the toolkit's mnemonic `marker` doubled, so it shows as typed.
#[must_use]
pub fn escape_mnemonic(label: &str, marker: char) -> String {
    label.replace(marker, &String::from_iter([marker, marker]))
}

/// Every extension entry the menu can carry.
fn extension_updates() -> impl Iterator<Item = ExtensionUpdate> {
    [ExtensionUpdate::Login, ExtensionUpdate::Install].into_iter()
}

/// Shell action of one menu id; `None` for anything that is not clickable.
#[must_use]
pub fn menu_id_action(id: &str) -> Option<TrayAction> {
    if let Some(clip) = id.strip_prefix(CLIP_MENU_PREFIX) {
        return Uuid::parse_str(clip).ok().map(TrayAction::CopyPermanent);
    }
    if let Some(clip) = id.strip_prefix(MACRO_MENU_PREFIX) {
        return Uuid::parse_str(clip).ok().map(TrayAction::RunPermanent);
    }
    if let Some(action) = crate::plugin_menu::menu_action(id) {
        return Some(action);
    }
    Some(match id {
        "tray.show" => TrayAction::OpenPopup,
        "tray.pause" | "tray.resume" => TrayAction::TogglePause,
        "tray.pause_1h" => TrayAction::PauseFor1h,
        "tray.skip_next" => TrayAction::SkipNextCopy,
        "tray.cancel_queue" => TrayAction::CancelQueue,
        "tray.lock" => TrayAction::LockNow,
        "tray.stop_macro" => TrayAction::StopMacro,
        "tray.config" => TrayAction::OpenConfig,
        id if extension_updates().any(|update| update.text_id() == id) => TrayAction::OpenConfig,
        "tray.about" => TrayAction::About,
        "tray.quit" => TrayAction::Quit,
        _ => return None,
    })
}

/// Inputs driving one tray sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Independent facts about the tray.
pub struct TrayInputs {
    /// Monitoring paused flag.
    pub paused: bool,
    /// Caps degraded flag.
    pub degraded: bool,
    /// Daemon link up flag.
    pub attached: bool,
    /// Clips waiting in the paste queue.
    pub queued: usize,
    /// The GNOME extension still runs an old version.
    pub extension_update: Option<ExtensionUpdate>,
    /// A macro runs and can be stopped.
    pub macro_running: bool,
    /// The history is encrypted and unlocked.
    pub lockable: bool,
}

/// Menu labels for the current inputs, all from the string catalog.
#[must_use]
pub fn menu_model(inputs: &TrayInputs) -> Vec<String> {
    menu_entries(inputs)
        .iter()
        .filter_map(|entry| match entry {
            MenuEntry::Item(id) => Some(entry_label(id, inputs)),
            MenuEntry::Separator => None,
        })
        .collect()
}

/// Pure tray mapping driven by tests and the shell.
#[derive(Debug, Default)]
pub struct TrayLogic {
    ui: TrayUiState,
}

impl TrayLogic {
    /// Build tray logic starting in the normal state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Read the presentation state.
    #[must_use]
    pub fn state(&self) -> TrayUiState {
        self.ui
    }

    /// Push state, tooltip and menu into the controller.
    pub fn sync<T: TrayController>(&mut self, tray: &mut T, inputs: &TrayInputs) {
        self.ui = if !inputs.attached || inputs.degraded {
            TrayUiState::Attention
        } else if inputs.paused {
            TrayUiState::Paused
        } else {
            TrayUiState::Normal
        };
        tray.set_state(match self.ui {
            TrayUiState::Normal => TrayState::Idle,
            TrayUiState::Paused => TrayState::Paused,
            TrayUiState::Attention => TrayState::Attention,
        });
        tray.set_tooltip(if inputs.paused {
            strings::text("tray.paused_tip")
        } else {
            strings::text("tray.show")
        });
        tray.set_menu(&menu_model(inputs));
    }

    /// Drain controller events into shell actions.
    pub fn on_events<T: TrayController>(&mut self, tray: &mut T) -> Vec<TrayAction> {
        tray.poll_events()
            .iter()
            .map(|event| match event {
                TrayEvent::Activated => TrayAction::OpenPopup,
                TrayEvent::MenuItem(label) => {
                    if label == strings::text("tray.show") {
                        TrayAction::OpenPopup
                    } else if label == strings::text("tray.pause")
                        || label == strings::text("tray.resume")
                    {
                        TrayAction::TogglePause
                    } else if label == strings::text("tray.pause_1h") {
                        TrayAction::PauseFor1h
                    } else if label == strings::text("tray.skip_next") {
                        TrayAction::SkipNextCopy
                    } else if label == strings::text("tray.stop_macro") {
                        TrayAction::StopMacro
                    } else if is_cancel_queue(label) {
                        TrayAction::CancelQueue
                    } else if label == strings::text("tray.config")
                        || extension_updates()
                            .any(|update| label == strings::text(update.text_id()))
                    {
                        TrayAction::OpenConfig
                    } else if label == strings::text("tray.about") {
                        TrayAction::About
                    } else {
                        TrayAction::Quit
                    }
                }
            })
            .collect()
    }
}

/// Left-button events delivered by the native tray.
#[derive(Debug, Clone, Copy)]
pub enum LeftButtonEvent {
    /// Button pressed.
    Down,
    /// Button released.
    Up,
    /// The second press of a double-click.
    DoubleClick,
}

/// Translate one native left-button event at an injected monotonic time.
#[must_use]
pub fn left_button_action(event: LeftButtonEvent, at: std::time::Instant) -> Option<TrayAction> {
    // Windows delivers Down, Up, DoubleClick, Up for a double-click.
    // Act on the first press only; releases cannot undo a focus-loss hide.
    matches!(event, LeftButtonEvent::Down).then_some(TrayAction::ToggleAt(at))
}

#[cfg(test)]
mod tip_tests {
    use super::*;

    #[test]
    fn pausing_or_resuming_alone_changes_the_tooltip() {
        let watching = TrayInputs {
            paused: false,
            degraded: false,
            attached: true,
            queued: 0,
            extension_update: None,
            macro_running: false,
            lockable: false,
        };
        let paused = TrayInputs {
            paused: true,
            ..watching
        };
        assert!(tip_changed(&watching, &paused, false));
        assert!(tip_changed(&paused, &watching, false));
        assert!(!tip_changed(&paused, &paused, false));
        assert!(tip_changed(&paused, &paused, true));
    }
}
