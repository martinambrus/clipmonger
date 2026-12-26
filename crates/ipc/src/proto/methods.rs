//! Method Params/Result pairs for every v1 IPC method.

use clipmonger_core::model::{Clip, PermanentClip, PermanentKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Monitor target state for `monitor.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonitorState {
    On,
    PausedUntil(i64),
}

/// Empty params for `status`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusParams {}
/// Status output (shape is builder freedom; existence + roundtrip pinned).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusResult {}
/// Empty params for `caps.get`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapsGetParams {}
/// Capability matrix output (shape is builder freedom).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapsGetResult {}
/// Empty params for `caps.refresh`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapsRefreshParams {}
/// Refreshed capability matrix output (shape is builder freedom).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapsRefreshResult {}
/// Filters for `history.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_removed: Option<bool>,
}
/// Clip page for `history.list`. A clip too large for a page by itself comes
/// with a shortened `search_text` and `"search_text_cut": true` in its row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryListResult {
    #[serde(default)]
    pub clips: Vec<Clip>,
}
/// Bounded scan request; owner is a client session correlation, not authentication.
/// `byte_budget` counts search/preview/ID bytes. Metadata has separate per-step
/// bounds of 1,056 index entries and 266,240 raw bytes; oversized MIME count or
/// MIME value returns `metadata_too_large`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryCompactParams {
    #[serde(default, skip_serializing_if = "is_default_search_mode")]
    pub search_mode: clipmonger_core::search_matcher::SearchMode,
    pub owner: u64,
    pub generation: u64,
    pub query: String,
    #[serde(default)]
    pub cursor: Option<String>,
    pub byte_budget: usize,
    pub candidate_budget: usize,
    pub row_budget: usize,
    /// A new scan (no cursor) returns every pinned row first, then the rest.
    #[serde(default)]
    pub pinned_first: bool,
}
#[allow(clippy::trivially_copy_pass_by_ref)] // Serde skip predicates receive references.
fn is_default_search_mode(mode: &clipmonger_core::search_matcher::SearchMode) -> bool {
    *mode == clipmonger_core::search_matcher::SearchMode::default()
}
/// Compact page; an empty page with a cursor is progress, not completion.
#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryCompactResult {
    pub owner: u64,
    pub generation: u64,
    pub rows: Vec<clipmonger_core::store::CompactHit>,
    pub cursor: Option<String>,
    pub done: bool,
    pub bytes_read: usize,
    pub candidates: usize,
    #[serde(default = "uri_search_unknown")]
    pub uri_search_incomplete: bool,
    /// Live clips that are not pinned; on the first step of a pinned-first
    /// scan only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpinned_total: Option<u64>,
}
fn uri_search_unknown() -> bool {
    true
}
/// Cancel a session's current query cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryCompactCancelParams {
    pub owner: u64,
    pub generation: u64,
    pub query: String,
    pub cursor: String,
}
/// Cancellation correlation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCompactCancelResult {
    pub owner: u64,
    pub generation: u64,
    pub cancelled: bool,
}
/// Clip lookup for `history.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryGetParams {
    pub clip: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_text: Option<bool>,
    /// Longest `plain_text` to return, 768 KiB when not given; a longer one is
    /// reported as `plain_text_len` instead. A text lookup returns the clip
    /// with an empty `search_text`, so that the text travels once. Without
    /// `plain_text`, a too large `search_text` is shortened and marked as in
    /// [`HistoryListResult`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_text_max_bytes: Option<u64>,
}
/// Clip lookup output for `history.get`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryGetResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<Clip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_text_len: Option<u64>,
    /// The clip's title, empty when it has none; absent without a clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}
