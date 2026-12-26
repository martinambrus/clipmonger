//! Dedicated IPC thread owning the blocking client transport.

use std::sync::mpsc;
use std::thread;

use clipmonger_core::model::PermanentClip;
use clipmonger_core::store::MAX_EDIT_TEXT_BYTES;
use clipmonger_ipc::proto::methods::{
    HistoryCompactCancelParams, HistoryCompactParams, PermanentCreateParams,
};
use clipmonger_ipc::proto::IpcError;
use serde_json::Value;
use uuid::Uuid;

use crate::push::Wake;
use crate::secret::Secret;
use crate::{plugin_panel, reset_panel, transfer_panel};

/// Blocking IPC call used by the bridge thread.
pub trait Transport: Send {
    /// Call one IPC method and wait for its reply.
    ///
    /// # Errors
    ///
    /// Returns the daemon wire error when the call fails.
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError>;
}

/// QR byte capacity at error correction level L, also used without the GUI.
pub const QR_MAX_BYTES: usize = 2953;

/// Local correlation captured with a compact request, including values that
/// cannot be recovered from an error reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactRequest {
    pub params: HistoryCompactParams,
    pub page: u64,
    pub request: u64,
    pub restore_epoch: u64,
}

/// Command sent from the shell to the bridge thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCmd {
    /// Fetch daemon status.
    Status,
    /// Fetch one history page.
    ListHistory,
    /// Scan one bounded chunk of compact history.
    CompactHistory(CompactRequest),
    /// Release a compact history cursor.
    CancelCompactHistory(HistoryCompactCancelParams),
    /// Fetch the newest full clip independently of the filtered view.
    CompactCurrent(u64),
    /// Delete one clip.
    DeleteClip(Uuid),
    /// Delete these clips in one call.
    DeleteClips(Vec<Uuid>),
    /// Queue these clips, to be pasted one per press of the queue hotkey.
    QueueStart(Vec<Uuid>),
    /// Empty the paste queue.
    QueueCancel,
    /// Empty the clipboard of a copy that was refused as private.
    ClearRefused,
    /// Pin or unpin one clip.
    PinClip(Uuid, bool),
    /// Paste one clip picked in the popup: into the target window (HWND
    /// value captured when the hotkey opened the popup) when known, else
    /// into the foreground window; the pick time (unix ms) lets the daemon
    /// refuse a request that would land late; the gesture minted with that
    /// press lets it paste into an admin window.
    PasteClipTo(Uuid, Option<u64>, i64, Option<u64>),
    /// Paste the texts of these clips joined, with the same target, deadline
    /// and gesture as a normal pick.
    PasteClipsTo(Vec<Uuid>, Option<u64>, i64, Option<u64>),
    /// A text-only paste action, with the same target and deadline as a normal pick.
    PasteClipAs(
        Uuid,
        Option<u64>,
        i64,
        Option<u64>,
        clipmonger_core::text_transform::TextTransform,
    ),
    /// Stop the daemon.
    Stop,
    /// Fetch the full config document.
    ConfigGet,
    /// Refresh following a restore.
    ConfigGetAfterRestore,
    /// Apply one config key.
    ConfigSet(String, Value),
    /// Fetch capabilities.
    CapsGet,
    /// Toggle monitoring pause.
    MonitorToggle,
    /// Arm "ignore next copy".
    SkipNextCopy,
    /// Fetch one clip payload.
    HistoryGet(Uuid),
    /// Fetch full plain text for a QR menu, with a request generation.
    QrText(Uuid, u64),
    /// Fetch one clip for the editor, with the editor's generation.
    EditLoad(Uuid, u64),
    /// Save the editor's changes; `None` leaves that part as it is.
    EditSave {
        tag: u64,
        clip: Uuid,
        title: Option<String>,
        text: Option<String>,
        expected_hash: String,
    },
    /// Purge removed clips.
    PurgeRemoved,
    /// Delete every clip that is not pinned.
    ClearHistory,
    /// Fetch all permanents.
    ListPermanents,
    /// Create one permanent.
    PermCreate(PermanentCreateParams),
    /// Copy a history clip into a permanent group: clip, group, name.
    PermFromClip(Uuid, String, String),
    /// Update one permanent.
    PermUpdate(PermanentClip),
    /// Delete one permanent.
    PermDelete(Uuid),
    /// Fetch permanent groups.
    PermGroups,
    /// Create one permanent group.
    PermGroupCreate(String),
    /// Create a group whose clips never show in the popup.
    PermGroupCreateHidden(String),
    /// Move one permanent up (`true`) or down within its group.
    PermMove(Uuid, bool),
    /// Move one group up (`true`) or down.
    PermGroupMove(String, bool),
    /// What a macro would do; nothing is done. The number matches the reply.
    MacroTest {
        tag: u64,
        body: String,
        js: Option<String>,
        run_in_shell: bool,
    },
    /// Delete one permanent group.
    PermGroupDelete(String),
    /// Execute one permanent: id, target window, pick time, gesture.
    ExecPermanent(Uuid, Option<u64>, i64, Option<u64>),
    /// Run a macro on a history clip: macro, clip, then as `ExecPermanent`.
    ExecOnClip(Uuid, Uuid, Option<u64>, i64, Option<u64>),
    /// Run one macro from the tray menu, into whatever is in front.
    RunPermanent(Uuid),
    /// Answer the question whether a macro may start a program.
    MacroAnswer(String, bool),
    /// Stop the running macro.
    MacroStop,
    /// Put one permanent on the clipboard without pasting it (the tray menu).
    CopyPermanent(Uuid),
    /// Fetch database diagnostics; `true` also runs the integrity check.
    DbInfo(bool),
    /// Compact the database.
    DbCompact,
    /// Create a backup ZIP at the given dest path.
    BackupCreate(String),
    /// Restore a backup ZIP over the profile.
    BackupRestore(String),
    /// Fetch the last N audit log lines (compat).
    LogsTail(u64),
    /// Fetch the last N log lines with explicit source.
    LogsTailSource {
        lines: u64,
        source: String,
    },
    /// Export or import, from the Databases tab.
    Transfer(transfer_panel::Request),
    /// List or do a reset of settings.
    ConfigReset(reset_panel::Request),
    /// The clipboard bar: read the newest `items` compact rows.
    BarRows {
        owner: u64,
        generation: u64,
        items: usize,
    },
    /// The clipboard bar: paste into whatever is in front (clip, pick time).
    BarPaste(Uuid, i64),
    /// The clipboard bar: show the popup for the window in front.
    BarOpen,
    /// Set recording paused or not, whatever it is now.
    MonitorSet(bool),
    Plugin(plugin_panel::Request),
    /// Whether the history is encrypted or locked, and why.
    EncryptionStatus,
    /// Unlock the history with what was typed.
    EncryptionUnlock(Secret),
    /// "Lock now".
    EncryptionLock,
    /// What turning encryption on would work with.
    EncryptionPlan,
    /// Turn encryption on with this passphrase, deleting these damaged copies.
    EncryptionEnable(Secret, Vec<String>),
    /// Turn encryption off.
    EncryptionDisable(Secret),
    /// Change the passphrase: the old one, the new one.
    EncryptionPassphrase(Secret, Secret),
    /// Whether the system keychain unlocks the history.
    EncryptionKeychain(bool),
    /// Restore an encrypted backup with its passphrase.
    BackupRestoreEncrypted(String, Secret),
}

/// Event delivered from the bridge thread to the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEvent {
    /// Status reply body.
    Status(Value),
    /// History-list reply body.
    History(Value),
    /// Compact reply or error correlated with its original request.
    CompactHistory(CompactRequest, Result<Value, IpcError>),
    /// A cursor cancellation has completed.
    CompactCancelled,
    /// Newest full clip result correlated with its refresh.
    CompactCurrent(u64, Result<Value, IpcError>),
    /// Server-confirmed delete.
    Deleted(Uuid),
    /// Server-confirmed delete of several clips.
    DeletedMany(Vec<Uuid>),
    /// The service took the paste queue.
    QueueStarted,
    /// The service emptied the paste queue.
    QueueCancelled,
    /// How `ClearRefused` went: `emptied`, `changed` or `unknown`.
    RefusedCleared(String),
    /// Server-confirmed pin with the stored flag.
    Pinned(Uuid, bool),
    /// Paste accepted by the daemon.
    PasteDone(Uuid),
    /// A successful clipboard-only paste needs a visible manual-paste hint.
    PasteNotice(String),
    /// Popup paste failed; carries the error message.
    PasteFailed(String),
    /// Permanent execution failed; carries its id and the daemon error.
    ExecFailed(Uuid, IpcError),
    /// Daemon acknowledged stop.
    Stopped,
    /// The stop request failed; carries the message.
    StopFailed(String),
    /// A status or history call failed because the daemon link is down
    /// (not running, connection lost); carries the message.
    Offline(String),
    /// Anything else, carrying the guard message.
    Error(String),
    /// Config document reply body.
    Config(Value),
    /// One config key applied.
    ConfigApplied(String),
    /// Capabilities reply body.
    Caps(Value),
    /// One clip reply body.
    HistoryClip(Value),
    /// QR text lookup, correlated independently of the current clip.
    QrText(Uuid, u64, Result<Value, IpcError>),
    /// The editor's clip lookup, with its generation.
    EditLoaded(u64, Result<Value, IpcError>),
    /// The editor's save was answered.
    EditSaved(u64, Result<(), IpcError>),
    /// Monitoring paused flag after a toggle.
    MonitorPaused(bool),
    /// Removed clips purged.
    Purged(u64),
    /// History cleared: how many clips were deleted.
    HistoryCleared(u64),
    /// Permanents-list reply body.
    Permanents(Value),
    /// Permanent create/update confirmed.
    PermanentSaved,
    /// A history clip became a permanent clip (`PermFromClip`).
    PermanentMade,
    /// `PermFromClip` failed: the message.
    MakePermanentFailed(String),
    /// Server-confirmed permanent delete.
    PermanentDeleted(Uuid),
    /// Permanent-groups reply body.
    PermGroups(Value),
    /// Permanent group set changed.
    PermGroupsChanged,
    /// Reply to `MacroTest`, with its number.
    MacroTested(u64, Result<Value, IpcError>),
    /// Database diagnostics reply body.
    DbInfo(Value),
    /// Database compacted: sizes before and after.
    DbCompacted(u64, u64),
    /// A database diagnostics or compact request failed.
    DbError(String),
    /// Backup created at the given path.
    BackupDone(String),
    /// Restore completed; history now serves restored clips.
    RestoreDone {
        warning: Option<RestoreWarning>,
    },
    RestoreFailed(String),
    RestoredConfig(Value),
    RestoredConfigError(String),
    /// Log tail lines with source identity for stale-reply protection.
    LogsTail {
        source: String,
        lines: Vec<String>,
        sink_error: Option<String>,
    },
    /// Log tail lines error with source.
    LogsTailError {
        source: String,
        message: String,
    },
    /// Config-window error text (never an offline misreport).
    ConfigError(String),
    /// A `config.set` for one key failed; shown under that setting.
    ConfigSetFailed {
        key: String,
        message: String,
    },
    /// Daemon push: may a macro start this program.
    MacroConfirm(Value),
    /// Daemon push: a macro runs or has ended.
    MacroState(Value),
    /// Capture or saving keeps failing: the catalog id of what to say.
    Notice(&'static str),
    /// Daemon push: a macro asks for one of the windows.
    UiOpen(Value),
    /// `MacroAnswer` or `MacroStop` was answered. A question that is over
    /// needs nothing more.
    MacroReplied,
    /// Daemon push: show the popup (hotkey press or `popup.open`).
    ShowPopup(clipmonger_ipc::proto::methods::ShowPopupEvent),
    /// Another UI instance owns the popup; this one should exit.
    AnotherInstance,
    /// Daemon push: a captured clip was stored (an open popup lists again).
    HistoryChanged,
    /// Daemon push: the popup-hotkey state changed (status and caps again).
    CapsChanged,
    /// The permanent clips may have changed: a daemon push, or a new
    /// subscription that may have missed one.
    PermanentsChanged,
    /// The configuration may have changed: a daemon push, or a new
    /// subscription.
    ConfigChanged,
    /// `CopyPermanent` put the clip on the clipboard.
    PermanentCopied,
    /// `CopyPermanent` failed.
    PermanentCopyFailed(IpcError),
    /// An export or import call was answered.
    Transfer(transfer_panel::Request, Result<Value, IpcError>),
    /// A reset call was answered.
    ConfigReset(reset_panel::Request, Result<Value, IpcError>),
    /// `BarRows` was answered.
    BarRows(Result<Value, IpcError>),
    /// The bar's paste went out; a message when it has to be finished by hand.
    BarPasted(Option<String>),
    /// Something the bar asked for failed.
    BarFailed(String),
    /// The service took the bar's request to show the popup.
    BarOpened,
    /// The push subscription ended: the service may be gone.
    Disconnected,
    Plugin(plugin_panel::Request, Result<Value, IpcError>),
    /// `plugins.changed`: the list is to be read again.
    PluginsChanged,
    /// `plugin.confirm`: the question before a plugin is enabled.
    PluginConfirm(Value),
    /// `EncryptionStatus` was answered.
    Encryption(Result<Value, IpcError>),
    /// `EncryptionUnlock` was answered.
    Unlocked(Result<Value, IpcError>),
    /// The service says the history is locked.
    Locked,
    /// Daemon push: the history was locked or unlocked, or a conversion
    /// started or ended.
    EncryptionChanged,
    /// A request of the Encryption settings was answered.
    EncryptionReply(EncryptionStep, Result<Value, IpcError>),
    /// The backup to restore is encrypted and was given no passphrase, or a
    /// wrong one; nothing was changed.
    RestorePassphrase {
        wrong: bool,
    },
}