/// Soft-delete request for `history.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryDeleteParams {
    pub clip: Uuid,
}
/// Soft-delete output for `history.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryDeleteResult {
    pub deleted: bool,
}
/// Pin toggle for `history.pin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPinParams {
    pub clip: Uuid,
    pub pinned: bool,
}
/// Pin output for `history.pin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPinResult {
    pub pinned: bool,
}
/// Title and text change for `history.update`. At least one of the two.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryUpdateParams {
    pub clip: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Replaces every format of the clip with this plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The content hash the edit was made from; another one is a conflict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_hash: Option<String>,
}
/// Output of `history.update`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryUpdateResult {
    pub updated: bool,
    /// The equal clip that survived in place of the edited one.
    #[serde(default)]
    pub merged_into: Option<Uuid>,
}
/// Script input request for `history.add`; oversized input needs no upload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryAddParams {
    pub mime: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<String>,
}
/// Stored or deduplicated clip from `history.add`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryAddResult {
    pub id: Uuid,
}
/// Optional `paste.execute` params added after the first release
/// (`permanent.exec` takes `deliver` too). A service that does not know one
/// ignores it and pastes something else than asked, so `status` lists the ones
/// it takes as `paste_params` and a client checks before it sends one.
/// `clips`, a list of ids, stands in for `clip` to paste their texts joined
/// together; `history.delete` takes it too, so the same check covers both.
pub const PASTE_EXTRA_PARAMS: &[&str] = &["transform", "deliver", "clips"];
/// Paste request for `paste.execute`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasteExecuteParams {
    pub clip: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Value>,
}
/// Paste output for `paste.execute`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasteExecuteResult {
    pub strategy: String,
}
/// Reply to a `deliver: "clipboard"` request. A service that pastes by hand
/// also adds a `toast` string id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyResult {
    pub copied: bool,
    pub format: String,
}
/// Monitor change for `monitor.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorSetParams {
    pub state: MonitorState,
}
/// Monitor change output for `monitor.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorSetResult {
    pub ok: bool,
}
/// Hotkey registration for `hotkey.register`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyRegisterParams {
    pub id: u32,
    pub chord: String,
}
/// Hotkey registration output for `hotkey.register`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyRegisterResult {
    pub ok: bool,
}
/// Hotkey removal for `hotkey.unregister`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyUnregisterParams {
    pub id: u32,
}
/// Hotkey removal output for `hotkey.unregister`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyUnregisterResult {
    pub ok: bool,
}
/// Config read for `config.get`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigGetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}
/// Config read output for `config.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigGetResult {
    pub config: Value,
}
/// Config write for `config.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSetParams {
    pub key: String,
    pub value: Value,
}
/// Config write output for `config.set`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSetResult {
    pub ok: bool,
}
/// Backup request for `backup.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupCreateParams {
    pub dest: String,
}
/// Backup output for `backup.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupCreateResult {
    pub path: String,
}
/// Restore request for `backup.restore`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRestoreParams {
    pub src: String,
}
/// Restore output for `backup.restore`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRestoreResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autostart_warning: Option<AutostartWarning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_warning: Option<RestoreConfigWarning>,
}
/// The archive's settings were skipped while the rest of the profile was restored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreConfigWarning {
    pub code: RestoreConfigWarningCode,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreConfigWarningCode {
    Unreadable,
}
/// The saved setting could not be applied after restoring the profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartWarning {
    pub code: AutostartWarningCode,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutostartWarningCode {
    /// Applying may have partially changed the OS state.
    ApplyFailed,
    Unavailable,
    Portable,
}
/// Log tail request for `logs.tail`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogsTailParams {
    pub lines: u64,
}
/// Log tail output for `logs.tail`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogsTailResult {
    #[serde(default)]
    pub lines: Vec<String>,
}
/// Empty params for `daemon.stop`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStopParams {}
/// Stop output for `daemon.stop`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStopResult {
    pub ok: bool,
}
/// Topic subscription for `events.subscribe`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsSubscribeParams {
    #[serde(default)]
    pub topics: Vec<String>,
}
/// Subscription output for `events.subscribe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsSubscribeResult {
    pub ok: bool,
}
/// Event topic the daemon pushes to the UI to show its popup.
pub const SHOW_POPUP_TOPIC: &str = "ui.show_popup";
/// Event topic the daemon pushes when its config was replaced; subscribers
/// (the GNOME extension) re-read it with `config.get`.
pub const CONFIG_CHANGED_TOPIC: &str = "config.changed";
/// Event topic the daemon pushes after it stored a captured clip; an open
/// popup lists the history again.
pub const HISTORY_CHANGED_TOPIC: &str = "history.changed";
/// Event topic the daemon pushes when the popup-hotkey state changed
/// (refused, held again, conflict set or cleared); the UI reads the status
/// and caps again.
pub const CAPS_CHANGED_TOPIC: &str = "caps.changed";
/// Event topic the daemon pushes to the GNOME extension to paste a clip on
/// GNOME Wayland: `{id, mime, data_b64, inject}`, or for a clip too large
/// for one frame `{id, mime, size, chunks, inject}`, whose bytes the
/// extension pulls with `paste.assist_chunk {id, seq}` (`{data_b64}`); the
/// extension answers with `paste.assist_done {id, ok, injected, error?}`.
pub const PASTE_ASSIST_TOPIC: &str = "paste.assist";
/// Event topic the daemon pushes to the GNOME extension when a removed clip
/// may still be on the clipboard: `{id, token}` empties it, with `mime` and
/// `data_b64` puts that there instead, in both cases only while it holds what
/// `token` names. The extension answers `clipboard.clear_done {id, result,
/// token?}`, `result` being `done`, `changed` or `failed`.
pub const CLIPBOARD_CLEAR_TOPIC: &str = "clipboard.clear_if";
/// Event topic the daemon pushes after permanent clips or groups changed;
/// the GNOME extension re-reads them to bind per-clip hotkeys on Wayland.
pub const PERMANENTS_CHANGED_TOPIC: &str = "permanents.changed";
/// Event topic the daemon pushes as a macro starts and ends:
/// `{state, code, message, name}`, `state` being `running`, `done`, `failed`
/// or `stopped`.
pub const MACRO_STATE_TOPIC: &str = "macro.state";
/// Event topic the daemon pushes to the UI before a macro starts a program
/// the user has not approved: `{id, name, command, shell, input, output}`,
/// answered with `macro.confirm_answer {id, run}`.
pub const MACRO_CONFIRM_TOPIC: &str = "macro.confirm";
/// Event topic the daemon pushes to the UI when a macro asks for a window:
/// `{window, tab?, search?, clip?, stay_open?}`. The search text may hold
/// clipboard content.
pub const UI_OPEN_TOPIC: &str = "ui.open";
/// Event topic the daemon pushes to the UI when capture or saving keeps
/// failing: `{kind: "capture"|"store"}`.
pub const UI_NOTICE_TOPIC: &str = "ui.notice";
/// A window's rectangle in the desktop's own coordinates: physical pixels on
/// Windows and X11, points on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The plugins or their states changed.
pub const PLUGINS_CHANGED_TOPIC: &str = "plugins.changed";
/// A question whether to enable a plugin, for the UI only.
pub const PLUGIN_CONFIRM_TOPIC: &str = "plugin.confirm";
/// Payload of the daemon→UI `ui.show_popup` event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowPopupEvent {
    /// `hotkey` for a key press, `request` for `popup.open`.
    pub source: String,
    /// The press came while the popup was in front: hide it instead.
    #[serde(default)]
    pub toggle: bool,
    /// Paste target captured at the press (Windows HWND, X11 window id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<u64>,
    /// Single-use gesture token minted for the press.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gesture: Option<u64>,
    /// X11 server time of the press, for focus requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x11_time: Option<u32>,
    /// Wayland xdg-activation token for the press when provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_token: Option<String>,
    /// Permanent group to open the popup on: the one last used with the
    /// program in front.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Where the target window is, when the popup is to open over it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rect: Option<WindowRect>,
    /// Where the popup is to open, in physical screen pixels: the point the
    /// right button was held at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<(i32, i32)>,
}
/// Empty params for `popup.open` (no gesture, no target).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupOpenParams {}
/// Output for `popup.open`: whether a running UI got the request (otherwise
/// it waits for the UI the daemon starts).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupOpenResult {
    pub delivered: bool,
}
/// Capture relay for `capture.report`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureReportParams {
    pub event: Value,
    /// Stable identity of one logical report, retained across reconnects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_key: Option<String>,
}
/// Capture relay output for `capture.report`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureReportResult {
    pub accepted: bool,
}
/// Hotkey fire notice for `hotkey.fired`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyFiredParams {
    pub id: u32,
    /// Process of the focused window titled like the popup (GNOME): the
    /// daemon hides the popup when it is the UI's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_popup_pid: Option<u32>,
}
/// Hotkey fire output for `hotkey.fired`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyFiredResult {
    pub ok: bool,
}
/// Hotkey conflict notice for `hotkey.conflict`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyConflictParams {
    pub chord: String,
    #[serde(default)]
    pub reason: String,
    /// `chord` registered after an earlier conflict: drop the conflict note.
    #[serde(default)]
    pub cleared: bool,
}
/// Hotkey conflict output for `hotkey.conflict`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyConflictResult {
    pub ok: bool,
}
/// Empty params for `ping`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingParams {}
/// Heartbeat output for `ping`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingResult {
    pub pong: bool,
}
/// One upload frame for `blob.put`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPutParams {
    pub clip: Uuid,
    pub mime: String,
    pub seq: u64,
    pub data_b64: String,
    pub eof: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}