/// Which request of the Encryption settings a reply answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncryptionStep {
    Plan,
    Enable,
    Disable,
    Passphrase,
    Keychain,
}

/// Bridge handle spawner; the thread owns the transport alone.
#[derive(Debug)]
pub struct Bridge;

impl Bridge {
    /// Spawn the thread and return the shell-side channel ends.
    #[must_use]
    pub fn spawn(transport: Box<dyn Transport>) -> (mpsc::Sender<UiCmd>, mpsc::Receiver<UiEvent>) {
        let (cmds, _, events) = Self::spawn_shared(transport);
        (cmds, events)
    }

    /// Like [`Bridge::spawn`], plus a sender into the same event queue for
    /// events that answer no command (daemon pushes).
    #[must_use]
    pub fn spawn_shared(
        transport: Box<dyn Transport>,
    ) -> (
        mpsc::Sender<UiCmd>,
        mpsc::Sender<UiEvent>,
        mpsc::Receiver<UiEvent>,
    ) {
        Self::spawn_inner(transport, None)
    }

    /// Like [`Bridge::spawn_shared`], and `wake` runs on the bridge thread
    /// right after every reply event it queued, so that a host asleep in its
    /// event loop notices the reply.
    #[must_use]
    pub fn spawn_shared_with_wake(
        transport: Box<dyn Transport>,
        wake: Wake,
    ) -> (
        mpsc::Sender<UiCmd>,
        mpsc::Sender<UiEvent>,
        mpsc::Receiver<UiEvent>,
    ) {
        Self::spawn_inner(transport, Some(wake))
    }

    fn spawn_inner(
        transport: Box<dyn Transport>,
        wake: Option<Wake>,
    ) -> (
        mpsc::Sender<UiCmd>,
        mpsc::Sender<UiEvent>,
        mpsc::Receiver<UiEvent>,
    ) {
        let (cmd_tx, cmd_rx) = mpsc::channel::<UiCmd>();
        let (push_tx, evt_rx) = mpsc::channel::<UiEvent>();
        let evt_tx = push_tx.clone();
        thread::spawn(move || {
            let mut transport = transport;
            while let Ok(cmd) = cmd_rx.recv() {
                let method = method_for(&cmd);
                let mut params = params_for(&cmd);
                let outcome = params_supported(transport.as_mut(), method, &params).and_then(
                    |()| match cmd {
                        UiCmd::ListPermanents => {
                            all_pages(transport.as_mut(), method, &params, "permanents")
                        }
                        UiCmd::PermGroups => {
                            all_pages(transport.as_mut(), method, &params, "groups")
                        }
                        UiCmd::BarRows { items, .. } => {
                            newest_rows(transport.as_mut(), &params, items)
                        }
                        _ => transport.call(method, &params),
                    },
                );
                clipmonger_ipc::secret::wipe_params(&mut params);
                let _ = evt_tx.send(handle(cmd, outcome));
                if let Some(wake) = &wake {
                    wake();
                }
            }
        });
        (cmd_tx, push_tx, evt_rx)
    }
}

/// Every row under `rows`: `method` answers one page at a time.
fn all_pages(
    transport: &mut dyn Transport,
    method: &str,
    params: &Value,
    rows: &str,
) -> Result<Value, IpcError> {
    let mut reply = transport.call(method, params)?;
    let mut next = reply.get("next_offset").and_then(Value::as_u64);
    let mut offset = 0;
    // An offset that does not advance would ask for the same page for ever.
    while let Some(wanted) = next.filter(|wanted| *wanted > offset) {
        offset = wanted;
        let mut paged = params.clone();
        paged["offset"] = Value::from(offset);
        let mut page = transport.call(method, &paged)?;
        next = page.get("next_offset").and_then(Value::as_u64);
        if let (Some(all), Some(more)) = (
            reply.get_mut(rows).and_then(Value::as_array_mut),
            page.get_mut(rows).and_then(Value::as_array_mut),
        ) {
            all.append(more);
        }
        // Each page counts the clips it had to pass over.
        let oversized = |body: &Value| body.get("oversized").and_then(Value::as_u64);
        if let Some(more) = oversized(&page) {
            reply["oversized"] = Value::from(oversized(&reply).unwrap_or(0) + more);
        }
    }
    Ok(reply)
}

/// Steps after which a scan that has not found enough rows is given up.
const BAR_SCAN_STEPS: usize = 64;

/// The newest `items` compact rows, as `{"rows": [..]}`. A scan that is not
/// done by then is cancelled: its snapshot would otherwise stay registered in
/// the service and starve the popup's own scans.
fn newest_rows(
    transport: &mut dyn Transport,
    params: &Value,
    items: usize,
) -> Result<Value, IpcError> {
    let mut params = params.clone();
    let mut rows: Vec<Value> = Vec::new();
    for _ in 0..BAR_SCAN_STEPS {
        params["row_budget"] = Value::from((items - rows.len()).clamp(1, 50));
        let mut reply = match transport.call("history.compact", &params) {
            Ok(reply) => reply,
            Err(error) => {
                cancel_scan(transport, &params);
                return Err(error);
            }
        };
        if let Some(more) = reply.get_mut("rows").and_then(Value::as_array_mut) {
            rows.append(more);
        }
        params["cursor"] = reply["cursor"].take();
        if rows.len() >= items || params["cursor"].is_null() {
            break;
        }
    }
    cancel_scan(transport, &params);
    rows.truncate(items);
    Ok(serde_json::json!({ "rows": rows }))
}

/// Release the scan of `params`, when it has a cursor. It expires by itself
/// should this fail.
fn cancel_scan(transport: &mut dyn Transport, params: &Value) {
    if params["cursor"].is_string() {
        let _ = transport.call(
            "history.compact.cancel",
            &serde_json::json!({
                "owner": params["owner"],
                "generation": params["generation"],
                "query": params["query"],
                "cursor": params["cursor"],
            }),
        );
    }
}

/// The `paste.execute` params every service version takes.
const PASTE_BASE_PARAMS: &[&str] = &["clip", "picked_ms", "target", "target_hwnd", "gesture"];

/// Refuse a paste or copy whose newer params the running service would ignore:
/// a copy it does not know would paste. It is asked each time: the service may have been replaced since the last call.
fn params_supported(
    transport: &mut dyn Transport,
    method: &str,
    params: &Value,
) -> Result<(), IpcError> {
    // `notify` only adds a hint, so a service that ignores it is safe.
    let (base, refusal): (&[&str], &str) = match method {
        "paste.execute" if params.get("clips").is_some() => {
            (PASTE_BASE_PARAMS, "popup.several_daemon_old")
        }
        "paste.execute" => (PASTE_BASE_PARAMS, "popup.paste_as_daemon_old"),
        // An older service ignores the list and deletes nothing.
        "history.delete" => (&["clip"], "popup.several_daemon_old"),
        // A service that ignores where to paste still pastes into the front.
        // A service too old for `clip` refuses every macro, so none runs on the wrong one.
        "permanent.exec" => (
            &[
                "id",
                "notify",
                "picked_ms",
                "target_hwnd",
                "gesture",
                "clip",
            ],
            "tray.copy_daemon_old",
        ),
        _ => return Ok(()),
    };
    let extra: Vec<&str> = params
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::keys)
        .map(String::as_str)
        .filter(|key| !base.contains(key))
        .collect();
    if extra.is_empty() {
        return Ok(());
    }
    let status = transport.call("status", &serde_json::json!({}))?;
    let advertised = status.get("paste_params").and_then(Value::as_array);
    let known = |key: &&str| advertised.is_some_and(|list| list.iter().any(|item| item == key));
    if extra.iter().all(known) {
        Ok(())
    } else {
        Err(IpcError::new(
            "unsupported",
            crate::strings::text(refusal).to_string(),
        ))
    }
}

/// Warning returned after a successful restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreWarning {
    ConfigUnreadable,
    ApplyFailed,
    Unavailable,
    Portable,
    Unknown,
}

/// Map one command to its IPC method name.
#[must_use]
pub fn method_for(cmd: &UiCmd) -> &'static str {
    match cmd {
        UiCmd::Status => "status",
        UiCmd::ListHistory | UiCmd::CompactCurrent(_) => "history.list",
        UiCmd::CompactHistory(_) | UiCmd::BarRows { .. } => "history.compact",
        UiCmd::CancelCompactHistory(_) => "history.compact.cancel",
        UiCmd::DeleteClip(_) | UiCmd::DeleteClips(_) => "history.delete",
        UiCmd::QueueStart(_) => "paste.queue_start",
        UiCmd::QueueCancel => "paste.queue_cancel",
        UiCmd::ClearRefused => "clipboard.clear_refused",
        UiCmd::PinClip(_, _) => "history.pin",
        UiCmd::PasteClipTo(..)
        | UiCmd::PasteClipsTo(..)
        | UiCmd::PasteClipAs(..)
        | UiCmd::BarPaste(..) => "paste.execute",
        UiCmd::Stop => "daemon.stop",
        UiCmd::ConfigGet | UiCmd::ConfigGetAfterRestore => "config.get",
        UiCmd::ConfigSet(_, _) => "config.set",
        UiCmd::CapsGet => "caps.get",
        UiCmd::MonitorToggle | UiCmd::SkipNextCopy | UiCmd::MonitorSet(_) => "monitor.set",
        UiCmd::HistoryGet(_) | UiCmd::QrText(..) | UiCmd::EditLoad(..) => "history.get",
        UiCmd::EditSave { .. } => "history.update",
        UiCmd::PurgeRemoved => "history.purge_removed",
        UiCmd::ClearHistory => "history.clear",
        UiCmd::ListPermanents => "permanent.list",
        UiCmd::PermCreate(_) => "permanent.create",
        UiCmd::PermFromClip(..) => "permanent.from_clip",
        UiCmd::PermUpdate(_) => "permanent.update",
        UiCmd::PermDelete(_) => "permanent.delete",
        UiCmd::PermGroups => "permanent.groups",
        UiCmd::PermGroupCreate(_) | UiCmd::PermGroupCreateHidden(_) => "permanent.group_create",
        UiCmd::PermMove(..) => "permanent.move",
        UiCmd::PermGroupMove(..) => "permanent.group_move",
        UiCmd::MacroTest { .. } => "macro.test",
        UiCmd::PermGroupDelete(_) => "permanent.group_delete",
        UiCmd::ExecPermanent(..)
        | UiCmd::ExecOnClip(..)
        | UiCmd::RunPermanent(_)
        | UiCmd::CopyPermanent(_) => "permanent.exec",
        UiCmd::MacroAnswer(..) => "macro.confirm_answer",
        UiCmd::MacroStop => "macro.stop",
        UiCmd::DbInfo(_) => "db.info",
        UiCmd::DbCompact => "db.compact",
        UiCmd::BackupCreate(_) => "backup.create",
        UiCmd::BackupRestore(_) | UiCmd::BackupRestoreEncrypted(..) => "backup.restore",
        UiCmd::LogsTail(_) | UiCmd::LogsTailSource { .. } => "logs.tail",
        UiCmd::Transfer(request) => request.method(),
        UiCmd::ConfigReset(_) => "config.reset",
        UiCmd::BarOpen => "popup.open",
        UiCmd::Plugin(request) => request.method(),
        UiCmd::EncryptionStatus => "encryption.status",
        UiCmd::EncryptionUnlock(_) => "encryption.unlock",
        UiCmd::EncryptionLock => "encryption.lock",
        UiCmd::EncryptionPlan => "encryption.plan",
        UiCmd::EncryptionEnable(..) => "encryption.enable",
        UiCmd::EncryptionDisable(_) => "encryption.disable",
        UiCmd::EncryptionPassphrase(..) => "encryption.passphrase",
        UiCmd::EncryptionKeychain(_) => "encryption.keychain",
    }
}

/// What every paste request says besides which clips: `what` with the pick
/// time and, when known, the target window and gesture.
fn paste_params(
    mut what: Value,
    target: Option<u64>,
    picked_ms: i64,
    gesture: Option<u64>,
) -> Value {
    what["picked_ms"] = Value::from(picked_ms);
    if let Some(hwnd) = target {
        what["target_hwnd"] = Value::from(hwnd);
    }
    if let Some(gesture) = gesture {
        what["gesture"] = Value::from(gesture);
    }
    what
}