/// Upload frame output for `blob.put`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPutResult {
    pub ok: bool,
}
/// Permanent-clip exec for `permanent.exec`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentExecParams {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver: Option<String>,
}
/// Permanent-clip exec output for `permanent.exec`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentExecResult {
    pub ok: bool,
}
/// List filter for `permanent.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}
/// Permanent page for `permanent.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentListResult {
    #[serde(default)]
    pub permanents: Vec<PermanentClip>,
}
/// Create request for `permanent.create` (id/rev are server-owned).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentCreateParams {
    pub group: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    pub body: String,
    /// Paste or macro; a paste clip when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PermanentKind>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub run_in_shell: bool,
    /// The macro's script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js: Option<String>,
    /// Allow the script to run on this computer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub js_on: bool,
}
/// Create output for `permanent.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentCreateResult {
    pub permanent: PermanentClip,
}
/// Update request for `permanent.update` (full edited clip).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentUpdateParams {
    pub permanent: PermanentClip,
}
/// Update output for `permanent.update`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentUpdateResult {
    pub updated: bool,
}
/// Delete request for `permanent.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentDeleteParams {
    pub id: Uuid,
}
/// Delete output for `permanent.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentDeleteResult {
    pub deleted: bool,
}
/// Empty params for `permanent.groups`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupsParams {}
/// One group row for `permanent.groups`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupInfo {
    pub name: String,
    pub system: bool,
    pub count: u64,
}
/// Groups output for `permanent.groups`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupsResult {
    #[serde(default)]
    pub groups: Vec<PermanentGroupInfo>,
}
/// One step up or down within its group, for `permanent.move`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentMoveParams {
    pub id: Uuid,
    pub up: bool,
}
/// One step up or down among the groups, for `permanent.group_move`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupMoveParams {
    pub name: String,
    pub up: bool,
}
/// Output of both moves; `false` when there was nowhere to go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentMoveResult {
    pub moved: bool,
}
/// Group create for `permanent.group_create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupCreateParams {
    pub name: String,
    /// The group is for hotkeys only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system: bool,
}
/// Group create output for `permanent.group_create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupCreateResult {
    pub created: bool,
}
/// Group delete for `permanent.group_delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupDeleteParams {
    pub name: String,
}
/// Group delete output for `permanent.group_delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentGroupDeleteResult {
    pub deleted: bool,
}
/// Empty params for `history.purge_removed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPurgeRemovedParams {}
/// Purge output for `history.purge_removed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPurgeRemovedResult {
    pub purged: u64,
}
/// Params for `history.thumbnail`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryThumbnailParams {
    pub clip: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
}
/// One thumbnail result for `history.thumbnail`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryThumbnail {
    pub clip: Uuid,
    pub content_hash: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub png_base64: String,
}
/// Output for `history.thumbnail`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryThumbnailResult {
    #[serde(default)]
    pub thumbnail: Option<HistoryThumbnail>,
}

/// Pushed when the history was locked or unlocked: ask `encryption.status`.
pub const ENCRYPTION_CHANGED_TOPIC: &str = "encryption.changed";