/// Build the params object for one command.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn params_for(cmd: &UiCmd) -> Value {
    match cmd {
        UiCmd::Status
        | UiCmd::ListHistory
        | UiCmd::Stop
        | UiCmd::ConfigGet
        | UiCmd::ConfigGetAfterRestore
        | UiCmd::CapsGet
        | UiCmd::PurgeRemoved
        | UiCmd::ClearHistory
        | UiCmd::DbCompact
        | UiCmd::PermGroups
        | UiCmd::QueueCancel
        | UiCmd::ClearRefused
        | UiCmd::MacroStop
        | UiCmd::EncryptionStatus
        | UiCmd::EncryptionLock
        | UiCmd::EncryptionPlan => serde_json::json!({}),
        UiCmd::EncryptionEnable(passphrase, remove) => {
            serde_json::json!({ "passphrase": passphrase.expose(), "remove_corrupt": remove })
        }
        UiCmd::EncryptionPassphrase(old, new) => {
            serde_json::json!({ "old": old.expose(), "new": new.expose() })
        }
        UiCmd::EncryptionKeychain(enable) => serde_json::json!({ "enable": enable }),
        UiCmd::BackupRestoreEncrypted(src, passphrase) => {
            serde_json::json!({ "src": src, "passphrase": passphrase.expose() })
        }
        UiCmd::EncryptionUnlock(passphrase) | UiCmd::EncryptionDisable(passphrase) => {
            serde_json::json!({ "passphrase": passphrase.expose() })
        }
        UiCmd::RunPermanent(id) => serde_json::json!({ "id": id.to_string() }),
        UiCmd::MacroAnswer(id, run) => serde_json::json!({ "id": id, "run": run }),
        UiCmd::ExecOnClip(id, clip, target, picked_ms, gesture) => {
            let permanent = serde_json::json!({ "id": id.to_string(), "clip": clip.to_string() });
            paste_params(permanent, *target, *picked_ms, *gesture)
        }
        UiCmd::DbInfo(check) => serde_json::json!({ "check": check }),
        UiCmd::CompactHistory(request) => {
            serde_json::to_value(&request.params).unwrap_or(Value::Null)
        }
        UiCmd::CancelCompactHistory(request) => {
            serde_json::to_value(request).unwrap_or(Value::Null)
        }
        UiCmd::CompactCurrent(_) => serde_json::json!({"limit": 1}),
        UiCmd::ConfigSet(key, value) => serde_json::json!({ "key": key, "value": value }),
        UiCmd::MonitorToggle => serde_json::json!({ "toggle": true }),
        UiCmd::SkipNextCopy => serde_json::json!({ "skip_next": true }),
        UiCmd::ListPermanents => serde_json::json!({ "omit_large_bodies": true }),
        UiCmd::HistoryGet(id) => serde_json::json!({ "clip": id.to_string() }),
        UiCmd::QrText(id, _) => {
            serde_json::json!({ "clip": id.to_string(), "plain_text": true, "plain_text_max_bytes": QR_MAX_BYTES })
        }
        UiCmd::EditLoad(id, _) => {
            serde_json::json!({ "clip": id.to_string(), "plain_text": true, "plain_text_max_bytes": MAX_EDIT_TEXT_BYTES })
        }
        UiCmd::EditSave {
            clip,
            title,
            text,
            expected_hash,
            ..
        } => {
            let mut params =
                serde_json::json!({ "clip": clip.to_string(), "expected_hash": expected_hash });
            if let Some(title) = title {
                params["title"] = Value::from(title.as_str());
            }
            if let Some(text) = text {
                params["text"] = Value::from(text.as_str());
            }
            params
        }
        UiCmd::DeleteClip(id) => {
            serde_json::json!({ "clip": id.to_string() })
        }
        UiCmd::PasteClipTo(id, target, picked_ms, gesture)
        | UiCmd::PasteClipAs(id, target, picked_ms, gesture, _) => {
            let clip = serde_json::json!({ "clip": id.to_string() });
            let mut params = paste_params(clip, *target, *picked_ms, *gesture);
            if let UiCmd::PasteClipAs(_, _, _, _, transform) = cmd {
                params["transform"] = Value::from(transform.as_str());
            }
            params
        }
        UiCmd::DeleteClips(ids) | UiCmd::QueueStart(ids) => serde_json::json!({ "clips": ids }),
        UiCmd::PasteClipsTo(ids, target, picked_ms, gesture) => {
            let clips = serde_json::json!({ "clips": ids });
            paste_params(clips, *target, *picked_ms, *gesture)
        }
        UiCmd::PermDelete(id) => {
            serde_json::json!({ "id": id.to_string() })
        }
        UiCmd::ExecPermanent(id, target, picked_ms, gesture) => {
            let permanent = serde_json::json!({ "id": id.to_string() });
            paste_params(permanent, *target, *picked_ms, *gesture)
        }
        UiCmd::CopyPermanent(id) => {
            serde_json::json!({ "id": id.to_string(), "deliver": "clipboard", "notify": true })
        }
        UiCmd::PermCreate(params) => serde_json::to_value(params).unwrap_or(Value::Null),
        UiCmd::PermFromClip(clip, group, name) => {
            serde_json::json!({ "clip": clip.to_string(), "group": group, "name": name })
        }
        UiCmd::PermUpdate(clip) => {
            serde_json::json!({ "permanent": serde_json::to_value(clip).unwrap_or(Value::Null) })
        }
        UiCmd::PermGroupCreate(name) | UiCmd::PermGroupDelete(name) => {
            serde_json::json!({ "name": name })
        }
        UiCmd::PermGroupCreateHidden(name) => {
            serde_json::json!({ "name": name, "system": true })
        }
        UiCmd::PermMove(id, up) => serde_json::json!({ "id": id.to_string(), "up": up }),
        UiCmd::PermGroupMove(name, up) => serde_json::json!({ "name": name, "up": up }),
        UiCmd::MacroTest {
            body,
            js,
            run_in_shell,
            ..
        } => {
            let mut params = serde_json::json!({ "body": body, "run_in_shell": run_in_shell });
            if let Some(js) = js {
                params["js"] = js.as_str().into();
            }
            params
        }
        UiCmd::BackupCreate(dest) => serde_json::json!({ "dest": dest }),
        UiCmd::BackupRestore(src) => serde_json::json!({ "src": src }),
        UiCmd::LogsTail(lines) => serde_json::json!({ "lines": lines }),
        UiCmd::LogsTailSource { lines, source } => {
            serde_json::json!({ "lines": lines, "source": source })
        }
        UiCmd::PinClip(id, pinned) => {
            serde_json::json!({ "clip": id.to_string(), "pinned": pinned })
        }
        UiCmd::Transfer(request) => request.params(),
        UiCmd::ConfigReset(request) => request.params(),
        UiCmd::BarRows {
            owner,
            generation,
            items,
        } => serde_json::to_value(HistoryCompactParams {
            search_mode: clipmonger_core::search_matcher::SearchMode::Substring,
            owner: *owner,
            generation: *generation,
            query: String::new(),
            cursor: None,
            byte_budget: 65536,
            candidate_budget: 32,
            row_budget: *items,
            pinned_first: false,
        })
        .unwrap_or(Value::Null),
        UiCmd::BarPaste(id, picked_ms) => paste_params(
            serde_json::json!({ "clip": id.to_string() }),
            None,
            *picked_ms,
            None,
        ),
        UiCmd::BarOpen => serde_json::json!({ "capture_target": true }),
        UiCmd::MonitorSet(paused) => {
            serde_json::json!({ "state": if *paused { "Off" } else { "On" } })
        }
        UiCmd::Plugin(request) => request.params(),
    }
}

/// Error codes of an absent or lost daemon link.
const TRANSPORT_CODES: [&str; 3] = ["unavailable", "io_failed", "connection_closed"];

pub(crate) fn is_transport_error(error: &IpcError) -> bool {
    TRANSPORT_CODES.contains(&error.code.as_str())
}

/// Turn one transport outcome into shell events.
#[allow(clippy::match_same_arms)]
#[allow(clippy::too_many_lines)]
fn handle(cmd: UiCmd, outcome: Result<Value, IpcError>) -> UiEvent {
    match (cmd, outcome) {
        (UiCmd::Transfer(request), outcome) => UiEvent::Transfer(request, outcome),
        (UiCmd::ConfigReset(request), outcome) => UiEvent::ConfigReset(request, outcome),
        (UiCmd::BarRows { .. }, outcome) => UiEvent::BarRows(outcome),
        (UiCmd::BarPaste(..), Ok(body)) => UiEvent::BarPasted(
            (body.get("toast").and_then(Value::as_str) == Some("paste.manual"))
                .then(|| crate::strings::text("paste.manual").into()),
        ),
        (UiCmd::BarOpen, Ok(_)) => UiEvent::BarOpened,
        (UiCmd::EncryptionStatus, outcome) => UiEvent::Encryption(outcome),
        (UiCmd::EncryptionUnlock(_), outcome) => UiEvent::Unlocked(outcome),
        (UiCmd::EncryptionLock, Ok(_)) => UiEvent::Locked,
        (UiCmd::EncryptionLock, Err(error)) => UiEvent::Error(error.message),
        (UiCmd::EncryptionPlan, outcome) => UiEvent::EncryptionReply(EncryptionStep::Plan, outcome),
        (UiCmd::EncryptionEnable(..), outcome) => {
            UiEvent::EncryptionReply(EncryptionStep::Enable, outcome)
        }
        (UiCmd::EncryptionDisable(_), outcome) => {
            UiEvent::EncryptionReply(EncryptionStep::Disable, outcome)
        }
        (UiCmd::EncryptionPassphrase(..), outcome) => {
            UiEvent::EncryptionReply(EncryptionStep::Passphrase, outcome)
        }
        (UiCmd::EncryptionKeychain(_), outcome) => {
            UiEvent::EncryptionReply(EncryptionStep::Keychain, outcome)
        }
        (UiCmd::BackupRestore(_) | UiCmd::BackupRestoreEncrypted(..), Err(error))
            if matches!(
                error.code.as_str(),
                "passphrase_required" | "wrong_passphrase"
            ) =>
        {
            UiEvent::RestorePassphrase {
                wrong: error.code == "wrong_passphrase",
            }
        }
        // Not an error to show: the popup asks for the passphrase instead.
        (UiCmd::ListHistory | UiCmd::PermGroups, Err(error)) if error.code == "locked" => {
            UiEvent::Locked
        }
        (UiCmd::MonitorSet(_), Ok(body)) => UiEvent::MonitorPaused(
            body.get("monitoring_paused")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
        (UiCmd::BarPaste(..) | UiCmd::BarOpen | UiCmd::MonitorSet(_), Err(error)) => {
            UiEvent::BarFailed(error.message)
        }
        (UiCmd::Plugin(request), outcome) => UiEvent::Plugin(request, outcome),
        (UiCmd::Status, Ok(body)) => UiEvent::Status(body),
        (UiCmd::ListHistory, Ok(body)) => UiEvent::History(body),
        (UiCmd::CompactHistory(request), outcome) => UiEvent::CompactHistory(request, outcome),
        (UiCmd::CancelCompactHistory(_), _) => UiEvent::CompactCancelled,
        (UiCmd::CompactCurrent(tag), outcome) => UiEvent::CompactCurrent(tag, outcome),
        (UiCmd::DeleteClip(id), Ok(body)) => {
            if body.get("deleted").and_then(Value::as_bool) == Some(true) {
                UiEvent::Deleted(id)
            } else {
                UiEvent::Error(
                    crate::strings::text("app.delete_unconfirmed_for")
                        .replace("{id}", &id.to_string()),
                )
            }
        }
        (UiCmd::DeleteClip(id), Err(error)) => UiEvent::Error(
            crate::strings::text("app.delete_failed_for")
                .replace("{id}", &id.to_string())
                .replace("{message}", &error.message),
        ),
        (UiCmd::DeleteClips(ids), Ok(body)) => {
            if body.get("deleted").and_then(Value::as_bool) == Some(true) {
                UiEvent::DeletedMany(ids)
            } else {
                UiEvent::Error(crate::strings::text("app.delete_unconfirmed").into())
            }
        }
        (UiCmd::DeleteClips(_), Err(error)) => UiEvent::Error(
            crate::strings::text("app.delete_failed").replace("{message}", &error.message),
        ),
        (UiCmd::QueueStart(_), Ok(_)) => UiEvent::QueueStarted,
        (UiCmd::QueueCancel, Ok(_)) => UiEvent::QueueCancelled,
        (UiCmd::ClearRefused, Ok(body)) => UiEvent::RefusedCleared(
            body.get("clipboard")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
        (UiCmd::ClearRefused, Err(error)) => UiEvent::Error(error.message),
        (UiCmd::QueueStart(_) | UiCmd::QueueCancel, Err(error)) => UiEvent::Error(error.message),
        (UiCmd::PinClip(id, _), Ok(body)) => {
            if let Some(pinned) = body.get("pinned").and_then(Value::as_bool) {
                UiEvent::Pinned(id, pinned)
            } else {
                UiEvent::Error(
                    crate::strings::text("app.pin_unconfirmed").replace("{id}", &id.to_string()),
                )
            }
        }
        (UiCmd::PinClip(id, _), Err(error)) => UiEvent::Error(
            crate::strings::text("app.pin_failed")
                .replace("{id}", &id.to_string())
                .replace("{message}", &error.message),
        ),
        (UiCmd::ListPermanents, Ok(body)) => UiEvent::Permanents(body),
        (UiCmd::PermGroups, Ok(body)) => UiEvent::PermGroups(body),
        (UiCmd::PermCreate(_), Ok(_)) => UiEvent::PermanentSaved,
        (UiCmd::PermFromClip(..), Ok(_)) => UiEvent::PermanentMade,
        (UiCmd::PermFromClip(..), Err(error)) => UiEvent::MakePermanentFailed(error.message),
        (UiCmd::PermUpdate(_), Ok(body)) => {
            if body.get("updated").and_then(Value::as_bool) == Some(true) {
                UiEvent::PermanentSaved
            } else {
                UiEvent::Error(crate::strings::text("app.permanent_update_unconfirmed").into())
            }
        }
        (UiCmd::PermDelete(id), Ok(body)) => {
            if body.get("deleted").and_then(Value::as_bool) == Some(true) {
                UiEvent::PermanentDeleted(id)
            } else {
                UiEvent::Error(
                    crate::strings::text("app.permanent_delete_unconfirmed")
                        .replace("{id}", &id.to_string()),
                )
            }
        }
        (UiCmd::PermGroupCreate(_) | UiCmd::PermGroupCreateHidden(_), Ok(_)) => {
            UiEvent::PermGroupsChanged
        }
        (UiCmd::PermMove(..) | UiCmd::PermGroupMove(..), Ok(_)) => UiEvent::PermanentsChanged,
        (UiCmd::MacroTest { tag, .. }, outcome) => UiEvent::MacroTested(tag, outcome),
        (UiCmd::PermGroupDelete(_), Ok(body)) => {
            if body.get("deleted").and_then(Value::as_bool) == Some(true) {
                UiEvent::PermGroupsChanged
            } else {
                UiEvent::Error(crate::strings::text("app.group_delete_unconfirmed").into())
            }
        }
        (
            UiCmd::ExecPermanent(..)
            | UiCmd::ExecOnClip(..)
            | UiCmd::RunPermanent(_)
            | UiCmd::PasteClipTo(..)
            | UiCmd::PasteClipsTo(..)
            | UiCmd::PasteClipAs(..),
            Ok(body),
        ) if body.get("toast").and_then(Value::as_str) == Some("paste.manual") => {
            UiEvent::PasteNotice(crate::strings::text("paste.manual").into())
        }
        (
            UiCmd::ExecPermanent(id, ..) | UiCmd::ExecOnClip(id, ..) | UiCmd::RunPermanent(id),
            Ok(_),
        ) => UiEvent::PasteDone(id),
        // The state push says how the macro went on.
        (UiCmd::MacroAnswer(..) | UiCmd::MacroStop, _) => UiEvent::MacroReplied,
        (UiCmd::CopyPermanent(_), Ok(_)) => UiEvent::PermanentCopied,
        (UiCmd::PasteClipTo(id, ..) | UiCmd::PasteClipAs(id, ..), Ok(_)) => UiEvent::PasteDone(id),
        // No single clip was pasted.
        (UiCmd::PasteClipsTo(..), Ok(_)) => UiEvent::PasteDone(Uuid::nil()),
        (UiCmd::Stop, Ok(_)) => UiEvent::Stopped,
        (UiCmd::ConfigGet, Ok(body)) => UiEvent::Config(body),
        (UiCmd::ConfigGetAfterRestore, Ok(body)) => UiEvent::RestoredConfig(body),
        (UiCmd::ConfigGetAfterRestore, Err(error)) => UiEvent::RestoredConfigError(error.message),
        (UiCmd::CapsGet, Ok(body)) => UiEvent::Caps(body),
        (UiCmd::HistoryGet(_), Ok(body)) => UiEvent::HistoryClip(body),
        (UiCmd::QrText(id, tag), outcome) => UiEvent::QrText(id, tag, outcome),
        (UiCmd::EditLoad(_, tag), outcome) => UiEvent::EditLoaded(tag, outcome),
        (UiCmd::EditSave { tag, .. }, outcome) => UiEvent::EditSaved(tag, outcome.map(|_| ())),
        (UiCmd::ConfigSet(key, _), Ok(body)) => {
            if body.get("ok").and_then(Value::as_bool) == Some(true) {
                UiEvent::ConfigApplied(key)
            } else {
                UiEvent::ConfigSetFailed {
                    key,
                    message: crate::strings::text("config.set_unconfirmed").into(),
                }
            }
        }
        (UiCmd::MonitorToggle | UiCmd::SkipNextCopy, Ok(body)) => UiEvent::MonitorPaused(
            body.get("monitoring_paused")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
        (UiCmd::PurgeRemoved, Ok(body)) => {
            UiEvent::Purged(body.get("purged").and_then(Value::as_u64).unwrap_or(0))
        }
        (UiCmd::ClearHistory, Ok(body)) => {
            UiEvent::HistoryCleared(body.get("cleared").and_then(Value::as_u64).unwrap_or(0))
        }
        (UiCmd::DbInfo(_), Ok(body)) => UiEvent::DbInfo(body),
        (UiCmd::DbCompact, Ok(body)) => {
            match (
                body.get("before").and_then(Value::as_u64),
                body.get("after").and_then(Value::as_u64),
            ) {
                (Some(before), Some(after)) => UiEvent::DbCompacted(before, after),
                _ => UiEvent::DbError(crate::strings::text("app.db_compact_unconfirmed").into()),
            }
        }
        (UiCmd::DbInfo(_) | UiCmd::DbCompact, Err(error)) => UiEvent::DbError(error.message),
        (UiCmd::BackupCreate(_), Ok(body)) => {
            if let Some(path) = body.get("path").and_then(Value::as_str) {
                UiEvent::BackupDone(path.to_string())
            } else {
                UiEvent::ConfigError(crate::strings::text("app.backup_create_unconfirmed").into())
            }
        }
        (UiCmd::BackupRestore(_) | UiCmd::BackupRestoreEncrypted(..), Ok(body)) => {
            if body.get("ok").and_then(Value::as_bool) == Some(true) {
                let warning = if body.get("config_warning").is_some() {
                    Some(RestoreWarning::ConfigUnreadable)
                } else {
                    body.get("autostart_warning").map(|warning| {
                        match warning.get("code").and_then(Value::as_str) {
                            Some("apply_failed") => RestoreWarning::ApplyFailed,
                            Some("unavailable") => RestoreWarning::Unavailable,
                            Some("portable") => RestoreWarning::Portable,
                            _ => RestoreWarning::Unknown,
                        }
                    })
                };
                UiEvent::RestoreDone { warning }
            } else {
                UiEvent::RestoreFailed(
                    crate::strings::text("app.backup_restore_unconfirmed").into(),
                )
            }
        }
        (UiCmd::LogsTail(_), Ok(body)) => log_reply("audit".to_string(), &body),
        (UiCmd::LogsTailSource { source, .. }, Ok(body)) => log_reply(source, &body),
        (UiCmd::BackupCreate(_), Err(error)) => UiEvent::ConfigError(error.message),
        (UiCmd::BackupRestore(_) | UiCmd::BackupRestoreEncrypted(..), Err(error)) => {
            UiEvent::RestoreFailed(error.message)
        }
        (UiCmd::LogsTail(lines), Err(error)) => {
            let _ = lines;
            UiEvent::LogsTailError {
                source: "audit".to_string(),
                message: error.message,
            }
        }
        (UiCmd::LogsTailSource { lines: _, source }, Err(error)) => {
            let src = source.clone();
            UiEvent::LogsTailError {
                source: src,
                message: error.message,
            }
        }
        // The config request at start fails while the daemon is still
        // starting: offline, not an error line (status replies retry it).
        (UiCmd::ConfigGet, Err(error)) if is_transport_error(&error) => {
            UiEvent::Offline(error.message)
        }
        (
            UiCmd::ConfigGet
            | UiCmd::CapsGet
            | UiCmd::HistoryGet(_)
            | UiCmd::MonitorToggle
            | UiCmd::SkipNextCopy
            | UiCmd::PurgeRemoved
            | UiCmd::ClearHistory
            | UiCmd::ListPermanents
            | UiCmd::PermGroups
            | UiCmd::PermCreate(_)
            | UiCmd::PermUpdate(_)
            | UiCmd::PermDelete(_)
            | UiCmd::PermGroupCreate(_)
            | UiCmd::PermGroupCreateHidden(_)
            | UiCmd::PermMove(..)
            | UiCmd::PermGroupMove(..)
            | UiCmd::PermGroupDelete(_),
            Err(error),
        ) => UiEvent::Error(error.message),
        (UiCmd::ConfigSet(key, _), Err(error)) => UiEvent::ConfigSetFailed {
            key,
            message: error.message,
        },
        (UiCmd::Stop, Err(error)) => UiEvent::StopFailed(error.message),
        (UiCmd::Status | UiCmd::ListHistory, Err(error)) if is_transport_error(&error) => {
            UiEvent::Offline(error.message)
        }
        (UiCmd::Status | UiCmd::ListHistory, Err(error)) => UiEvent::Error(error.message),
        (UiCmd::PasteClipTo(..) | UiCmd::PasteClipsTo(..) | UiCmd::PasteClipAs(..), Err(error)) => {
            UiEvent::PasteFailed(error.message)
        }
        (
            UiCmd::ExecPermanent(id, ..) | UiCmd::ExecOnClip(id, ..) | UiCmd::RunPermanent(id),
            Err(error),
        ) => UiEvent::ExecFailed(id, error),
        (UiCmd::CopyPermanent(_), Err(error)) => UiEvent::PermanentCopyFailed(error),
    }
}

fn log_reply(source: String, body: &Value) -> UiEvent {
    let Some(items) = body.get("lines").and_then(Value::as_array) else {
        return UiEvent::LogsTailError {
            source,
            message: crate::strings::text("app.logs_unconfirmed").into(),
        };
    };
    if items.iter().any(|item| !item.is_string()) {
        return UiEvent::LogsTailError {
            source,
            message: crate::strings::text("app.logs_invalid").into(),
        };
    }
    let sink_error = if source == "ui" {
        // The UI owns this static; the daemon cannot report UI process state.
        clipmonger_core::runtime_log::global_status(clipmonger_core::runtime_log::Role::Ui)
    } else {
        body.get("sink_error")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    UiEvent::LogsTail {
        source,
        lines: items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        sink_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers compact steps with one row each, never done, and records calls.
    struct Slow(mpsc::Sender<(String, Value)>);
    impl Transport for Slow {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
            let _ = self.0.send((method.to_string(), params.clone()));
            Ok(serde_json::json!({"rows": [params["cursor"]], "cursor": "c1", "done": false}))
        }
    }

    #[test]
    fn the_bar_read_follows_the_cursor_and_cancels_the_unfinished_scan() {
        let (seen, calls) = mpsc::channel();
        let (cmd_tx, events) = Bridge::spawn(Box::new(Slow(seen)));
        cmd_tx
            .send(UiCmd::BarRows {
                owner: 7,
                generation: 1,
                items: 3,
            })
            .unwrap();
        let event = events
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let UiEvent::BarRows(Ok(body)) = event else {
            panic!("{event:?}");
        };
        assert_eq!(body["rows"].as_array().map(Vec::len), Some(3));
        let calls: Vec<(String, Value)> = calls.try_iter().collect();
        let methods: Vec<&str> = calls.iter().map(|(method, _)| method.as_str()).collect();
        assert_eq!(
            methods,
            [
                "history.compact",
                "history.compact",
                "history.compact",
                "history.compact.cancel"
            ]
        );
        assert_eq!(calls[0].1["pinned_first"], Value::from(false));
        assert_eq!(calls[1].1["cursor"], Value::from("c1"));
        assert_eq!(calls[3].1["cursor"], Value::from("c1"));
        assert_eq!(calls[3].1["owner"], Value::from(7));
    }

    #[test]
    fn the_bar_names_the_wanted_pause_state_and_no_paste_target() {
        assert_eq!(
            params_for(&UiCmd::MonitorSet(true)),
            serde_json::json!({"state": "Off"})
        );
        assert_eq!(
            params_for(&UiCmd::MonitorSet(false)),
            serde_json::json!({"state": "On"})
        );
        let id = Uuid::from_u128(1);
        assert_eq!(
            params_for(&UiCmd::BarPaste(id, 5)),
            serde_json::json!({"clip": id.to_string(), "picked_ms": 5})
        );
        assert_eq!(
            params_for(&UiCmd::BarOpen),
            serde_json::json!({"capture_target": true})
        );
    }

    #[test]
    fn listing_permanents_reads_every_page() {
        struct Pages(Vec<Value>);
        impl Transport for Pages {
            fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
                assert_eq!(method, "permanent.list");
                let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
                let next = (offset < 2).then_some(offset + 1);
                self.0.push(params.clone());
                Ok(serde_json::json!({
                    "permanents": [offset], "next_offset": next, "oversized": offset
                }))
            }
        }
        let (cmd_tx, events) = Bridge::spawn(Box::new(Pages(Vec::new())));
        cmd_tx.send(UiCmd::ListPermanents).unwrap();
        let event = events
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let UiEvent::Permanents(body) = event else {
            panic!("{event:?}");
        };
        assert_eq!(body["permanents"], serde_json::json!([0, 1, 2]));
        assert_eq!(
            body["oversized"],
            serde_json::json!(3),
            "summed over the pages"
        );
    }

    #[test]
    fn listing_permanents_asks_for_rows_without_their_large_bodies() {
        struct Echo(mpsc::Sender<Value>);
        impl Transport for Echo {
            fn call(&mut self, _method: &str, params: &Value) -> Result<Value, IpcError> {
                self.0.send(params.clone()).unwrap();
                let next = params.get("offset").is_none().then_some(1);
                Ok(serde_json::json!({"permanents": [], "next_offset": next}))
            }
        }
        let (seen_tx, seen) = mpsc::channel();
        let (cmd_tx, events) = Bridge::spawn(Box::new(Echo(seen_tx)));
        cmd_tx.send(UiCmd::ListPermanents).unwrap();
        events
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(
            seen.try_iter().collect::<Vec<_>>(),
            [
                serde_json::json!({"omit_large_bodies": true}),
                serde_json::json!({"omit_large_bodies": true, "offset": 1})
            ]
        );
    }

    #[test]
    fn listing_permanent_groups_reads_every_page() {
        struct Pages;
        impl Transport for Pages {
            fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
                assert_eq!(method, "permanent.groups");
                let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
                let next = (offset < 2).then_some(offset + 1);
                Ok(serde_json::json!({"groups": [offset], "next_offset": next}))
            }
        }
        let (cmd_tx, events) = Bridge::spawn(Box::new(Pages));
        cmd_tx.send(UiCmd::PermGroups).unwrap();
        let event = events
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let UiEvent::PermGroups(body) = event else {
            panic!("{event:?}");
        };
        assert_eq!(body["groups"], serde_json::json!([0, 1, 2]));
    }

    #[test]
    fn a_failed_purge_is_shown_like_a_failed_clear() {
        for cmd in [UiCmd::PurgeRemoved, UiCmd::ClearHistory] {
            let error = IpcError::new("backend", "refused".to_string());
            assert!(matches!(
                handle(cmd, Err(error)),
                UiEvent::Error(message) if message == "refused"
            ));
        }
    }
}
