//! Daemon skeleton: single-instance lock, rendezvous files, capability
//! aggregation, headless script replay, and the IPC request handler.
//!
//! Implements the frozen binary contract (seg-02 S1/S9, D-F20/F21/F22).
//! No payload bytes are ever logged; only metadata reaches stderr.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use clipmonger_core::config::FileFallback;
use clipmonger_core::{CoreError, Store};
use clipmonger_ipc::proto::IpcError;
use clipmonger_platform::denylist::SharedDenylist;
use clipmonger_platform::types::{BackendCaps, Level, PasteStrategy};
use serde_json::Value;

#[cfg(all(test, unix))]
mod audit_tests;
pub mod autostart;
mod autoswitch;
#[cfg(all(test, linux_wayland))]
mod autoswitch_tests;
pub mod capture;
mod capture_rules;
mod capture_skips;
mod clip_files;
mod config_safety;
mod config_transfer;
mod edge_trigger;
mod extension_update;
mod failure_notice;
#[cfg(test)]
mod failure_notice_tests;
mod history_lock;
#[cfg(test)]
mod history_lock_tests;
pub mod keychain;
pub mod new_profile;
mod temp_sweep;
pub mod texts;
mod transfer_jobs;
#[cfg(test)]
#[path = "transfer_jobs_tests.rs"]
mod transfer_jobs_tests;
pub use history_lock::conversion::EncryptionJobs;
pub use temp_sweep::sweep_leftover_copies;
pub use transfer_jobs::TransferJobs;
#[cfg(test)]
mod config_transfer_tests;
mod office_split;
use office_split::{CaptureExtras, OfficePicture};
#[cfg(test)]
mod capture_rules_allow_tests;
#[cfg(test)]
mod capture_rules_skip_tests;
#[cfg(test)]
mod capture_rules_tests;
#[cfg(test)]
mod capture_source_tests;
mod cli_copy;
mod live_clipboard;
#[cfg(test)]
mod live_clipboard_marker_tests;
#[cfg(all(test, linux_x11))]
mod live_clipboard_tests;
#[cfg(test)]
mod live_route_tests;
mod macro_approval;
mod macro_program;
mod macro_run;
#[cfg(test)]
mod macro_run_tests;
mod macro_script;
mod macro_target;
pub use macro_run::MacroRunner;
mod plugins;
pub use plugins::{approve_plugin_folder, PluginHost, PluginLimits};
mod paste_many;
#[cfg(test)]
mod paste_many_tests;
mod paste_methods;
mod paste_queue;
#[cfg(test)]
mod paste_queue_tests;
mod paste_select;
#[cfg(test)]
mod paste_transform_tests;
#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend,
    test
))]
mod paste_transforms;
use cli_copy::{dispatch_delivery, notify_after_copy};
#[cfg(target_os = "linux")]
pub mod desktop_entry;
pub mod thumbnail;

fn daemon_runtime_emit(
    sev: clipmonger_core::runtime_log::Severity,
    event: &str,
    fields: &[(&str, &str)],
) {
    let _ = clipmonger_core::runtime_log::global_emit(
        clipmonger_core::runtime_log::Role::Daemon,
        sev,
        event,
        fields,
    );
}

/// Classify before formatting; backend messages can contain user-controlled text.
#[must_use]
pub fn runtime_platform_class(error: &clipmonger_platform::types::Error) -> &'static str {
    use clipmonger_platform::types::Error;
    match error {
        Error::Unavailable(_) | Error::CaptureChanged => "unavailable",
        Error::Denied(_) | Error::CaptureExcluded | Error::CaptureAppExcluded => "denied",
        Error::Timeout(_) => "timeout",
        Error::TooLarge(_) | Error::ReadLimit(_) => "too_large",
        Error::Unsupported(_) => "unsupported",
        Error::Io(_) => "io",
        Error::Internal(_) => "internal",
    }
}
fn log_capture_read_skipped(error: &clipmonger_platform::types::Error) {
    daemon_runtime_emit(
        clipmonger_core::runtime_log::Severity::Warn,
        "capture.read_skipped",
        &[
            ("operation", "capture_read"),
            ("class", runtime_platform_class(error)),
        ],
    );
}

fn runtime_origin(origin: &str) -> &'static str {
    match origin {
        "windows" => "windows",
        "x11" => "x11",
        "wayland" => "wayland",
        "gnome" => "gnome",
        "macos" => "macos",
        _ => "other",
    }
}

/// Largest `history.list` reply body: under the 1 MiB IPC frame with room
/// for the envelope.
const HISTORY_LIST_BUDGET: usize = 768 * 1024;

/// Largest permanent clip a `permanent.list` page of its own can carry, with
/// room left on the line for every hotkey.
const PERMANENT_ROW_MAX: usize = 900 * 1024;

/// How much of an omitted permanent body is sent for searching.
const PERMANENT_SEARCH_MAX: usize = 64 * 1024;

/// Largest `history.get` reply body: the line, less room for the envelope.
const REPLY_MAX: usize = clipmonger_ipc::proto::MAX_LINE_BYTES - 4096;

/// What each long string keeps in a clip too large to send whole.
const LONG_FIELD_MAX: usize = 4 * 1024;

/// What the format names keep in such a clip.
const FORMATS_MAX: usize = 64 * 1024;

/// The bytes `value` takes on the IPC line.
fn wire_size(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |v| v.len())
}

/// Cut a clip's `search_text` so that the serialized clip takes at most
/// [`HISTORY_LIST_BUDGET`] bytes, and mark it `search_text_cut`. Returns the
/// new size, or `None` when the rest of the clip is too large by itself.
fn cut_search_text(clip: &mut Value) -> Option<usize> {
    let clip = clip.as_object_mut()?;
    let Some(Value::String(mut text)) = clip.insert("search_text".into(), "".into()) else {
        return None;
    };
    clip.insert("search_text_cut".into(), true.into());
    let mut room = HISTORY_LIST_BUDGET.checked_sub(wire_size(clip))?;
    let mut end = 0;
    for (at, c) in text.char_indices() {
        // What JSON writes for the character: escapes are longer than it.
        let cost = match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' => 6,
            _ => c.len_utf8(),
        };
        if cost > room {
            break;
        }
        room -= cost;
        end = at + c.len_utf8();
    }
    text.truncate(end);
    clip.insert("search_text".into(), text.into());
    Some(wire_size(clip))
}

/// Shorten `value`, when a string, to at most [`LONG_FIELD_MAX`] bytes.
fn cut_string(value: &mut Value) -> bool {
    let Value::String(text) = value else {
        return false;
    };
    if text.len() <= LONG_FIELD_MAX {
        return false;
    }
    let mut end = LONG_FIELD_MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

/// Shorten every long field of a clip except `search_text`, and drop the
/// format names past [`FORMATS_MAX`]. Returns whether anything was lost.
fn cut_fields(clip: &mut Value) -> bool {
    let mut cut = false;
    for key in [
        "source_app",
        "source_os",
        "preview",
        "content_hash",
        "origin_dev",
        "origin",
    ] {
        cut |= clip.get_mut(key).is_some_and(cut_string);
    }
    cut |= clip
        .get_mut("rev")
        .and_then(|rev| rev.get_mut("dev"))
        .is_some_and(cut_string);
    if let Some(formats) = clip.get_mut("formats").and_then(Value::as_array_mut) {
        let before = formats.len();
        let mut bytes = 0_usize;
        formats.retain(|format| {
            bytes = bytes.saturating_add(wire_size(format) + 1);
            // The editor decides from these two what it may offer.
            bytes <= FORMATS_MAX
                || format.as_str().is_some_and(|mime| {
                    mime.len() <= 64 && (mime.starts_with("text/plain") || mime == "text/uri-list")
                })
        });
        cut |= formats.len() < before;
    }
    cut
}

/// Bring a serialized clip within [`HISTORY_LIST_BUDGET`]: the search text
/// is cut first, and the other fields only when they are too large without
/// it, which marks the clip `fields_cut`. Returns whether those were cut.
fn fit_clip(clip: &mut Value) -> bool {
    let size = wire_size(clip);
    if size <= HISTORY_LIST_BUDGET {
        return false;
    }
    let text = clip.get("search_text").map_or(0, wire_size);
    let cut = size.saturating_sub(text) > HISTORY_LIST_BUDGET && cut_fields(clip);
    if cut {
        // Before the text is fitted, so that the mark is part of the size.
        clip["fields_cut"] = true.into();
    }
    if wire_size(clip) > HISTORY_LIST_BUDGET {
        cut_search_text(clip);
    }
    cut
}

/// `permanent.groups {offset?}`: one page of the groups. `next_offset` is
/// there only when more follow.
fn groups_page(groups: &[clipmonger_core::store::PermGroup], params: &Value) -> Value {
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let mut next = usize::try_from(offset).map_or(groups.len(), |at| at.min(groups.len()));
    let mut page = Vec::new();
    let mut bytes = 0_usize;
    for g in &groups[next..] {
        let entry = serde_json::json!({"name": g.name, "system": g.system, "count": g.count});
        let size = wire_size(&entry) + 1;
        // A name no line could carry would stop the paging for ever.
        if size <= PERMANENT_ROW_MAX {
            if !page.is_empty() && bytes + size > HISTORY_LIST_BUDGET {
                break;
            }
            bytes += size;
            page.push(entry);
        }
        next += 1;
    }
    let mut reply = serde_json::json!({"groups": page});
    if next < groups.len() {
        reply["next_offset"] = next.into();
    }
    reply
}

/// Protocol tag written to the rendezvous file.
pub const PROTOCOL: &str = "ipc/v1";
#[cfg(linux_wayland)]
pub mod kwin;
#[cfg(any(linux_wayland, linux_x11))]
mod notify;
pub mod popup;
#[cfg(feature = "backend-windows")]
mod right_hold;
mod window_rect;

/// Reserved permanent id of the "paste as plain text" hotkey
/// (`popup.plain_paste_hotkey`). It rides along with the permanent clip
/// chords, so every hotkey owner (X11, Windows, macOS, the portal, the
/// GNOME extension) binds and delivers it without its own plumbing.
pub const PLAIN_PASTE_ID: uuid::Uuid =
    uuid::Uuid::from_u128(0x636c_6970_6d6f_6e67_0000_706c_6169_6e01);

/// Reserved permanent id of the "ignore next copy" hotkey
/// (`popup.ignore_next_hotkey`), bound and delivered like [`PLAIN_PASTE_ID`].
/// A press of it pastes nothing.
pub const IGNORE_NEXT_ID: uuid::Uuid =
    uuid::Uuid::from_u128(0x636c_6970_6d6f_6e67_0000_736b_6970_6e01);

/// Reserved permanent id of the "paste one by one" hotkey
/// (`popup.queue_hotkey`), bound and delivered like [`PLAIN_PASTE_ID`]. A
/// press pastes the next clip of the paste queue.
pub const PASTE_QUEUE_ID: uuid::Uuid =
    uuid::Uuid::from_u128(0x636c_6970_6d6f_6e67_0000_7175_6575_6501);
#[cfg(linux_wayland)]
pub mod portal;
#[cfg(linux_wayland)]
mod portal_raw;
#[cfg(linux_wayland)]
pub mod wlr;

/// Whether `$XDG_CURRENT_DESKTOP` names `desktop` (case ignored), e.g.
/// `GNOME` or `KDE`.
#[must_use]
pub fn current_desktop_is(desktop: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|current| current.split(':').any(|d| d.eq_ignore_ascii_case(desktop)))
}

/// Daemon crate version reported by `status`.
pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Note carried by every skeleton capability snapshot.
pub const SKELETON_NOTE: &str = "no backends in foundation skeleton";

/// Single-instance profile lock backed by `std::fs::File::try_lock`.
///
/// The lock file is `<profile>/daemon.lock`. A second `acquire` on the same
/// profile (same or other process) fails with a message containing
/// `already_running`. The lock releases when the guard drops.
pub struct DaemonLock {
    /// Held open for the guard lifetime; drop closes and releases.
    _file: fs::File,
}

impl DaemonLock {
    /// Acquire the exclusive profile lock.
    ///
    /// # Errors
    ///
    /// Returns an error containing `already_running` when another daemon
    /// holds the lock, or an I/O error when the profile cannot be prepared.
    pub fn acquire(profile_dir: &Path) -> Result<Self, CoreError> {
        fs::create_dir_all(profile_dir).map_err(CoreError::Io)?;
        let file = fs::File::create(profile_dir.join("daemon.lock")).map_err(CoreError::Io)?;
        file.try_lock().map_err(|_| CoreError::Unsupported {
            message: "already_running: another daemon holds the profile lock".to_string(),
        })?;
        Ok(Self { _file: file })
    }
}

/// Write `<profile>/rendezvous.json` as `{socket, protocol}` (never a token).
///
/// # Errors
///
/// Returns an I/O error when the profile dir or file cannot be written.
pub fn write_rendezvous(profile_dir: &Path, socket_path: &Path) -> Result<(), CoreError> {
    fs::create_dir_all(profile_dir).map_err(CoreError::Io)?;
    let body = serde_json::json!({
        "socket": socket_path.to_string_lossy(),
        "protocol": PROTOCOL,
    });
    let text = serde_json::to_string(&body).unwrap_or_else(|_| {
        format!(
            r#"{{"socket":"{}","protocol":"{PROTOCOL}"}}"#,
            socket_path.to_string_lossy()
        )
    });
    fs::write(profile_dir.join("rendezvous.json"), text).map_err(CoreError::Io)?;
    Ok(())
}

/// Read `<profile>/rendezvous.json`, returning `(socket_path, protocol)`.
///
/// # Errors
///
/// Returns an error when the file is missing or lacks a `socket` string.
pub fn read_rendezvous(profile_dir: &Path) -> Result<(PathBuf, String), CoreError> {
    let raw = fs::read_to_string(profile_dir.join("rendezvous.json")).map_err(CoreError::Io)?;
    let value: Value = serde_json::from_str(&raw).map_err(|e| CoreError::Config {
        message: format!("rendezvous is not JSON: {e}"),
    })?;
    let socket = value
        .get("socket")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Config {
            message: "rendezvous lacks a socket path".to_string(),
        })?;
    let protocol = value
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL)
        .to_string();
    Ok((PathBuf::from(socket), protocol))
}

// ---------------------------------------------------------------------------
// Elevated-helper routing (seg-04 S5, WIN-F6 audit)
// ---------------------------------------------------------------------------

/// Gesture-token TTL in ms (matches the backend helper contract; kept as a
/// literal here so the daemon builds without the backend on non-Windows).
pub const GESTURE_TTL_MS: i64 = 300_000;

#[derive(Debug)]
pub enum GestureError {
    Entropy(clipmonger_core::entropy::Error),
    Poisoned,
    Exhausted,
}

impl std::fmt::Display for GestureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GestureError::Entropy(e) => write!(f, "entropy unavailable: {e}"),
            GestureError::Poisoned => write!(f, "gesture store poisoned"),
            GestureError::Exhausted => write!(f, "gesture entropy exhausted"),
        }
    }
}

impl std::error::Error for GestureError {}

/// Append one JSONL audit event to `<profile>/audit.log`.
///
/// Callers pass metadata only (action, op hash, target exe name, ts,
/// result); payload bytes must never reach this function.
pub fn append_audit(profile_dir: &Path, event: Value) {
    if profile_dir.as_os_str().is_empty() {
        return;
    }
    let mut stamped = event;
    if history_lock::conversion::audit_without_hashes(profile_dir) {
        if let Some(fields) = stamped.as_object_mut() {
            fields.remove("op_hash");
        }
    }
    if stamped.get("ts").is_none() {
        stamped["ts"] = Value::from(now_ms());
    }
    let mut line = serde_json::to_string(&stamped).unwrap_or_default();
    if line.is_empty() {
        return;
    }
    line.push('\n');
    if fs::create_dir_all(profile_dir).is_err() {
        return;
    }
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    // A plugin can put a pipe there: opening it must not wait for a reader.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    if let Ok(mut file) = options.open(profile_dir.join("audit.log")) {
        if file.metadata().is_ok_and(|meta| meta.is_file()) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// The text of the audit log at `path`. A pipe put there is refused, not waited
/// for.
fn read_audit(path: &Path) -> std::io::Result<String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a file"));
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut file, &mut text)?;
    Ok(text)
}

/// Paste refusal while no verified elevated helper is connected.
#[cfg(all(windows, feature = "backend-windows"))]
const HELPER_NOT_RUNNING: &str = "unavailable: admin helper is not running";
/// The helper connection dropped during a job.
#[cfg(all(windows, feature = "backend-windows"))]
const HELPER_LOST: &str = "helper connection lost";
/// The helper did not answer within the job deadline (treated as hung).
#[cfg(all(windows, feature = "backend-windows"))]
const HELPER_TIMED_OUT: &str = "helper result timed out";
/// Refusal for a paste whose deadline passed before it could run.
#[cfg(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend))]
const PASTE_EXPIRED: &str = "unavailable: paste request expired";
/// Paste deadline: a clip picked in the popup (or a paste request without a
/// pick time) must be delivered within this many ms, else it is refused;
/// the helper enforces the same absolute deadline before injecting.
#[cfg(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend))]
const PASTE_DEADLINE_MS: i64 = 2_000;

/// Elevated-helper supervisor: an always-listening pipe server for the
/// elevated helper (UAC-launched worker or logon-task helper), peer
/// verification, liveness from the pipe itself (helper exit closes it, no
/// heartbeat needed), per-job deadlines, audit entries, refusal latching
/// into caps paste Degraded.
///
/// The library never launches the helper; the daemon binary's consent flow
/// does (manual QA leg, never automated).
pub struct HelperSupervisor {
    /// Whether a verified helper is connected right now.
    connected: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Job queue of the supervisor thread (Windows only; `None` until started).
    #[cfg(all(windows, feature = "backend-windows"))]
    jobs: Option<tokio::sync::mpsc::UnboundedSender<SupervisorJob>>,
}

/// One helper job handed to the supervisor thread.
#[cfg(all(windows, feature = "backend-windows"))]
struct SupervisorJob {
    /// Validated high-integrity target process id.
    target_pid: u32,
    /// Target top-level window the helper must paste into.
    target_hwnd: Option<i64>,
    /// Helper operation (text injection or paste chord).
    op: clipmonger_backend_windows::helper::JobOp,
    /// Input text bytes (UTF-8); empty for a paste-chord job.
    payload: String,
    /// Absolute deadline (unix ms); the job never runs after it.
    expires_ms: i64,
    /// Outcome channel back to the IPC handler.
    reply: std::sync::mpsc::Sender<Result<(), String>>,
}

impl HelperSupervisor {
    /// Idle supervisor with no helper connected.
    #[must_use]
    pub fn new() -> Self {
        Self {
            connected: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(all(windows, feature = "backend-windows"))]
            jobs: None,
        }
    }

    /// True while a verified helper is connected.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.connected.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Start the supervisor thread once (Windows only). It listens on the
    /// profile's helper pipe for the whole daemon lifetime, so a helper can
    /// attach whenever it starts (logon task or UAC consent).
    #[cfg(all(windows, feature = "backend-windows"))]
    pub fn start(&mut self, profile: &Path) {
        if self.jobs.is_some() {
            return;
        }
        let (jobs_tx, jobs_rx) = tokio::sync::mpsc::unbounded_channel::<SupervisorJob>();
        let connected = std::sync::Arc::clone(&self.connected);
        let profile = profile.to_path_buf();
        std::thread::spawn(move || helper_supervisor_thread(&profile, &connected, jobs_rx));
        self.jobs = Some(jobs_tx);
    }
}

impl Default for HelperSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

/// Supervisor thread body (Windows only): one current-thread runtime that
/// serves helper sessions back to back for the daemon lifetime.
#[cfg(all(windows, feature = "backend-windows"))]
#[allow(clippy::needless_pass_by_value)]
fn helper_supervisor_thread(
    profile: &Path,
    connected: &std::sync::atomic::AtomicBool,
    mut jobs: tokio::sync::mpsc::UnboundedReceiver<SupervisorJob>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            append_audit(
                profile,
                serde_json::json!({
                    "kind": "helper",
                    "action": "refused",
                    "result": format!("helper runtime failed: {e}"),
                }),
            );
            return;
        }
    };
    runtime.block_on(supervise_helper(profile, connected, &mut jobs));
}

/// Listen for the helper, verify it, serve one session, repeat. While no
/// verified helper is connected every job fails at once, so no paste can
/// queue up and run later against whatever window is focused by then.
#[cfg(all(windows, feature = "backend-windows"))]
async fn supervise_helper(
    profile: &Path,
    connected: &std::sync::atomic::AtomicBool,
    jobs: &mut tokio::sync::mpsc::UnboundedReceiver<SupervisorJob>,
) {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tokio::net::windows::named_pipe::{PipeMode, ServerOptions};

    let pipe_name = clipmonger_backend_windows::helper::persistent_pipe_name(profile);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("clipmonger-daemon"));
    let mut job_id: u64 = 0;
    let mut last_error = String::new();
    let mut mismatch_logged = false;
    loop {
        // Only this user (the elevated helper runs as the same user) and
        // SYSTEM may open the pipe; the peer binary is checked after connect.
        let created =
            clipmonger_backend_windows::sys::OwnerOnlySecurity::new().and_then(|mut security| {
                let mut options = ServerOptions::new();
                options
                    .first_pipe_instance(true)
                    .max_instances(1)
                    .reject_remote_clients(true)
                    .pipe_mode(PipeMode::Byte);
                // Safety: the attributes and their descriptor outlive the call.
                #[allow(unsafe_code)]
                unsafe {
                    options.create_with_security_attributes_raw(&pipe_name, security.as_ptr())
                }
                .map_err(|e| e.to_string())
            });
        let server = match created {
            Ok(server) => server,
            Err(e) => {
                // The previous instance may still be closing, or another
                // process holds the name; report each distinct error once.
                let message = format!("helper pipe failed: {e}");
                if message != last_error {
                    append_audit(
                        profile,
                        serde_json::json!({"kind": "helper", "action": "pipe_error", "result": message}),
                    );
                    last_error = message;
                }
                if !fail_jobs_for(jobs, Duration::from_millis(500)).await {
                    return;
                }
                continue;
            }
        };
        last_error.clear();
        match wait_for_helper(&server, jobs).await {
            None => return,
            Some(false) => {
                if !fail_jobs_for(jobs, Duration::from_millis(50)).await {
                    return;
                }
                continue;
            }
            Some(true) => {}
        }
        if !helper_peer_ok(&server, &exe) {
            // A foreign or stale helper keeps retrying; audit it once per
            // streak instead of once per attempt.
            if !mismatch_logged {
                append_audit(
                    profile,
                    serde_json::json!({"kind": "helper", "action": "alert", "result": "peer mismatch"}),
                );
                mismatch_logged = true;
            }
            drop(server);
            if !fail_jobs_for(jobs, Duration::from_secs(2)).await {
                return;
            }
            continue;
        }
        mismatch_logged = false;
        connected.store(true, Ordering::SeqCst);
        append_audit(
            profile,
            serde_json::json!({"kind": "helper", "action": "connected", "result": "ok"}),
        );
        let keep_running = serve_helper_session(server, profile, jobs, &mut job_id).await;
        connected.store(false, Ordering::SeqCst);
        append_audit(
            profile,
            serde_json::json!({"kind": "helper", "action": "disconnected", "result": "pipe closed"}),
        );
        if !keep_running {
            return;
        }
    }
}

/// Wait for a helper to connect; jobs arriving meanwhile fail at once.
/// `None` means the job queue closed (daemon stopping).
#[cfg(all(windows, feature = "backend-windows"))]
async fn wait_for_helper(
    server: &tokio::net::windows::named_pipe::NamedPipeServer,
    jobs: &mut tokio::sync::mpsc::UnboundedReceiver<SupervisorJob>,
) -> Option<bool> {
    let connect = server.connect();
    tokio::pin!(connect);
    loop {
        tokio::select! {
            result = &mut connect => return Some(result.is_ok()),
            job = jobs.recv() => {
                let job = job?;
                let _ = job.reply.send(Err(HELPER_NOT_RUNNING.to_string()));
            }
        }
    }
}

/// Fail every job for `wait` (no helper to serve them); false when the job
/// queue closed.
#[cfg(all(windows, feature = "backend-windows"))]
async fn fail_jobs_for(
    jobs: &mut tokio::sync::mpsc::UnboundedReceiver<SupervisorJob>,
    wait: std::time::Duration,
) -> bool {
    let pause = tokio::time::sleep(wait);
    tokio::pin!(pause);
    loop {
        tokio::select! {
            () = &mut pause => return true,
            job = jobs.recv() => {
                let Some(job) = job else {
                    return false;
                };
                let _ = job.reply.send(Err(HELPER_NOT_RUNNING.to_string()));
            }
        }
    }
}

/// Serve jobs over one verified helper connection until it closes; returns
/// false only when the job queue closed (daemon stopping).
#[cfg(all(windows, feature = "backend-windows"))]
async fn serve_helper_session(
    server: tokio::net::windows::named_pipe::NamedPipeServer,
    profile: &Path,
    jobs: &mut tokio::sync::mpsc::UnboundedReceiver<SupervisorJob>,
    job_id: &mut u64,
) -> bool {
    use tokio::io::AsyncBufReadExt as _;

    let (read_half, mut write_half) = tokio::io::split(server);
    // A dedicated reader turns the stream into whole lines; the helper
    // exiting closes the pipe, which closes this channel.
    let (lines_tx, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
    let reader = tokio::spawn(async move {
        let mut reader = tokio::io::BufReader::new(read_half);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    if lines_tx.send(line).is_err() {
                        return;
                    }
                }
            }
        }
    });
    let keep_running = loop {
        tokio::select! {
            job = jobs.recv() => {
                let Some(job) = job else {
                    break false;
                };
                if clipmonger_backend_windows::helper::job_expired(Some(job.expires_ms), now_ms()) {
                    // Queued behind a slow job: never deliver it late.
                    let _ = job.reply.send(Err(PASTE_EXPIRED.to_string()));
                    continue;
                }
                *job_id = job_id.wrapping_add(1);
                let started = std::time::Instant::now();
                let outcome = run_helper_job(&mut write_half, &mut lines, *job_id, &job).await;
                append_audit(
                    profile,
                    serde_json::json!({
                        "kind": "helper",
                        "action": "job",
                        "op_hash": fnv_hex(job.payload.as_bytes()),
                        "ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        "result": match &outcome {
                            Ok(()) => "ok".to_string(),
                            Err(e) => e.clone(),
                        },
                    }),
                );
                // A helper that misses its deadline is treated as hung: end
                // the session so status and the consent flow see it gone.
                let lost = matches!(&outcome, Err(e) if e == HELPER_LOST || e == HELPER_TIMED_OUT);
                let _ = job.reply.send(outcome);
                if lost {
                    break true;
                }
            }
            line = lines.recv() => {
                // Only late results of timed-out jobs land here; EOF ends
                // the session.
                if line.is_none() {
                    break true;
                }
            }
        }
    };
    reader.abort();
    // Let the aborted reader drop its pipe half before the caller creates
    // the next first-instance pipe under the same name.
    let _ = reader.await;
    keep_running
}

/// Send one job and wait for its matching result. The helper enforces the
/// same deadline, so nothing is injected after this side gives up.
#[cfg(all(windows, feature = "backend-windows"))]
async fn run_helper_job(
    write_half: &mut tokio::io::WriteHalf<tokio::net::windows::named_pipe::NamedPipeServer>,
    lines: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    job_id: u64,
    job: &SupervisorJob,
) -> Result<(), String> {
    use std::time::Duration;
    use tokio::io::AsyncWriteExt as _;

    let line =
        clipmonger_backend_windows::helper::encode_job(&clipmonger_backend_windows::helper::Job {
            job_id,
            target_pid: job.target_pid,
            op: job.op,
            payload: job.payload.clone(),
            target_hwnd: job.target_hwnd,
            expires_ms: Some(job.expires_ms),
        })
        .map_err(|e| format!("backend: {e}"))?;
    let written = tokio::time::timeout(Duration::from_secs(1), async {
        write_half.write_all(line.as_bytes()).await?;
        write_half.flush().await
    })
    .await;
    if !matches!(written, Ok(Ok(()))) {
        return Err(HELPER_LOST.to_string());
    }
    let remaining_ms = u64::try_from(job.expires_ms - now_ms()).unwrap_or(0);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(remaining_ms + 1_500);
    loop {
        let line = match tokio::time::timeout_at(deadline, lines.recv()).await {
            Ok(Some(line)) => line,
            Ok(None) => return Err(HELPER_LOST.to_string()),
            Err(_) => return Err(HELPER_TIMED_OUT.to_string()),
        };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("job_id").and_then(Value::as_u64) != Some(job_id) {
            continue;
        }
        if value.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        return Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("helper refused")
            .to_string());
    }
}

/// Verify the connected helper peer: image path must equal our own exe and
/// its token must be high-integrity. Mismatch drops the connection.
#[cfg(all(windows, feature = "backend-windows"))]
fn helper_peer_ok(server: &tokio::net::windows::named_pipe::NamedPipeServer, exe: &Path) -> bool {
    use std::os::windows::io::AsRawHandle as _;
    let Some(pid) = clipmonger_backend_windows::pipe_client_pid(server.as_raw_handle().cast())
    else {
        return false;
    };
    let own = exe.to_string_lossy().to_ascii_lowercase();
    let peer_ok = clipmonger_backend_windows::process_image_path(pid)
        .is_some_and(|image| image.to_ascii_lowercase() == own);
    peer_ok && clipmonger_backend_windows::process_token_high(pid) == Some(true)
}

/// Map a helper failure message to a wire error: refusals latch caps paste
/// Degraded, everything is audited with metadata only (never payloads).
#[cfg(all(windows, feature = "backend-windows"))]
fn helper_ipc_error(
    state: &DaemonState,
    target: &clipmonger_platform::types::PasteTarget,
    message: &str,
) -> IpcError {
    let profile = state
        .profile_dir
        .lock()
        .map_or_else(|_| PathBuf::new(), |dir| dir.clone());
    append_audit(
        &profile,
        serde_json::json!({
            "kind": "helper",
            "action": "route_error",
            "target": target.app.exe,
            "result": message,
        }),
    );
    if message.starts_with("elevation refused") {
        state.note_elevation_refused(message);
        IpcError::new("denied", format!("paste.execute: {message}"))
    } else if message.starts_with("unavailable") {
        IpcError::new("unavailable", format!("paste.execute: {message}"))
    } else {
        IpcError::new("backend", format!("paste.execute: {message}"))
    }
}

/// Skeleton capability aggregator over registered backend snapshots.
///
/// The foundation skeleton has no live backends: `snapshot` reports the
/// store-backed monitor as degraded and everything else unavailable with a
/// skeleton note. `set_extension_connected(false)` marks the (future) GNOME
/// entry unavailable via an extra note.
///
/// A live backend registers its typed [`BackendCaps`] via `register_backend`
/// (WIN-F3); the string `register` API is kept for non-platform reporters.
/// Once typed snapshots are present the skeleton levels are replaced by the
/// merged multi-backend view (seg-06 S8 dual-backend).
pub struct CapsAggregator {
    /// Backend snapshots by name, kept for future aggregation.
    registered: Mutex<HashMap<String, String>>,
    /// GNOME extension link state.
    extension_connected: Mutex<bool>,
    /// Whether this is a GNOME session on Linux: only there does a missing
    /// extension cost paste and capture, and only there is it noted.
    gnome_session: bool,
    /// Live typed backend snapshots by name (`windows`, `x11`, `wayland`).
    backends: Mutex<HashMap<String, BackendCaps>>,
}

/// Render a [`Level`] as the lowercase status string.
fn level_str(level: Level) -> &'static str {
    match level {
        Level::Full => "full",
        Level::Degraded => "degraded",
        Level::Unavailable => "unavailable",
    }
}

/// Render a [`PasteStrategy`] as the lowercase status string.
fn strategy_str(strategy: PasteStrategy) -> &'static str {
    match strategy {
        PasteStrategy::UnicodeInject => "unicode_inject",
        PasteStrategy::ClipboardRestore => "clipboard_restore",
        PasteStrategy::ElevatedRoute => "elevated_route",
        PasteStrategy::WriteAndToast => "write_and_toast",
        PasteStrategy::ExtensionAssisted => "extension_assisted",
        PasteStrategy::Unavailable => "unavailable",
    }
}

impl CapsAggregator {
    /// Create an aggregator with no extension connected and no backends,
    /// for the desktop this process runs in.
    #[must_use]
    pub fn new() -> Self {
        Self::for_desktop(cfg!(target_os = "linux") && current_desktop_is("gnome"))
    }

    /// Create an aggregator, stating whether this is a GNOME session (where
    /// a disconnected extension is noted).
    #[must_use]
    pub fn for_desktop(gnome_session: bool) -> Self {
        Self {
            registered: Mutex::new(HashMap::new()),
            extension_connected: Mutex::new(false),
            gnome_session,
            backends: Mutex::new(HashMap::new()),
        }
    }

    /// Whether this is a GNOME session ([`Self::for_desktop`]).
    #[must_use]
    pub fn gnome_session(&self) -> bool {
        self.gnome_session
    }

    /// Register one backend's capability summary under `name`.
    pub fn register(&self, name: String, summary: String) {
        if let Ok(mut map) = self.registered.lock() {
            map.insert(name, summary);
        }
    }

    /// Register one backend's typed capability snapshot under `name`.
    ///
    /// Re-registering the same name replaces that backend's entry only;
    /// other backends are untouched (dual-backend merge, seg-06 S8).
    /// Whether a live backend registered under `name` (`x11`, `wayland`).
    #[must_use]
    pub fn has_backend(&self, name: &str) -> bool {
        self.backends
            .lock()
            .is_ok_and(|backends| backends.contains_key(name))
    }

    pub fn register_backend(&self, name: &str, caps: BackendCaps) {
        if let Ok(mut backends) = self.backends.lock() {
            backends.insert(name.to_string(), caps);
        }
    }

    /// What the backend registered under `name` last reported.
    fn backend(&self, name: &str) -> Option<BackendCaps> {
        self.backends
            .lock()
            .ok()
            .and_then(|backends| backends.get(name).cloned())
    }

    /// Update one registered backend's paste strategy in place.
    pub fn set_paste_strategy(&self, name: &str, strategy: PasteStrategy) {
        if let Ok(mut backends) = self.backends.lock() {
            if let Some(caps) = backends.get_mut(name) {
                if caps.paste.strategy != PasteStrategy::ElevatedRoute {
                    caps.paste.strategy = strategy;
                }
            }
        }
    }

    fn update_backend(&self, name: &str, update: impl FnOnce(&mut BackendCaps)) {
        if let Ok(mut backends) = self.backends.lock() {
            if let Some(caps) = backends.get_mut(name) {
                update(caps);
            }
        }
    }

    /// Flip the GNOME extension link state.
    pub fn set_extension_connected(&self, connected: bool) {
        if let Ok(mut flag) = self.extension_connected.lock() {
            *flag = connected;
        }
    }

    /// The GNOME extension link state.
    #[must_use]
    pub fn extension_connected(&self) -> bool {
        self.extension_connected.lock().is_ok_and(|flag| *flag)
    }

    /// Aggregate snapshot as JSON (levels as lowercase strings).
    ///
    /// With live backends the top-level keys keep their existing shape with
    /// best-of levels, and a per-backend breakdown rides in the additive
    /// `backends` map.
    #[must_use]
    pub fn snapshot(&self) -> Value {
        let extension_up = self.extension_connected.lock().map_or(true, |f| *f);
        let note_extension = !extension_up && self.gnome_session;
        let backends = self
            .backends
            .lock()
            .map(|slot| slot.clone())
            .unwrap_or_default();
        if !backends.is_empty() {
            return Self::merged_snapshot(&backends, extension_up, note_extension);
        }
        let mut notes = vec![Value::from(SKELETON_NOTE)];
        if note_extension {
            notes.push(Value::from(
                "gnome extension disconnected: paste unavailable",
            ));
        }
        Self::without_unknown(serde_json::json!({
            "monitor": {"level": "degraded", "reason": SKELETON_NOTE},
            "transfer": {"level": "unavailable", "reason": SKELETON_NOTE},
            "hotkey": {"level": "unavailable", "reason": SKELETON_NOTE},
            "paste": {"level": "unavailable", "strategy": "unavailable", "reason": SKELETON_NOTE},
            "tray": {"level": "unavailable", "reason": SKELETON_NOTE},
            "autostart": false,
            "primary_selection": false,
            "extension_connected": extension_up,
            "notes": notes,
        }))
    }

    /// Leave out what the service cannot know: on Linux the tray belongs to
    /// the UI process.
    fn without_unknown(mut snapshot: Value) -> Value {
        if cfg!(target_os = "linux") {
            if let Some(fields) = snapshot.as_object_mut() {
                fields.remove("tray");
            }
        }
        snapshot
    }

    /// Render a typed backend snapshot into the status JSON shape;
    /// `note_extension` adds the GNOME extension-disconnected note.
    fn typed_snapshot(caps: &BackendCaps, extension_up: bool, note_extension: bool) -> Value {
        let mut notes: Vec<Value> = caps
            .notes
            .iter()
            .map(|note| Value::from(note.as_str()))
            .collect();
        if note_extension {
            notes.push(Value::from(
                "gnome extension disconnected: paste unavailable",
            ));
        }
        let reason = |level: Level| {
            if level == Level::Full {
                String::new()
            } else {
                caps.notes.join("; ")
            }
        };
        Self::without_unknown(serde_json::json!({
            "monitor": {"level": level_str(caps.monitor), "reason": reason(caps.monitor)},
            "transfer": {"level": level_str(caps.transfer), "reason": reason(caps.transfer)},
            "hotkey": {"level": level_str(caps.hotkey), "reason": reason(caps.hotkey)},
            "paste": {
                "level": level_str(caps.paste.level),
                "strategy": strategy_str(caps.paste.strategy),
                "reason": caps.paste.reason.clone(),
            },
            "tray": {"level": level_str(caps.tray), "reason": reason(caps.tray)},
            "autostart": caps.autostart,
            "primary_selection": caps.primary_selection,
            "extension_connected": extension_up,
            "notes": notes,
        }))
    }

    /// Rank a level for best-of merging (Full > Degraded > Unavailable).
    fn rank(level: Level) -> u8 {
        match level {
            Level::Full => 2,
            Level::Degraded => 1,
            Level::Unavailable => 0,
        }
    }

    /// Merge per-backend snapshots: top-level keys keep their shape with
    /// best-of levels, notes carry `[name]` prefixes, and the per-backend
    /// breakdown rides in the additive `backends` map.
    fn merged_snapshot(
        backends: &HashMap<String, BackendCaps>,
        extension_up: bool,
        note_extension: bool,
    ) -> Value {
        let mut names: Vec<&String> = backends.keys().collect();
        names.sort();
        let pick = |level: fn(&BackendCaps) -> Level| {
            names
                .iter()
                .map(|name| level(&backends[*name]))
                .max_by_key(|level| Self::rank(*level))
                .unwrap_or(Level::Unavailable)
        };
        let paste = names
            .iter()
            .map(|name| &backends[*name].paste)
            .max_by_key(|paste| Self::rank(paste.level));
        let mut prefixed_notes = Vec::new();
        for name in &names {
            for note in &backends[*name].notes {
                prefixed_notes.push(format!("[{name}] {note}"));
            }
        }
        let merged = BackendCaps {
            monitor: pick(|caps| caps.monitor),
            transfer: pick(|caps| caps.transfer),
            hotkey: pick(|caps| caps.hotkey),
            paste: paste
                .cloned()
                .unwrap_or(clipmonger_platform::types::PasteCaps {
                    level: Level::Unavailable,
                    strategy: PasteStrategy::Unavailable,
                    reason: String::new(),
                }),
            tray: pick(|caps| caps.tray),
            autostart: names.iter().any(|name| backends[*name].autostart),
            primary_selection: names.iter().any(|name| backends[*name].primary_selection),
            notes: prefixed_notes,
        };
        let mut snapshot = Self::typed_snapshot(&merged, extension_up, note_extension);
        let mut breakdown = serde_json::Map::new();
        for name in names {
            breakdown.insert(
                (*name).clone(),
                Self::typed_snapshot(&backends[name], extension_up, note_extension),
            );
        }
        snapshot["backends"] = Value::Object(breakdown);
        snapshot
    }
}

impl Default for CapsAggregator {
    fn default() -> Self {
        Self::new()
    }
}

/// Current wall-clock time in unix millis.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// Time for `last_used_ms`. History sorts on it and breaks ties by ID, so two
/// uses within one millisecond would let the newer clip ID win over the clip
/// used last.
fn recency_ms() -> i64 {
    static LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = now_ms();
    let mut last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let next = next_recency(last, now);
        match LAST.compare_exchange_weak(
            last,
            next,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// A `last` a second or more ahead means the clock was set back: follow the
/// clock instead of counting on from it.
fn next_recency(last: i64, now: i64) -> i64 {
    if last >= now && last - now < 1000 {
        last + 1
    } else {
        now
    }
}

/// Fresh capture ID, ordered within this process even in the same millisecond.
fn new_id() -> uuid::Uuid {
    uuid::Uuid::now_v7()
}

/// Trivial hex fingerprint of bytes for the stored `content_hash` field.
///
/// The store computes its own canonical dedupe hash from payloads; this only
/// fills the row metadata.
fn fnv_hex(bytes: &[u8]) -> String {
    format!("{:016x}", clipmonger_core::hash::fnv1a64(bytes))
}

/// Bounded wanted-format metadata for one oversized capture observation.
#[derive(Debug, Clone)]
pub struct OversizeEntry {
    /// Canonical MIME selected by the capture policy.
    pub mime: String,
    /// Actual normalized byte count when known; native/decoder errors use None.
    pub bytes_hint: Option<u64>,
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 && bytes.is_multiple_of(1024 * 1024) {
        format!("{} MiB", bytes / (1024 * 1024))
    } else if bytes >= 1024 && bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}

// Bound metadata before cloning any producer-controlled names or vectors.
const MAX_CAPTURE_FORMATS: usize = clipmonger_core::config::MAX_MONITOR_FORMATS;
/// Sanity cap on the formats an owner advertises, before filtering.
const MAX_CAPTURE_OFFERS: usize = 256;
const MAX_CAPTURE_MIME_BYTES: usize = 128;

fn valid_capture_mime(mime: &str) -> bool {
    !mime.is_empty()
        && mime.len() <= MAX_CAPTURE_MIME_BYTES
        && mime.contains('/')
        && mime
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
}

/// The wanted capture formats an observation offers, one entry per MIME
/// with its largest size hint.
/// Programs never recorded: `monitor.ignores` and `privacy.denylist`.
fn excluded_programs(config: &clipmonger_core::Config) -> Vec<String> {
    [&config.monitor.ignores[..], &config.privacy.denylist[..]].concat()
}

/// Why a read was refused: the ignore list, or a private marker.
fn read_refusal_reason(error: &clipmonger_platform::types::Error) -> &'static str {
    if matches!(error, clipmonger_platform::types::Error::CaptureAppExcluded) {
        "app"
    } else {
        "private"
    }
}

fn wanted_offers(
    event: &clipmonger_platform::types::CaptureEvent,
    cfg: &clipmonger_core::Config,
    keep: impl Fn(&str) -> bool,
) -> Vec<OversizeEntry> {
    let mut wanted: Vec<OversizeEntry> = Vec::new();
    for offer in event.offers.iter().take(MAX_CAPTURE_OFFERS) {
        if !valid_capture_mime(&offer.mime)
            || !keep(&offer.mime)
            || !capture::wanted_format(&offer.mime, &cfg.monitor.formats)
            || (cfg.privacy.strict && !capture::plain_text(&offer.mime))
        {
            continue;
        }
        if let Some(entry) = wanted.iter_mut().find(|entry| entry.mime == offer.mime) {
            entry.bytes_hint = entry.bytes_hint.max(offer.bytes_hint);
        } else {
            wanted.push(OversizeEntry {
                mime: offer.mime.clone(),
                bytes_hint: offer.bytes_hint,
            });
        }
    }
    if wanted.len() > MAX_CAPTURE_FORMATS {
        // Ordinary copies keep the owner's format preference when pasted again.
        wanted.sort_by_key(|entry| capture_offer_priority(&entry.mime));
        wanted.truncate(MAX_CAPTURE_FORMATS);
    }
    wanted
}

fn capture_offer_priority(mime: &str) -> u8 {
    if capture::plain_text(mime) {
        0
    } else if mime.starts_with("image/") {
        1
    } else {
        2
    }
}

/// Whether what was read under `before` is still what was reported. A check
/// that cannot be made counts against it.
fn capture_selection_kept<T: clipmonger_platform::traits::ClipboardTransfer>(
    transfer: &T,
    event: &clipmonger_platform::types::CaptureEvent,
    before: Option<&str>,
) -> clipmonger_platform::types::Result<()> {
    let Some(before) = before else {
        return Ok(());
    };
    match transfer.capture_read_guard_after(event, before)? {
        Some(after) if after != before => Err(clipmonger_platform::types::Error::CaptureChanged),
        _ => Ok(()),
    }
}

struct CaptureReadPlan {
    previous_read: bool,
    rules: capture_rules::CaptureDecision,
    cfg: clipmonger_core::Config,
    wanted: Vec<OversizeEntry>,
    /// Formats a rule leaves out that still have to be read.
    skipped: Vec<OversizeEntry>,
    /// The rules left nothing of this copy to read.
    emptied: bool,
}

#[derive(Default)]
struct FormatDrops {
    any: bool,
    text: bool,
}

impl FormatDrops {
    fn record(&mut self, mime: &str) {
        daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Info,
            "capture.format_dropped",
            &[(
                "class",
                clipmonger_core::config::format_class(mime).unwrap_or("unknown"),
            )],
        );
        self.any = true;
        self.text |= clipmonger_core::config::format_class(mime) == Some("text");
    }

    fn companion(&self, mime: &str) -> bool {
        self.text && clipmonger_core::config::text_companion(mime)
    }
}

fn limit_capture_offers(
    wanted: &mut Vec<OversizeEntry>,
    monitor: &clipmonger_core::config::MonitorConfig,
) -> FormatDrops {
    let mut dropped = FormatDrops::default();
    wanted.retain(|entry| {
        let drop = entry
            .bytes_hint
            .is_some_and(|bytes| monitor.exceeds_format_limit(&entry.mime, bytes));
        if drop {
            dropped.record(&entry.mime);
        }
        !drop
    });
    wanted.retain(|entry| !dropped.companion(&entry.mime));
    // Decide the text policy before reading or stubbing its rich-text copies.
    if monitor
        .format_limits
        .get("text")
        .is_some_and(|limit| *limit > 0)
    {
        wanted.sort_by_key(|entry| !capture::plain_text(&entry.mime));
    }
    dropped
}

fn bounded_oversize_entries(
    entries: &[OversizeEntry],
    cfg: &clipmonger_core::Config,
) -> (Vec<OversizeEntry>, FormatDrops) {
    let mut wanted: Vec<_> = entries
        .iter()
        .filter(|entry| valid_capture_mime(&entry.mime) && wanted_capture_mime(&entry.mime, cfg))
        .cloned()
        .collect();
    let drops = limit_capture_offers(&mut wanted, &cfg.monitor);
    let mut bounded: Vec<OversizeEntry> = Vec::new();
    for entry in &wanted {
        if let Some(previous) = bounded
            .iter_mut()
            .find(|previous| previous.mime == entry.mime)
        {
            previous.bytes_hint = previous.bytes_hint.max(entry.bytes_hint);
        } else {
            bounded.push(entry.clone());
        }
    }
    (bounded, drops)
}

fn known_capture_oversize(
    wanted: &[OversizeEntry],
    monitor: &clipmonger_core::config::MonitorConfig,
) -> Vec<OversizeEntry> {
    let text_pending = wanted.iter().any(|entry| capture::plain_text(&entry.mime))
        && monitor
            .format_limits
            .get("text")
            .is_some_and(|limit| *limit > 0);
    wanted
        .iter()
        .filter(|entry| !(text_pending && clipmonger_core::config::text_companion(&entry.mime)))
        .filter(|entry| {
            entry
                .bytes_hint
                .is_some_and(|bytes| clipmonger_core::policy::needs_stub(bytes, monitor.max_bytes))
        })
        .cloned()
        .collect()
}

/// Whether `mime` is an office suite's own document data: the OLE embed
/// source or object descriptor that `LibreOffice` and Microsoft Office offer
/// with a copy (Windows names arrive `x-os/`-prefixed, `LibreOffice` on Linux
/// uses its own MIME types).
fn office_document_offer(mime: &str) -> bool {
    let name = mime.strip_prefix("x-os/").unwrap_or(mime);
    matches!(
        name,
        "Embed Source"
            | "Object Descriptor"
            | "Star Embed Source (XML)"
            | "Star Object Descriptor (XML)"
    ) || name.starts_with("application/x-openoffice-embed-source")
        || name.starts_with("application/x-openoffice-objectdescriptor")
}

/// Take the image offers out of `wanted` when they only picture copied
/// office text: an office copy (a spreadsheet cell, a text selection)
/// offers a bitmap of the selection next to its text. Its document data is
/// not kept, so on paste an office app takes the bitmap over the text and
/// inserts a picture. The taken offers are returned for a fallback read.
fn take_office_rendering(
    event: &clipmonger_platform::types::CaptureEvent,
    wanted: &mut Vec<OversizeEntry>,
) -> Vec<OversizeEntry> {
    let office = event
        .offers
        .iter()
        .any(|offer| office_document_offer(&offer.mime));
    if !office || !wanted.iter().any(|entry| capture::plain_text(&entry.mime)) {
        return Vec::new();
    }
    let (images, rest) = std::mem::take(wanted)
        .into_iter()
        .partition(|entry| entry.mime.starts_with("image/"));
    *wanted = rest;
    images
}

/// Whether `payloads` hold plain text with something besides whitespace.
fn has_visible_text(payloads: &[(String, Vec<u8>)], drop_blank: bool) -> bool {
    if clipmonger_core::policy::should_drop_blank(drop_blank, &trim_text_terminators(payloads)) {
        return false;
    }
    payloads.iter().any(|(mime, bytes)| {
        capture::plain_text(mime)
            && String::from_utf8_lossy(bytes)
                .chars()
                .any(|c| !c.is_whitespace() && c != '\0')
    })
}

/// [`has_visible_text`] for choosing whether an office rendering is the copy
/// itself: while blank copies are dropped, text of only zero-width marks
/// leaves nothing to see but the picture.
fn has_text_beside_picture(payloads: &[(String, Vec<u8>)], drop_blank: bool) -> bool {
    has_visible_text(payloads, drop_blank)
        && (!drop_blank
            || payloads.iter().any(|(mime, bytes)| {
                capture::plain_text(mime)
                    && String::from_utf8_lossy(bytes)
                        .chars()
                        .any(|c| !c.is_whitespace() && !matches!(c, '\0' | '\u{200b}' | '\u{feff}'))
            }))
}

/// Drop reads that cannot be what their format says ([`plausible_payload`])
/// and report whether nothing is left. Windows makes its PNGs itself; other
/// paths relay what an app served.
fn nothing_plausible(origin: &str, payloads: &mut Vec<(String, Vec<u8>)>) -> bool {
    if origin != "windows" {
        payloads.retain(|(mime, bytes)| plausible_payload(mime, bytes));
    }
    payloads.is_empty()
}

/// What a backend names this content by, where it can.
fn event_token(event: &clipmonger_platform::types::CaptureEvent) -> Option<String> {
    event
        .selection_indicator
        .clone()
        .or_else(|| event.native_sequence.map(|sequence| sequence.to_string()))
}

/// Text of a refused copy read for its hash even below `monitor.max_bytes`.
const SENSITIVE_TEXT_MAX: u64 = 1024 * 1024;

/// Hash of a text payload with trailing NULs dropped, as it is stored.
fn sensitive_text_hash(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |last| last + 1);
    sha256_hex(&bytes[..end])
}

/// Whether captured `bytes` can be what `mime` says. A PNG must start
/// with its signature: a broken X11 INCR read once stored the tail of an
/// image as if it were the whole one.
fn plausible_payload(mime: &str, bytes: &[u8]) -> bool {
    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    mime != "image/png" || bytes.starts_with(PNG_SIGNATURE)
}

/// Window in which another capture path's stub is the same copy (the
/// dual-backend merge window, seg-06 S8).
const STUB_REPEAT_MS: i64 = 2_000;

/// Why the latest copy was not stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SkipNote {
    reason: &'static str,
    at_ms: i64,
    /// About a mouse selection, not the clipboard.
    selection: bool,
}

#[derive(Default)]
struct OversizeObservation {
    initial: bool,
    primary: bool,
    copy: Option<String>,
    /// The program the copy came from, when known.
    program: Option<String>,
}

impl OversizeObservation {
    fn from_event(event: &clipmonger_platform::types::CaptureEvent) -> Self {
        let copy = event
            .native_sequence
            .map(|sequence| format!("sequence:{sequence}"))
            .or_else(|| event.selection_indicator.clone())
            .map(|identity| format!("{:?}:{identity}", event.origin));
        Self {
            initial: event.initial,
            primary: event.origin == clipmonger_platform::types::CaptureOrigin::Primary,
            copy,
            program: clip_program(event.source_apps.iter().map(String::as_str)).map(str::to_string),
        }
    }
}

/// Programs that put older copies back on the clipboard: a clip must not be
/// taken from the program it was first copied in.
const CLIPBOARD_KEEPERS: [&str; 4] = ["klipper", "plasmashell", "xfce4-clipman", "copyq"];

/// The identity to keep with a clip: the first one known, which a rule can
/// match, unless it is a clipboard keeper's. A Windows path is cut to its file
/// name.
fn clip_program<'a>(mut ids: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    ids.find(|id| !id.trim().is_empty())
        .map(|id| id.rsplit_once('\\').map_or(id, |(_, name)| name))
        .filter(|program| {
            !CLIPBOARD_KEEPERS
                .iter()
                .any(|keeper| keeper.eq_ignore_ascii_case(program))
        })
}

/// One stored oversize stub, with metadata and any native copy identity.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StubSeen {
    origin: String,
    mimes: Vec<String>,
    metadata: String,
    copy: Option<String>,
    at_ms: i64,
}

impl StubSeen {
    fn new(origin: &str, entries: &[OversizeEntry], copy: Option<String>, at_ms: i64) -> Self {
        let mut mimes: Vec<String> = entries.iter().map(|entry| entry.mime.clone()).collect();
        mimes.sort();
        Self {
            origin: origin.to_string(),
            mimes,
            metadata: oversize_identity(entries),
            copy,
            at_ms,
        }
    }
}

/// Whether `next` is another capture path's report of the last stub's copy.
/// On GNOME Xorg one oversized copy is seen by the X11 watcher and by the
/// extension; a stub has no content for the payload merge to compare, so
/// formats, origin and timing decide. A later same-path recopy reaches store
/// dedupe and refreshes recency unless both reports identify the same copy.
fn repeat_stub(last: Option<&StubSeen>, next: &StubSeen) -> bool {
    last.is_some_and(|last| {
        if last.mimes != next.mimes {
            return false;
        }
        if last.origin == next.origin {
            if last.metadata != next.metadata {
                return false;
            }
            if let (Some(last), Some(next)) = (&last.copy, &next.copy) {
                return last == next;
            }
            return false;
        }
        (0..STUB_REPEAT_MS).contains(&next.at_ms.saturating_sub(last.at_ms))
    })
}

fn stub_preview(
    entries: &[OversizeEntry],
    max_bytes: u64,
    bounded_input: bool,
    translated: bool,
) -> String {
    use clipmonger_core::i18n::messages;
    let message = |id: &'static str, values: &[(&str, &dyn std::fmt::Display)]| {
        let text = if translated {
            messages::text(id)
        } else {
            messages::english(id).unwrap_or(id)
        };
        messages::fill(text, values)
    };
    let details = entries
        .iter()
        .take(3)
        .map(|entry| match entry.bytes_hint {
            Some(_) if bounded_input => message(
                "daemon.stub_over",
                &[("mime", &entry.mime), ("max", &max_bytes)],
            ),
            Some(bytes) => message(
                "daemon.stub_sized",
                &[("mime", &entry.mime), ("bytes", &bytes)],
            ),
            None => message("daemon.stub_unknown", &[("mime", &entry.mime)]),
        })
        .collect::<Vec<_>>()
        .join(", ");
    message(
        "daemon.stub_preview",
        &[("limit", &format_bytes(max_bytes)), ("details", &details)],
    )
    .chars()
    .take(200)
    .collect()
}

fn strict_oversize_requires_skip(entries: &[OversizeEntry], cfg: &clipmonger_core::Config) -> bool {
    cfg.privacy.strict
        && entries.iter().any(|entry| {
            capture::wanted_format(&entry.mime, &cfg.monitor.formats)
                && !capture::plain_text(&entry.mime)
        })
        && !entries.iter().any(|entry| {
            capture::wanted_format(&entry.mime, &cfg.monitor.formats)
                && capture::plain_text(&entry.mime)
        })
}

fn matches_startup_stub(
    store: &Store,
    entries: &[OversizeEntry],
    max_bytes: u64,
) -> Result<bool, IpcError> {
    // Versions that stored these stubs wrote the label in English.
    let preview = stub_preview(entries, max_bytes, false, false);
    // A three-format legacy label cannot reveal whether more formats were
    // omitted; a full-length label may also have been truncated.
    let legacy_identity =
        (entries.len() < 3 && preview.chars().count() < 200).then(|| fnv_hex(preview.as_bytes()));
    store
        .contains_stub(
            &oversize_identity(entries),
            legacy_identity.as_deref(),
            &preview,
        )
        .map_err(|error| IpcError::new(error.code(), error.to_string()))
}

fn capture_write_payloads(
    items: &[(String, Vec<u8>)],
    cfg: &clipmonger_core::Config,
) -> Vec<(String, Vec<u8>)> {
    use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
    let event = CaptureEvent {
        ignored_app: false,
        origin: CaptureOrigin::Clipboard,
        sensitive: false,
        initial: false,
        native_sequence: None,
        selection_indicator: None,
        source_apps: vec![],
        offers: items
            .iter()
            .take(MAX_CAPTURE_OFFERS)
            .map(|(mime, _)| FormatOffer {
                mime: mime.clone(),
                bytes_hint: None,
            })
            .collect(),
    };
    wanted_offers(&event, cfg, |_| true)
        .into_iter()
        .filter_map(|entry| items.iter().find(|(mime, _)| *mime == entry.mime).cloned())
        .collect()
}

// A refused payload is never read just to recognize an echo. Its MIME and
// known size still distinguish unrelated all-limited copies cheaply.
#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend,
    test
))]
fn limited_payload_identity(payloads: &[(String, Vec<u8>)]) -> String {
    oversize_identity(
        &payloads
            .iter()
            .map(|(mime, bytes)| OversizeEntry {
                mime: mime.clone(),
                bytes_hint: Some(bytes.len() as u64),
            })
            .collect::<Vec<_>>(),
    )
}

#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend,
    test
))]
fn limited_mime_identity(payloads: &[(String, Vec<u8>)]) -> String {
    oversize_identity(
        &payloads
            .iter()
            .map(|(mime, _)| OversizeEntry {
                mime: mime.clone(),
                bytes_hint: None,
            })
            .collect::<Vec<_>>(),
    )
}

/// The identity by which a capture of our own write is recognised.
fn write_identity(payloads: &[(String, Vec<u8>)]) -> String {
    let native = |mime: &str| mime.starts_with("x-os/") || mime.starts_with("x-os:");
    if !payloads.iter().any(|(mime, _)| native(mime)) {
        return clipmonger_core::hash::content_hash(payloads);
    }
    // A content hash leaves native formats out. Renamed, they count: a copy
    // with the same text and other native bytes is not our write.
    let renamed: Vec<_> = payloads
        .iter()
        .map(|(mime, bytes)| {
            let prefix = if native(mime) { "native:" } else { "" };
            (format!("{prefix}{mime}"), bytes.clone())
        })
        .collect();
    clipmonger_core::hash::content_hash(&renamed)
}

#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend
))]
fn filtered_write_hash(
    payloads: &mut Vec<(String, Vec<u8>)>,
    monitor: &clipmonger_core::config::MonitorConfig,
) -> String {
    let before = limited_payload_identity(payloads);
    monitor.filter_format_limits(payloads);
    if payloads.is_empty() {
        before
    } else {
        write_identity(payloads)
    }
}

fn oversize_identity(entries: &[OversizeEntry]) -> String {
    let mut metadata: Vec<_> = entries
        .iter()
        .map(|entry| (&entry.mime, entry.bytes_hint))
        .collect();
    metadata.sort();
    // The full metadata, unlike the bounded preview, distinguishes every format.
    let metadata = serde_json::to_vec(&metadata).expect("oversize metadata serializes");
    clipmonger_core::hash::content_hash(&[("application/x-clipmonger-oversize".into(), metadata)])
}

#[allow(clippy::too_many_arguments)]
fn store_stub(
    store: &Store,
    origin: &str,
    entries: &[OversizeEntry],
    max_bytes: u64,
    now: i64,
    mut random: impl FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
    bounded_input: bool,
    source_app: Option<&str>,
) -> Result<uuid::Uuid, IpcError> {
    if let Some(id) = store
        .bump_stub(&oversize_identity(entries), now)
        .map_err(|error| IpcError::new(error.code(), error.to_string()))?
    {
        return Ok(id);
    }
    // Existing OS entropy is fallible on every platform. No timestamp, /proc
    // or counter fallback: failure must happen before any Store write.
    let high = random().map_err(|error| IpcError::new("unavailable", error.to_string()))?;
    let low = random().map_err(|error| IpcError::new("unavailable", error.to_string()))?;
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&high.to_be_bytes());
    bytes[8..].copy_from_slice(&low.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let id = uuid::Uuid::from_bytes(bytes);
    let preview = stub_preview(entries, max_bytes, bounded_input, true);
    // The same bounded label is searchable; formats are reconstructed from
    // payload rows by Store, so a true stub has formats=[], including in IPC.
    let clip_json = serde_json::json!({
        "id": id,
        "created_ms": now,
        "source_app": source_app,
        "source_os": origin,
        "pinned": false,
        "removed": false,
        "preview": preview,
        "search_text": format!("{preview}\ntoo large"),
        "formats": [],
        "bytes_total": 0,
        "content_hash": oversize_identity(entries),
        "rev": {"wall_ms": now, "dev": "daemon", "ctr": 0},
        "last_used_ms": now,
        "origin_dev": "daemon",
        "origin": origin,
    });
    let clip = serde_json::from_value(clip_json)
        .map_err(|error| IpcError::new("internal", format!("stub build failed: {error}")))?;
    store
        .insert_metadata_capture(&clip)
        .map_err(|error| IpcError::new(error.code(), error.to_string()))?;
    Ok(id)
}

fn with_pasteable_payloads<T>(
    payloads: &[(String, Vec<u8>)],
    deliver: impl FnOnce() -> Result<T, IpcError>,
) -> Result<T, IpcError> {
    if payloads.is_empty() {
        return Err(IpcError::new(
            "unavailable",
            "paste.execute: clip has no pasteable payload (too large)".to_string(),
        ));
    }
    deliver()
}

struct CaptureReportMetadata<'a> {
    source_app: Option<&'a str>,
    source_apps: Vec<&'a str>,
    offers: &'a [Value],
    truncated: &'a [Value],
    payloads: &'a Value,
    mimes: Vec<&'a str>,
    blob_text_dropped: bool,
}

fn invalid_report_metadata() -> IpcError {
    IpcError::new(
        "backend",
        "capture.report: invalid bounded metadata".to_string(),
    )
}

fn bounded_report_array(value: Option<&Value>) -> Result<&[Value], IpcError> {
    match value {
        None => Ok(&[]),
        Some(Value::Array(items)) if items.len() <= MAX_CAPTURE_FORMATS => Ok(items),
        _ => Err(invalid_report_metadata()),
    }
}

fn report_source_identities(event: &Value) -> Result<(Option<&str>, Vec<&str>), IpcError> {
    let source_app = match event.get("source_app") {
        None | Some(Value::Null) => None,
        Some(Value::String(app)) if app.len() <= 256 && !app.chars().any(char::is_control) => {
            Some(app.as_str())
        }
        _ => return Err(invalid_report_metadata()),
    };
    let mut source_apps = Vec::new();
    if let Some(value) = event.get("source_apps") {
        let values = value
            .as_array()
            .filter(|values| values.len() <= 16)
            .ok_or_else(invalid_report_metadata)?;
        for value in values {
            if let Some(app) = value
                .as_str()
                .filter(|app| app.len() <= 256 && !app.chars().any(char::is_control))
            {
                source_apps.push(app);
            } else {
                static LOGGED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    daemon_runtime_emit(
                        clipmonger_core::runtime_log::Severity::Warn,
                        "capture.invalid_source_identity",
                        &[],
                    );
                }
            }
        }
    }
    source_apps.extend(source_app);
    Ok((source_app, source_apps))
}

fn report_program<'a>(meta: &CaptureReportMetadata<'a>) -> Option<&'a str> {
    clip_program(
        meta.source_app
            .into_iter()
            .chain(meta.source_apps.iter().copied()),
    )
}

fn read_report_metadata(params: &Value) -> Result<CaptureReportMetadata<'_>, IpcError> {
    let event = params.get("event").unwrap_or(&Value::Null);
    let (source_app, source_apps) = report_source_identities(event)?;
    let offers = bounded_report_array(event.get("offers"))?;
    let truncated =
        bounded_report_array(event.get("truncated").or_else(|| params.get("truncated")))?;
    let payloads = params
        .get("payloads")
        .or_else(|| event.get("payloads"))
        .unwrap_or(&Value::Null);
    match payloads {
        Value::Object(map) if map.len() <= MAX_CAPTURE_FORMATS => {}
        Value::Array(items) if items.len() <= MAX_CAPTURE_FORMATS => {}
        Value::Null => {}
        _ => return Err(invalid_report_metadata()),
    }
    // All three containers are bounded before constructing this borrowed list.
    let mut mimes = Vec::new();
    let mut add = |mime| -> Result<(), IpcError> {
        if !valid_capture_mime(mime) {
            return Err(invalid_report_metadata());
        }
        mimes.push(mime);
        Ok(())
    };
    for offer in offers {
        add(offer
            .get("mime")
            .and_then(Value::as_str)
            .ok_or_else(invalid_report_metadata)?)?;
        if let Some(size) = offer.get("bytes_hint") {
            // GNOME's existing JS-number contract cannot represent larger exact integers.
            if !size.is_null()
                && size
                    .as_u64()
                    .is_none_or(|bytes| bytes > 9_007_199_254_740_991)
            {
                return Err(invalid_report_metadata());
            }
        }
    }
    for value in truncated {
        add(value.as_str().ok_or_else(invalid_report_metadata)?)?;
    }
    match payloads {
        Value::Object(map) => {
            for mime in map.keys() {
                add(mime)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                add(item
                    .get("mime")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid_report_metadata)?)?;
            }
        }
        _ => {}
    }
    Ok(CaptureReportMetadata {
        source_app,
        source_apps,
        offers,
        truncated,
        payloads,
        mimes,
        blob_text_dropped: false,
    })
}

fn wanted_capture_mime(mime: &str, cfg: &clipmonger_core::Config) -> bool {
    capture::wanted_format(mime, &cfg.monitor.formats)
        && (!cfg.privacy.strict || capture::plain_text(mime))
}

/// Klipper marks the copy it puts on an empty clipboard (after the owning
/// app quit or the screen unlocked) with this type.
const KLIPPER_REFILL_MIME: &str = "application/x-kde-onlyReplaceEmpty";

/// The empty text a removed clip was replaced with ([`live_clipboard`]).
fn cleared_clipboard(event: &clipmonger_platform::types::CaptureEvent) -> bool {
    use clipmonger_platform::live::CLEARED_MARKER;
    event
        .offers
        .iter()
        .any(|offer| offer.mime.strip_prefix("x-os/").unwrap_or(&offer.mime) == CLEARED_MARKER)
}

/// Klipper refilling an empty clipboard with an older item: not a new copy.
/// Capturing it would move that item back to the top of the history.
/// On X11 the marker arrives as an unknown target, `x-os/`-prefixed.
fn klipper_refill(event: &clipmonger_platform::types::CaptureEvent) -> bool {
    event
        .offers
        .iter()
        .any(|offer| offer.mime.strip_prefix("x-os/").unwrap_or(&offer.mime) == KLIPPER_REFILL_MIME)
}

/// The merge key, offered MIME types and clock of one observation.
#[cfg(linux_wayland)]
fn merge_observation(payloads: &[(String, Vec<u8>)]) -> (String, Vec<String>, u64) {
    (
        clipmonger_backend_wayland::merge::MergeKey::of(payloads),
        payloads.iter().map(|(mime, _)| mime.clone()).collect(),
        u64::try_from(now_ms().max(0)).unwrap_or_default(),
    )
}

fn strict_capture_requires_skip(
    event: &clipmonger_platform::types::CaptureEvent,
    cfg: &clipmonger_core::Config,
) -> bool {
    cfg.privacy.strict
        && event.offers.iter().any(|offer| {
            capture::wanted_format(&offer.mime, &cfg.monitor.formats)
                && !capture::plain_text(&offer.mime)
        })
        && !event.offers.iter().any(|offer| {
            capture::wanted_format(&offer.mime, &cfg.monitor.formats)
                && capture::plain_text(&offer.mime)
        })
}

fn short_windows_capture(origin: &str, min_len: u64, payloads: &[(String, Vec<u8>)]) -> bool {
    if origin != "windows" || min_len == 0 {
        return false;
    }
    let has_text = payloads.iter().any(|(mime, _)| capture::plain_text(mime));
    let short_text = payloads
        .iter()
        .filter(|(mime, _)| capture::plain_text(mime))
        .all(|(_, bytes)| (bytes.len() as u64) < min_len);
    // A picture is content whatever the length of the text beside it.
    let pictured = payloads
        .iter()
        .any(|(mime, bytes)| mime == "text/html" && has_img_tag(bytes));
    has_text
        && short_text
        && !pictured
        && payloads.iter().all(|(mime, _)| {
            capture::plain_text(mime) || matches!(mime.as_str(), "text/html" | "text/rtf")
        })
}

fn has_img_tag(html: &[u8]) -> bool {
    html.windows(5).any(|window| {
        window[..4].eq_ignore_ascii_case(b"<img")
            && (window[4].is_ascii_whitespace() || matches!(window[4], b'/' | b'>'))
    })
}

fn report_source_ignored(app: Option<&str>, cfg: &clipmonger_core::Config) -> bool {
    app.is_some_and(|app| {
        clipmonger_platform::paste_policy::desktop_program_matches(&[app], &cfg.privacy.denylist)
            || clipmonger_platform::paste_policy::desktop_program_matches(
                &[app],
                &cfg.monitor.ignores,
            )
    })
}

fn report_text_limited(meta: &CaptureReportMetadata<'_>, cfg: &clipmonger_core::Config) -> bool {
    meta.blob_text_dropped
        || meta.mimes.iter().any(|mime| {
            if !wanted_capture_mime(mime, cfg) || !capture::plain_text(mime) {
                return false;
            }
            if meta.offers.iter().any(|offer| {
                offer.get("mime").and_then(Value::as_str) == Some(mime)
                    && offer
                        .get("bytes_hint")
                        .and_then(Value::as_u64)
                        .is_some_and(|bytes| cfg.monitor.exceeds_format_limit(mime, bytes))
            }) {
                return true;
            }
            let encoded = match meta.payloads {
                Value::Object(map) => map.get(*mime).and_then(Value::as_str),
                Value::Array(items) => items
                    .iter()
                    .find(|item| item.get("mime").and_then(Value::as_str) == Some(mime))
                    .and_then(|item| {
                        item.get("inline_b64")
                            .or_else(|| item.get("data_b64"))
                            .or_else(|| item.get("b64"))
                    })
                    .and_then(Value::as_str),
                _ => None,
            };
            encoded.is_some_and(|encoded| {
                cfg.monitor
                    .exceeds_format_limit(mime, decoded_report_len(encoded))
            })
        })
}

fn decoded_report_len(encoded: &str) -> u64 {
    let padding = encoded
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count() as u64;
    (encoded.len() as u64)
        .saturating_div(4)
        .saturating_mul(3)
        .saturating_sub(padding)
}

fn report_format_limited(
    meta: &CaptureReportMetadata<'_>,
    mime: &str,
    cfg: &clipmonger_core::Config,
) -> bool {
    if report_text_limited(meta, cfg)
        && (clipmonger_core::config::text_companion(mime)
            || (mime.starts_with("image/")
                && meta.mimes.iter().any(|mime| office_document_offer(mime))))
    {
        return true;
    }
    meta.offers.iter().any(|offer| {
        offer.get("mime").and_then(Value::as_str) == Some(mime)
            && offer
                .get("bytes_hint")
                .and_then(Value::as_u64)
                .is_some_and(|bytes| cfg.monitor.exceeds_format_limit(mime, bytes))
    })
}

fn limited_report_identity(
    meta: &CaptureReportMetadata<'_>,
    cfg: &clipmonger_core::Config,
) -> String {
    let mut mimes = meta.mimes.clone();
    mimes.sort_unstable();
    mimes.dedup();
    let entries = mimes
        .into_iter()
        .filter(|mime| wanted_capture_mime(mime, cfg))
        .map(|mime| {
            let inline = match meta.payloads {
                Value::Object(map) => map.get(mime).and_then(Value::as_str),
                Value::Array(items) => items
                    .iter()
                    .find(|item| item["mime"].as_str() == Some(mime))
                    .and_then(|item| {
                        item.get("inline_b64")
                            .or_else(|| item.get("data_b64"))
                            .or_else(|| item.get("b64"))
                    })
                    .and_then(Value::as_str),
                _ => None,
            };
            let bytes_hint = meta
                .offers
                .iter()
                .filter(|offer| offer["mime"].as_str() == Some(mime))
                .filter_map(|offer| offer["bytes_hint"].as_u64())
                .filter(|size| *size > 0)
                .max()
                .or_else(|| inline.map(decoded_report_len));
            OversizeEntry {
                mime: mime.into(),
                bytes_hint,
            }
        })
        .collect::<Vec<_>>();
    oversize_identity(&entries)
}

fn report_oversize_entries(
    meta: &CaptureReportMetadata<'_>,
    cfg: &clipmonger_core::Config,
) -> Result<Vec<OversizeEntry>, IpcError> {
    let mut entries: Vec<OversizeEntry> = Vec::new();
    for value in meta.truncated {
        let mime = value.as_str().ok_or_else(invalid_report_metadata)?;
        if !wanted_capture_mime(mime, cfg)
            || report_format_limited(meta, mime, cfg)
            || entries.iter().any(|entry| entry.mime == mime)
        {
            continue;
        }
        let bytes_hint = meta
            .offers
            .iter()
            .filter(|offer| offer.get("mime").and_then(Value::as_str) == Some(mime))
            .filter_map(|offer| offer.get("bytes_hint").and_then(Value::as_u64))
            .max()
            .filter(|bytes| clipmonger_core::policy::needs_stub(*bytes, cfg.monitor.max_bytes));
        entries.push(OversizeEntry {
            mime: mime.to_string(),
            bytes_hint,
        });
    }
    for offer in meta.offers {
        let mime = offer
            .get("mime")
            .and_then(Value::as_str)
            .ok_or_else(invalid_report_metadata)?;
        let hint = offer.get("bytes_hint").and_then(Value::as_u64);
        if wanted_capture_mime(mime, cfg)
            && !report_format_limited(meta, mime, cfg)
            && hint.is_some_and(|bytes| {
                clipmonger_core::policy::needs_stub(bytes, cfg.monitor.max_bytes)
            })
            && !entries.iter().any(|entry| entry.mime == mime)
        {
            if entries.len() == MAX_CAPTURE_FORMATS {
                return Err(invalid_report_metadata());
            }
            entries.push(OversizeEntry {
                mime: mime.to_string(),
                bytes_hint: hint,
            });
        }
    }
    Ok(entries)
}

fn order_report_payloads(payloads: &mut [(String, Vec<u8>)], offers: &[Value]) {
    // Blob transport must not move large formats behind inline formats.
    payloads.sort_by_key(|(mime, _)| {
        offers
            .iter()
            .position(|offer| offer.get("mime").and_then(Value::as_str) == Some(mime.as_str()))
            .unwrap_or(offers.len())
    });
}

fn decode_report_payloads(
    meta: &CaptureReportMetadata<'_>,
    cfg: &clipmonger_core::Config,
    format_dropped: &mut bool,
    optional_images: bool,
    oversize_images: &mut Vec<OversizeEntry>,
) -> Result<Vec<(String, Vec<u8>)>, IpcError> {
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::new();
    let mut decode = |mime: &str, encoded: Option<&str>| -> Result<(), IpcError> {
        if !wanted_capture_mime(mime, cfg) || payloads.iter().any(|(previous, _)| previous == mime)
        {
            return Ok(());
        }
        if report_format_limited(meta, mime, cfg) {
            *format_dropped = true;
            return Ok(());
        }
        let optional = optional_images && mime.starts_with("image/");
        let Some(encoded) = encoded else {
            return if optional {
                Ok(())
            } else {
                Err(invalid_report_metadata())
            };
        };
        let decoded_len = decoded_report_len(encoded);
        if cfg.monitor.exceeds_format_limit(mime, decoded_len) {
            *format_dropped = true;
            return Ok(());
        }
        if optional && decoded_len > cfg.monitor.max_bytes {
            if !oversize_images.iter().any(|entry| entry.mime == mime) {
                oversize_images.push(OversizeEntry {
                    mime: mime.to_string(),
                    bytes_hint: Some(decoded_len),
                });
            }
            return Ok(());
        }
        if encoded.len() as u64
            > cfg
                .monitor
                .max_bytes
                .saturating_add(2)
                .saturating_div(3)
                .saturating_mul(4)
        {
            if optional {
                return Ok(());
            }
            return Err(IpcError::new(
                "backend",
                "capture.report: inline payload exceeds cap".to_string(),
            ));
        }
        let Some(bytes) = b64_decode(encoded) else {
            return if optional {
                Ok(())
            } else {
                Err(invalid_report_metadata())
            };
        };
        if bytes.len() as u64 > cfg.monitor.max_bytes {
            return if optional {
                Ok(())
            } else {
                Err(invalid_report_metadata())
            };
        }
        payloads.push((mime.to_string(), bytes));
        Ok(())
    };
    match meta.payloads {
        Value::Object(map) => {
            for (mime, encoded) in map {
                decode(mime, encoded.as_str())?;
            }
        }
        Value::Array(items) => {
            for item in items {
                let mime = item
                    .get("mime")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid_report_metadata)?;
                decode(
                    mime,
                    item.get("inline_b64")
                        .or_else(|| item.get("data_b64"))
                        .or_else(|| item.get("b64"))
                        .and_then(Value::as_str),
                )?;
            }
        }
        _ => {}
    }
    Ok(payloads)
}

/// Decode standard padded base64; `None` on any malformed input.
#[doc(hidden)]
#[must_use]
pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && !chunk[4 - pad..].iter().all(|&b| b == b'=')) {
            return None;
        }
        let mut vals = [0u8; 4];
        for (i, &b) in chunk.iter().enumerate() {
            vals[i] = if b == b'=' { 0 } else { value(b)? };
        }
        let triple = (u32::from(vals[0]) << 18)
            | (u32::from(vals[1]) << 12)
            | (u32::from(vals[2]) << 6)
            | u32::from(vals[3]);
        out.push(((triple >> 16) & 0xFF) as u8);
        if pad < 2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if pad < 1 {
            out.push((triple & 0xFF) as u8);
        }
    }
    Some(out)
}

// IPC chunks are independently padded, so use three-byte-aligned segment boundaries.
/// Standard padded base64 of `png` (any bytes), in frame-sized segments.
fn encode_thumbnail_png(png: &[u8]) -> String {
    let segment_len = clipmonger_ipc::proto::CHUNK_RAW_BYTES / 3 * 3;
    png.chunks(segment_len)
        .flat_map(clipmonger_ipc::framing::chunk_blob)
        .map(|chunk| chunk.data_b64)
        .collect()
}

/// Lowercase hex SHA-256 of `data` (self-contained FIPS 180-4).
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut padded = data.to_vec();
    let bit_len = u64::try_from(data.len())
        .unwrap_or(u64::MAX)
        .wrapping_mul(8);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    let (blocks, _) = padded.as_chunks::<64>();
    for block in blocks {
        let mut w = [0_u32; 64];
        let (words, _) = block.as_chunks::<4>();
        for (i, word) in words.iter().enumerate().take(16) {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
            state[0], state[1], state[2], state[3], state[4], state[5], state[6], state[7],
        );
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = String::with_capacity(64);
    for word in state {
        use std::fmt::Write as _;
        let _ = write!(out, "{word:08x}");
    }
    out
}

/// In-flight `blob.put` assembly for one `(clip, mime)` stream.
struct BlobAsm {
    data: Vec<u8>,
    next_seq: u64,
    updated_ms: i64,
    /// All chunks arrived and verified; waits for its `capture.report`.
    done: bool,
    /// The writes of ours begun before the first chunk: a later one is newer
    /// than this copy.
    writes: u64,
}

/// Apply one dotted config key (`section.field`) to `config`.
///
/// Known fields are typed by the `Config` serde shape; unknown fields are
/// preserved through its `extra` maps. Implemented via a JSON round-trip so
/// no TOML value type is needed here.
fn apply_config_key(
    config: &mut clipmonger_core::Config,
    key: &str,
    value: &Value,
) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("config.set: empty key".to_string());
    }
    let value = validated_config_value(key, value)?;
    let mut root = serde_json::to_value(&*config).map_err(|e| e.to_string())?;
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(format!("{key}: empty key segment"));
    }
    let mut cursor = &mut root;
    for part in &parts[..parts.len() - 1] {
        let obj = cursor
            .as_object_mut()
            .ok_or_else(|| format!("{key}: not an object"))?;
        cursor = obj
            .entry((*part).to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if !cursor.is_object() {
            *cursor = Value::Object(serde_json::Map::new());
        }
    }
    let last = parts[parts.len() - 1];
    cursor
        .as_object_mut()
        .ok_or_else(|| format!("{key}: not an object"))?
        .insert(last.to_string(), value);
    let mut candidate: clipmonger_core::Config =
        serde_json::from_value(root).map_err(|e| format!("{key}: {e}"))?;
    candidate.load_problems.clone_from(&config.load_problems);
    candidate.warned_newer_version = config.warned_newer_version;
    for entry in &candidate.popup.paste_chords {
        entry
            .chord
            .parse::<clipmonger_core::config::PasteMethod>()
            .map_err(|e| format!("popup.paste_chords: {e}"))?;
    }
    *config = candidate;
    Ok(())
}

/// Forget what was wrong with the file under `key`, which was just written.
fn settle_load_problems(config: &mut clipmonger_core::Config, key: &str) {
    config.file_fallback = None;
    let section = key.split_once('.').map_or(key, |(section, _)| section);
    config.load_problems.retain(|problem| {
        problem.key != "config.toml"
            && problem.key != section
            && problem.key != key
            && !problem
                .key
                .strip_prefix(key)
                .is_some_and(|suffix| suffix.starts_with('.') || suffix.starts_with('['))
    });
    // Rules are saved as written, so a broken one is still in the file.
    if key == "privacy" || key == "privacy.rules" {
        let problems = config.privacy.rule_problems();
        config.load_problems.extend(problems);
    }
}

// Validate the supplied edit only: unknown classes inherited from a file stay ignored.
fn validated_config_value(key: &str, value: &Value) -> Result<Value, String> {
    if key == "monitor.format_limits" {
        return format_limits_value(value);
    }
    if let Some(class) = key.strip_prefix("monitor.format_limits.") {
        format_limit_entry(class, value)?;
    }
    match key {
        "ui.native_notices" => flag_value(value)?,
        "ui.locale" => locale_value(value, true)?,
        "ui.fallback_locale" => locale_value(value, false)?,
        "ui" => {
            if let Some(notices) = value.get("native_notices") {
                flag_value(notices)?;
            }
            if let Some(locale) = value.get("locale") {
                locale_value(locale, true)?;
            }
            if let Some(fallback) = value.get("fallback_locale") {
                locale_value(fallback, false)?;
            }
        }
        _ => {}
    }
    let mut value = value.clone();
    if key == "monitor" {
        if let Some(limits) = value.get_mut("format_limits") {
            *limits = format_limits_value(limits)?;
        }
    }
    Ok(value)
}

fn flag_value(value: &Value) -> Result<(), String> {
    value
        .as_bool()
        .map(|_| ())
        .ok_or_else(|| "expected true or false".to_string())
}

/// A language tag, or "system" where following the system makes sense.
fn locale_value(value: &Value, system_allowed: bool) -> Result<(), String> {
    use clipmonger_core::i18n::{valid_tag, SYSTEM};
    match value.as_str() {
        Some(tag) if valid_tag(tag) || system_allowed && tag == SYSTEM => Ok(()),
        _ if system_allowed => Err("expected \"system\" or a language tag".to_string()),
        _ => Err("expected a language tag".to_string()),
    }
}

fn format_limits_value(value: &Value) -> Result<Value, String> {
    let limits = if let Some(text) = value.as_str() {
        clipmonger_core::config::parse_format_limits(text)?
    } else {
        let object = value.as_object().ok_or("expected class=bytes")?;
        let mut limits = std::collections::BTreeMap::new();
        for (class, bytes) in object {
            limits.extend(format_limit_entry(class, bytes)?);
        }
        limits
    };
    serde_json::to_value(limits).map_err(|e| e.to_string())
}

fn format_limit_entry(
    class: &str,
    bytes: &Value,
) -> Result<std::collections::BTreeMap<String, u64>, String> {
    use clipmonger_core::config::parse_format_limits;
    let probe = parse_format_limits(&format!("{class}=0"))?;
    if probe.len() != 1 || !probe.contains_key(class) {
        return Err(format!("unknown format class: {class}"));
    }
    parse_format_limits(&format!("{class}={bytes}"))
}

/// Outcome of storing real monitor payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreDecision {
    /// Inserted a new row.
    Stored(uuid::Uuid),
    /// Existing content moved to the top without inserting a row.
    MovedToTop(uuid::Uuid),
    /// Sensitive: counted in `privacy_skips`, no row written.
    Sensitive,
    /// Store write failed; carries metadata only, never payloads.
    Failed,
}

/// Keep a refusal with its observation rather than reading shared status later.
enum IngestOutcome {
    Stored(uuid::Uuid),
    /// Kept in memory until the history is unlocked.
    Held,
    Skipped(&'static str),
}

impl IngestOutcome {
    fn kept(&self) -> bool {
        matches!(self, Self::Stored(_) | Self::Held)
    }
}

struct StoreFailure {
    class: &'static str,
    code: String,
}
impl StoreFailure {
    fn fixed(class: &'static str) -> Self {
        Self {
            class,
            code: class.into(),
        }
    }
}

/// The popup chord another application holds, for the popup banner: a
/// backend note `hotkey Degraded: <chord>: denied: ...` (`set_hotkey_status`
/// with a refused registration) or the extension's `hotkey conflict: <chord>`
/// note. Refusals that are not a conflict (starting, connection errors) and
/// cleared conflicts yield `None`.
fn popup_hotkey_conflict(snapshot: &Value, extension_note: Option<&str>) -> Option<String> {
    let backend = snapshot
        .get("backends")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|backends| backends.values())
        .filter_map(|caps| caps.get("notes").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|note| {
            let (chord, why) = note.strip_prefix("hotkey Degraded: ")?.split_once(": ")?;
            why.starts_with("denied:").then(|| chord.to_string())
        });
    backend.or_else(|| {
        let rest = extension_note?.strip_prefix("hotkey conflict: ")?;
        let chord = rest.split_once(": ").map_or(rest, |(chord, _)| chord);
        (!chord.is_empty()).then(|| chord.to_string())
    })
}

/// Pure rule behind `DaemonState::xwayland_mirror`: drop X11-watcher
/// captures when another route owns capture on a Wayland session.
#[cfg(linux_x11)]
fn skip_x11_capture(origin: &str, x11_session: bool, other_capture_route: bool) -> bool {
    origin == "x11" && !x11_session && other_capture_route
}

/// Pure rule behind `DaemonState::extension_report_redundant`: drop GNOME
/// extension reports on an X11 session that runs the live X11 backend.
#[cfg(linux_x11)]
fn skip_extension_capture(x11_session: bool, x11_backend: bool) -> bool {
    x11_session && x11_backend
}

/// Text payloads without trailing NUL terminators: some X11 apps (GNOME Text
/// Editor's `text/plain` target) append one. Kept, it is pasted back and
/// makes the clip differ from the same text captured elsewhere, so copies
/// neither merge nor deduplicate.
fn trim_text_terminators(
    payloads: &[(String, Vec<u8>)],
) -> std::borrow::Cow<'_, [(String, Vec<u8>)]> {
    let is_text = |mime: &str| mime.trim_start().to_ascii_lowercase().starts_with("text/");
    if !payloads
        .iter()
        .any(|(mime, bytes)| is_text(mime) && bytes.last() == Some(&0))
    {
        return std::borrow::Cow::Borrowed(payloads);
    }
    std::borrow::Cow::Owned(
        payloads
            .iter()
            .map(|(mime, bytes)| {
                let end = if is_text(mime) {
                    bytes
                        .iter()
                        .rposition(|byte| *byte != 0)
                        .map_or(0, |last| last + 1)
                } else {
                    bytes.len()
                };
                (mime.clone(), bytes[..end].to_vec())
            })
            .collect(),
    )
}

/// Store monitor payloads with an independent ID and the capture time as metadata.
/// Sensitive events only bump `privacy_skips`.
#[cfg(test)]
fn store_payloads(
    store: &Store,
    origin: &str,
    sensitive: bool,
    payloads: &[(String, Vec<u8>)],
    now: i64,
) -> (StoreDecision, Option<StoreFailure>) {
    store_payloads_from(store, origin, sensitive, payloads, now, None)
}

fn store_payloads_from(
    store: &Store,
    origin: &str,
    sensitive: bool,
    payloads: &[(String, Vec<u8>)],
    now: i64,
    source_app: Option<&str>,
) -> (StoreDecision, Option<StoreFailure>) {
    if sensitive {
        let _ = store.record_privacy_skip();
        return (StoreDecision::Sensitive, None);
    }
    if payloads.is_empty() {
        return (
            StoreDecision::Failed,
            Some(StoreFailure::fixed("no_payload")),
        );
    }
    let (preview, search_text) = clipmonger_core::plain_text::preview_and_search_text(payloads);
    let formats: Vec<String> = payloads.iter().map(|(mime, _)| mime.clone()).collect();
    let bytes_total: u64 = payloads.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    let clip_json = serde_json::json!({
        "id": new_id(),
        "created_ms": now,
        "source_app": source_app,
        "source_os": origin,
        "pinned": false,
        "removed": false,
        "preview": preview,
        "search_text": search_text,
        "formats": formats,
        "bytes_total": bytes_total,
        // Left empty: the store fills in the canonical content hash.
        "content_hash": "",
        "rev": {"wall_ms": now, "dev": "daemon", "ctr": 0},
        "last_used_ms": now,
        "origin_dev": "daemon",
        "origin": origin,
    });
    let clip: clipmonger_core::model::Clip = match serde_json::from_value(clip_json) {
        Ok(clip) => clip,
        Err(_) => {
            return (
                StoreDecision::Failed,
                Some(StoreFailure::fixed("clip_build")),
            );
        }
    };
    match store.insert_clip(&clip, payloads) {
        Ok(outcome) => {
            use clipmonger_core::store::InsertOutcome;
            let decision = match outcome {
                InsertOutcome::Inserted(id) | InsertOutcome::Stubbed(id) => {
                    StoreDecision::Stored(id)
                }
                InsertOutcome::MovedToTop(id) => StoreDecision::MovedToTop(id),
            };
            if let StoreDecision::Stored(id) | StoreDecision::MovedToTop(id) = decision {
                clip_files::record(store, id, payloads);
            }
            (decision, None)
        }
        Err(e) => (
            StoreDecision::Failed,
            Some(StoreFailure {
                class: clipmonger_core::runtime_log::core_class(&e),
                code: clipmonger_core::runtime_log::core_code(&e),
            }),
        ),
    }
}

/// The clip the latest monitor capture stored or bumped, with the formats that
/// copy had.
type LastCapture = (uuid::Uuid, Vec<String>);

fn newest_capture_contains(
    store: &Store,
    payloads: &[(String, Vec<u8>)],
) -> Result<bool, IpcError> {
    let newest = store.list_history(1, 0, false).map_err(compare_error)?;
    let Some(clip) = newest.first() else {
        return Ok(false);
    };
    clip_contains(store, clip.id, &clip.formats, payloads)
}

fn compare_error(_: CoreError) -> IpcError {
    IpcError::new("unavailable", "capture history query failed".into())
}

/// Only strict format subsets can be an owner-exit echo. Check the formats
/// first, then read only the compared payloads: this holds the database lock.
fn clip_contains(
    store: &Store,
    id: uuid::Uuid,
    formats: &[String],
    payloads: &[(String, Vec<u8>)],
) -> Result<bool, IpcError> {
    let plain = |mime: &str| clipmonger_core::config::format_class(mime) == Some("text");
    if payloads.is_empty()
        || payloads.len() >= formats.len()
        || !payloads.iter().all(|(mime, _)| {
            formats
                .iter()
                .any(|old_mime| mime == old_mime || (plain(mime) && plain(old_mime)))
        })
    {
        return Ok(false);
    }
    'incoming: for (mime, bytes) in payloads {
        let textual = mime.starts_with("text/")
            || matches!(
                clipmonger_core::config::format_class(mime),
                Some("text" | "rtf")
            );
        // Room for a CR before every line feed and a byte order mark.
        let cap = if textual {
            bytes.len().saturating_mul(2).saturating_add(8)
        } else {
            bytes.len()
        };
        // Dedupe can bump a clip that spells plain text differently.
        let aliases: &[&str] = if plain(mime) {
            &["text/plain", "text/plain;charset=utf-8", "UTF8_STRING"]
        } else {
            &[]
        };
        let stored = formats
            .iter()
            .map(String::as_str)
            .filter(|old| *old == mime || (plain(mime) && plain(old)));
        for old_mime in stored.chain(aliases.iter().copied()) {
            let old = match store.get_payload(id, old_mime, cap) {
                Ok(Some(old)) => old.data,
                // Absent, removed, or too long to be the same content.
                Ok(None) | Err(CoreError::TooLarge { .. }) => continue,
                Err(error) => return Err(compare_error(error)),
            };
            if old == *bytes || (textual && comparable_text(&old).eq(comparable_text(bytes))) {
                continue 'incoming;
            }
        }
        return Ok(false);
    }
    Ok(true)
}

/// Text without a UTF-8 byte order mark and with CR or CRLF read as LF:
/// clipboard owners change both when they hand a copy over on exit.
fn comparable_text(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut after_cr = false;
    bytes.iter().filter_map(move |&byte| {
        let skip = after_cr && byte == b'\n';
        after_cr = byte == b'\r';
        (!skip).then_some(if byte == b'\r' { b'\n' } else { byte })
    })
}

fn capture_store_error(origin: &str, reason: Option<StoreFailure>) -> IpcError {
    let failure = reason.unwrap_or_else(|| StoreFailure::fixed("store_failed"));
    daemon_runtime_emit(
        clipmonger_core::runtime_log::Severity::Error,
        "capture.store_failed",
        &[
            ("operation", "store_insert"),
            ("origin", runtime_origin(origin)),
            ("class", failure.class),
            ("code", &failure.code),
        ],
    );
    IpcError::new("backend", "capture store failed".to_string())
}

/// A shortcut an import would not take is not bound by hand either.
fn check_permanent_hotkey(hotkey: Option<&str>) -> Result<(), IpcError> {
    let Some(hotkey) = hotkey.map(str::trim).filter(|h| !h.is_empty()) else {
        return Ok(());
    };
    let message = match transfer_jobs::normal_chord(hotkey) {
        None => "permanent hotkey is not a key combination",
        Some(chord) if clipmonger_core::transfer::import::takes_typing_key(&chord) => {
            "permanent hotkey would take a key that typing or the clipboard needs"
        }
        Some(_) => return Ok(()),
    };
    Err(IpcError::new("config", message.to_string()))
}

/// Retention caps from `[history]` (seg-03 §8), halved under
/// `privacy.strict`. An item or byte cap of 0 means no cap: only
/// `max_age_days` documents 0 as off, and a hand-edited 0 must never purge
/// the whole history.
fn retention_limits(config: &clipmonger_core::Config) -> clipmonger_core::policy::Limits {
    let cap = |n: u64| {
        let n = if n == 0 { u64::MAX } else { n };
        if config.privacy.strict {
            (n / 2).max(1)
        } else {
            n
        }
    };
    let age = config.history.max_age_days;
    clipmonger_core::policy::Limits {
        max_items: cap(config.history.max_items),
        max_images: if config.history.max_images == 0 {
            0
        } else {
            cap(config.history.max_images)
        },
        max_store_bytes: cap(config.history.max_store_bytes),
        max_age_days: if age == 0 { 0 } else { cap(age) },
    }
}

/// Wait for the modifiers of a portal shortcut to come up, as far as
/// `XWayland` can tell; `false` when they stay held.
#[cfg(linux_wayland)]
fn wait_portal_modifiers() -> bool {
    #[cfg(linux_x11)]
    {
        use clipmonger_platform::types::Error;
        match clipmonger_backend_x11::paste::wait_modifiers_released(
            None,
            std::time::Duration::from_millis(1500),
        ) {
            Ok(()) => return true,
            Err(Error::Denied(_)) => return false,
            Err(_) => {}
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    true
}

/// How long an X11 popup paste waits for its target to be in front again
/// after the popup hides.
#[cfg(linux_x11)]
const X11_TARGET_SETTLE: std::time::Duration = std::time::Duration::from_millis(750);

/// Whether this is an X11 session (no Wayland compositor): popup paste then
/// goes through the X11 engine. Under Wayland, `DISPLAY` names `XWayland`.
#[cfg(linux_x11)]
fn x11_session() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    set("DISPLAY") && !set("WAYLAND_DISPLAY")
}

/// Whether popup paste skips the extension: an X11 session (the X11 engine
/// pastes) or a build without the X11 backend's session check.
#[cfg(linux_wayland)]
fn x11_session_or_absent() -> bool {
    #[cfg(linux_x11)]
    {
        x11_session()
    }
    #[cfg(not(linux_x11))]
    {
        false
    }
}

/// On GNOME Wayland with the extension connected, popup paste goes through
/// the extension (`paste.assist`): report that as the Wayland and top-level
/// paste instead of "no extension write path" or `XWayland`'s X11 engine.
#[cfg(linux_wayland)]
fn extension_paste_caps(snapshot: &mut Value) {
    let paste = serde_json::json!({
        "level": "full",
        "strategy": "write_and_toast",
        "reason": "via GNOME extension: Ctrl+V pressed into the window focused at the popup press, else a toast",
    });
    if let Some(wayland) = snapshot.pointer_mut("/backends/wayland") {
        wayland["paste"] = paste.clone();
        snapshot["paste"] = paste;
    }
}

/// The command a desktop shortcut runs to open the popup: the CLI next to
/// this daemon, for this profile. Paths with spaces or quotes are quoted
/// for a shell (Sway's `exec`, Hyprland's `exec_cmd` and COSMIC's custom
/// shortcuts all run the command through `sh -c`).
#[cfg(linux_wayland)]
fn popup_hotkey_command(profile: &Path) -> String {
    let cli = std::env::current_exe().map_or_else(
        |_| PathBuf::from("clipmonger-cli"),
        |exe| exe.with_file_name("clipmonger-cli"),
    );
    format!(
        "{} --profile-dir {} show-popup",
        shell_quote(&cli.to_string_lossy()),
        shell_quote(&profile.to_string_lossy())
    )
}

/// The command a compositor config runs at login to start Clipmonger in
/// the tray (Sway and Hyprland ignore XDG autostart entries).
#[cfg(linux_wayland)]
fn autostart_command(profile: &Path) -> String {
    let ui = std::env::current_exe().map_or_else(
        |_| PathBuf::from("clipmonger"),
        |exe| exe.with_file_name("clipmonger"),
    );
    format!(
        "{} --minimized --profile-dir {}",
        shell_quote(&ui.to_string_lossy()),
        shell_quote(&profile.to_string_lossy())
    )
}

/// `text` as one shell word: unchanged when it holds only safe characters,
/// else single-quoted.
#[cfg(linux_wayland)]
fn shell_quote(text: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c);
    if !text.is_empty() && text.chars().all(safe) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// On wlroots-family sessions (Sway, Hyprland, COSMIC, ...) apps cannot
/// set a working global shortcut: Sway has no shortcut portal, Hyprland's
/// binds nothing until its config names the shortcut. Report the hotkey as
/// degraded and publish the command to bind in the desktop's own settings
/// (the UI shows it). The `XWayland` grab is off there (it would only see
/// keys while an X11 window has focus).
#[cfg(linux_wayland)]
fn manual_hotkey_caps(snapshot: &mut Value, command: &str) {
    let hotkey = serde_json::json!({
        "level": "degraded",
        "reason": "bind a key in the desktop's shortcut settings to run popup_hotkey_command",
    });
    if let Some(wayland) = snapshot.pointer_mut("/backends/wayland") {
        wayland["hotkey"] = hotkey.clone();
    }
    if let Some(x11) = snapshot.pointer_mut("/backends/x11") {
        x11["hotkey"] = serde_json::json!({
            "level": "unavailable",
            "reason": "XWayland grabs see keys only while an X11 window has focus",
        });
    }
    snapshot["hotkey"] = hotkey;
    snapshot["popup_hotkey_command"] = Value::from(command);
    // Paste follows the Wayland backend: the X11 engine reaches only
    // `XWayland` windows.
    if let Some(paste) = snapshot.pointer("/backends/wayland/paste").cloned() {
        snapshot["paste"] = paste;
    }
}

/// Paste target named by `paste.execute` / `permanent.exec`: `target` (an
/// integer window handle) or its older alias `target_hwnd`. A malformed
/// value, or the two disagreeing, is refused instead of silently falling
/// back to whatever window is in front.
#[cfg_attr(
    not(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend)),
    allow(dead_code)
)]
fn requested_target(params: &Value) -> Result<Option<u64>, IpcError> {
    let read = |key: &str| match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| {
            IpcError::new(
                "invalid_params",
                format!("paste: {key} must be a window handle number"),
            )
        }),
    };
    match (read("target")?, read("target_hwnd")?) {
        (Some(target), Some(alias)) if target != alias => Err(IpcError::new(
            "invalid_params",
            "paste: target and target_hwnd disagree".to_string(),
        )),
        (Some(target), _) | (None, Some(target)) => Ok(Some(target)),
        (None, None) => Ok(None),
    }
}

/// Store one headless replay line; returns the JSON report line for it.
fn process_capture(store: &Store, line: &str, index: u64) -> String {
    let event: Value = match serde_json::from_str(line) {
        Ok(event) => event,
        Err(_) => {
            return serde_json::json!({
                "accepted": false, "stored": false,
                "reason": "invalid_json", "index": index,
            })
            .to_string();
        }
    };
    if event.get("sensitive").and_then(Value::as_bool) == Some(true) {
        let _ = store.record_privacy_skip();
        return serde_json::json!({
            "accepted": false, "stored": false,
            "reason": "sensitive", "index": index,
        })
        .to_string();
    }
    let now = recency_ms();
    let origin = event
        .get("origin")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let payload = format!("headless replay {index}").into_bytes();
    let clip_json = serde_json::json!({
        "id": new_id(),
        "created_ms": now,
        "source_os": "linux",
        "pinned": false,
        "removed": false,
        "preview": format!("headless replay {index}"),
        "search_text": format!("headless replay {index}"),
        "formats": ["text/plain"],
        "bytes_total": payload.len(),
        "content_hash": fnv_hex(&payload),
        "rev": {"wall_ms": now, "dev": "daemon", "ctr": 0},
        "last_used_ms": now,
        "origin_dev": "daemon",
        "origin": origin,
    });
    let clip: clipmonger_core::model::Clip = match serde_json::from_value(clip_json) {
        Ok(clip) => clip,
        Err(e) => {
            return serde_json::json!({
                "accepted": false, "stored": false,
                "reason": format!("clip build failed: {e}"), "index": index,
            })
            .to_string();
        }
    };
    match store.insert_clip(&clip, &[("text/plain".to_string(), payload)]) {
        Ok(_) => serde_json::json!({
            "accepted": true, "stored": true, "index": index,
        })
        .to_string(),
        Err(e) => serde_json::json!({
            "accepted": false, "stored": false,
            "reason": format!("store failed: {e}"), "index": index,
        })
        .to_string(),
    }
}

/// Headless `--script` semantics: one JSON report line per input line.
///
/// Sensitive events are counted but record nothing. Pure apart from the
/// store writes; no sockets involved.
#[must_use]
pub fn replay_script(store: &Store, lines: impl Iterator<Item = String>) -> Vec<String> {
    lines
        .enumerate()
        .map(|(index, line)| {
            process_capture(store, &line, u64::try_from(index).unwrap_or_default())
        })
        .collect()
}

#[cfg(test)]
type RestoreHook = Box<dyn FnOnce(&clipmonger_core::store::PreparedRestore) + Send>;

#[cfg(linux_x11)]
trait PermanentX11Engine: Send {
    /// The engine itself, for a macro's steps.
    fn x11(&mut self) -> Option<&mut clipmonger_backend_x11::X11Paste> {
        None
    }

    fn set_method(&mut self, _method: clipmonger_platform::paste_policy::PasteMethod) {}

    /// Shift+Left presses to send once the next delivery's target has read it.
    fn select_after_paste(&mut self, _count: Option<usize>) {}

    /// Formats that restoring the previous clipboard must leave out.
    fn leave_unrestored(&mut self, _mimes: Vec<String>) {}

    fn serving_health(&self) -> clipmonger_platform::types::Result<bool> {
        Err(clipmonger_platform::types::Error::Unavailable(
            "X11 engine health unknown".into(),
        ))
    }
    fn close_dead_serving(&mut self) -> clipmonger_platform::types::Result<()> {
        Err(clipmonger_platform::types::Error::Unavailable(
            "X11 engine cleanup unavailable".into(),
        ))
    }
    fn deliver(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
        id: uuid::Uuid,
        payloads: &[(String, Vec<u8>)],
    ) -> clipmonger_platform::types::Result<()>;
    /// Deliver with a hook around each clipboard write; `restore` is
    /// `popup.restore_clipboard`.
    fn deliver_with(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
        id: uuid::Uuid,
        payloads: &[(String, Vec<u8>)],
        _restore: bool,
        _write: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
    ) -> clipmonger_platform::types::Result<()> {
        self.deliver(target, id, payloads)
    }
    /// Names the window a restore writes the clipboard from, as a token of
    /// the live clipboard.
    fn restore_writer(&self) -> Option<String> {
        None
    }
    /// Publish without a target, paste chord or restore.
    fn copy(
        &self,
        _payloads: &[(String, Vec<u8>)],
        _write: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
    ) -> clipmonger_platform::types::Result<()> {
        Err(clipmonger_platform::types::Error::Unavailable(
            "X11 copy unavailable".into(),
        ))
    }
}

#[cfg(linux_x11)]
struct PermanentX11Cache {
    engine: Option<Box<dyn PermanentX11Engine>>,
}

#[cfg(linux_x11)]
impl PermanentX11Engine for clipmonger_backend_x11::X11Paste {
    fn x11(&mut self) -> Option<&mut clipmonger_backend_x11::X11Paste> {
        Some(self)
    }

    fn select_after_paste(&mut self, count: Option<usize>) {
        self.set_select_back(count);
    }

    fn leave_unrestored(&mut self, mimes: Vec<String>) {
        self.set_unrestored(mimes);
    }

    fn set_method(&mut self, method: clipmonger_platform::paste_policy::PasteMethod) {
        self.set_method(method);
    }

    fn serving_health(&self) -> clipmonger_platform::types::Result<bool> {
        clipmonger_backend_x11::X11Paste::serving_health(self)
    }
    fn close_dead_serving(&mut self) -> clipmonger_platform::types::Result<()> {
        clipmonger_backend_x11::X11Paste::close_dead_serving(self)
    }
    fn deliver(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
        id: uuid::Uuid,
        payloads: &[(String, Vec<u8>)],
    ) -> clipmonger_platform::types::Result<()> {
        self.paste_payloads(target, &clipmonger_platform::types::ClipRef(id), payloads)
    }
    fn deliver_with(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
        id: uuid::Uuid,
        payloads: &[(String, Vec<u8>)],
        restore: bool,
        write: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
    ) -> clipmonger_platform::types::Result<()> {
        self.paste_payloads_restoring(
            target,
            &clipmonger_platform::types::ClipRef(id),
            payloads,
            restore,
            write,
        )
    }
    fn restore_writer(&self) -> Option<String> {
        Some(clipmonger_backend_x11::X11Paste::restore_writer(self))
    }
    fn copy(
        &self,
        payloads: &[(String, Vec<u8>)],
        write: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
    ) -> clipmonger_platform::types::Result<()> {
        self.copy_payloads(payloads, write)
    }
}

struct CaptureReportReply {
    key: String,
    reply: Result<Value, IpcError>,
}

#[cfg(test)]
type TestPasteDelivery = std::sync::Arc<
    dyn Fn(clipmonger_platform::types::ClipRef, &[(String, Vec<u8>)]) -> Result<Value, IpcError>
        + Send
        + Sync,
>;

/// Shared daemon request state behind the IPC handler.
pub struct DaemonState {
    #[cfg(test)]
    paste_delivery: Mutex<Option<TestPasteDelivery>>,
    self_writes: std::sync::Arc<Mutex<clipmonger_platform::paste_policy::SuppressionRegistry>>,
    self_write_clock: std::time::Instant,
    /// Whether an encrypted history is locked, and what is kept meanwhile.
    history_lock: history_lock::HistoryLock,
    /// Clip store for history methods. Interior mutability so
    /// `backup.restore` can reopen the store on the restored profile
    /// while other arms hold only read guards.
    store: RwLock<Option<Store>>,
    /// Capability aggregator for status/caps methods.
    caps: CapsAggregator,
    #[cfg(linux_x11)]
    wayland_session: bool,
    #[cfg(linux_x11)]
    x11_session: bool,
    #[cfg(linux_x11)]
    capture_routes_started: std::sync::atomic::AtomicBool,
    /// Monitor pause flag toggled by `monitor.set`.
    monitoring_paused: Mutex<bool>,
    /// "Ignore next copy": the next copy that would be stored is dropped.
    skip_next_copy: std::sync::atomic::AtomicBool,
    /// Marked clips waiting to be pasted one per hotkey press.
    paste_queue: Mutex<paste_queue::PasteQueue>,
    /// The permanent group last pasted from into each program.
    autoswitch: Mutex<autoswitch::AutoSwitch>,
    autoswitch_write: Mutex<()>,
    /// Why the latest copy was not stored and when (unix ms); cleared when
    /// a copy is stored. Reported in `status` for the popup.
    last_skip: Mutex<Option<SkipNote>>,
    note_push: live_clipboard::NotePush,
    /// One coherent paste snapshot: unicode limit, dwell, delivery and restore.
    paste_limits: Mutex<(u64, u64, clipmonger_core::PasteDelivery, bool)>,
    /// Profile dir for the audit log (set once at startup).
    profile_dir: Mutex<PathBuf>,
    /// Live single-use gesture tokens (hotkey/popup trigger path only):
    /// token -> (minted at, paste target it was minted for).
    gesture_tokens: Mutex<HashMap<u64, (i64, Option<u64>)>>,
    /// Elevation-refusal latch (caps paste Degraded until restart).
    elevation_refused: Mutex<bool>,
    /// Elevated-helper supervisor (Windows runas thread; idle elsewhere).
    helper: Mutex<HelperSupervisor>,
    /// Portal shortcut bind outstanding (system dialog may be showing).
    portal_bind_pending: Mutex<bool>,
    /// Loaded config served by `config.get`/`config.set`.
    config: Mutex<clipmonger_core::Config>,
    capture_started: config_safety::CaptureStarted,
    config_backup: Mutex<config_safety::ConfigBackup>,
    /// config.toml as last kept beside or written by us: nothing to keep again.
    config_kept: Mutex<Option<Vec<u8>>>,
    /// What the previous poll of an unreadable config.toml saw.
    config_poll: Mutex<Option<config_safety::ConfigSeen>>,
    /// Serialize profile operations (backup.create, backup.restore, config.set)
    profile_op: Mutex<()>,
    capture_ingest: Mutex<()>,
    /// The export or import that runs ([`transfer_jobs`]).
    transfer: transfer_jobs::Jobs,
    /// The macro that runs ([`macro_run`]).
    macros: macro_run::Macros,
    plugins: plugins::Plugins,
    /// Emptying the clipboard of removed clips (see [`live_clipboard`]).
    live: live_clipboard::Live,
    /// Replies survive reconnects so a lost response cannot repeat a copy.
    capture_reports: Mutex<VecDeque<CaptureReportReply>>,
    capture_skips: Mutex<capture_skips::CaptureSkips>,
    extension_build: extension_update::ExtensionBuild,
    /// Failing saves and the last notice of each kind ([`failure_notice`]).
    failure_limits: Mutex<failure_notice::Limits>,
    /// The history limits could not be applied the last time.
    retention_failed: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    restore_hook: Mutex<Option<RestoreHook>>,
    #[cfg(test)]
    publication_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    capture_store_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// In-flight `blob.put` assemblies keyed by `(clip, mime)`.
    blob_buf: Mutex<HashMap<(String, String), BlobAsm>>,
    /// Latest `hotkey.conflict` note surfaced in caps notes.
    hotkey_conflict_note: Mutex<Option<String>>,
    /// Daemon-owned autostart service (single init, retained for explicit apply).
    autostart: Mutex<Option<autostart::AutostartService>>,
    /// Popup trigger path: event hub, UI launcher, debounce state.
    popup: Mutex<popup::PopupTrigger>,
    edge_trigger: edge_trigger::Control,
    #[cfg(feature = "backend-windows")]
    right_hold: right_hold::Control,
    /// Keep the X11 clipboard owner alive across hotkey-manager replacements.
    #[cfg(linux_x11)]
    permanent_x11_engine: Mutex<PermanentX11Cache>,
    /// Dual-backend merge window state (seg-06 S8, W-F5: 2000 ms).
    #[cfg(linux_wayland)]
    merger: Mutex<clipmonger_backend_wayland::merge::Merger>,
    /// Origin, formats and time of the last stored stub ([`repeat_stub`]).
    last_stub: Mutex<Option<StubSeen>>,
    /// Owner-exit copies are matched against this too: a paste or type-out
    /// moves another clip to the top while the clipboard still holds this one.
    last_captured: Mutex<Option<LastCapture>>,
    /// SHA-256 of the text of the last sensitive copy (never stored).
    sensitive_text: Mutex<capture_rules::RefusedTexts>,
    /// `monitor.ignores` + `privacy.denylist` as the X11 and macOS monitors
    /// read them.
    native_denylist: SharedDenylist,
    /// The capture rules and their patterns, read when the list changes.
    rule_cache: Mutex<capture_rules::RuleCache>,
    /// `privacy.ignore_patterns`, compiled when the list changes.
    ignore_patterns: Mutex<clipmonger_core::ignore_patterns::IgnorePatterns>,
    /// Whether the last capture read its payload ([`klipper_refill`]).
    last_capture_read: std::sync::atomic::AtomicBool,
    /// Active window as reported by the `KWin` script ([`kwin`]) or the
    /// foreign-toplevel tracker ([`wlr`]).
    #[cfg(linux_wayland)]
    focus: Mutex<crate::kwin::Focus>,
    /// Native hotkey workers schedule notices on the daemon's runtime.
    #[cfg(any(linux_x11, linux_wayland))]
    notification_runtime: Option<tokio::runtime::Handle>,
    thumbnail: crate::thumbnail::ThumbnailService,
    #[cfg(test)]
    thumbnail_snapshot_hook: Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(test)]
    thumbnail_payload_reads: std::sync::atomic::AtomicUsize,
}

#[cfg(all(windows, feature = "backend-windows"))]
struct WindowsWriteObserver<'a>(&'a DaemonState);

#[cfg(all(windows, feature = "backend-windows"))]
impl WindowsWriteObserver<'_> {
    /// Every format of a saved snapshot, as a paste restore judges it.
    fn saved_payloads(
        &self,
        saved: &[(u32, Vec<u8>)],
        name_for_id: &dyn Fn(u32) -> Option<String>,
        saved_file_list: Option<&[u8]>,
    ) -> Option<Vec<(String, Vec<u8>)>> {
        let max_bytes = self.0.config.lock().ok()?.monitor.max_bytes;
        clipmonger_backend_windows::transfer::project_saved_snapshot_with_file(
            saved,
            name_for_id,
            max_bytes,
            |_| true,
            saved_file_list,
        )
    }
}

#[cfg(all(windows, feature = "backend-windows"))]
impl clipmonger_backend_windows::paste::ClipboardWriteObserver for WindowsWriteObserver<'_> {
    fn begin(&self, payloads: &[(String, Vec<u8>)]) -> Option<u64> {
        self.0.forget_last_capture();
        let cfg = self.0.config.lock().ok()?;
        let mut projected = clipmonger_backend_windows::transfer::project_write_payloads_filtered(
            payloads,
            cfg.monitor.max_bytes,
            |mime| wanted_capture_mime(mime, &cfg),
        )?;
        let mime_identity = limited_mime_identity(&projected);
        let hash = filtered_write_hash(&mut projected, &cfg.monitor);
        let all_limited = projected.is_empty();
        drop(cfg);
        let id = self.0.self_writes.lock().ok().map(|mut registry| {
            let id = registry.register_pending(hash.clone(), self.0.self_write_now());
            if all_limited {
                registry.register_hash_alias(id, hash, mime_identity);
            }
            id
        });
        if let Some(id) = id {
            self.0.stage_write(id, payloads);
        }
        id
    }

    fn written(&self, id: u64, sequence: Option<u32>, synthesised: u32) {
        if let Ok(mut registry) = self.0.self_writes.lock() {
            if let Some(sequence) = sequence {
                registry.finalize_pending_span(id, sequence, synthesised);
            } else {
                registry.cancel_tracked(id);
            }
        }
        if sequence.is_some() {
            self.0.staged_written(id);
        }
    }

    fn written_unnumbered(&self, id: u64) {
        if let Ok(mut registry) = self.0.self_writes.lock() {
            registry.finalize_unnumbered(id);
        }
    }

    fn failed(&self, id: u64) {
        if let Ok(mut registry) = self.0.self_writes.lock() {
            registry.cancel_tracked(id);
        }
    }

    fn allows_restore(
        &self,
        saved: &[(u32, Vec<u8>)],
        name_for_id: &dyn Fn(u32) -> Option<String>,
        saved_file_list: Option<&[u8]>,
    ) -> bool {
        self.saved_payloads(saved, name_for_id, saved_file_list)
            .is_none_or(|projected| self.0.restore_allowed(&projected))
    }

    fn restored(
        &self,
        saved: &[(u32, Vec<u8>)],
        name_for_id: &dyn Fn(u32) -> Option<String>,
        saved_file_list: Option<&[u8]>,
        sequence: Option<u32>,
    ) {
        // Also without a description: the restore happened, and a refused copy
        // it put back stays refused.
        let projected = self.saved_payloads(saved, name_for_id, saved_file_list);
        self.0
            .restore_made(&projected.unwrap_or_default(), sequence);
    }

    fn emptied(&self) {
        self.0.clipboard_emptied();
    }

    fn snapshot_file_limit(&self) -> Option<u64> {
        let cfg = self.0.config.lock().ok()?;
        wanted_capture_mime("text/uri-list", &cfg).then_some(cfg.monitor.max_bytes)
    }

    fn begin_restore(
        &self,
        _saved: &[(u32, Vec<u8>)],
        _name_for_id: &dyn Fn(u32) -> Option<String>,
        _saved_file_list: Option<&[u8]>,
    ) -> Option<u64> {
        self.0.expect_restore()
    }
}

/// A failing erasure rewrites a lot of data, so it is not retried every tick.
const ERASE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(600);

fn warn_erase_failed(error: &CoreError) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Warn,
            "erase.scrub_failed",
            &[
                ("class", clipmonger_core::runtime_log::core_class(error)),
                ("code", &clipmonger_core::runtime_log::core_code(error)),
            ],
        );
    }
}

/// Owned background maintenance; dropping it cancels and joins its worker.
pub struct CompactMaintenance {
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl CompactMaintenance {
    pub fn start(state: &std::sync::Arc<DaemonState>) -> Self {
        let weak = std::sync::Arc::downgrade(state);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = std::sync::Arc::clone(&cancel);
        let worker = std::thread::spawn(move || {
            let mut erase_retry_at: Option<std::time::Instant> = None;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let Some(state) = weak.upgrade() else { break };
                state.expire_uploads(now_ms());
                state.refresh_paste_queue(now_ms());
                if let Ok(guard) = state.store.read() {
                    if let Some(store) = guard.as_ref() {
                        store.expire_compact_snapshots();
                        let _ = store.prepare_compact_history_index(
                            std::time::Duration::from_secs(2),
                            std::sync::Arc::clone(&stop),
                        );
                        let _ = store.maintain_uri_search();
                        if erase_retry_at.is_none_or(|at| std::time::Instant::now() >= at) {
                            erase_retry_at = store.maintain_erasure().err().map(|e| {
                                warn_erase_failed(&e);
                                std::time::Instant::now() + ERASE_RETRY_DELAY
                            });
                        }
                    }
                }
                drop(state);
                std::thread::park_timeout(std::time::Duration::from_secs(5));
            }
        });
        Self {
            cancel,
            worker: Some(worker),
        }
    }
}
impl Drop for CompactMaintenance {
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

impl DaemonState {
    #[cfg(any(linux_wayland, linux_x11, macos_backend))]
    fn self_write_with<T, E>(
        &self,
        payloads: &[(String, Vec<u8>)],
        alternate: Option<&[(String, Vec<u8>)]>,
        origin: &str,
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        // A selection beside the clipboard leaves the record of that alone.
        let number = if origin.ends_with("-primary") {
            self.set_refused(None);
            self.set_last_capture(None);
            None
        } else {
            Some(self.forget_last_capture())
        };
        let expected = self.config.lock().ok().and_then(|cfg| {
            let hash = |items: &[(String, Vec<u8>)]| {
                let mut wanted = Vec::new();
                let mut limited = capture_write_payloads(items, &cfg);
                if limited.is_empty() {
                    return None;
                }
                let mime_identity = limited_mime_identity(&limited);
                let limited_hash = filtered_write_hash(&mut limited, &cfg.monitor);
                if limited.is_empty() {
                    return Some((limited_hash, Some(mime_identity)));
                }
                for (mime, bytes) in &limited {
                    if !valid_capture_mime(mime)
                        || !wanted_capture_mime(mime, &cfg)
                        || cfg.monitor.exceeds_format_limit(mime, bytes.len() as u64)
                    {
                        continue;
                    }
                    if bytes.len() as u64 > cfg.monitor.max_bytes
                        || wanted.iter().any(|(prior, _)| prior == mime)
                    {
                        return None;
                    }
                    wanted.push((mime.clone(), bytes.clone()));
                }
                let identity = write_identity(&wanted);
                // A capture leaves the picture of office text out.
                let mut text_only = wanted.clone();
                text_only.retain(|(mime, _)| !mime.starts_with("image/"));
                let without_picture = (text_only.len() < wanted.len()
                    && items.iter().any(|(mime, _)| office_document_offer(mime))
                    && has_text_beside_picture(&text_only, cfg.monitor.drop_blank))
                .then(|| write_identity(&text_only));
                Some((identity, without_picture))
            };
            Some((hash(payloads)?, alternate.and_then(hash)))
        });
        let primary_ttl = if origin.ends_with("-primary") {
            self.config.lock().map_or(2000, |cfg| {
                cfg.monitor.primary_debounce_ms.saturating_add(2000)
            })
        } else {
            0
        };
        let id = expected.and_then(|(hash, alternate)| {
            self.self_writes.lock().ok().map(|mut registry| {
                let now = self.self_write_now();
                let (hash, alias) = hash;
                let (alternate, alternate_alias) =
                    alternate.map_or((None, None), |(hash, alias)| (Some(hash), alias));
                let id =
                    registry.register_bridged_for(origin, hash.clone(), alternate.clone(), now);
                if let Some(alias) = alias {
                    registry.register_hash_alias(id, hash, alias);
                }
                if let Some((hash, alias)) = alternate.zip(alternate_alias) {
                    registry.register_hash_alias(id, hash, alias);
                }
                if origin.ends_with("-primary") {
                    registry.extend_tracked(id, now.saturating_add(primary_ttl));
                }
                id
            })
        });
        let result = write();
        if let (Some(id), Ok(mut registry)) = (id, self.self_writes.lock()) {
            if result.is_ok() {
                registry.completed(id);
            } else {
                registry.cancel_tracked(id);
            }
        }
        if let (true, Some(number)) = (result.is_ok(), number) {
            // For X11 `payloads` is the projection of what is written.
            let written = alternate.filter(|_| origin == "x11").unwrap_or(payloads);
            self.wrote_clipboard(number, written);
        }
        result
    }

    #[cfg(linux_wayland)]
    fn wayland_self_write<T, E>(
        &self,
        payloads: &[(String, Vec<u8>)],
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        #[cfg(linux_x11)]
        let alternate = Self::x11_projection(payloads);
        #[cfg(linux_x11)]
        let alternate = Some(alternate.as_slice());
        #[cfg(not(linux_x11))]
        let alternate = None;
        self.self_write_with(payloads, alternate, "wayland", write)
    }

    #[cfg(linux_x11)]
    fn x11_projection(payloads: &[(String, Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
        use clipmonger_backend_x11::mime::{
            canonical_to_x11, offered_mimes, served_target, targets_for,
        };
        let names = payloads
            .iter()
            .map(|(mime, _)| mime.clone())
            .collect::<Vec<_>>();
        let mut projected = Vec::new();
        for mime in offered_mimes(&targets_for(&names)) {
            let target = canonical_to_x11(&mime)
                .unwrap_or_else(|| mime.strip_prefix("x-os/").unwrap_or(&mime));
            if let Some((_, bytes)) = served_target(target, payloads) {
                projected.push((mime, bytes.to_vec()));
            }
        }
        projected
    }

    #[cfg(linux_x11)]
    fn x11_self_write<T, E>(
        &self,
        payloads: &[(String, Vec<u8>)],
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let projected = Self::x11_projection(payloads);
        self.self_write_with(&projected, Some(payloads), "x11", write)
    }

    /// The native formats the settings ask to capture. A restore leaves them
    /// out.
    #[cfg(linux_x11)]
    fn captured_native_formats(&self) -> Vec<String> {
        self.config.lock().map_or_else(
            |_| Vec::new(),
            |config| {
                let native =
                    |mime: &&String| mime.starts_with("x-os/") || mime.starts_with("x-os:");
                config
                    .monitor
                    .formats
                    .iter()
                    .filter(native)
                    .cloned()
                    .collect()
            },
        )
    }

    fn self_write_now(&self) -> u64 {
        u64::try_from(self.self_write_clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    /// Wrap an opened store with fresh skeleton caps.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self::with_config(store, clipmonger_core::Config::default())
    }

    /// Wrap an opened store with the loaded `config`.
    #[must_use]
    pub fn with_config(store: Store, config: clipmonger_core::Config) -> Self {
        // Read once: a popup press must not wait for the database.
        let autoswitch = store.auto_switch();
        Self::assemble(Some(store), autoswitch, config)
    }

    fn assemble(
        store: Option<Store>,
        autoswitch: Vec<(String, String)>,
        config: clipmonger_core::Config,
    ) -> Self {
        Self {
            #[cfg(test)]
            paste_delivery: Mutex::new(None),
            history_lock: history_lock::HistoryLock::default(),
            self_writes: std::sync::Arc::new(Mutex::new(
                clipmonger_platform::paste_policy::SuppressionRegistry::new(),
            )),
            self_write_clock: std::time::Instant::now(),
            store: RwLock::new(store),
            caps: CapsAggregator::new(),
            #[cfg(linux_x11)]
            capture_routes_started: std::sync::atomic::AtomicBool::new(false),
            #[cfg(linux_x11)]
            x11_session: x11_session(),
            #[cfg(linux_x11)]
            wayland_session: std::env::var_os("WAYLAND_DISPLAY")
                .is_some_and(|display| !display.is_empty()),
            monitoring_paused: Mutex::new(false),
            skip_next_copy: std::sync::atomic::AtomicBool::new(false),
            paste_queue: Mutex::default(),
            last_skip: Mutex::new(None),
            note_push: live_clipboard::NotePush::default(),
            autoswitch: Mutex::new(autoswitch::AutoSwitch::new(autoswitch)),
            autoswitch_write: Mutex::default(),
            paste_limits: Mutex::new((
                config.popup.unicode_limit,
                config.popup.delivery_dwell_ms,
                config.popup.delivery,
                config.popup.restore_clipboard,
            )),
            profile_dir: Mutex::new(PathBuf::new()),
            gesture_tokens: Mutex::new(HashMap::new()),
            elevation_refused: Mutex::new(false),
            helper: Mutex::new(HelperSupervisor::new()),
            portal_bind_pending: Mutex::new(false),
            config: Mutex::new(config),
            capture_started: config_safety::CaptureStarted::default(),
            config_backup: Mutex::new(config_safety::ConfigBackup::Pending),
            config_kept: Mutex::new(None),
            config_poll: Mutex::new(None),
            profile_op: Mutex::new(()),
            capture_ingest: Mutex::new(()),
            transfer: transfer_jobs::Jobs::default(),
            macros: macro_run::Macros::default(),
            plugins: plugins::Plugins::default(),
            live: live_clipboard::Live::default(),
            capture_reports: Mutex::new(VecDeque::new()),
            capture_skips: Mutex::new(capture_skips::CaptureSkips::default()),
            extension_build: extension_update::ExtensionBuild::default(),
            failure_limits: Mutex::default(),
            retention_failed: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            restore_hook: Mutex::new(None),
            #[cfg(test)]
            publication_hook: Mutex::new(None),
            #[cfg(test)]
            capture_store_hook: Mutex::new(None),
            blob_buf: Mutex::new(HashMap::new()),
            hotkey_conflict_note: Mutex::new(None),
            autostart: Mutex::new(None),
            popup: Mutex::new(popup::PopupTrigger::default()),
            edge_trigger: edge_trigger::Control::default(),
            #[cfg(feature = "backend-windows")]
            right_hold: right_hold::Control::default(),
            #[cfg(linux_x11)]
            permanent_x11_engine: Mutex::new(PermanentX11Cache { engine: None }),
            #[cfg(linux_wayland)]
            merger: Mutex::new(clipmonger_backend_wayland::merge::Merger::new(2000)),
            last_captured: Mutex::new(None),
            last_stub: Mutex::new(None),
            sensitive_text: Mutex::default(),
            rule_cache: Mutex::default(),
            native_denylist: SharedDenylist::default(),
            ignore_patterns: Mutex::new(clipmonger_core::ignore_patterns::IgnorePatterns::default()),
            last_capture_read: std::sync::atomic::AtomicBool::new(true),
            #[cfg(linux_wayland)]
            focus: Mutex::new(crate::kwin::Focus::default()),
            #[cfg(any(linux_x11, linux_wayland))]
            notification_runtime: tokio::runtime::Handle::try_current().ok(),
            thumbnail: crate::thumbnail::ThumbnailService::new_for_daemon(),
            #[cfg(test)]
            thumbnail_snapshot_hook: Mutex::new(None),
            #[cfg(test)]
            thumbnail_payload_reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    pub fn new_with_thumbnail(store: Store, thumbnail: crate::thumbnail::ThumbnailService) -> Self {
        let mut state = Self::new(store);
        state.thumbnail = thumbnail;
        state
    }
    pub fn thumbnail_shutdown_and_wait(&self) {
        self.thumbnail.shutdown_and_wait();
    }
    #[cfg(test)]
    pub fn set_thumbnail_snapshot_hook(
        &self,
        hook: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    ) {
        if let Ok(mut slot) = self.thumbnail_snapshot_hook.lock() {
            *slot = hook;
        }
    }

    /// Replace the stored config (call once at startup with the loaded one).
    pub fn set_config(&self, config: clipmonger_core::Config) {
        self.publish_config(config);
    }

    /// Expect a paste restore of the Windows clipboard, to be numbered with
    /// `finalize_pending_span`. Its content was there before, so nothing about
    /// it has to be known to leave it out of the history.
    #[cfg(any(all(windows, feature = "backend-windows"), all(test, linux_x11)))]
    fn expect_restore(&self) -> Option<u64> {
        self.forget_last_capture();
        let now = self.self_write_now();
        let mut registry = self.self_writes.lock().ok()?;
        Some(registry.register_restore(now))
    }

    /// Live Windows capture exclusions; None means the config lock failed.
    #[must_use]
    pub fn windows_capture_exclusions(&self) -> Option<Vec<String>> {
        self.config
            .lock()
            .ok()
            .map(|config| excluded_programs(&config))
    }

    /// The same list for the monitors that hold on to it.
    #[must_use]
    pub fn native_denylist(&self) -> SharedDenylist {
        self.native_denylist.clone()
    }

    /// Whether a clipboard sequence belongs to a completed write of our own
    /// that the capture boundary will suppress. Does not consume it.
    #[must_use]
    pub fn expects_self_write(&self, sequence: u32) -> bool {
        self.self_writes.lock().is_ok_and(|registry| {
            registry.expects_sequence(&sequence.to_string(), self.self_write_now())
        })
    }

    /// Whether Scroll Lock toggling is configured.
    #[must_use]
    pub fn scroll_lock_toggle_enabled(&self) -> bool {
        self.config
            .lock()
            .is_ok_and(|config| config.monitor.scroll_lock_toggle)
    }

    /// Apply the same monitor toggle used by IPC and status/tray.
    ///
    /// # Errors
    /// Returns an error if the monitoring state cannot be locked.
    pub fn toggle_monitor_from_scroll_lock(&self) -> Result<(), IpcError> {
        self.handle_monitor(&serde_json::json!({"toggle": true}))
            .map(|_| ())
    }

    /// Flip the GNOME extension link state in caps.
    pub fn set_extension_connected(&self, connected: bool) {
        self.caps.set_extension_connected(connected);
        self.notify_caps_changed();
    }

    /// Whether the GNOME extension is connected (it owns the GNOME chord).
    #[must_use]
    pub fn extension_connected(&self) -> bool {
        self.caps.extension_connected()
    }

    /// The configured popup chord, read live so a `config.set` applies
    /// without a restart.
    #[must_use]
    pub fn popup_hotkey(&self) -> String {
        self.config
            .lock()
            .map_or_else(|_| String::new(), |config| config.popup.hotkey.clone())
    }

    /// The configured "paste as plain text" chord, trimmed; empty when off.
    fn plain_paste_hotkey(&self) -> String {
        self.config.lock().map_or_else(
            |_| String::new(),
            |config| config.popup.plain_paste_hotkey.trim().to_string(),
        )
    }

    /// The configured "ignore next copy" chord, trimmed; empty when off.
    fn ignore_next_hotkey(&self) -> String {
        self.config.lock().map_or_else(
            |_| String::new(),
            |config| config.popup.ignore_next_hotkey.trim().to_string(),
        )
    }

    /// The hotkeys that are not permanent clips and are set, in binding
    /// order.
    fn reserved_hotkeys(&self) -> Vec<(uuid::Uuid, String)> {
        self.config
            .lock()
            .map_or_else(|_| Vec::new(), |config| Self::reserved_hotkeys_of(&config))
    }

    /// [`Self::reserved_hotkeys`] as `config` would have them.
    fn reserved_hotkeys_of(config: &clipmonger_core::Config) -> Vec<(uuid::Uuid, String)> {
        [
            (PLAIN_PASTE_ID, &config.popup.plain_paste_hotkey),
            (IGNORE_NEXT_ID, &config.popup.ignore_next_hotkey),
            (PASTE_QUEUE_ID, &config.popup.queue_hotkey),
        ]
        .into_iter()
        .map(|(id, chord)| (id, chord.trim().to_string()))
        .filter(|(_, chord)| !chord.is_empty())
        .collect()
    }

    /// A press of the "ignore next copy" hotkey: arm it and have an open
    /// popup read the status again. No window or clipboard is looked at.
    /// `false` when the hotkey is off or no longer `expected_chord`.
    fn arm_ignore_next(&self, expected_chord: Option<&str>) -> bool {
        let chord = self.ignore_next_hotkey();
        if chord.is_empty() || expected_chord.is_some_and(|wanted| wanted != chord) {
            return false;
        }
        self.skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify_caps_changed();
        true
    }

    /// The text on the clipboard as one plain-text payload, which after a
    /// clip was moved or typed out is not the top of the history. Refused
    /// when the clipboard may hold what was not stored, maybe a password,
    /// and when it has no text or file list.
    fn plain_paste_payloads(&self) -> Result<Vec<(String, Vec<u8>)>, IpcError> {
        let refused = |why: &str| IpcError::new("unavailable", format!("plain paste: {why}"));
        let found = match self.on_clipboard(true)? {
            live_clipboard::OnClipboard::MayNot => {
                return Err(refused("the latest copy was not stored"))
            }
            live_clipboard::OnClipboard::Holds { payloads, clips }
                if !live_clipboard::is_cleared(&payloads) =>
            {
                clipmonger_core::plain_text::plain_text(&payloads).map(|text| (clips, text))
            }
            _ => None,
        };
        let (clips, text) = found.ok_or_else(|| refused("no text to paste"))?;
        let payloads = vec![("text/plain;charset=utf-8".to_string(), text.into_bytes())];
        if !clips.is_empty() {
            self.remember_written(&clips, &payloads);
        }
        Ok(payloads)
    }

    /// Install one immutable autostart service before serving requests.
    ///
    /// # Errors
    ///
    /// Returns an error if the service lock fails or a service is already installed.
    pub fn set_autostart_service(
        &self,
        service: autostart::AutostartService,
    ) -> Result<(), clipmonger_platform::types::Error> {
        let mut slot = self.autostart.lock().map_err(|_| {
            clipmonger_platform::types::Error::Internal("autostart lock failed".into())
        })?;
        if slot.is_some() {
            return Err(clipmonger_platform::types::Error::Internal(
                "autostart already installed".into(),
            ));
        }
        *slot = Some(service);
        Ok(())
    }

    fn autostart_service(
        &self,
    ) -> Result<autostart::AutostartService, clipmonger_platform::types::Error> {
        self.autostart
            .lock()
            .map_err(|_| {
                clipmonger_platform::types::Error::Internal("autostart lock failed".into())
            })?
            .clone()
            .ok_or_else(|| {
                clipmonger_platform::types::Error::Unavailable("autostart unavailable".into())
            })
    }

    /// Apply the installed service’s startup setting.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be accessed or its operation fails.
    pub async fn apply_autostart_startup(
        &self,
        enabled: bool,
    ) -> Result<autostart::StartupOutcome, clipmonger_platform::types::Error> {
        self.autostart_service()?.apply_startup(enabled).await
    }

    /// Apply an explicit setting through the installed service.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be accessed or its operation fails.
    pub async fn apply_autostart_explicit(
        &self,
        enabled: bool,
    ) -> Result<autostart::ExplicitOutcome, clipmonger_platform::types::Error> {
        self.autostart_service()?.apply_explicit(enabled).await
    }

    /// Query the installed service for the actual autostart state.
    ///
    /// # Errors
    ///
    /// Returns an error if the service cannot be accessed or its query fails.
    pub async fn query_autostart(&self) -> Result<bool, clipmonger_platform::types::Error> {
        self.autostart_service()?.query().await
    }

    /// Whether the installed autostart service runs in portable mode.
    pub fn autostart_is_portable(&self) -> bool {
        self.autostart.lock().is_ok_and(|s| {
            s.as_ref()
                .is_some_and(autostart::AutostartService::is_portable)
        })
    }

    #[cfg(test)]
    pub fn autostart_is_available(&self) -> bool {
        self.autostart.lock().is_ok_and(|s| {
            s.as_ref()
                .is_some_and(autostart::AutostartService::is_available)
        })
    }

    /// Stored config as JSON (full document).
    fn config_json(&self) -> Value {
        self.config.lock().map_or(Value::Null, |config| {
            serde_json::to_value(&*config).unwrap_or(Value::Null)
        })
    }

    /// Point audit/helper events at `<profile>` (call once at startup).
    pub fn set_profile_dir(&self, dir: &Path) {
        if let Ok(mut slot) = self.profile_dir.lock() {
            *slot = dir.to_path_buf();
        }
        #[cfg(all(windows, feature = "backend-windows"))]
        if let Ok(mut sup) = self.helper.lock() {
            sup.start(dir);
        }
    }

    /// Mint one single-use gesture token, bound to `target` when the press
    /// captured one. HOTKEY/POPUP TRIGGER PATH ONLY: the generic
    /// `paste.execute` IPC arm must never call this (a same-user caller
    /// driving `paste.execute` gets standard-user paste at most).
    ///
    /// # Errors
    /// Returns an error if entropy or token storage is unavailable, or retries exhaust.
    pub fn mint_gesture_token(&self, target: Option<u64>) -> Result<u64, GestureError> {
        let at_ms = now_ms();
        self.mint_gesture_token_with(target, at_ms, &mut || {
            clipmonger_core::entropy::random_u64()
        })
    }

    fn mint_gesture_token_with<F>(
        &self,
        target: Option<u64>,
        at_ms: i64,
        draw: &mut F,
    ) -> Result<u64, GestureError>
    where
        F: FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
    {
        let mut tokens = self
            .gesture_tokens
            .lock()
            .map_err(|_| GestureError::Poisoned)?;
        tokens.retain(|_, (minted, _)| {
            at_ms
                .checked_sub(*minted)
                .is_some_and(|age| (0..=GESTURE_TTL_MS).contains(&age))
        });
        for _ in 0..8 {
            let candidate = draw().map_err(GestureError::Entropy)?;
            if candidate == 0 {
                continue;
            }
            if tokens.contains_key(&candidate) {
                continue;
            }
            tokens.insert(candidate, (at_ms, target));
            return Ok(candidate);
        }
        Err(GestureError::Exhausted)
    }

    /// Consume one gesture token: true exactly once while unexpired, and
    /// only for the target it was minted for (an unbound token fits any).
    #[cfg_attr(not(all(windows, feature = "backend-windows")), allow(dead_code))]
    fn consume_gesture_token(&self, token: u64, at_ms: i64, target: Option<u64>) -> bool {
        let minted = self
            .gesture_tokens
            .lock()
            .ok()
            .and_then(|mut tokens| tokens.remove(&token));
        minted.is_some_and(|(minted, bound)| {
            at_ms
                .checked_sub(minted)
                .is_some_and(|age| (0..=GESTURE_TTL_MS).contains(&age))
                && bound.is_none_or(|bound| Some(bound) == target)
        })
    }

    /// Latch elevation refusal: caps paste Degraded plus an audit entry.
    /// Never retry-spawns in a loop; the next attempt re-prompts.
    pub fn note_elevation_refused(&self, reason: &str) {
        if let Ok(mut flag) = self.elevation_refused.lock() {
            *flag = true;
        }
        self.audit_elevation_refused(reason);
    }

    /// Audit one refused elevated paste without touching caps: a missing
    /// gesture refuses that paste only (caps degrade on a UAC refusal,
    /// seg-04 §5).
    fn audit_elevation_refused(&self, reason: &str) {
        let profile = self
            .profile_dir
            .lock()
            .map_or_else(|_| PathBuf::new(), |dir| dir.clone());
        append_audit(
            &profile,
            serde_json::json!({
                "kind": "helper",
                "action": "elevation_refused",
                "result": reason,
            }),
        );
    }

    /// Whether elevation was refused (caps paste Degraded until restart).
    #[must_use]
    pub fn elevation_refused(&self) -> bool {
        self.elevation_refused.lock().is_ok_and(|flag| *flag)
    }

    /// Whether a verified elevated helper is connected right now.
    #[must_use]
    pub fn helper_connected(&self) -> bool {
        self.helper
            .lock()
            .is_ok_and(|supervisor| supervisor.connected())
    }

    /// Helper route state for `status`: route, liveness, refusal latch.
    #[must_use]
    pub fn helper_route_state(&self) -> Value {
        let alive = self.helper_connected();
        serde_json::json!({
            "route": if alive { "helper" } else { "unavailable" },
            "alive": alive,
            "elevation_refused": self.elevation_refused(),
        })
    }

    /// Capability snapshot for `status`/`caps.*`.
    #[must_use]
    pub fn caps_snapshot(&self) -> Value {
        let mut snapshot = self.caps.snapshot();
        let extension_note = self
            .hotkey_conflict_note
            .lock()
            .ok()
            .and_then(|note| note.clone());
        if let Some(note) = extension_note.as_ref() {
            if let Some(notes) = snapshot.get_mut("notes").and_then(Value::as_array_mut) {
                notes.push(Value::from(note.clone()));
            }
        }
        snapshot["popup_hotkey_conflict"] =
            popup_hotkey_conflict(&snapshot, extension_note.as_deref())
                .map_or(Value::Null, Value::from);
        #[cfg(linux_wayland)]
        if self.extension_connected() && !x11_session_or_absent() {
            extension_paste_caps(&mut snapshot);
        }
        #[cfg(linux_wayland)]
        if crate::wlr::is_wlr_wayland() {
            let profile = self
                .profile_dir
                .lock()
                .map(|dir| dir.clone())
                .unwrap_or_default();
            manual_hotkey_caps(&mut snapshot, &popup_hotkey_command(&profile));
            snapshot["autostart_command"] = Value::from(autostart_command(&profile));
        }
        #[cfg(linux_x11)]
        if self.caps.gnome_session() && self.xwayland_mirror("x11") {
            let note = if self.extension_connected() {
                "capture by the GNOME extension (the X11 watcher stays off on Wayland)"
            } else {
                "capture paused: the GNOME extension is off"
            };
            if let Some(notes) = snapshot.get_mut("notes").and_then(Value::as_array_mut) {
                notes.push(Value::from(note));
            }
        }
        if self.elevation_refused() {
            if let Some(paste) = snapshot.get_mut("paste") {
                paste["level"] = Value::from("degraded");
                paste["strategy"] = Value::from("elevated_route");
                paste["reason"] = Value::from("elevation refused");
            }
            if let Some(notes) = snapshot.get_mut("notes").and_then(Value::as_array_mut) {
                notes.push(Value::from(
                    "paste Degraded: elevation refused, retry available",
                ));
            }
        }
        snapshot
    }

    /// Typed backend snapshot for live backends (WIN-F3). For the Windows
    /// backend, a configured clipboard-restore delivery is reflected in
    /// the reported paste strategy.
    pub fn register_backend(&self, name: &str, mut caps: BackendCaps) {
        if name == "windows" {
            let delivery = self
                .config
                .lock()
                .map_or(clipmonger_core::PasteDelivery::ClipboardRestore, |c| {
                    c.popup.delivery
                });
            if delivery == clipmonger_core::PasteDelivery::ClipboardRestore
                && caps.paste.strategy != PasteStrategy::ElevatedRoute
            {
                caps.paste.strategy = PasteStrategy::ClipboardRestore;
            }
        }
        self.caps.register_backend(name, caps);
    }

    /// Refresh only capture availability; concurrent hotkey, helper and
    /// configured paste capabilities remain intact.
    pub fn set_monitor_available(&self, name: &str, available: bool) {
        const NOTE: &str = "monitor Degraded: session clipboard unavailable";
        self.caps.update_backend(name, |caps| {
            caps.monitor = if available {
                Level::Full
            } else {
                Level::Degraded
            };
            caps.notes.retain(|note| note != NOTE);
            if !available {
                caps.notes.push(NOTE.to_string());
            }
        });
    }

    /// Refresh only the paste capability from a fresh probe (`fresh`), e.g.
    /// once a display that was down at start-up comes up: the delivery
    /// strategy already chosen and every other capability stay intact.
    pub fn refresh_paste_caps(&self, name: &str, fresh: &BackendCaps) {
        self.caps.update_backend(name, |caps| {
            let strategy = caps.paste.strategy;
            caps.paste = fresh.paste.clone();
            caps.paste.strategy = strategy;
            caps.notes
                .retain(|note| !note.starts_with("paste Degraded:"));
            caps.notes.extend(
                fresh
                    .notes
                    .iter()
                    .filter(|note| note.starts_with("paste Degraded:"))
                    .cloned(),
            );
        });
        self.notify_caps_changed();
    }

    /// Publish the popup registration result without replacing other caps.
    pub fn set_hotkey_status(&self, name: &str, status: &popup::ChordStatus) {
        self.caps.update_backend(name, |caps| {
            caps.notes
                .retain(|note| !note.starts_with("hotkey Degraded:"));
            match status {
                popup::ChordStatus::Held => caps.hotkey = Level::Full,
                popup::ChordStatus::Refused(why) => {
                    caps.hotkey = Level::Degraded;
                    caps.notes.push(format!("hotkey Degraded: {why}"));
                }
            }
        });
        self.notify_caps_changed();
    }

    /// Override the paste delivery budget from config.
    pub fn set_paste_limits(&self, unicode_limit: u64, dwell_ms: u64) {
        if let Ok(mut limits) = self.paste_limits.lock() {
            limits.0 = unicode_limit;
            limits.1 = dwell_ms;
        }
    }

    #[allow(clippy::needless_pass_by_value)]
    fn publish_config(&self, config: clipmonger_core::Config) {
        texts::apply_language(&config);
        clipmonger_core::runtime_log::apply_level(&config);
        let mut turned_off = false;
        let mut plugins_switched = false;
        if let Ok(mut slot) = self.config.lock() {
            plugins_switched = slot.plugins.enabled != config.plugins.enabled;
            turned_off = slot.popup.auto_switch && !config.popup.auto_switch;
            *slot = config.clone();
            // Under the lock, so that two changes cannot cross.
            self.native_denylist.set(excluded_programs(&config));
        }
        if turned_off {
            self.forget_auto_switch();
        }
        if config.file_fallback.is_none() {
            self.keep_last_good_config();
        }
        #[cfg(test)]
        if let Some(hook) = self.publication_hook.lock().unwrap().take() {
            hook();
        }
        if let Ok(mut settings) = self.paste_limits.lock() {
            *settings = (
                config.popup.unicode_limit,
                config.popup.delivery_dwell_ms,
                config.popup.delivery,
                config.popup.restore_clipboard,
            );
        }
        self.caps.set_paste_strategy(
            "windows",
            match config.popup.delivery {
                clipmonger_core::PasteDelivery::ClipboardRestore => PasteStrategy::ClipboardRestore,
                clipmonger_core::PasteDelivery::UnicodeInject => PasteStrategy::UnicodeInject,
            },
        );
        self.edge_trigger.configure(&config.popup);
        #[cfg(feature = "backend-windows")]
        self.right_hold.configure(&config.popup);
        if plugins_switched {
            self.plugins_switched();
        }
        self.notify_config_changed();
    }

    /// Snapshot all settings used by one paste. Restore publishes this tuple
    /// in one assignment, so a delivery cannot combine two configurations.
    #[cfg_attr(
        not(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend)),
        allow(dead_code)
    )]
    fn paste_budget(&self) -> (u64, u64, clipmonger_core::PasteDelivery, bool) {
        let mut settings = self.paste_limits.lock().map_or(
            (
                65536,
                1000,
                clipmonger_core::PasteDelivery::ClipboardRestore,
                false,
            ),
            |settings| *settings,
        );
        settings.1 = clipmonger_core::config::effective_delivery_dwell_ms(settings.1);
        settings
    }

    /// Mark a portal shortcut bind as outstanding or settled (W-F4).
    pub fn set_portal_bind_pending(&self, pending: bool) {
        if let Ok(mut flag) = self.portal_bind_pending.lock() {
            *flag = pending;
        }
    }

    /// Whether a portal shortcut bind is outstanding.
    #[must_use]
    pub fn portal_bind_pending(&self) -> bool {
        self.portal_bind_pending.lock().is_ok_and(|flag| *flag)
    }

    /// Ingest one live monitor observation with already-read `payloads`.
    ///
    /// Sensitive observations only bump `privacy_skips` and store nothing.
    /// With the wayland feature, bridged X11↔Wayland duplicates inside the
    /// merge window are suppressed (first delivery wins, seg-06 S8 W-F5).
    /// Returns whether a row was stored.
    pub fn ingest_capture(
        &self,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
    ) -> bool {
        match self.ingest_capture_checked(origin, sensitive, payloads) {
            Ok(stored) => stored,
            Err(error) => {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Error,
                    "capture.unavailable",
                    &[("operation", "capture"), ("class", "unavailable")],
                );
                eprintln!("daemon: capture unavailable: {error}");
                false
            }
        }
    }

    /// Reserve the GNOME route before any backend watcher can emit a snapshot.
    #[cfg(linux_x11)]
    pub fn begin_capture_setup(&self) {
        self.capture_routes_started
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Wayland's X11 mirror has no source-app privacy metadata. GNOME owns
    /// capture even before the extension connects; other Wayland desktops
    /// keep the registered-backend rule used by the native route.
    #[cfg_attr(not(linux_x11), allow(clippy::unused_self))]
    fn xwayland_mirror(&self, origin: &str) -> bool {
        #[cfg(linux_x11)]
        {
            let started = self
                .capture_routes_started
                .load(std::sync::atomic::Ordering::SeqCst);
            let x11 = if started {
                self.x11_session
            } else {
                x11_session()
            };
            skip_x11_capture(
                origin,
                x11,
                self.caps.has_backend("wayland")
                    || (started
                        && self.wayland_session
                        && (self.caps.gnome_session() || self.extension_connected())),
            )
        }
        #[cfg(not(linux_x11))]
        {
            let _ = origin;
            false
        }
    }

    /// Captures settled before any read: `XWayland`'s mirror is dropped
    /// first, since it repeats a Wayland copy (privacy hints included) the
    /// GNOME extension already reported; a sensitive copy is counted once.
    fn mirror_or_sensitive(
        &self,
        origin: &str,
        sensitive: bool,
        initial: bool,
        primary: bool,
    ) -> Option<Result<bool, IpcError>> {
        self.mirror_or_refused(origin, sensitive.then_some("private"), initial, primary)
    }

    /// [`Self::mirror_or_sensitive`] with the reason a refused copy is
    /// reported under.
    fn mirror_or_refused(
        &self,
        origin: &str,
        refusal: Option<&'static str>,
        initial: bool,
        primary: bool,
    ) -> Option<Result<bool, IpcError>> {
        if self.xwayland_mirror(origin) {
            return Some(Ok(false));
        }
        refusal.map(|reason| {
            if initial {
                return Ok(false);
            }
            self.record_private_skip(reason, false, primary)
        })
    }

    /// Keep the hash of a sensitive copy's text (read once, never stored).
    /// When the copying app quits, GNOME's clipboard manager offers the
    /// same text again without the password hint; [`Self::sensitive_text_echo`]
    /// recognises it.
    fn remember_sensitive_selection<T: clipmonger_platform::traits::ClipboardTransfer>(
        &self,
        transfer: &T,
        origin: clipmonger_platform::types::CaptureOrigin,
    ) {
        let limit = self.refused_text_limit();
        let text = ["text/plain;charset=utf-8", "text/plain"]
            .iter()
            .find_map(|mime| transfer.read_capture(origin, mime, limit).ok())
            .filter(|bytes| !bytes.is_empty());
        if let Ok(mut slots) = self.sensitive_text.lock() {
            let slot = capture_rules::slot(origin);
            slots.private_textless[slot] = text.is_none();
            if let Some(bytes) = text {
                slots.private[slot] = Some(sensitive_text_hash(&bytes));
            }
        }
    }

    /// A Klipper refill is skipped once the copy it replaces was read; if
    /// that read failed (the app quit at once), the refill is the copy.
    fn refill_of_read_copy(&self, event: &clipmonger_platform::types::CaptureEvent) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        if klipper_refill(event) && self.last_capture_read.load(SeqCst) {
            return true;
        }
        if event.origin != clipmonger_platform::types::CaptureOrigin::Primary {
            self.last_capture_read.store(true, SeqCst);
        }
        false
    }

    /// One window activation reported by the `KWin` script or the
    /// foreign-toplevel tracker.
    #[cfg(linux_wayland)]
    pub(crate) fn window_activated(&self, ids: Vec<String>) {
        if let Ok(mut focus) = self.focus.lock() {
            focus.activated(ids);
        }
    }

    /// Whether a text format of `payloads` matches `privacy.ignore_patterns`.
    fn ignored_by_pattern(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        let Ok(patterns) = self
            .config
            .lock()
            .map(|cfg| cfg.privacy.ignore_patterns.clone())
        else {
            return false;
        };
        if patterns.is_empty() {
            return false;
        }
        let Ok(mut compiled) = self.ignore_patterns.lock() else {
            return false;
        };
        if !compiled.compiled_from(&patterns) {
            *compiled = clipmonger_core::ignore_patterns::IgnorePatterns::compile(&patterns);
        }
        compiled.matches(payloads)
    }

    /// Whether `payloads` carry the text of a refused copy that `origin`
    /// may be offering again. Adding a text by hand is not a re-offer of one
    /// that only a rule refused.
    fn sensitive_text_echo(&self, origin: &str, payloads: &[(String, Vec<u8>)]) -> bool {
        let Ok(slots) = self.sensitive_text.lock() else {
            return false;
        };
        let ruled = (origin != "clipmonger-cli").then_some(&slots.ruled);
        let hashes: Vec<&String> = slots
            .private
            .iter()
            .chain(ruled.into_iter().flatten())
            .flatten()
            .collect();
        !hashes.is_empty()
            && payloads.iter().any(|(mime, bytes)| {
                mime.split(';').next().map(str::trim) == Some("text/plain")
                    && hashes.contains(&&sensitive_text_hash(bytes))
            })
    }

    fn blank_capture(
        &self,
        payloads: &[(String, Vec<u8>)],
        capture: bool,
        primary: bool,
    ) -> Result<bool, IpcError> {
        let enabled = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?
            .monitor
            .drop_blank;
        let blank = clipmonger_core::policy::should_drop_blank(enabled, payloads);
        if blank && capture {
            self.note_skip_of("blank", primary);
        }
        Ok(blank)
    }

    fn ingest_capture_checked(
        &self,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<bool, IpcError> {
        self.ingest_capture_with(origin, sensitive, payloads, true, CaptureExtras::default())
            .map(|outcome| outcome.kept())
    }

    #[cfg(test)]
    fn ingest_capture_id(
        &self,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
        capture: bool,
    ) -> Result<IngestOutcome, IpcError> {
        self.ingest_capture_with(
            origin,
            sensitive,
            payloads,
            capture,
            CaptureExtras::default(),
        )
    }

    #[allow(clippy::too_many_lines)] // one ordered list of gates
    fn ingest_capture_with(
        &self,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
        capture: bool,
        mut extras: CaptureExtras<'_>,
    ) -> Result<IngestOutcome, IpcError> {
        if let Some(skipped) = capture
            .then(|| self.mirror_or_sensitive(origin, sensitive, extras.initial, extras.primary))
            .flatten()
        {
            return skipped
                .map(|_| IngestOutcome::Skipped(if sensitive { "private" } else { "mirror" }));
        }
        let mut trimmed = trim_text_terminators(payloads);
        let payloads: &[(String, Vec<u8>)] = &trimmed;
        if self.sensitive_text_echo(origin, payloads) {
            if capture && !extras.primary {
                self.clipboard_withheld();
            }
            return Ok(IngestOutcome::Skipped("private"));
        }
        let cfg = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?
            .clone();
        // Dropped only now, so that our own echo and the patterns saw them.
        let mut left_out = Vec::new();
        if !extras.rules.skip.is_empty() {
            let (skipped, kept) = std::mem::take(trimmed.to_mut())
                .into_iter()
                .partition(|(mime, _)| extras.rules.skips(mime));
            left_out = skipped;
            *trimmed.to_mut() = kept;
        }
        let rule_left_out = self.ignored_by_rule_pattern(&extras.rules.patterns, &left_out);
        let pattern_left_out = rule_left_out || self.ignored_by_pattern(&left_out);
        let had_payloads = !trimmed.is_empty();
        if !had_payloads && !left_out.is_empty() {
            if pattern_left_out {
                self.count_privacy_skip("pattern", capture, extras.initial, extras.primary)?;
                return Ok(IngestOutcome::Skipped("pattern"));
            }
            let named = extras.rules.named_skip;
            self.record_emptied(named, extras.initial, extras.primary)?;
            return Ok(IngestOutcome::Skipped("rule"));
        }
        if trimmed
            .iter()
            .any(|(mime, bytes)| cfg.monitor.exceeds_format_limit(mime, bytes.len() as u64))
        {
            cfg.monitor.filter_format_limits(trimmed.to_mut());
        }
        if trimmed.is_empty() && had_payloads {
            if capture && !extras.initial {
                self.note_format_limit(extras.primary);
            }
            return Ok(IngestOutcome::Skipped("format_limit"));
        }
        let payloads: &[(String, Vec<u8>)] = &trimmed;
        if self.blank_capture(payloads, capture && !extras.initial, extras.primary)? {
            return Ok(IngestOutcome::Skipped("blank"));
        }
        // Privacy refusals leave Ignore next armed for a storable copy.
        let ruled_pattern = self.ignored_by_rule_pattern(&extras.rules.patterns, payloads);
        let ignored_by_pattern =
            pattern_left_out || ruled_pattern || self.ignored_by_pattern(payloads);
        // A deferred Office picture is still part of the copy. Let its existing
        // read and storage path run rather than discard it based on text alone.
        let compare = capture
            && !sensitive
            && extras.picture.payloads.is_empty()
            && extras.deferred.is_none();
        let capture_guard = compare.then(|| self.lock_capture_ingest());
        if self.known_initial_payloads(extras.initial, payloads)? {
            return Ok(IngestOutcome::Skipped("initial observation"));
        }
        if compare && !ignored_by_pattern && self.owner_exit_capture(payloads) {
            self.clear_capture_skip(extras.primary);
            // Copied again over what we wrote.
            if !extras.primary {
                self.clipboard_seen(payloads);
            }
            return Ok(IngestOutcome::Skipped("duplicate monitor observation"));
        }
        if ignored_by_pattern {
            // A keeper offering this copy again names another program or
            // none, so the rule's pattern would not be asked.
            if ruled_pattern || rule_left_out {
                self.remember_ruled_payloads(extras.primary, payloads);
            }
            return self
                .count_privacy_skip("pattern", capture, extras.initial, extras.primary)
                .map(|_| IngestOutcome::Skipped("pattern"));
        }
        // Later copies retain the native text-only skip path, which avoids
        // asking an application for an Office picture we will discard.
        if !extras.initial
            && origin != "windows"
            && self.ignore_capture_once(origin, capture, payloads, extras.primary)
        {
            return Ok(IngestOutcome::Skipped("skip_next"));
        }
        if has_visible_text(payloads, cfg.monitor.drop_blank) && !cfg.privacy.strict {
            if let Some(read) = extras.deferred.take() {
                match read() {
                    Ok(picture) => extras.picture = picture,
                    Err(
                        error @ (clipmonger_platform::types::Error::CaptureExcluded
                        | clipmonger_platform::types::Error::CaptureAppExcluded),
                    ) => {
                        let reason = read_refusal_reason(&error);
                        self.record_private_skip(reason, extras.initial, extras.primary)?;
                        return Ok(IngestOutcome::Skipped(reason));
                    }
                    Err(clipmonger_platform::types::Error::Timeout(_)) if origin == "wayland" => {
                        self.note_capture_unread(extras.primary);
                        return Ok(IngestOutcome::Skipped("read_failed"));
                    }
                    Err(_) => return Ok(IngestOutcome::Skipped("changed")),
                }
            }
        } else {
            extras.picture = OfficePicture::default();
        }
        // Companion reads can discover a privacy exclusion after text. Only
        // a fully checked, storable copy may consume Ignore next.
        if self.ignore_capture_once(origin, capture, payloads, extras.primary) {
            return Ok(IngestOutcome::Skipped("skip_next"));
        }
        if self.capture_merged(origin, sensitive, payloads, capture) {
            return Ok(IngestOutcome::Skipped("duplicate monitor observation"));
        }
        // Keep comparison and storage serialized, but never hold this lock
        // while a deferred picture read talks to the clipboard owner.
        let _capture = capture_guard.unwrap_or_else(|| self.lock_capture_ingest());
        let cfg = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?
            .clone();
        let identities = if extras.source_apps.is_empty() {
            extras.source_app.into_iter().collect::<Vec<_>>()
        } else {
            extras.source_apps.clone()
        };
        if !office_split::identities_requested(origin, &identities, &cfg.monitor) {
            extras.picture = OfficePicture::default();
        }
        if self.history_locked() {
            if sensitive {
                return Ok(IngestOutcome::Skipped("private"));
            }
            // It could never be stored, and would block what follows it.
            if payloads.is_empty() {
                return Ok(IngestOutcome::Skipped("blank"));
            }
            // An added clip is answered with its id: only a copy is held.
            if !capture {
                return Err(history_lock::locked_error());
            }
            self.hold_capture(origin, payloads, extras, &cfg);
            return Ok(IngestOutcome::Held);
        }
        self.store_capture_pair(origin, sensitive, payloads, capture, extras, &cfg)
            .inspect_err(|_| self.forget_merged(payloads))
    }

    /// Keep a copy that passed every gate until the history is unlocked.
    fn hold_capture(
        &self,
        origin: &str,
        payloads: &[(String, Vec<u8>)],
        extras: CaptureExtras<'_>,
        cfg: &clipmonger_core::Config,
    ) {
        let primary = extras.primary;
        if !extras.picture.payloads.is_empty() {
            // Reserve the companion's time before the text and the next copy.
            recency_ms();
        }
        self.hold(history_lock::Held {
            identity: clipmonger_core::hash::content_hash(payloads),
            origin: origin.to_string(),
            at_ms: recency_ms(),
            program: extras
                .program
                .filter(|_| !cfg.privacy.strict)
                .map(str::to_string),
            primary,
            initial: extras.initial,
            body: history_lock::HeldBody::Copy {
                payloads: payloads.to_vec(),
                picture: extras.picture.payloads,
                source_app: extras.source_app.map(str::to_string),
            },
        });
        self.clear_capture_skip(primary);
        if !primary {
            self.clipboard_seen(payloads);
        }
    }

    fn known_initial_payloads(
        &self,
        initial: bool,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<bool, IpcError> {
        if !initial || payloads.is_empty() {
            return Ok(false);
        }
        let hash = clipmonger_core::hash::content_hash(payloads);
        let store = match self.store_read() {
            // The history is asked when the held copy is stored.
            Err(error) if error.code == "locked" => {
                return Ok(self.known_capture_skip(&hash) || self.holds(&hash))
            }
            store => store?,
        };
        let store = store
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".into()))?;
        let known = store
            .contains_payloads(payloads)
            .map_err(|_| IpcError::new("unavailable", "startup history query failed".into()))?;
        Ok(known || self.known_capture_skip(&hash))
    }

    fn known_capture_skip(&self, hash: &str) -> bool {
        self.capture_skips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(hash, std::time::Instant::now())
    }

    /// Skip a capture under "ignore next copy". A mouse selection is not a
    /// copy: it is skipped too, but the flag stays armed for the next one.
    fn skip_capture_identity(&self, hash: String, primary: bool) -> bool {
        let skip = if primary {
            self.skip_next_armed()
        } else {
            self.take_skip_next()
        };
        if !skip {
            return false;
        }
        // Skipped secrets must leave no digest on disk. A daemon restart
        // deliberately forgets these short-lived reconnect identities.
        self.capture_skips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remember(hash, std::time::Instant::now());
        if !primary {
            self.note_skip("skip_next");
        }
        true
    }

    fn lock_capture_ingest(&self) -> std::sync::MutexGuard<'_, ()> {
        self.capture_ingest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn owner_exit_capture(&self, payloads: &[(String, Vec<u8>)]) -> bool {
        if self.history_locked() {
            return self.newest_held_contains(payloads);
        }
        let contains = (|| {
            let guard = self.store_read()?;
            let store = guard
                .as_ref()
                .ok_or_else(|| IpcError::new("unavailable", "store unavailable".into()))?;
            if newest_capture_contains(store, payloads)? {
                return Ok(true);
            }
            let last = self
                .last_captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            match last {
                Some((id, formats)) => clip_contains(store, id, &formats, payloads),
                None => Ok::<_, IpcError>(false),
            }
        })();
        if let Ok(contains) = contains {
            contains
        } else {
            static LOGGED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "capture.newest_compare_failed",
                    &[],
                );
            }
            false
        }
    }

    fn set_last_capture(&self, last: Option<LastCapture>) {
        if last.is_some() {
            self.clipboard_stored();
        }
        *self
            .last_captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = last;
    }

    /// Call before writing the clipboard: it no longer holds the last copy, so
    /// a later recopy of that must move it to the top again.
    #[cfg(any(
        all(windows, feature = "backend-windows"),
        linux_x11,
        linux_wayland,
        macos_backend
    ))]
    pub(crate) fn forget_last_capture(&self) -> u64 {
        // Something else is about to be written over it.
        self.set_refused(None);
        self.set_last_capture(None);
        self.begin_write()
    }

    fn clear_capture_skip(&self, primary: bool) {
        // A selection between the two reports of a copy must not forget it.
        if !primary {
            if let Ok(mut last) = self.last_stub.lock() {
                *last = None;
            }
        }
        self.clear_skip_of(primary);
    }

    /// [`Self::clear_skip`] for a stored copy that may be a mouse selection,
    /// which leaves the note and the offer about the clipboard alone.
    fn clear_skip_of(&self, primary: bool) {
        if primary {
            let _push = self.hold_note_push();
            if let Ok(mut slot) = self.last_skip.lock() {
                if slot.is_some_and(|note| note.selection) {
                    *slot = None;
                }
            }
        } else {
            self.clear_skip();
        }
    }

    fn store_capture_pair(
        &self,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
        capture: bool,
        extras: CaptureExtras<'_>,
        cfg: &clipmonger_core::Config,
    ) -> Result<IngestOutcome, IpcError> {
        #[cfg(test)]
        {
            let hook = self.capture_store_hook.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        // Pin the profile across both writes and rollback, even if a restore is waiting.
        let gate = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".into()))?;
        if extras
            .stopped
            .is_some_and(|stopped| stopped.load(std::sync::atomic::Ordering::SeqCst))
        {
            return Ok(IngestOutcome::Skipped("stopped"));
        }
        let store_opt = self.store_read()?;
        let store = store_opt
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".into()))?;
        drop(gate);
        let primary = extras.primary;
        let picture = Self::store_office_picture(
            store,
            origin,
            extras.picture,
            extras.source_app,
            cfg,
            recency_ms(),
        );
        let program = extras.program.filter(|_| !cfg.privacy.strict);
        let outcome = self.store_capture_payloads(
            store, origin, sensitive, payloads, capture, primary, program,
        );
        if let (Ok(IngestOutcome::Stored(_)), Some(picture)) = (&outcome, &picture) {
            self.live.note_companion(picture.id);
        }
        if !matches!(outcome, Ok(IngestOutcome::Stored(_))) {
            if let Some(picture) = picture {
                if let Err(error) = Self::rollback_office_picture(store, &picture) {
                    daemon_runtime_emit(
                        clipmonger_core::runtime_log::Severity::Error,
                        "capture.office_picture_rollback_failed",
                        &[("code", &error.code)],
                    );
                }
            }
        }
        outcome
    }

    /// Let the other bridge retry a copy that could not be stored.
    #[allow(clippy::unused_self, unused_variables)]
    fn forget_merged(&self, payloads: &[(String, Vec<u8>)]) {
        #[cfg(linux_wayland)]
        {
            if let Ok(mut merger) = self.merger.lock() {
                merger.forget(&clipmonger_backend_wayland::merge::MergeKey::of(payloads));
            }
        }
    }

    /// Whether the other bridge already delivered this observation; unlike
    /// [`Self::capture_merged`] nothing is recorded.
    #[allow(clippy::unused_self, unused_variables)]
    fn merge_duplicate(
        &self,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
        capture: bool,
    ) -> bool {
        #[cfg(linux_wayland)]
        {
            if capture && !sensitive && !payloads.is_empty() {
                let (key, mimes, at_ms) = merge_observation(payloads);
                return self
                    .merger
                    .lock()
                    .is_ok_and(|merger| merger.suppresses(origin, &key, &mimes, at_ms));
            }
        }
        false
    }

    /// Keep the other bridge from storing a copy that was skipped here.
    #[allow(clippy::unused_self, unused_variables)]
    fn hold_merged(&self, origin: &str, payloads: &[(String, Vec<u8>)]) {
        #[cfg(linux_wayland)]
        {
            if !payloads.is_empty() {
                let (key, mimes, at_ms) = merge_observation(payloads);
                if let Ok(mut merger) = self.merger.lock() {
                    merger.hold(origin, &key, &mimes, at_ms);
                }
            }
        }
    }

    #[allow(clippy::unused_self, unused_variables)]
    fn capture_merged(
        &self,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
        capture: bool,
    ) -> bool {
        #[cfg(linux_wayland)]
        {
            // Explicit script adds must reach store dedupe, even if a monitor
            // just observed the same content through a clipboard bridge.
            if capture && !sensitive && !payloads.is_empty() {
                let (key, mimes, at_ms) = merge_observation(payloads);
                let duplicate = self.merger.lock().is_ok_and(|mut merger| {
                    merger.offer(origin, &key, &mimes, at_ms)
                        == clipmonger_backend_wayland::merge::MergeDecision::SuppressDuplicate
                });
                if duplicate {
                    return true;
                }
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn store_capture_payloads(
        &self,
        store: &Store,
        origin: &str,
        sensitive: bool,
        payloads: &[(String, Vec<u8>)],
        capture: bool,
        primary: bool,
        program: Option<&str>,
    ) -> Result<IngestOutcome, IpcError> {
        let limits = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))
            .map(|cfg| retention_limits(&cfg))?;
        let (decision, reason) =
            store_payloads_from(store, origin, sensitive, payloads, recency_ms(), program);
        let stored = matches!(
            decision,
            StoreDecision::Stored(_) | StoreDecision::MovedToTop(_)
        );
        if capture && !matches!(decision, StoreDecision::Sensitive) {
            self.note_store_result(stored);
        }
        if matches!(decision, StoreDecision::Failed) {
            return Err(capture_store_error(origin, reason));
        }
        if stored {
            if capture {
                self.clear_capture_skip(primary);
                if let StoreDecision::Stored(id) | StoreDecision::MovedToTop(id) = decision {
                    self.plugin_captured(id);
                    if !primary {
                        let formats = payloads.iter().map(|(mime, _)| mime.clone()).collect();
                        self.set_last_capture(Some((id, formats)));
                    }
                }
            }
            self.apply_retention(store, &limits, origin);
            self.notify_history_changed();
        }
        Ok(match decision {
            StoreDecision::Stored(id) | StoreDecision::MovedToTop(id) => IngestOutcome::Stored(id),
            _ => IngestOutcome::Skipped("private"),
        })
    }

    /// Apply the limits after a copy was stored. A failure is logged: the
    /// copy is stored all the same.
    fn apply_retention(
        &self,
        store: &Store,
        limits: &clipmonger_core::policy::Limits,
        origin: &str,
    ) {
        match self.note_retention(store.enforce_retention(limits)) {
            Ok(0) => {}
            Ok(purged) => {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Info,
                    "retention.purged",
                    &[
                        ("count", &purged.to_string()),
                        ("origin", runtime_origin(origin)),
                    ],
                );
                eprintln!("daemon: retention purged {purged} clips");
            }
            Err(e) => {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "retention.failed",
                    &[
                        ("operation", "retention"),
                        ("class", clipmonger_core::runtime_log::core_class(&e)),
                        ("code", &clipmonger_core::runtime_log::core_code(&e)),
                    ],
                );
                eprintln!("daemon: retention failed: {e}");
            }
        }
    }

    /// Remember for `status` whether this attempt to apply the limits failed.
    fn note_retention<T, E>(&self, result: Result<T, E>) -> Result<T, E> {
        self.retention_failed
            .store(result.is_err(), std::sync::atomic::Ordering::SeqCst);
        result
    }

    /// Enforce the retention caps without a new capture (seg-03: on insert
    /// and hourly), so `max_age_days` also expires clips while nothing is
    /// copied. Returns how many clips were purged.
    ///
    /// # Errors
    /// Returns an error when the store is unavailable or the purge fails.
    pub fn enforce_retention_now(&self) -> Result<u64, IpcError> {
        if self.history_locked() {
            return Ok(0);
        }
        self.store_held_now();
        let _gate = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".to_string()))?;
        self.enforce_retention_locked("retention_scheduled")
    }

    /// The caller holds `profile_op`, so config publication and retention
    /// use one coherent profile without recursively locking it.
    fn enforce_retention_locked(&self, operation: &str) -> Result<u64, IpcError> {
        // The user's limits are unknown; the defaults could delete history.
        if self.file_fallback() == Some(FileFallback::Nothing) || self.history_locked() {
            return Ok(0);
        }
        let mut store_failure = None;
        let result = (|| {
            let limits = self
                .config
                .lock()
                .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))
                .map(|cfg| retention_limits(&cfg))?;
            self.with_store(|store| {
                store.enforce_retention(&limits).map_err(|e| {
                    store_failure = Some((
                        clipmonger_core::runtime_log::core_class(&e).to_string(),
                        clipmonger_core::runtime_log::core_code(&e),
                    ));
                    IpcError::new(e.code(), e.to_string())
                })
            })
        })();
        let purged = self.note_retention(result).inspect_err(|e| {
            // State failures have no CoreError, but still need one warning.
            let (class, code) = store_failure.unwrap_or_else(|| (e.code.clone(), e.code.clone()));
            daemon_runtime_emit(
                clipmonger_core::runtime_log::Severity::Warn,
                "retention.failed",
                &[("operation", operation), ("class", &class), ("code", &code)],
            );
        })?;
        if purged > 0 {
            daemon_runtime_emit(
                clipmonger_core::runtime_log::Severity::Info,
                "retention.purged",
                &[("count", &purged.to_string()), ("origin", operation)],
            );
            eprintln!("daemon: {operation} retention purged {purged} clips");
            self.notify_history_changed();
        }
        Ok(purged)
    }

    /// Store a bounded wanted oversize observation, obeying current capture policy.
    pub fn ingest_oversize(&self, origin: &str, entries: &[OversizeEntry]) -> bool {
        match self.ingest_oversize_checked(origin, entries) {
            Ok(stored) => stored,
            Err(error) => {
                eprintln!("daemon: oversize capture unavailable: {error}");
                false
            }
        }
    }

    fn record_capture_privacy_skip(&self, reason: &'static str) -> Result<bool, IpcError> {
        self.record_privacy_skip(reason, true, false)
    }

    fn disarm_ignore_next(&self) {
        if !self.paused() {
            self.take_skip_next();
        }
    }

    fn record_privacy_skip(
        &self,
        reason: &'static str,
        capture: bool,
        initial: bool,
    ) -> Result<bool, IpcError> {
        // Other refusals cannot tell a new copy from the desktop's keeper
        // re-offering an old one, so they must not spend Ignore next on it.
        if matches!(reason, "private" | "app") && capture && !initial {
            self.disarm_ignore_next();
        }
        self.count_privacy_skip(reason, capture, initial, false)
    }

    /// A private mouse selection is counted like a private copy, but it is
    /// not the copy "ignore next copy" waits for. `reason` is "private", or
    /// "app" for a copy refused only by the denylist.
    fn record_private_skip(
        &self,
        reason: &'static str,
        initial: bool,
        primary: bool,
    ) -> Result<bool, IpcError> {
        if primary {
            self.count_privacy_skip(reason, true, initial, true)
        } else {
            self.record_privacy_skip(reason, true, initial)
        }
    }

    /// Record a privacy refusal and leave "ignore next copy" as it is.
    fn count_privacy_skip(
        &self,
        reason: &'static str,
        capture: bool,
        initial: bool,
        primary: bool,
    ) -> Result<bool, IpcError> {
        if initial {
            return Ok(false);
        }
        if capture {
            self.note_skip_of(reason, primary);
        }
        match self.with_store(|store| {
            store
                .record_privacy_skip()
                .map_err(|error| IpcError::new(error.code(), error.to_string()))
        }) {
            Err(error) if error.code == "locked" => self.count_held_skip(),
            counted => counted?,
        }
        Ok(false)
    }

    fn note_format_limit(&self, primary: bool) {
        self.note_skip_of("format_limit", primary);
    }

    /// Remember why the latest copy was not stored (see `last_skip`).
    fn note_skip(&self, reason: &'static str) {
        self.macros.copy_refused();
        self.clipboard_withheld();
        let _push = self.hold_note_push();
        self.set_refused(None);
        if let Ok(mut slot) = self.last_skip.lock() {
            *slot = Some(SkipNote {
                reason,
                at_ms: now_ms(),
                selection: false,
            });
        }
    }

    /// [`Self::note_skip`] for a copy that may be a mouse selection, whose
    /// refusal never replaces the note about the clipboard.
    fn note_skip_of(&self, reason: &'static str, primary: bool) {
        if !primary {
            self.note_skip(reason);
            return;
        }
        let _push = self.hold_note_push();
        if let Ok(mut slot) = self.last_skip.lock() {
            if slot.is_none_or(|note| note.selection) {
                *slot = Some(SkipNote {
                    reason,
                    at_ms: now_ms(),
                    selection: true,
                });
            }
        }
    }

    /// The clipboard holds stored content, so the last skip note is stale.
    fn clear_skip(&self) {
        let _push = self.hold_note_push();
        self.set_refused(None);
        if let Ok(mut slot) = self.last_skip.lock() {
            *slot = None;
        }
    }

    /// Record that the latest capture read nothing (see `last_capture_read`).
    /// A mouse selection says nothing about the clipboard.
    fn note_capture_unread(&self, primary: bool) {
        if !primary {
            self.clipboard_withheld();
        }
        self.note_capture_superseded(primary);
    }

    /// [`Self::note_capture_unread`] for a copy that another has replaced
    /// already: that one, reported next, says what the clipboard holds.
    fn note_capture_superseded(&self, primary: bool) {
        if !primary {
            self.last_capture_read
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn primary_capture_suppressed(
        &self,
        origin: clipmonger_platform::types::CaptureOrigin,
    ) -> bool {
        origin == clipmonger_platform::types::CaptureOrigin::Primary
            && self.self_writes.lock().is_ok_and(|mut registry| {
                registry.primary_capture_suppressed(self.self_write_now())
            })
    }

    /// Actual lazy-read capture adapter shared by Windows, X11 and Wayland.
    /// Sensitive/strict/pause checks precede payload reads and metadata copies;
    /// known oversize hints preflight the whole observation before any read.
    ///
    /// # Errors
    /// Returns policy/store errors; ordinary transfer errors are reported to `log`.
    pub fn capture_event<T: clipmonger_platform::traits::ClipboardTransfer>(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        transfer: &T,
        log: impl FnMut(&str),
    ) -> Result<bool, IpcError> {
        if event.is_emptied() {
            // Something may have been put there since, and is reported next.
            if !self.xwayland_mirror(origin)
                && !transfer.formats().is_ok_and(|formats| !formats.is_empty())
            {
                self.clipboard_found_empty();
            }
            return Ok(false);
        }
        self.live.forget_note();
        let stored = self.during_capture(|| self.capture_event_read(origin, event, transfer, log));
        if matches!(stored, Ok(true))
            && event.origin == clipmonger_platform::types::CaptureOrigin::Clipboard
        {
            self.remember_capture(event_token(event));
        }
        stored
    }

    fn capture_event_read<T: clipmonger_platform::traits::ClipboardTransfer>(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        transfer: &T,
        log: impl FnMut(&str),
    ) -> Result<bool, IpcError> {
        let Some(plan) = self.capture_read_plan(origin, event, transfer, None)? else {
            return Ok(false);
        };
        match transfer.capture_snapshot(event) {
            Ok(Some(snapshot)) => {
                let Some(plan) = self.capture_read_plan(
                    origin,
                    &snapshot.event,
                    &snapshot,
                    Some(plan.previous_read),
                )?
                else {
                    return Ok(false);
                };
                self.capture_event_inner(origin, &snapshot.event, &snapshot, plan, log)
            }
            Ok(None) => self.capture_event_inner(origin, event, transfer, plan, log),
            Err(error) => {
                self.note_capture_unread(
                    event.origin == clipmonger_platform::types::CaptureOrigin::Primary,
                );
                log_capture_read_skipped(&error);
                Ok(false)
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn capture_event_inner<T: clipmonger_platform::traits::ClipboardTransfer>(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        transfer: &T,
        plan: CaptureReadPlan,
        mut log: impl FnMut(&str),
    ) -> Result<bool, IpcError> {
        let CaptureReadPlan {
            previous_read,
            rules,
            cfg,
            mut wanted,
            mut skipped,
            emptied,
        } = plan;
        if emptied {
            self.refuse_emptied(origin, event, transfer, rules.named_skip)?;
            return Ok(false);
        }
        if let Some(refusal) = rules.refusal {
            // A refused program's copy, unless it is our own write.
            return self.refuse_unless_own_write(
                origin,
                event,
                transfer,
                &cfg.monitor,
                [wanted, skipped].concat(),
                (refusal, rules.named_refusal),
            );
        }
        let primary = event.origin == clipmonger_platform::types::CaptureOrigin::Primary;
        // Defer selection pictures so their size cannot replace the text copy.
        let rendering = take_office_rendering(event, &mut wanted);
        let limited_identity = oversize_identity(&[&wanted[..], &skipped[..]].concat());
        let mut format_dropped = limit_capture_offers(&mut wanted, &cfg.monitor);
        let known_oversize = known_capture_oversize(&wanted, &cfg.monitor);
        if !known_oversize.is_empty() {
            return self.ingest_oversize_observation(
                origin,
                &known_oversize,
                OversizeObservation::from_event(event),
            );
        }
        let selection = match transfer.capture_read_guard(event) {
            Ok(selection) => selection,
            Err(error) => {
                log_capture_read_skipped(&error);
                // A late report of a change that was replaced, often one of
                // our own writes, says nothing about the clipboard now.
                if matches!(error, clipmonger_platform::types::Error::CaptureChanged) {
                    self.note_capture_superseded(primary);
                } else {
                    self.note_capture_unread(primary);
                }
                return Ok(false);
            }
        };
        let mut payloads = Vec::new();
        let mut read_failed = false;
        if let Some(done) = self.read_capture_entries(
            origin,
            event,
            transfer,
            &cfg.monitor,
            wanted,
            &mut payloads,
            &mut read_failed,
            &mut format_dropped,
            true,
            &mut log,
        ) {
            return done;
        }
        let split = !rendering.is_empty()
            && !format_dropped.text
            && office_split::requested(origin, event, &cfg.monitor, &payloads);
        if !split
            && !rendering.is_empty()
            && !format_dropped.text
            && !has_text_beside_picture(&payloads, cfg.monitor.drop_blank)
        {
            if let Some(done) = self.read_capture_entries(
                origin,
                event,
                transfer,
                &cfg.monitor,
                rendering.clone(),
                &mut payloads,
                &mut read_failed,
                &mut format_dropped,
                true,
                &mut log,
            ) {
                return done;
            }
        }
        // Read only to be tested and recognised: these make no stub and are
        // reported under no limit.
        let kept = payloads.len();
        skipped.retain(|entry| !format_dropped.companion(&entry.mime));
        if let Some(done) = self.read_capture_entries(
            origin,
            event,
            transfer,
            &cfg.monitor,
            skipped,
            &mut payloads,
            &mut read_failed,
            &mut FormatDrops::default(),
            false,
            &mut log,
        ) {
            return done;
        }
        if read_failed && kept == 0 && payloads.iter().all(|(mime, _)| rules.skips(mime)) {
            // What should have been stored was not read.
            self.note_capture_unread(primary);
            return Ok(false);
        }
        if let Err(error) = capture_selection_kept(transfer, event, selection.as_deref()) {
            log_capture_read_skipped(&error);
            // The monitor will deliver a new selection separately; never store a mixture.
            if matches!(error, clipmonger_platform::types::Error::CaptureChanged) {
                self.note_capture_superseded(primary);
            } else {
                self.note_capture_unread(primary);
            }
            return Ok(false);
        }
        // A window can take the selection again unseen, now for a password.
        if !event.sensitive && transfer.capture_marked_secret(event) {
            self.note_capture_unread(primary);
            return Ok(false);
        }
        payloads.retain(|(mime, _)| !format_dropped.companion(mime));
        if payloads.is_empty() && format_dropped.any {
            self.finish_limited_capture(
                origin,
                event,
                read_failed,
                previous_read,
                &limited_identity,
            );
            return Ok(false);
        }
        if nothing_plausible(origin, &mut payloads) {
            self.note_capture_unread(primary);
            return Ok(false);
        }
        // Our own write first: a short one is not a skipped copy.
        if (!read_failed && self.suppress_capture(origin, event, &payloads))
            || self.capture_is_short(origin, event, &cfg.monitor, &payloads)?
        {
            return Ok(false);
        }
        let mut extras = if split {
            office_split::deferred_picture(
                origin,
                event,
                transfer,
                &cfg.monitor,
                &rendering,
                &mut log,
            )
        } else {
            CaptureExtras::default()
        };
        extras.initial = event.initial;
        extras.primary = primary;
        extras.rules = rules;
        extras.program = clip_program(event.source_apps.iter().map(String::as_str));
        let outcome = self.store_read_capture(origin, &payloads, extras)?;
        if matches!(outcome, IngestOutcome::Skipped("rule")) {
            self.note_emptied(origin, event);
        }
        // The refused content is still on the clipboard, under this copy's
        // token: a keeper offering a sensitive text again, or an Office copy
        // refused at its picture. Wayland has no token, only the text.
        if matches!(outcome, IngestOutcome::Skipped("private"))
            && !primary
            && !event.initial
            && (split || self.sensitive_text_echo(origin, &payloads))
        {
            if origin == "wayland" {
                self.note_offered_again(origin, event, &payloads);
            } else {
                self.note_refused(origin, event);
            }
        }
        Ok(outcome.kept())
    }

    fn store_read_capture(
        &self,
        origin: &str,
        payloads: &[(String, Vec<u8>)],
        extras: CaptureExtras<'_>,
    ) -> Result<IngestOutcome, IpcError> {
        let primary = extras.primary;
        if !primary {
            self.live.note_content(payloads);
        }
        self.ingest_capture_with(origin, false, payloads, true, extras)
            // The copy is lost, so a Klipper refill of it must be read.
            .inspect_err(|_| self.note_capture_unread(primary))
    }

    fn capture_read_plan<T: clipmonger_platform::traits::ClipboardTransfer>(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        transfer: &T,
        previous_read: Option<bool>,
    ) -> Result<Option<CaptureReadPlan>, IpcError> {
        let Some(previous_read) =
            self.capture_read_allowed(origin, event, transfer, previous_read)?
        else {
            return Ok(None);
        };
        let Some(rules) = self.native_rules(origin, event, transfer)? else {
            return Ok(None);
        };
        let Some(cfg) = self.capture_offers(event)? else {
            // What was there at a start is no copy made meanwhile.
            if !event.initial
                && event.origin == clipmonger_platform::types::CaptureOrigin::Clipboard
                && self.capture_paused()?
            {
                self.seen_while_paused(self.own_write_pending(origin, event));
            }
            return Ok(None);
        };
        let wanted = wanted_offers(event, &cfg, |mime| !rules.skips(mime));
        let mut skipped = wanted_offers(event, &cfg, |mime| rules.skips(mime));
        let left_out = !skipped.is_empty();
        // Never-store patterns test every text format, so those are read
        // before they are dropped. Our own write is recognised by everything
        // it holds, so all of it is read while one is expected.
        if !self.own_write_pending(origin, event) {
            let patterns = !cfg.privacy.ignore_patterns.is_empty() || !rules.patterns.is_empty();
            skipped.retain(|entry| patterns && entry.mime.starts_with("text/"));
        }
        let emptied = left_out && wanted.is_empty() && skipped.is_empty();
        Ok(Some(CaptureReadPlan {
            previous_read,
            rules,
            cfg,
            wanted,
            skipped,
            emptied,
        }))
    }

    fn restored_write(&self, event: &clipmonger_platform::types::CaptureEvent) -> bool {
        event.native_sequence.is_some_and(|sequence| {
            self.self_writes.lock().is_ok_and(|mut registry| {
                registry.consume_restore(&sequence.to_string(), self.self_write_now())
            })
        })
    }

    /// Whether `event` is numbered as the refused copy, which holds also when
    /// its restore is no longer expected.
    fn still_refused(&self, event: &clipmonger_platform::types::CaptureEvent) -> bool {
        let number = event.native_sequence.map(|sequence| sequence.to_string());
        number.is_some() && self.refusal().and_then(|refused| refused.token) == number
    }

    fn capture_read_allowed<T: clipmonger_platform::traits::ClipboardTransfer>(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        transfer: &T,
        previous_read: Option<bool>,
    ) -> Result<Option<bool>, IpcError> {
        // Our own emptied clipboard: not a copy, so nothing is read or noted.
        if cleared_clipboard(event) || self.primary_capture_suppressed(event.origin) {
            if event.origin == clipmonger_platform::types::CaptureOrigin::Clipboard {
                self.echo_seen();
            }
            return Ok(None);
        }
        if event.sensitive && origin != "windows" && !self.xwayland_mirror(origin) {
            self.remember_sensitive_selection(transfer, event.origin);
        }
        // A paste restore of ours, which may be a refused copy, or the refused
        // copy the offer still names: left alone before anything of it is read
        // or judged.
        if origin == "windows" && (self.restored_write(event) || self.still_refused(event)) {
            return Ok(None);
        }
        let _push = self.hold_note_push();
        let primary = event.origin == clipmonger_platform::types::CaptureOrigin::Primary;
        let reason = if event.ignored_app { "app" } else { "private" };
        let refusal = event.sensitive.then_some(reason);
        if let Some(skipped) = self.mirror_or_refused(origin, refusal, event.initial, primary) {
            if !primary && event.sensitive && !event.initial && !self.xwayland_mirror(origin) {
                self.note_refused(origin, event);
            }
            // A Klipper refill of a private copy must never stand in for it,
            // even when the earlier copy went unread.
            if event.sensitive
                && event.origin == clipmonger_platform::types::CaptureOrigin::Clipboard
                && !self.xwayland_mirror(origin)
            {
                self.last_capture_read
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            return skipped.map(|_| None);
        }
        // The retained offer must recheck privacy without marking this copy read twice.
        if let Some(previous_read) = previous_read {
            return Ok(Some(previous_read));
        }
        let previous_read = self
            .last_capture_read
            .load(std::sync::atomic::Ordering::SeqCst);
        if self.refill_of_read_copy(event) {
            return Ok(None);
        }
        Ok(Some(previous_read))
    }

    fn capture_is_short(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        monitor: &clipmonger_core::config::MonitorConfig,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<bool, IpcError> {
        if !short_windows_capture(origin, monitor.min_len, payloads) {
            return Ok(false);
        }
        // Only the Windows clipboard, which has no selections, is cut here.
        if !self.blank_capture(&trim_text_terminators(payloads), !event.initial, false)?
            && !event.initial
        {
            self.note_skip("short");
        }
        Ok(true)
    }

    fn capture_offers(
        &self,
        event: &clipmonger_platform::types::CaptureEvent,
    ) -> Result<Option<clipmonger_core::Config>, IpcError> {
        let cfg = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?
            .clone();
        if self.capture_paused()? {
            return Ok(None);
        }
        if strict_capture_requires_skip(event, &cfg) {
            let primary = event.origin == clipmonger_platform::types::CaptureOrigin::Primary;
            return self
                .count_privacy_skip("strict", true, event.initial, primary)
                .map(|_| None);
        }
        Ok(Some(cfg))
    }

    /// Read `entries` into `payloads`. `Some` is the capture's outcome when
    /// a read ends it early: an oversize stub, a privacy refusal or a
    /// clipboard that changed under the read.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn read_capture_entries<T: clipmonger_platform::traits::ClipboardTransfer>(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        transfer: &T,
        monitor: &clipmonger_core::config::MonitorConfig,
        entries: Vec<OversizeEntry>,
        payloads: &mut Vec<(String, Vec<u8>)>,
        read_failed: &mut bool,
        format_dropped: &mut FormatDrops,
        stubs: bool,
        log: &mut impl FnMut(&str),
    ) -> Option<Result<bool, IpcError>> {
        for entry in entries {
            if format_dropped.companion(&entry.mime) {
                continue;
            }
            if entry
                .bytes_hint
                .is_some_and(|bytes| clipmonger_core::policy::needs_stub(bytes, monitor.max_bytes))
            {
                if !stubs {
                    continue;
                }
                return Some(self.ingest_oversize_observation(
                    origin,
                    &[entry],
                    OversizeObservation::from_event(event),
                ));
            }
            let own_limit = clipmonger_core::config::format_class(&entry.mime)
                .and_then(|class| monitor.format_limits.get(class))
                .copied()
                .filter(|limit| *limit > 0);
            let read_limit =
                own_limit.map_or(monitor.max_bytes, |limit| limit.min(monitor.max_bytes));
            match transfer.read_capture(event.origin, &entry.mime, read_limit) {
                Ok(bytes) => {
                    if monitor.exceeds_format_limit(&entry.mime, bytes.len() as u64) {
                        format_dropped.record(&entry.mime);
                        continue;
                    }
                    if clipmonger_core::policy::needs_stub(bytes.len() as u64, monitor.max_bytes) {
                        if !stubs {
                            continue;
                        }
                        return Some(self.ingest_oversize_observation(
                            origin,
                            &[OversizeEntry {
                                mime: entry.mime,
                                bytes_hint: Some(bytes.len() as u64),
                            }],
                            OversizeObservation::from_event(event),
                        ));
                    }
                    payloads.push((entry.mime, bytes));
                }
                Err(error) => {
                    if origin == "windows" && event.native_sequence.is_some() {
                        match error {
                            clipmonger_platform::types::Error::CaptureExcluded
                            | clipmonger_platform::types::Error::CaptureAppExcluded => {
                                return Some(self.record_privacy_skip(
                                    read_refusal_reason(&error),
                                    true,
                                    event.initial,
                                ))
                            }
                            clipmonger_platform::types::Error::CaptureChanged => {
                                self.note_capture_superseded(
                                    event.origin
                                        == clipmonger_platform::types::CaptureOrigin::Primary,
                                );
                                return Some(Ok(false));
                            }
                            _ => {}
                        }
                    }
                    if matches!(error, clipmonger_platform::types::Error::ReadLimit(_))
                        && own_limit.is_some_and(|limit| limit <= monitor.max_bytes)
                    {
                        format_dropped.record(&entry.mime);
                        continue;
                    }
                    log_capture_read_skipped(&error);
                    if matches!(
                        error,
                        clipmonger_platform::types::Error::TooLarge(_)
                            | clipmonger_platform::types::Error::ReadLimit(_)
                    ) {
                        // A native or decoder guard does not establish the final size.
                        if !stubs {
                            continue;
                        }
                        return Some(self.ingest_oversize_observation(
                            origin,
                            &[OversizeEntry {
                                mime: entry.mime,
                                bytes_hint: None,
                            }],
                            OversizeObservation::from_event(event),
                        ));
                    }
                    *read_failed = true;
                    log(&format!("payload read skipped ({}): {error}", entry.mime));
                    if origin == "wayland"
                        && matches!(error, clipmonger_platform::types::Error::Timeout(_))
                    {
                        // A stalled source cannot leave a partial copy in history,
                        // and retrying its other formats would repeat the deadline.
                        self.note_capture_unread(
                            event.origin == clipmonger_platform::types::CaptureOrigin::Primary,
                        );
                        return Some(Ok(false));
                    }
                }
            }
        }
        None
    }

    fn finish_limited_capture(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        read_failed: bool,
        previous_read: bool,
        identity: &str,
    ) {
        let primary = event.origin == clipmonger_platform::types::CaptureOrigin::Primary;
        if !read_failed && self.suppress_capture_hash(origin, event, identity) {
            if !primary {
                self.last_capture_read
                    .store(previous_read, std::sync::atomic::Ordering::SeqCst);
            }
        } else {
            self.note_capture_unread(primary);
            if !event.initial {
                self.note_format_limit(primary);
            }
        }
    }

    fn suppress_capture(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        payloads: &[(String, Vec<u8>)],
    ) -> bool {
        self.suppress_capture_hash(origin, event, &write_identity(payloads))
    }

    fn suppress_capture_hash(
        &self,
        origin: &str,
        event: &clipmonger_platform::types::CaptureEvent,
        hash: &str,
    ) -> bool {
        let primary_origin = format!("{origin}-primary");
        let origin = if event.origin == clipmonger_platform::types::CaptureOrigin::Primary {
            primary_origin.as_str()
        } else {
            origin
        };
        let sequence = event.native_sequence.map(|value| value.to_string());
        let ours = self.self_writes.lock().is_ok_and(|mut registry| {
            registry.should_suppress_from(
                hash,
                sequence.as_deref(),
                self.self_write_now(),
                Some(origin),
            )
        });
        if ours && event.origin == clipmonger_platform::types::CaptureOrigin::Clipboard {
            self.echo_seen();
        }
        ours
    }

    fn ingest_oversize_checked(
        &self,
        origin: &str,
        entries: &[OversizeEntry],
    ) -> Result<bool, IpcError> {
        self.ingest_oversize_with(
            origin,
            entries,
            recency_ms(),
            clipmonger_core::entropy::random_u64,
        )
    }

    fn ingest_oversize_observation(
        &self,
        origin: &str,
        entries: &[OversizeEntry],
        observation: OversizeObservation,
    ) -> Result<bool, IpcError> {
        let primary = observation.primary;
        self.ingest_oversize_observed_id(
            origin,
            entries,
            recency_ms(),
            clipmonger_core::entropy::random_u64,
            true,
            observation,
        )
        .map(|outcome| outcome.kept())
        // The copy is lost, so a Klipper refill of it must be read.
        .inspect_err(|_| self.note_capture_unread(primary))
    }

    fn ingest_oversize_with(
        &self,
        origin: &str,
        entries: &[OversizeEntry],
        now: i64,
        random: impl FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
    ) -> Result<bool, IpcError> {
        self.ingest_oversize_id(origin, entries, now, random, true)
            .map(|outcome| outcome.kept())
    }

    fn remember_stub(&self, seen: StubSeen) {
        if let Ok(mut last) = self.last_stub.lock() {
            *last = Some(seen);
        }
    }

    /// The other capture path's report no longer counts as a repeat of the
    /// last stub: its clip may be the one removed, and then it is a new copy.
    fn end_stub_bridge(&self) {
        if let Ok(mut last) = self.last_stub.lock() {
            if let Some(seen) = last.as_mut() {
                seen.at_ms = i64::MIN;
            }
        }
    }

    fn ingest_oversize_id(
        &self,
        origin: &str,
        entries: &[OversizeEntry],
        now: i64,
        random: impl FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
        capture: bool,
    ) -> Result<IngestOutcome, IpcError> {
        self.ingest_oversize_observed_id(
            origin,
            entries,
            now,
            random,
            capture,
            OversizeObservation::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    fn ingest_oversize_observed_id(
        &self,
        origin: &str,
        entries: &[OversizeEntry],
        now: i64,
        random: impl FnMut() -> Result<u64, clipmonger_core::entropy::Error>,
        capture: bool,
        observation: OversizeObservation,
    ) -> Result<IngestOutcome, IpcError> {
        let OversizeObservation {
            initial,
            primary,
            copy,
            program,
        } = observation;
        let _capture = self
            .capture_ingest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.xwayland_mirror(origin) {
            return Ok(IngestOutcome::Skipped("mirror"));
        }
        let gate = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".to_string()))?;
        let cfg = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?
            .clone();
        if self.capture_paused()? {
            return Ok(IngestOutcome::Skipped("monitoring paused"));
        }
        let (bounded, drops) = bounded_oversize_entries(entries, &cfg);
        if bounded.is_empty() && drops.any {
            if capture && !initial {
                self.note_format_limit(primary);
            }
            return Ok(IngestOutcome::Skipped("format_limit"));
        }
        if strict_oversize_requires_skip(entries, &cfg) {
            return self
                .count_privacy_skip("strict", capture, initial, primary)
                .map(|_| IngestOutcome::Skipped("strict"));
        }
        if entries.len() > MAX_CAPTURE_FORMATS || origin.len() > 16 || !origin.is_ascii() {
            return Err(IpcError::new(
                "backend",
                "invalid oversize metadata".to_string(),
            ));
        }
        if bounded.is_empty() {
            return Ok(IngestOutcome::Skipped("format disabled"));
        }
        // Stable: `capture_ingest` is held.
        let store_opt = (!self.history_locked())
            .then(|| self.store_read())
            .transpose()?;
        let store = store_opt
            .as_ref()
            .map(|guard| {
                guard
                    .as_ref()
                    .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))
            })
            .transpose()?;
        let identity = clipmonger_core::hash::content_hash(&[(
            "application/x-clipmonger-oversize".into(),
            oversize_identity(&bounded).into_bytes(),
        )]);
        let in_history = match store {
            Some(store) if initial => matches_startup_stub(store, &bounded, cfg.monitor.max_bytes)?,
            _ => false,
        };
        if initial && (in_history || self.known_capture_skip(&identity)) {
            return Ok(IngestOutcome::Skipped("initial observation"));
        }
        let seen = StubSeen::new(origin, &bounded, copy, now);
        // Before Ignore next: the other path's report of a delivered copy
        // must not use it up.
        // Only clipboard stubs are remembered, so a selection is not one of them.
        if capture
            && !primary
            && self
                .last_stub
                .lock()
                .is_ok_and(|last| repeat_stub(last.as_ref(), &seen))
        {
            // It may be a copy made again over what we wrote.
            self.clipboard_withheld();
            return Ok(IngestOutcome::Skipped("duplicate monitor observation"));
        }
        if capture && self.skip_capture_identity(identity.clone(), primary) {
            // The other path may still report the skipped copy.
            if !primary {
                self.remember_stub(seen);
            }
            return Ok(IngestOutcome::Skipped("skip_next"));
        }
        drop(gate);
        let Some(store) = store else {
            if !capture {
                return Err(history_lock::locked_error());
            }
            self.hold(history_lock::Held {
                identity,
                origin: origin.to_string(),
                at_ms: now,
                program: program.filter(|_| !cfg.privacy.strict),
                primary,
                initial,
                body: history_lock::HeldBody::Stub(bounded),
            });
            if capture {
                if !primary {
                    self.remember_stub(seen);
                }
                self.clear_skip_of(primary);
            }
            return Ok(IngestOutcome::Held);
        };
        let id = store_stub(
            store,
            origin,
            &bounded,
            cfg.monitor.max_bytes,
            now,
            random,
            !capture,
            program.as_deref().filter(|_| !cfg.privacy.strict),
        );
        if capture {
            self.note_store_result(id.is_ok());
        }
        let id = id?;
        // Script input is not a clipboard bridge observation and must not
        // suppress a later real copy with the same format metadata.
        if capture && !primary {
            self.remember_stub(seen);
            // A stub keeps no formats, so no later copy matches it.
            self.set_last_capture(Some((id, Vec::new())));
        }
        self.apply_retention(store, &retention_limits(&cfg), origin);
        if capture {
            self.clear_skip_of(primary);
            self.plugin_captured(id);
        }
        self.notify_history_changed();
        Ok(IngestOutcome::Stored(id))
    }

    /// Resolve canonical UUIDs with a direct metadata-only lookup, including removed clips.
    fn find_clip(&self, id: &str) -> Result<Option<uuid::Uuid>, IpcError> {
        self.with_store(|store| {
            let parsed = uuid::Uuid::parse_str(id)
                .map_err(|_| IpcError::new("bad_params", "invalid clip UUID".to_string()))?;
            if parsed.hyphenated().to_string() != id {
                return Err(IpcError::new("bad_params", "invalid clip UUID".to_string()));
            }
            store
                .contains_clip_id(parsed)
                .map(|found| found.then_some(parsed))
                .map_err(|error| IpcError::new(error.code(), error.to_string()))
        })
    }

    /// Whether captured copies are refused: paused, or the privacy settings
    /// are unknown.
    fn capture_paused(&self) -> Result<bool, IpcError> {
        let paused = self
            .monitoring_paused
            .lock()
            .map(|flag| *flag)
            .map_err(|_| IpcError::new("internal", "monitor flag poisoned".to_string()))?;
        Ok(paused || self.file_fallback() == Some(FileFallback::Nothing))
    }

    /// Whether "ignore next copy" is armed.
    fn skip_next_armed(&self) -> bool {
        self.skip_next_copy
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn ignore_capture_once(
        &self,
        origin: &str,
        capture: bool,
        payloads: &[(String, Vec<u8>)],
        primary: bool,
    ) -> bool {
        if !capture || !self.skip_next_armed() {
            return false;
        }
        if self.merge_duplicate(origin, false, payloads, capture)
            || !self.skip_capture_identity(clipmonger_core::hash::content_hash(payloads), primary)
        {
            return false;
        }
        if !primary {
            self.hold_merged(origin, payloads);
        }
        true
    }

    /// Disarm "ignore next copy", returning whether it was armed: the copy
    /// at hand is the one to ignore.
    fn take_skip_next(&self) -> bool {
        self.skip_next_copy
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the monitor is currently paused.
    fn paused(&self) -> bool {
        self.monitoring_paused.lock().is_ok_and(|flag| *flag)
    }

    /// Read guard on the clip store for `&self` arms.
    fn store_read(&self) -> Result<std::sync::RwLockReadGuard<'_, Option<Store>>, IpcError> {
        // Before the lock: a waiting writer holds new readers back.
        if self.history_locked() {
            return Err(history_lock::locked_error());
        }
        let guard = self
            .store
            .read()
            .map_err(|_| IpcError::new("internal", "store lock poisoned".to_string()))?;
        if guard.is_none() {
            return Err(IpcError::new(
                "unavailable",
                "store unavailable".to_string(),
            ));
        }
        Ok(guard)
    }

    fn with_store<F, T>(&self, f: F) -> Result<T, IpcError>
    where
        F: FnOnce(&Store) -> Result<T, IpcError>,
    {
        let guard = self.store_read()?;
        let Some(store) = guard.as_ref() else {
            return Err(IpcError::new(
                "unavailable",
                "store unavailable".to_string(),
            ));
        };
        f(store)
    }

    /// Requested clip id from `params`, looked up in the store.
    fn requested_clip(&self, params: &Value) -> Result<Option<uuid::Uuid>, IpcError> {
        let id = params
            .get("clip")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        self.find_clip(&id)
    }

    // Suitable as a `map_err` callback without wrapping every call site.
    #[allow(clippy::needless_pass_by_value)]
    fn compact_error(error: clipmonger_core::store::ScanError) -> IpcError {
        use clipmonger_core::store::{ScanError, SnapshotError};
        if let ScanError::InvalidRegex(message) = &error {
            return IpcError::new("invalid_regex", message.clone());
        }
        let code = match error {
            ScanError::MetadataTooLarge => "metadata_too_large",
            ScanError::InvalidBudget
            | ScanError::Snapshot(
                SnapshotError::QueryTooLong
                | SnapshotError::InvalidToken
                | SnapshotError::QueryMismatch
                | SnapshotError::OwnerMismatch,
            ) => "bad_params",
            ScanError::Snapshot(SnapshotError::Unknown | SnapshotError::Expired) => "stale_cursor",
            ScanError::Snapshot(SnapshotError::Capacity) => "capacity",
            ScanError::Snapshot(
                SnapshotError::IndexMissing
                | SnapshotError::IndexMissingReadOnly
                | SnapshotError::IndexInvalid,
            ) => "not_ready",
            _ => "backend",
        };
        IpcError::new(code, "compact history request failed".to_string())
    }

    fn handle_compact(&self, params: &Value) -> Result<Value, IpcError> {
        use clipmonger_ipc::proto::methods::{HistoryCompactParams, HistoryCompactResult};
        let request: HistoryCompactParams = serde_json::from_value(params.clone())
            .map_err(|_| IpcError::new("bad_params", "invalid compact request".into()))?;
        if request.query.len() > 4096
            || !(1..=65536).contains(&request.byte_budget)
            || !(1..=32).contains(&request.candidate_budget)
            || !(1..=50).contains(&request.row_budget)
        {
            return Err(IpcError::new(
                "bad_params",
                "invalid compact budget or query".into(),
            ));
        }
        self.with_store(|store| {
            let token = match request.cursor.as_deref() {
                Some(value) => {
                    let token = clipmonger_core::store::SnapshotToken::decode(value)
                        .map_err(|e| Self::compact_error(e.into()))?;
                    store
                        .validate_compact_query(request.owner, token, &request.query)
                        .map_err(Self::compact_error)?;
                    store
                        .validate_compact_mode(request.owner, token, request.search_mode)
                        .map_err(Self::compact_error)?;
                    token
                }
                None if request.pinned_first => store
                    .begin_compact_scan_pinned_first_mode(
                        request.owner,
                        &request.query,
                        request.search_mode,
                    )
                    .map_err(Self::compact_error)?,
                None => store
                    .begin_compact_scan_mode(request.owner, &request.query, request.search_mode)
                    .map_err(Self::compact_error)?,
            };
            let unpinned_total = if request.pinned_first && request.cursor.is_none() {
                Some(
                    store
                        .unpinned_history_count()
                        .map_err(Self::compact_error)?,
                )
            } else {
                None
            };
            let chunk = store
                .step_compact_scan(
                    request.owner,
                    token,
                    request.byte_budget,
                    request.candidate_budget,
                    request.row_budget,
                )
                .map_err(Self::compact_error)?;
            let result = HistoryCompactResult {
                owner: request.owner,
                generation: request.generation,
                rows: chunk.rows,
                cursor: (!chunk.done).then(|| token.encode()),
                done: chunk.done,
                bytes_read: chunk.bytes_read,
                candidates: chunk.candidates,
                // Only a failed sweep is reported: a sweep that is still
                // catching up with new clips (a few seconds) is not news.
                uri_search_incomplete: store.uri_search_failed(),
                unpinned_total,
            };
            serde_json::to_value(result)
                .map_err(|_| IpcError::new("backend", "compact serialization failed".into()))
        })
    }

    fn handle_compact_cancel(&self, params: &Value) -> Result<Value, IpcError> {
        use clipmonger_ipc::proto::methods::{
            HistoryCompactCancelParams, HistoryCompactCancelResult,
        };
        let request: HistoryCompactCancelParams = serde_json::from_value(params.clone())
            .map_err(|_| IpcError::new("bad_params", "invalid compact cancel".into()))?;
        if request.query.len() > 4096 {
            return Err(IpcError::new("bad_params", "invalid compact query".into()));
        }
        let token = clipmonger_core::store::SnapshotToken::decode(&request.cursor)
            .map_err(|e| Self::compact_error(e.into()))?;
        self.with_store(|store| {
            store
                .validate_compact_query(request.owner, token, &request.query)
                .map_err(Self::compact_error)?;
            store
                .cancel_compact_scan(request.owner, token)
                .map_err(Self::compact_error)?;
            // The cursor may have been what kept deleted content on disk.
            let _ = store.maintain_erasure();
            serde_json::to_value(HistoryCompactCancelResult {
                owner: request.owner,
                generation: request.generation,
                cancelled: true,
            })
            .map_err(|_| IpcError::new("backend", "compact serialization failed".into()))
        })
    }

    /// Those of `ids` that are still in the history.
    fn live_clips(&self, ids: &[uuid::Uuid]) -> Vec<uuid::Uuid> {
        self.with_store(|store| {
            store
                .live_identities(Some(ids))
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })
        .map(|live| live.into_iter().map(|(id, _)| id).collect())
        .unwrap_or_default()
    }

    /// `history.purge_removed`: hard-delete the removed clips.
    fn handle_purge_removed(&self) -> Result<Value, IpcError> {
        let purged = self
            .store_read()?
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
            .purge_removed()
            .map_err(|e| IpcError::new(e.code(), e.to_string()))?;
        Ok(serde_json::json!({"purged": purged}))
    }

    /// `history.clear`: delete every clip that is not pinned.
    fn handle_history_clear(&self) -> Result<Value, IpcError> {
        let (cleared, clipboard) = self.removing(None, || {
            self.store_read()?
                .as_ref()
                .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
                .clear_history()
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })?;
        daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Info,
            "history.cleared",
            &[("count", &cleared.to_string())],
        );
        self.notify_history_changed();
        Ok(serde_json::json!({"cleared": cleared, "clipboard": clipboard}))
    }

    /// Read metadata and optional plain text derived from the stored payloads.
    fn handle_history_get(&self, params: &Value) -> Result<Value, IpcError> {
        let Some(found) = self.requested_clip(params)? else {
            return Ok(serde_json::json!({"clip": null}));
        };
        let guard = self.store_read()?;
        let store = guard
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
        let plain_text = params.get("plain_text").and_then(Value::as_bool) == Some(true);
        let fetched = if plain_text {
            store.get_clip_text(found)
        } else {
            store.get_clip(found)
        };
        let Some((mut clip, payloads)) = fetched
            .map_err(|e| IpcError::new("backend", e.to_string()))?
            .filter(|(clip, _)| !clip.removed)
        else {
            return Ok(serde_json::json!({"clip": null}));
        };
        // The reply is one IPC line, so a text lookup is bounded even when the
        // caller names no limit.
        let cap = params
            .get("plain_text_max_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(HISTORY_LIST_BUDGET as u64);
        if plain_text {
            // The search text repeats the text and can fill the line alone.
            clip.search_text.clear();
        }
        let title = store
            .clip_title(found)
            .map_err(|e| IpcError::new("backend", e.to_string()))?;
        let mut reply = serde_json::json!({"clip": clip, "title": title});
        let mut fields_cut = fit_clip(&mut reply["clip"]);
        // No edit stores a title this long, but the line must hold any row.
        fields_cut |= cut_string(&mut reply["title"]);
        if fields_cut {
            reply["fields_cut"] = true.into();
        }
        if plain_text {
            let text = clipmonger_core::plain_text::plain_text(&payloads);
            if let Some(len) = text
                .as_ref()
                .map(String::len)
                .filter(|len| *len as u64 > cap)
            {
                reply["plain_text_len"] = serde_json::json!(len);
            } else {
                reply["plain_text"] = serde_json::json!(text);
                // Escapes can make a text within the cap too long to send.
                if wire_size(&reply) > REPLY_MAX {
                    if let Some(reply) = reply.as_object_mut() {
                        reply.remove("plain_text");
                    }
                    reply["plain_text_len"] = serde_json::json!(text.map(|text| text.len()));
                }
            }
        }
        Ok(reply)
    }

    /// `history.update`: change a clip's title, text or both.
    fn handle_history_update(&self, params: &Value) -> Result<Value, IpcError> {
        use clipmonger_core::EditError;
        use clipmonger_ipc::proto::methods::{HistoryUpdateParams, HistoryUpdateResult};
        // No capture may store the new text between the search for an equal
        // clip and the edit. Taken before the store, as captures take them.
        let _capture = self.lock_capture_ingest();
        let guard = self.store_read()?;
        let store = guard
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
        // The parse error would quote the title or text.
        let request: HistoryUpdateParams = serde_json::from_value(params.clone())
            .map_err(|_| IpcError::new("bad_params", "invalid history.update".into()))?;
        let max_bytes = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?
            .monitor
            .max_bytes;
        // A larger limit than a capture's would store what none could.
        if request
            .text
            .as_ref()
            .is_some_and(|text| text.trim_end_matches('\0').len() as u64 > max_bytes)
        {
            return Err(IpcError::new(
                "bad_params",
                "history.update: text too long".into(),
            ));
        }
        let merged_into = store
            .edit_clip(
                request.clip,
                request.title.as_deref(),
                request.text.as_deref(),
                request.expected_hash.as_deref(),
            )
            .map_err(|error| {
                let code = match &error {
                    EditError::NotFound => "not_found",
                    EditError::Conflict => "conflict",
                    EditError::Refused(_) => "bad_params",
                    EditError::Core(error) => error.code(),
                };
                IpcError::new(code, format!("history.update: {error}"))
            })?;
        drop(guard);
        self.release_merge_window();
        self.notify_history_changed();
        serde_json::to_value(HistoryUpdateResult {
            updated: true,
            merged_into,
        })
        .map_err(|e| IpcError::new("internal", e.to_string()))
    }

    /// Dispatch one `history.*` method.
    fn handle_history(&self, method: &str, params: &Value) -> Result<Value, IpcError> {
        match method {
            "history.compact" => self.handle_compact(params),
            "history.compact.cancel" => self.handle_compact_cancel(params),
            "history.list" => {
                let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(100);
                let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
                let include_removed = params
                    .get("include_removed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let clips = self
                    .store_read()?
                    .as_ref()
                    .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
                    .list_history(limit, offset, include_removed)
                    .map_err(|e| IpcError::new("backend", e.to_string()))?;
                // Whole clips up to a byte budget: a page of large texts (each
                // carries its search text) must not exceed the IPC frame limit.
                let mut page = Vec::with_capacity(clips.len());
                let mut bytes = 0_usize;
                let mut truncated = false;
                for clip in clips {
                    let mut value = serde_json::to_value(&clip)
                        .map_err(|e| IpcError::new("internal", e.to_string()))?;
                    let mut size = wire_size(&value);
                    // Too large even for an empty page: paging by offset could
                    // never get past it.
                    if size > HISTORY_LIST_BUDGET && page.is_empty() {
                        fit_clip(&mut value);
                        size = wire_size(&value);
                    }
                    if bytes.saturating_add(size) > HISTORY_LIST_BUDGET {
                        truncated = true;
                        break;
                    }
                    bytes += size;
                    page.push(value);
                }
                Ok(serde_json::json!({"clips": page, "truncated": truncated}))
            }
            "history.get" => self.handle_history_get(params),
            "history.update" => self.handle_history_update(params),
            "history.delete" if params.get("clips").is_some() => {
                self.delete_clips(&params["clips"])
            }
            "history.delete" => match self.requested_clip(params)? {
                Some(found) => {
                    let live = self.live_clips(&[found]);
                    let ((), clipboard) = self.removing(Some(&[found]), || {
                        self.store_read()?
                            .as_ref()
                            .ok_or_else(|| {
                                IpcError::new("unavailable", "store unavailable".to_string())
                            })?
                            .soft_delete(found)
                            .map_err(|e| IpcError::new("backend", e.to_string()))
                    })?;
                    self.notify_history_deleted(&live);
                    Ok(serde_json::json!({"deleted": true, "clipboard": clipboard}))
                }
                None => Ok(serde_json::json!({"deleted": false})),
            },
            "history.pin" => {
                let pinned = params
                    .get("pinned")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let changed = match self.requested_clip(params)? {
                    Some(found) => self
                        .store_read()?
                        .as_ref()
                        .ok_or_else(|| {
                            IpcError::new("unavailable", "store unavailable".to_string())
                        })?
                        .set_pinned(found, pinned)
                        .map_err(|e| IpcError::new("backend", e.to_string()))?,
                    None => false,
                };
                // The clipboard bar is a second view of the history.
                if changed {
                    self.notify_history_changed();
                }
                Ok(serde_json::json!({"pinned": changed && pinned}))
            }
            "history.purge_removed" => self.handle_purge_removed(),
            "history.thumbnail" => self.handle_history_thumbnail(params),
            "history.clear" => self.handle_history_clear(),
            other => Err(IpcError::new(
                "unknown_method",
                format!("unknown method: {other}"),
            )),
        }
    }

    pub fn thumbnail_context_handler(
        state: std::sync::Arc<Self>,
    ) -> clipmonger_ipc::server::ContextHandler {
        clipmonger_ipc::server::ContextHandler {
            method: "history.thumbnail".to_string(),
            handler: std::sync::Arc::new(move |params, cancel| {
                state.handle_history_thumbnail_with_cancel(&params, Some(cancel))
            }),
        }
    }

    fn handle_history_thumbnail(&self, params: &Value) -> Result<Value, IpcError> {
        self.handle_history_thumbnail_with_cancel(params, None)
    }

    // Validation, admission, snapshot and child lifecycle retain their ordering.
    #[allow(clippy::too_many_lines)]
    fn handle_history_thumbnail_with_cancel(
        &self,
        params: &Value,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Value, IpcError> {
        use crate::thumbnail::{DEFAULT_MAX_PX, MAX_INPUT_BYTES, MAX_PX, MIN_PX};
        let check_cancel = || {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
            {
                Err(IpcError::new(
                    "cancelled",
                    "thumbnail cancelled".to_string(),
                ))
            } else {
                Ok(())
            }
        };
        // --- validation before admission ---
        let clip_val = params
            .get("clip")
            .ok_or_else(|| IpcError::new("invalid_params", "clip required".to_string()))?;
        let clip_str = clip_val
            .as_str()
            .ok_or_else(|| IpcError::new("invalid_params", "clip must be a string".to_string()))?;
        let clip_id = clip_str
            .parse::<uuid::Uuid>()
            .map_err(|_| IpcError::new("invalid_params", "invalid clip".to_string()))?;
        let max_px = match params.get("max_px") {
            None => DEFAULT_MAX_PX,
            Some(v) => {
                let n = v.as_u64().ok_or_else(|| {
                    IpcError::new("invalid_params", "max_px must be an integer".to_string())
                })?;
                if !(u64::from(MIN_PX)..=u64::from(MAX_PX)).contains(&n) {
                    return Err(IpcError::new(
                        "invalid_params",
                        "max_px out of range".to_string(),
                    ));
                }
                u32::try_from(n).map_err(|_| {
                    IpcError::new("invalid_params", "max_px out of range".to_string())
                })?
            }
        };
        if let Some(mime_val) = params.get("mime") {
            let mime_str = mime_val.as_str().ok_or_else(|| {
                IpcError::new("invalid_params", "mime must be a string".to_string())
            })?;
            if mime_str != "image/png" {
                return Err(IpcError::new(
                    "invalid_params",
                    "mime must be image/png".to_string(),
                ));
            }
        }
        check_cancel()?;
        // --- admission before store allocation ---
        let permit = self.thumbnail.try_admit().map_err(|e| match e {
            crate::thumbnail::ThumbnailError::Busy => {
                IpcError::new("busy", "thumbnail busy".to_string())
            }
            crate::thumbnail::ThumbnailError::Shutdown => {
                IpcError::new("shutdown", "thumbnail shutdown".to_string())
            }
            crate::thumbnail::ThumbnailError::SpawnFailed(_) => {
                IpcError::new("unavailable", "thumbnail unavailable".to_string())
            }
            _ => IpcError::new(e.code(), "thumbnail unavailable".to_string()),
        })?;
        check_cancel()?;
        // --- snapshot within with_store then release guard before child ---
        let snapshot_opt = {
            let result: Result<Option<clipmonger_core::PayloadSnapshot>, IpcError> = self
                .with_store(|store| {
                    #[cfg(test)]
                    {
                        let hook = self
                            .thumbnail_snapshot_hook
                            .lock()
                            .ok()
                            .and_then(|slot| slot.clone());
                        if let Some(hook) = hook {
                            hook();
                        }
                    }
                    check_cancel()?;
                    #[cfg(test)]
                    self.thumbnail_payload_reads
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    match store.get_payload(clip_id, "image/png", MAX_INPUT_BYTES) {
                        Ok(opt) => Ok(opt),
                        Err(e) => Err(IpcError::new(e.code(), "store error".to_string())),
                    }
                });
            result?
        };
        check_cancel()?;
        let Some(snapshot) = snapshot_opt else {
            return Ok(serde_json::json!({"thumbnail": null}));
        };
        let output = permit
            .decode_with_cancel(&snapshot.data, max_px, cancel)
            .map_err(|e| match e {
                crate::thumbnail::ThumbnailError::Busy => {
                    IpcError::new("busy", "thumbnail busy".to_string())
                }
                crate::thumbnail::ThumbnailError::Shutdown => {
                    IpcError::new("shutdown", "thumbnail shutdown".to_string())
                }
                crate::thumbnail::ThumbnailError::Timeout => {
                    IpcError::new("timeout", "thumbnail timeout".to_string())
                }
                crate::thumbnail::ThumbnailError::Cancelled => {
                    IpcError::new("cancelled", "thumbnail cancelled".to_string())
                }
                _ => IpcError::new(e.code(), "thumbnail decode failed".to_string()),
            })?;
        let b64 = encode_thumbnail_png(&output.png);
        Ok(serde_json::json!({
            "thumbnail": {
                "clip": snapshot.clip_id,
                "content_hash": snapshot.content_hash,
                "mime": "image/png",
                "width": output.width,
                "height": output.height,
                "png_base64": b64
            }
        }))
    }

    /// Dispatch `monitor.set`: explicit state wins, `toggle` flips the flag.
    fn handle_monitor(&self, params: &Value) -> Result<Value, IpcError> {
        let mut flag = self
            .monitoring_paused
            .lock()
            .map_err(|_| IpcError::new("internal", "monitor flag poisoned".to_string()))?;
        let before = *flag;
        if params.get("toggle").and_then(Value::as_bool) == Some(true) {
            *flag = !*flag;
        } else if let Some(state) = params.get("state") {
            *flag = state.as_str().unwrap_or("On") != "On";
        }
        let paused = *flag;
        drop(flag);
        if paused {
            self.end_paste_queue();
        }
        // The UI shows the state on a button; without this it learns of a
        // change made elsewhere only at its next poll.
        if paused != before {
            self.notify_caps_changed();
        }
        if let Some(skip) = params.get("skip_next").and_then(Value::as_bool) {
            self.skip_next_copy
                .store(skip, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(serde_json::json!({
            "ok": true,
            "monitoring_paused": paused,
            "skip_next": self.skip_next_armed(),
        }))
    }

    /// Dispatch GNOME's existing capture.report contract. Decide the entire
    /// capture from bounded metadata before decoding any ordinary payload.
    fn handle_capture(&self, params: &Value) -> Result<Value, IpcError> {
        let Some(key) = params.get("report_key") else {
            return self.handle_capture_uncached(params);
        };
        let key = key
            .as_str()
            .filter(|key| !key.is_empty() && key.len() <= 128)
            .ok_or_else(|| {
                IpcError::new("bad_params", "capture.report: invalid report_key".into())
            })?;
        // Serialize lookup and processing across connections; concurrent retries
        // must see the first reply before any capture side effects run again.
        // A panic cannot leave a partial entry: replies are appended only after
        // processing completes, so recovering this cache preserves valid replies.
        let mut reports = self
            .capture_reports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reply = if let Some(cached) = reports.iter().find(|cached| cached.key == key) {
            cached.reply.clone()
        } else {
            let reply = self.handle_capture_uncached(params);
            // Retry errors instead of preserving a failure under this key.
            // Invalid report keys return before this cache is reached.
            if reply.is_ok() {
                if reports.len() == 128 {
                    reports.pop_front();
                }
                reports.push_back(CaptureReportReply {
                    key: key.to_string(),
                    reply: reply.clone(),
                });
            }
            reply
        };
        // A retry can upload fresh blobs before discovering its cached reply.
        // Release those unused bytes, including formats refused before ingest.
        if let Some(clip) = params
            .get("event")
            .and_then(|event| event.get("clip"))
            .and_then(Value::as_str)
        {
            self.uploads().retain(|(id, _), _| id != clip);
        }
        reply
    }

    /// A stored report leaves its copy on the clipboard under the report's
    /// `token`, which is how a removal asks the extension about it.
    fn handle_capture_uncached(&self, params: &Value) -> Result<Value, IpcError> {
        self.live.forget_note();
        // Its blobs were sent first, so the copy is as old as the earliest.
        let clip = params
            .get("event")
            .and_then(|event| event.get("clip"))
            .and_then(Value::as_str);
        let began = self
            .uploads()
            .iter()
            .filter(|((id, _), _)| Some(id.as_str()) == clip)
            .map(|(_, asm)| asm.writes)
            .min()
            .unwrap_or_else(|| self.writes_begun());
        let reply = Self::during_capture_since(began, || self.handle_capture_report(params))?;
        if reply["accepted"] == true {
            if let Some(token) = params.get("token").and_then(Value::as_str) {
                self.remember_capture(Some(token.to_string()));
            }
        }
        Ok(reply)
    }

    #[allow(clippy::too_many_lines)]
    fn handle_capture_report(&self, params: &Value) -> Result<Value, IpcError> {
        if self.extension_report_redundant() {
            return Ok(serde_json::json!({"accepted": false}));
        }
        let _push = self.hold_note_push();
        let event = params.get("event").unwrap_or(&Value::Null);
        let initial = event.get("initial").map_or(Ok(false), |value| {
            value.as_bool().ok_or_else(invalid_report_metadata)
        })?;
        match event.get("sensitive") {
            Some(Value::Bool(true)) => {
                // The extension applies its denylist before reading, and
                // says so with no program name and nothing of the copy.
                if !initial && event.get("refused").and_then(Value::as_str) == Some("app") {
                    self.skip_app_report(params)?;
                } else if !initial {
                    self.record_capture_privacy_skip("private")?;
                    self.note_refused_report(params);
                }
                return Ok(serde_json::json!({"accepted": false}));
            }
            None | Some(Value::Bool(false)) => {}
            _ => return Err(invalid_report_metadata()),
        }
        let cfg = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?
            .clone();
        if self.capture_paused()? {
            // The extension does not report our own writes.
            if !initial {
                self.clipboard_withheld();
            }
            return Ok(serde_json::json!({"accepted": false}));
        }
        // The extension's word that there is nothing to take, with no copy.
        if let Some(nothing) = event.get("nothing").and_then(Value::as_str) {
            if !initial {
                match nothing {
                    "emptied" => self.clipboard_found_empty(),
                    "unsupported" => self.clipboard_withheld(),
                    _ => return Err(invalid_report_metadata()),
                }
            }
            return Ok(serde_json::json!({"accepted": false}));
        }
        let mut meta = read_report_metadata(params)?;
        if meta
            .source_apps
            .iter()
            .any(|app| report_source_ignored(Some(app), &cfg))
        {
            if !initial {
                self.skip_app_report(params)?;
            }
            return Ok(serde_json::json!({"accepted": false}));
        }
        let rules =
            self.capture_decision(&capture_rules::report_windows(event, &meta.source_apps))?;
        let clip = event
            .get("clip")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(refusal) = rules.refusal {
            meta.blob_text_dropped = self.report_blob_text_limited(clip, &meta, &cfg);
            self.refuse_report_unless_echo(
                params,
                &meta,
                &cfg,
                (refusal, rules.named_refusal),
                initial,
            )?;
            return Ok(serde_json::json!({"accepted": false}));
        }
        if cfg.privacy.strict
            && meta
                .mimes
                .iter()
                .any(|mime| capture::wanted_format(mime, &cfg.monitor.formats))
            && !meta
                .mimes
                .iter()
                .any(|mime| wanted_capture_mime(mime, &cfg))
        {
            self.record_privacy_skip("strict", true, initial)?;
            return Ok(serde_json::json!({"accepted": false}));
        }
        // GNOME assigns a new report ID on each poll, so it is not a copy identity.
        let observation = OversizeObservation {
            initial,
            program: report_program(&meta).map(str::to_string),
            ..OversizeObservation::default()
        };
        meta.blob_text_dropped = self.report_blob_text_limited(clip, &meta, &cfg);
        let office_text = !report_text_limited(&meta, &cfg)
            && meta.mimes.iter().any(|mime| office_document_offer(mime))
            && meta.mimes.iter().any(|mime| capture::plain_text(mime));
        let split = !cfg.privacy.strict
            && !rules.skips("image/png")
            && office_text
            && clipmonger_platform::paste_policy::desktop_program_matches(
                &meta.source_apps,
                &cfg.monitor.office_picture_split,
            );
        let mut oversize = report_oversize_entries(&meta, &cfg)?;
        oversize.retain(|entry| !rules.skips(&entry.mime));
        // Acted on only where the report would be stored, so that our own
        // paste coming back stays unremarked.
        let unnamed = self.old_extension_hides_the_program(&meta.source_apps, &cfg);
        if !oversize.is_empty()
            && (!office_text
                || oversize
                    .iter()
                    .any(|entry| !entry.mime.starts_with("image/")))
        {
            if unnamed {
                return self.skip_unnamed_report(initial);
            }
            let accepted = self.ingest_oversize_observation("gnome", &oversize, observation)?;
            return Ok(serde_json::json!({"accepted": accepted}));
        }
        let mut format_dropped = false;
        let mut payloads =
            decode_report_payloads(&meta, &cfg, &mut format_dropped, office_text, &mut oversize)?;
        payloads.extend(self.claim_report_blobs(clip, &meta, &cfg));
        order_report_payloads(&mut payloads, meta.offers);
        if self.report_is_paste_echo(&payloads, &limited_report_identity(&meta, &cfg)) {
            return Ok(serde_json::json!({"accepted": false}));
        }
        let mut wanted = meta
            .mimes
            .iter()
            .filter(|mime| wanted_capture_mime(mime, &cfg))
            .peekable();
        if payloads.is_empty()
            && oversize.is_empty()
            && wanted.peek().is_some()
            && wanted.all(|mime| rules.skips(mime))
        {
            self.record_emptied(rules.named_skip, initial, false)?;
            if !initial {
                self.note_refused_report(params);
            }
            return Ok(serde_json::json!({"accepted": false}));
        }
        if !initial
            && payloads.is_empty()
            && (format_dropped
                || meta.mimes.iter().any(|mime| {
                    wanted_capture_mime(mime, &cfg)
                        && !rules.skips(mime)
                        && report_format_limited(&meta, mime, &cfg)
                }))
        {
            self.note_format_limit(false);
        }
        if payloads.is_empty() {
            return Ok(serde_json::json!({"accepted": false}));
        }
        if unnamed {
            return self.skip_unnamed_report(initial);
        }
        self.ingest_office_report(
            (params, &meta),
            &cfg,
            payloads,
            &oversize,
            split,
            rules,
            observation,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn ingest_office_report(
        &self,
        (params, meta): (&Value, &CaptureReportMetadata<'_>),
        cfg: &clipmonger_core::Config,
        mut payloads: Vec<(String, Vec<u8>)>,
        oversize: &[OversizeEntry],
        split: bool,
        rules: capture_rules::CaptureDecision,
        observation: OversizeObservation,
    ) -> Result<Value, IpcError> {
        let mut extras = if meta.mimes.iter().any(|mime| office_document_offer(mime))
            && has_text_beside_picture(&payloads, cfg.monitor.drop_blank)
        {
            let (mut pictures, text) = payloads
                .into_iter()
                .partition(|(mime, _)| mime.starts_with("image/"));
            payloads = text;
            nothing_plausible("gnome", &mut pictures);
            if split {
                CaptureExtras {
                    source_app: meta
                        .source_app
                        .filter(|app| !app.trim().is_empty())
                        .or_else(|| {
                            meta.source_apps
                                .iter()
                                .copied()
                                .find(|app| !app.trim().is_empty())
                        }),
                    source_apps: meta.source_apps.clone(),
                    picture: OfficePicture { payloads: pictures },
                    ..CaptureExtras::default()
                }
            } else {
                CaptureExtras::default()
            }
        } else {
            if !oversize.is_empty() {
                let accepted = self.ingest_oversize_observation("gnome", oversize, observation)?;
                return Ok(serde_json::json!({"accepted": accepted}));
            }
            CaptureExtras::default()
        };
        extras.initial = observation.initial;
        extras.rules = rules;
        extras.program = report_program(meta);
        let outcome = self.ingest_capture_with("gnome", false, &payloads, true, extras)?;
        // "private" here is a refused copy offered again, by another owner and
        // so under another token.
        if matches!(outcome, IngestOutcome::Skipped("rule" | "private")) && !observation.initial {
            self.note_refused_report(params);
        }
        Ok(serde_json::json!({"accepted": outcome.kept()}))
    }

    /// Whether GNOME extension capture reports add nothing: on an X11
    /// session with the live X11 backend, its watcher sees every clipboard
    /// change (privacy hints included) and recognises the daemon's own
    /// writes, while the extension's copy of a paste or permanent-clip
    /// write would be stored as a new clip (GNOME 46 Xorg).
    #[allow(clippy::unused_self)]
    fn extension_report_redundant(&self) -> bool {
        #[cfg(linux_x11)]
        {
            skip_extension_capture(x11_session(), self.caps.has_backend("x11"))
        }
        #[cfg(not(linux_x11))]
        {
            false
        }
    }

    /// Dispatch `blob.put`: assemble chunks keyed by `(clip, mime)`; on
    /// `eof`, verify the total SHA-256 when present and ingest the assembled
    /// payload as one capture.
    /// Whether an extension report is the extension reading back its own
    /// paste (GNOME Wayland); other builds have no extension paste.
    #[allow(clippy::unused_self)]
    fn report_is_paste_echo(&self, payloads: &[(String, Vec<u8>)], limited_identity: &str) -> bool {
        #[cfg(linux_wayland)]
        {
            if payloads.is_empty() {
                self.assist_echo_hash(limited_identity)
            } else {
                self.assist_echo(payloads)
            }
        }
        #[cfg(not(linux_wayland))]
        {
            let _ = (payloads, limited_identity);
            false
        }
    }

    fn report_blob_text_limited(
        &self,
        clip: &str,
        meta: &CaptureReportMetadata<'_>,
        cfg: &clipmonger_core::Config,
    ) -> bool {
        let guard = self.uploads();
        meta.offers.iter().any(|offer| {
            let Some(mime) = offer.get("mime").and_then(Value::as_str) else {
                return false;
            };
            offer.get("blob").and_then(Value::as_bool) == Some(true)
                && wanted_capture_mime(mime, cfg)
                && capture::plain_text(mime)
                && guard
                    .get(&(clip.to_string(), mime.to_string()))
                    .is_some_and(|asm| {
                        asm.done
                            && cfg
                                .monitor
                                .exceeds_format_limit(mime, asm.data.len() as u64)
                    })
        })
    }

    /// Take the finished `blob.put` payloads that a report's offers name
    /// (`"blob": true`) for its `clip`. Formats the config does not want, or
    /// a blob that never finished, contribute nothing.
    fn claim_report_blobs(
        &self,
        clip: &str,
        meta: &CaptureReportMetadata<'_>,
        cfg: &clipmonger_core::Config,
    ) -> Vec<(String, Vec<u8>)> {
        let mut guard = self.uploads();
        let mut claimed = Vec::new();
        for offer in meta.offers {
            if offer.get("blob").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(mime) = offer.get("mime").and_then(Value::as_str) else {
                continue;
            };
            let key = (clip.to_string(), mime.to_string());
            if guard.get(&key).is_some_and(|asm| asm.done) {
                if let Some(asm) = guard.remove(&key) {
                    if wanted_capture_mime(mime, cfg) && !report_format_limited(meta, mime, cfg) {
                        claimed.push((key.1, asm.data));
                    }
                }
            }
        }
        claimed
    }

    /// The staged uploads. A panic elsewhere must not strand their bytes or
    /// refuse every later upload.
    fn uploads(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), BlobAsm>> {
        self.blob_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Drop uploads whose sender went away.
    fn expire_uploads(&self, now: i64) {
        self.uploads()
            .retain(|_, asm| now >= asm.updated_ms && now - asm.updated_ms <= 60_000);
    }

    fn handle_blob_put(&self, params: &Value) -> Result<Value, IpcError> {
        // Refuse while the store is down or read-only, like every capture
        // write: a blob accepted now could never be stored with its report.
        // A locked history holds the copy, so its blobs are taken.
        match self.store_read() {
            Err(error) if error.code == "locked" => {}
            guard => match guard?.as_ref() {
                None => {
                    return Err(IpcError::new(
                        "unavailable",
                        "store unavailable".to_string(),
                    ))
                }
                Some(store) if store.is_read_only() => {
                    return Err(IpcError::new(
                        "unsupported",
                        "store is open read-only for recovery".to_string(),
                    ));
                }
                Some(_) => {}
            },
        }
        let clip = params
            .get("clip")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mime = params
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if clip.is_empty() || mime.is_empty() {
            return Err(IpcError::new(
                "backend",
                "blob.put: clip and mime required".to_string(),
            ));
        }
        let seq = params
            .get("seq")
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX);
        let eof = params.get("eof").and_then(Value::as_bool).unwrap_or(false);
        let sha256 = params
            .get("sha256")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let chunk = params
            .get("data_b64")
            .and_then(Value::as_str)
            .and_then(b64_decode)
            .ok_or_else(|| IpcError::new("backend", "blob.put: bad base64 chunk".to_string()))?;
        let max_bytes = self
            .config
            .lock()
            .map_or(16 * 1024 * 1024, |config| config.monitor.max_bytes);
        let key = (clip, mime);
        {
            let writes = self.writes_begun();
            let now = now_ms();
            self.expire_uploads(now);
            let mut guard = self.uploads();
            if guard.get(&key).is_some_and(|asm| asm.done) {
                guard.remove(&key);
            }
            let asm = guard.entry(key.clone()).or_insert_with(|| BlobAsm {
                data: Vec::new(),
                next_seq: 0,
                updated_ms: now,
                done: false,
                writes,
            });
            if seq != asm.next_seq {
                guard.remove(&key);
                return Err(IpcError::new(
                    "backend",
                    "blob.put: non-contiguous seq".to_string(),
                ));
            }
            asm.data.extend_from_slice(&chunk);
            asm.next_seq = asm.next_seq.wrapping_add(1);
            asm.updated_ms = now;
            if asm.data.len() as u64 > max_bytes {
                guard.remove(&key);
                return Err(IpcError::new(
                    "backend",
                    "blob.put: assembled blob exceeds max_bytes".to_string(),
                ));
            }
            if !eof {
                return Ok(serde_json::json!({"ok": true}));
            }
            if let Some(expected) = sha256 {
                if !expected.eq_ignore_ascii_case(&sha256_hex(&asm.data)) {
                    guard.remove(&key);
                    return Err(IpcError::new(
                        "backend",
                        "blob.put: sha256 mismatch".to_string(),
                    ));
                }
            }
            // Stored with the rest of its copy when the capture.report
            // naming this clip arrives (handle_capture), so an image and
            // the HTML around it become one row, not one row each.
            asm.done = true;
        }
        Ok(serde_json::json!({"ok": true}))
    }

    /// Dispatch `config.get`: full stored config JSON, or one dotted key.
    fn handle_config_get(&self, params: &Value) -> Value {
        let Some(key) = params
            .get("key")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
        else {
            return self.config_load_status();
        };
        let full = self.config_json();
        let mut cursor = &full;
        for part in key.split('.') {
            match cursor.get(part) {
                Some(next) => cursor = next,
                None => return serde_json::json!({"config": Value::Null}),
            }
        }
        serde_json::json!({"config": cursor.clone()})
    }

    fn apply_autostart_sync(
        &self,
        enabled: bool,
    ) -> Result<autostart::ExplicitOutcome, clipmonger_platform::types::Error> {
        self.autostart_service()?.apply_explicit_sync(enabled)
    }

    /// Dispatch `config.set`: apply one dotted key and persist
    /// `<profile>/config.toml`.
    fn handle_config_set(&self, params: &Value) -> Result<Value, IpcError> {
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".to_string()))?;
        let profile = self
            .profile_dir
            .lock()
            .map_or_else(|_| PathBuf::new(), |dir| dir.clone());
        if profile.as_os_str().is_empty() {
            return Err(IpcError::new(
                "unavailable",
                "config.set: no profile dir configured".to_string(),
            ));
        }
        let key = params
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| IpcError::new("backend", "config.set: key required".to_string()))?;
        let value = params.get("value").cloned().unwrap_or(Value::Null);
        if key == "autostart" || key.starts_with("autostart.enabled.") {
            return Err(IpcError::new(
                "backend",
                "config.set: invalid autostart key".into(),
            ));
        }
        if key == "autostart.enabled" && !value.is_boolean() {
            return Err(IpcError::new(
                "backend",
                "config.set: autostart.enabled requires a boolean".into(),
            ));
        }
        if key == "autostart.enabled" && self.autostart_is_portable() {
            return Err(IpcError::new(
                "unsupported",
                "config.set: autostart is unavailable in portable mode".into(),
            ));
        }
        let current = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".into()))?
            .clone();
        let old_enabled = current.autostart.enabled;
        let previous_limits = retention_limits(&current);
        let mut candidate = current.without_env();
        apply_config_key(&mut candidate, key, &value)
            .map_err(|e| IpcError::new("backend", format!("config.set: {e}")))?;
        if key == "privacy" || key.starts_with("privacy.ignore_patterns") {
            clipmonger_core::ignore_patterns::validate_all(&candidate.privacy.ignore_patterns)
                .map_err(|e| {
                    IpcError::new(
                        "backend",
                        format!(
                            "config.set: privacy.ignore_patterns: pattern {}: {}",
                            e.index + 1,
                            e.message
                        ),
                    )
                })?;
        }
        // Lowering a limit without the history would delete unseen at unlock.
        // Strict mode, which halves them, stays settable.
        let mut limited = candidate.clone();
        limited.privacy.strict = current.privacy.strict;
        if self.history_locked()
            && retention_limits(&limited) != retention_limits(&current.without_env())
        {
            return Err(history_lock::locked_error());
        }
        self.save_config_candidate(&candidate, &profile.join("config.toml"), key, old_enabled)?;
        settle_load_problems(&mut candidate, key);
        candidate.apply_env();
        let retention_changed = previous_limits != retention_limits(&candidate);
        self.publish_config(candidate);
        if retention_changed {
            self.retain_after_config_set();
        }
        Ok(serde_json::json!({"ok": true}))
    }

    /// Apply changed retention caps at once. The setting is already saved
    /// and live, so a failing purge is logged like the capture path does and
    /// the hourly worker tries again.
    fn retain_after_config_set(&self) {
        if let Err(e) = self.enforce_retention_locked("config_set") {
            eprintln!("daemon: retention after config.set failed: {}", e.message);
        }
    }

    /// Dispatch `db.info`: the Databases tab diagnostics. With
    /// `{"check": true}` it also runs the full integrity check and reports
    /// `health` as `"ok"` or `"corrupt"` (with `health_detail`).
    fn handle_db_info(&self, params: &Value) -> Result<Value, IpcError> {
        let check = params.get("check").and_then(Value::as_bool) == Some(true);
        self.with_store(|store| {
            let info = store
                .diagnostics()
                .map_err(|e| IpcError::new(e.code(), e.to_string()))?;
            let mut body =
                serde_json::to_value(info).map_err(|e| IpcError::new("internal", e.to_string()))?;
            if check {
                let (health, detail) = match store.integrity_full() {
                    Ok(()) => ("ok", String::new()),
                    Err(e) => {
                        daemon_runtime_emit(
                            clipmonger_core::runtime_log::Severity::Error,
                            "db.integrity_failed",
                            &[
                                ("class", clipmonger_core::runtime_log::core_class(&e)),
                                ("code", &clipmonger_core::runtime_log::core_code(&e)),
                            ],
                        );
                        ("corrupt", e.to_string())
                    }
                };
                body["health"] = Value::from(health);
                body["health_detail"] = Value::from(detail);
            }
            Ok(body)
        })
    }

    /// Dispatch `db.compact`: vacuum the database in place and report the
    /// size before and after.
    fn handle_db_compact(&self) -> Result<Value, IpcError> {
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".to_string()))?;
        let (before, after) = self.with_store(|store| {
            store
                .compact()
                .map_err(|e| IpcError::new(e.code(), e.to_string()))
        })?;
        daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Info,
            "db.compacted",
            &[
                ("before", &before.to_string()),
                ("after", &after.to_string()),
            ],
        );
        Ok(serde_json::json!({"before": before, "after": after}))
    }

    /// Dispatch `backup.create`: snapshot the live store into a ZIP at `dest`.
    fn handle_backup_create(&self, params: &Value) -> Result<Value, IpcError> {
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".to_string()))?;
        let dest = params
            .get("dest")
            .and_then(Value::as_str)
            .ok_or_else(|| IpcError::new("backend", "backup.create: dest required".to_string()))?;
        self.with_store(|store| {
            store
                .backup_zip(Path::new(dest))
                .map_err(|e| IpcError::new(e.code(), e.to_string()))?;
            Ok(())
        })?;
        Ok(serde_json::json!({"path": dest}))
    }

    /// Dispatch `backup.restore`: transactionally restore a ZIP over the
    /// profile, then reopen the store so the same process serves the
    /// restored clips. A bad `src` leaves the old DB in place.
    fn handle_backup_restore(
        &self,
        params: &Value,
        passphrase: Option<&clipmonger_core::key_file::SecretString>,
    ) -> Result<Value, IpcError> {
        let src = params
            .get("src")
            .and_then(Value::as_str)
            .ok_or_else(|| IpcError::new("backend", "backup.restore: src required".to_string()))?;
        let profile = self
            .profile_dir
            .lock()
            .map_or_else(|_| PathBuf::new(), |dir| dir.clone());
        if profile.as_os_str().is_empty() {
            return Err(IpcError::new(
                "unavailable",
                "backup.restore: no profile dir configured".to_string(),
            ));
        }
        // Before the lock below, which the macro's own steps may need.
        self.macros.cancel_and_wait();
        let _op = self
            .profile_op
            .lock()
            .map_err(|_| IpcError::new("internal", "profile op poisoned".to_string()))?;
        // A job reads the store throughout, and a restore waiting for it
        // would stall every other reader. Jobs start under `profile_op`.
        if self.transfer.running() {
            return Err(transfer_jobs::busy());
        }
        let _restoring = self.begin_restore()?;
        // Prepare before closing Store
        let current = self.served_key();
        let secrets = clipmonger_core::store::RestoreSecrets {
            passphrase,
            current: current.as_ref(),
        };
        let prepared = Store::prepare_restore_with(Path::new(src), &profile, secrets)
            .map_err(|e| IpcError::new(e.code(), e.to_string()))?;
        if current.is_none() {
            self.ready_keychain_for_restore()?;
        }
        let config_warning = prepared.config_warning();
        let candidate = if prepared.incoming().join("config.toml").exists() {
            Some(
                clipmonger_core::Config::load(&prepared.incoming().join("config.toml"))
                    .map_err(|e| IpcError::new(e.code(), e.to_string()))?,
            )
        } else {
            None
        };
        if candidate.is_some() {
            let current = self
                .config
                .lock()
                .map_err(|_| IpcError::new("internal", "config state poisoned".into()))?
                .clone();
            self.preserve_invalid_config(&current, &profile.join("config.toml"))?;
        }
        // Approvals were given for the macros that are about to be replaced.
        self.forget_approvals()?;
        self.forget_scripts()?;
        self.forget_plugins()?;
        let installed = self.install_prepared_restore(prepared);
        // And one given meanwhile is for those too.
        let _ = self.forget_approvals();
        let _ = self.forget_scripts();
        let _ = self.forget_plugins();
        let mut result = installed?;
        self.load_auto_switch();
        self.end_paste_queue();
        if let Some(cfg) = candidate {
            if !cfg.load_problems.is_empty() {
                if let Ok(mut backup) = self.config_backup.lock() {
                    // The restored file needs its own original copy before any edit.
                    *backup = config_safety::ConfigBackup::Pending;
                }
            }
            let enabled = cfg.autostart.enabled;
            self.publish_config(cfg);
            let warning = match self.autostart_service() {
                Ok(service) if service.is_portable() => Some("portable"),
                Ok(service) if !service.is_available() => Some("unavailable"),
                Ok(service) => service
                    .apply_explicit_sync(enabled)
                    .err()
                    .map(|_| "apply_failed"),
                Err(_) => Some("unavailable"),
            };
            if let Some(code) = warning {
                result = serde_json::json!({"ok": true, "autostart_warning": {"code": code}});
            }
        }
        if let Some(kind) = config_warning {
            result["config_warning"] = serde_json::json!({"code": "unreadable"});
            daemon_runtime_emit(
                clipmonger_core::runtime_log::Severity::Warn,
                "config.restore_skipped",
                &[("key", "config.toml"), ("kind", kind)],
            );
        }
        // The restored settings are already live; warn once and retry on the hourly run.
        let _ = self.enforce_retention_locked("backup_restore");
        Ok(result)
    }

    fn install_prepared_restore(
        &self,
        prepared: clipmonger_core::store::PreparedRestore,
    ) -> Result<Value, IpcError> {
        let mut write = self
            .store
            .write()
            .map_err(|_| IpcError::new("internal", "store lock poisoned".to_string()))?;
        let old = write
            .take()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
        let was_encrypted = old.data_key().is_some();
        if let Err((old, error)) = old.close() {
            *write = Some(old);
            return Err(IpcError::new(error.code(), error.to_string()));
        }
        #[cfg(test)]
        {
            let hook = self.restore_hook.lock().unwrap().take();
            if let Some(hook) = hook {
                hook(&prepared);
            }
        }
        let (result, store) = match prepared.install_and_open() {
            Ok(store) => (Ok(serde_json::json!({"ok": true})), Some(store)),
            Err(failure) => {
                let code = if failure.recovery_dir.is_some() {
                    "unavailable"
                } else {
                    failure.error.code()
                };
                let error = IpcError::new(code, failure.error.to_string());
                (Err(error), failure.store)
            }
        };
        // A plain history that turned encrypted is the restored one, even when
        // its settings could not be installed.
        let replaced = !was_encrypted && store.as_ref().is_some_and(|s| s.data_key().is_some());
        *write = store;
        self.take_over_restored(write.as_ref());
        drop(write);
        if result.is_err() && replaced {
            self.load_auto_switch();
            self.end_paste_queue();
            self.notify_history_changed();
            self.notify_permanents_changed();
        }
        result
    }

    /// Dispatch `logs.tail`: the last `lines` of `<profile>/audit.log`,
    /// capped at 1000. Omitted/audit source preserves the audit contract;
    /// daemon/ui select fixed bounded active runtime files, never backups.
    fn handle_logs_tail(&self, params: &Value) -> Result<Value, IpcError> {
        let want = params
            .get("lines")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .min(1000) as usize;
        if params.get("source").is_some() && params.get("source").and_then(Value::as_str).is_none()
        {
            return Err(IpcError::new(
                "invalid_params",
                "logs.tail: source must be a string".to_string(),
            ));
        }
        let source = params.get("source").and_then(Value::as_str);
        match source {
            None | Some("audit") => {
                let path = self
                    .profile_dir
                    .lock()
                    .map_or_else(|_| PathBuf::new(), |dir| dir.join("audit.log"));
                let text = match read_audit(&path) {
                    Ok(text) => text,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(serde_json::json!({"lines": []}));
                    }
                    Err(e) => {
                        return Err(IpcError::new(
                            "backend",
                            format!("logs.tail: cannot read audit log: {e}"),
                        ));
                    }
                };
                let all: Vec<&str> = text.lines().collect();
                let start = all.len().saturating_sub(want);
                let lines: Vec<&str> = all[start..].to_vec();
                Ok(serde_json::json!({"lines": lines}))
            }
            Some("daemon" | "ui") => {
                let role = if source == Some("daemon") {
                    clipmonger_core::runtime_log::Role::Daemon
                } else {
                    clipmonger_core::runtime_log::Role::Ui
                };
                let profile = self
                    .profile_dir
                    .lock()
                    .map_err(|_| IpcError::new("internal", "profile state poisoned".to_string()))?
                    .clone();
                if profile.as_os_str().is_empty() {
                    return Err(IpcError::new(
                        "unavailable",
                        "logs.tail: no profile dir".to_string(),
                    ));
                }
                match clipmonger_core::runtime_log::global_tail(&profile, role, want) {
                    Ok(lines) => {
                        if let Some(err) = (role == clipmonger_core::runtime_log::Role::Daemon)
                            .then(|| clipmonger_core::runtime_log::global_status(role))
                            .flatten()
                        {
                            return Ok(serde_json::json!({"lines": lines, "sink_error": err}));
                        }
                        Ok(serde_json::json!({"lines": lines}))
                    }
                    Err(e) => Err(IpcError::new(
                        "backend",
                        format!("logs.tail: cannot read {} log: {e}", role.as_str()),
                    )),
                }
            }
            Some(other) => {
                if other.contains('/') || other.contains('\\') || other.contains("..") {
                    return Err(IpcError::new(
                        "invalid_params",
                        format!("logs.tail: invalid source {other}"),
                    ));
                }
                Err(IpcError::new(
                    "invalid_params",
                    format!("logs.tail: unknown source {other}"),
                ))
            }
        }
    }

    /// Chords that are not permanent clips, as `permanent.list` hands them
    /// to the GNOME extension to bind alike.
    fn extra_hotkeys(&self) -> Vec<Value> {
        self.reserved_hotkeys()
            .into_iter()
            .map(|(id, chord)| serde_json::json!({"id": id.to_string(), "hotkey": chord}))
            .collect()
    }

    /// `permanent.list {group?, offset?, omit_large_bodies?}`: one page of
    /// the permanent clips and the chords the GNOME extension binds with
    /// them. The extension reads the first page only, so that one carries
    /// every hotkey. A clip too large for any page is left out and counted,
    /// or with `omit_large_bodies` listed with `body_omitted` and no body.
    fn handle_permanent_list(&self, params: &Value) -> Result<Value, IpcError> {
        if self.history_locked() {
            return Ok(self.locked_permanent_list(params));
        }
        let group = params.get("group").and_then(Value::as_str);
        let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let offset = usize::try_from(offset).unwrap_or(usize::MAX);
        let omit = params.get("omit_large_bodies").and_then(Value::as_bool) == Some(true);
        let failed = |e: CoreError| IpcError::new(e.code(), e.to_string());
        let guard = self.store_read()?;
        let store = guard
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
        // Without the content, which does not fit in memory for every page.
        let index = store.permanent_index(group).map_err(failed)?;
        let mut extra = self.extra_hotkeys();
        let hotkeys: Vec<(usize, Value)> = index
            .iter()
            .enumerate()
            .filter(|_| offset == 0 && group.is_none())
            .filter_map(|(index, p)| {
                let chord = p.hotkey.as_deref().filter(|chord| !chord.is_empty())?;
                Some((index, serde_json::json!({"id": p.id, "hotkey": chord})))
            })
            .collect();
        let mut bytes = wire_size(&extra)
            + hotkeys
                .iter()
                .map(|(_, entry)| wire_size(entry) + 1)
                .sum::<usize>();
        let mut page = Vec::new();
        let mut next = offset.min(index.len());
        let mut oversized = 0_u64;
        for row in &index[next..] {
            // Too large on the body alone: only worth reading for the rest.
            let permanent = if !omit && row.body_bytes > PERMANENT_ROW_MAX as u64 {
                None
            } else {
                let found = store.get_permanent(row.id).map_err(failed)?;
                // Deleted since the index was read.
                if found.is_none() {
                    next += 1;
                    continue;
                }
                found
            };
            let mut permanent = permanent
                .map(|mut clip| {
                    clip.js_on = self.script_is_on(&clip);
                    clip
                })
                .map(serde_json::to_value)
                .transpose()
                .map_err(|e| IpcError::new("internal", e.to_string()))?;
            let mut size = permanent.as_ref().map_or(usize::MAX, |p| wire_size(p) + 1);
            if let Some(permanent) = permanent
                .as_mut()
                .filter(|_| omit && size > PERMANENT_ROW_MAX)
            {
                // A client cannot read this off the empty body.
                if permanent["kind"] == "Macro" {
                    let body = permanent["body"].as_str().unwrap_or_default();
                    permanent["needs_clip"] =
                        clipmonger_macrolib::parse(body).needs().clicked.into();
                }
                // The start of it, to be searched by.
                let body = permanent["body"].as_str().unwrap_or_default();
                let mut end = body.len().min(PERMANENT_SEARCH_MAX);
                while !body.is_char_boundary(end) {
                    end -= 1;
                }
                let search = body[..end].to_string();
                permanent["search_body"] = search.into();
                permanent["body"] = "".into();
                permanent["js"] = Value::Null;
                permanent["body_omitted"] = true.into();
                size = wire_size(permanent) + 1;
            }
            // No page could carry it, and failing would hide all the others.
            if size > PERMANENT_ROW_MAX {
                oversized += 1;
            } else if !page.is_empty() && bytes + size > HISTORY_LIST_BUDGET {
                break;
            } else {
                bytes += size;
                page.extend(permanent.map(|permanent| (next, permanent)));
            }
            next += 1;
        }
        extra.extend(
            hotkeys
                .into_iter()
                .filter(|(index, _)| !page.iter().any(|(listed, _)| listed == index))
                .map(|(_, entry)| entry),
        );
        let truncated = next < index.len();
        let page: Vec<_> = page.into_iter().map(|(_, permanent)| permanent).collect();
        Ok(serde_json::json!({
            "permanents": page,
            "extra_hotkeys": extra,
            "truncated": truncated,
            "next_offset": truncated.then_some(next),
            "oversized": oversized,
        }))
    }

    /// Dispatch one `permanent.*` method (perm.md §2).
    fn handle_permanent(&self, method: &str, params: &Value) -> Result<Value, IpcError> {
        let perm_err = |e: CoreError| IpcError::new(e.code(), e.to_string());
        match method {
            "permanent.list" => self.handle_permanent_list(params),
            "permanent.create" => self.handle_permanent_create(params),
            "permanent.update" => {
                let Some(raw) = params.get("permanent") else {
                    return Err(IpcError::new(
                        "backend",
                        "permanent.update: permanent required".to_string(),
                    ));
                };
                // Such a row carries an empty body in place of the stored one.
                if raw.get("body_omitted").and_then(Value::as_bool) == Some(true) {
                    return Err(IpcError::new(
                        "bad_params",
                        "permanent.update: the body was left out of the list".to_string(),
                    ));
                }
                let clip: clipmonger_core::model::PermanentClip =
                    serde_json::from_value(raw.clone())
                        .map_err(|e| IpcError::new("backend", format!("permanent.update: {e}")))?;
                // Held until the approval is written too.
                let guard = self.store_read()?;
                let store = guard
                    .as_ref()
                    .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
                // The stored shortcut stays, whatever it is: an edit of
                // another field neither loses it nor is refused.
                let stored = store.get_permanent(clip.id).map_err(perm_err)?;
                let hotkey = clip.hotkey.as_deref().map(str::trim);
                if stored.and_then(|old| old.hotkey).as_deref() != hotkey {
                    check_permanent_hotkey(hotkey)?;
                }
                let updated = store.update_permanent(&clip).map_err(perm_err)?;
                if updated {
                    self.set_script_on(&clip)?;
                }
                Ok(serde_json::json!({"updated": updated}))
            }
            "permanent.delete" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<uuid::Uuid>().ok())
                    .ok_or_else(|| {
                        IpcError::new("backend", "permanent.delete: id required".to_string())
                    })?;
                let deleted = self
                    .store_read()?
                    .as_ref()
                    .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
                    .delete_permanent(id)
                    .map_err(perm_err)?;
                Ok(serde_json::json!({"deleted": deleted}))
            }
            "permanent.groups" => {
                let groups = self
                    .store_read()?
                    .as_ref()
                    .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
                    .list_perm_groups()
                    .map_err(perm_err)?;
                Ok(groups_page(&groups, params))
            }
            "permanent.group_create" => {
                let created = self
                    .store_read()?
                    .as_ref()
                    .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
                    .create_perm_group_as(
                        params.get("name").and_then(Value::as_str).unwrap_or(""),
                        params.get("system").and_then(Value::as_bool) == Some(true),
                    )
                    .map_err(perm_err)?;
                Ok(serde_json::json!({"created": created}))
            }
            "permanent.group_delete" => {
                let deleted = self
                    .store_read()?
                    .as_ref()
                    .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
                    .delete_perm_group(params.get("name").and_then(Value::as_str).unwrap_or(""))
                    .map_err(perm_err)?;
                if deleted {
                    self.forget_auto_switch_group(
                        params.get("name").and_then(Value::as_str).unwrap_or(""),
                    );
                }
                Ok(serde_json::json!({"deleted": deleted}))
            }
            "permanent.move" | "permanent.group_move" => self.handle_permanent_move(method, params),
            "permanent.exec" => self.handle_permanent_exec(params),
            "permanent.from_clip" => self.handle_permanent_from_clip(params),
            other => Err(IpcError::new(
                "unknown_method",
                format!("unknown method: {other}"),
            )),
        }
    }

    /// `permanent.create`: a paste clip unless `kind` says otherwise.
    fn handle_permanent_create(&self, params: &Value) -> Result<Value, IpcError> {
        let kind = match params.get("kind") {
            None | Some(Value::Null) => clipmonger_core::model::PermanentKind::Paste,
            Some(kind) => serde_json::from_value(kind.clone())
                .map_err(|e| IpcError::new("backend", format!("permanent.create: {e}")))?,
        };
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or("");
        check_permanent_hotkey(params.get("hotkey").and_then(Value::as_str))?;
        // Held until the approval is written too.
        let guard = self.store_read()?;
        let mut created = guard
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
            .create_permanent_as(
                text("group"),
                text("name"),
                params.get("hotkey").and_then(Value::as_str),
                text("body"),
                kind,
                params.get("run_in_shell").and_then(Value::as_bool) == Some(true),
                params.get("js").and_then(Value::as_str),
            )
            .map_err(|e| IpcError::new(e.code(), e.to_string()))?;
        if params.get("js_on").and_then(Value::as_bool) == Some(true) {
            created.js_on = true;
            // The clip exists by now: the answer says that its script is off.
            if self.set_script_on(&created).is_err() {
                eprintln!("daemon: the script could not be turned on");
            }
            created.js_on = self.script_is_on(&created);
        }
        Ok(serde_json::json!({"permanent": created}))
    }

    /// `permanent.move` and `permanent.group_move`: one step up or down.
    fn handle_permanent_move(&self, method: &str, params: &Value) -> Result<Value, IpcError> {
        let required = |what: &str| IpcError::new("backend", format!("{method}: {what} required"));
        let up = params
            .get("up")
            .and_then(Value::as_bool)
            .ok_or_else(|| required("up"))?;
        let guard = self.store_read()?;
        let store = guard
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
        let moved = if method == "permanent.move" {
            let id = params
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<uuid::Uuid>().ok())
                .ok_or_else(|| required("id"))?;
            store.move_permanent(id, up)
        } else {
            store.move_perm_group(params.get("name").and_then(Value::as_str).unwrap_or(""), up)
        }
        .map_err(|e| IpcError::new(e.code(), e.to_string()))?;
        Ok(serde_json::json!({"moved": moved}))
    }

    /// `permanent.from_clip`: copy a history clip's plain text (a file list
    /// as its paths) into a permanent group as a new permanent clip; the
    /// group is created when it does not exist.
    fn handle_permanent_from_clip(&self, params: &Value) -> Result<Value, IpcError> {
        let clip = params
            .get("clip")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
            .ok_or_else(|| {
                IpcError::new(
                    "bad_params",
                    "permanent.from_clip: clip required".to_string(),
                )
            })?;
        let group = params.get("group").and_then(Value::as_str).unwrap_or("");
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let guard = self.store_read()?;
        let store = guard
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?;
        let core_err = |e: CoreError| IpcError::new(e.code(), e.to_string());
        let (_, payloads) = store
            .get_clip(clip)
            .map_err(core_err)?
            .filter(|(clip, _)| !clip.removed)
            .ok_or_else(|| {
                IpcError::new("not_found", "permanent.from_clip: no such clip".into())
            })?;
        let body = clipmonger_core::plain_text::plain_text(&payloads).ok_or_else(|| {
            IpcError::new(
                "unsupported",
                "permanent.from_clip: the clip has no text".to_string(),
            )
        })?;
        let created = store
            .create_permanent(group, name, None, &body)
            .map_err(core_err)?;
        Ok(serde_json::json!({"permanent": created}))
    }

    /// Execute one Paste permanent through the shared paste path.
    fn handle_permanent_exec(&self, params: &Value) -> Result<Value, IpcError> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<uuid::Uuid>().ok());
        let Some(id) = id else {
            return Err(IpcError::new(
                "backend",
                "permanent.exec: unknown permanent".to_string(),
            ));
        };
        if id == IGNORE_NEXT_ID {
            return if self.arm_ignore_next(None) {
                Ok(serde_json::json!({"ok": true}))
            } else {
                Err(IpcError::new(
                    "unavailable",
                    "permanent hotkey changed".into(),
                ))
            };
        }
        if self.ask_to_unlock(id) {
            return Ok(serde_json::json!({"ok": true, "locked": true}));
        }
        // The Shell reports presses whether or not anything is queued.
        if id == PASTE_QUEUE_ID && !self.paste_queue_ready() {
            return Ok(serde_json::json!({"ok": true}));
        }
        if let Some(clip) = self.macro_clip(id) {
            return self.exec_macro(&clip, params);
        }
        let result = self.execute_hotkey_with(id, None, |clip, payloads| {
            self.paste_payloads_nonempty(clip, payloads, params)
        });
        if let Ok(delivered) = &result {
            self.note_group_paste(id, delivered, params);
        }
        let result = notify_after_copy(params, result, || {
            #[cfg(any(linux_wayland, linux_x11))]
            self.manual_paste_hint();
        })?;
        if params.get("deliver").and_then(Value::as_str) == Some("clipboard")
            || result.get("toast").is_some()
        {
            return Ok(result);
        }
        Ok(serde_json::json!({"ok": true}))
    }

    fn execute_permanent_with<T>(
        &self,
        id: uuid::Uuid,
        expected_chord: Option<&str>,
        deliver: impl FnOnce(&[(String, Vec<u8>)]) -> Result<T, IpcError>,
    ) -> Result<T, IpcError> {
        let payloads = self.permanent_payloads(id, expected_chord)?;
        with_pasteable_payloads(&payloads, || deliver(&payloads))
    }

    fn permanent_payloads(
        &self,
        id: uuid::Uuid,
        expected_chord: Option<&str>,
    ) -> Result<Vec<(String, Vec<u8>)>, IpcError> {
        if id == PLAIN_PASTE_ID {
            let chord = self.plain_paste_hotkey();
            if chord.is_empty() || expected_chord.is_some_and(|wanted| wanted != chord) {
                return Err(IpcError::new(
                    "unavailable",
                    "permanent hotkey changed".into(),
                ));
            }
            return self.plain_paste_payloads();
        }
        let perm_err = |e: CoreError| IpcError::new(e.code(), e.to_string());
        let perm = self
            .store_read()?
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
            .get_permanent(id)
            .map_err(perm_err)?
            .ok_or_else(|| {
                IpcError::new("backend", "permanent.exec: unknown permanent".to_string())
            })?;
        if perm.kind != clipmonger_core::model::PermanentKind::Paste {
            return Err(IpcError::new(
                "unsupported",
                "permanent.exec: kind is v2".to_string(),
            ));
        }
        if expected_chord.is_some_and(|chord| perm.hotkey.as_deref() != Some(chord)) {
            return Err(IpcError::new(
                "unavailable",
                "permanent hotkey changed".into(),
            ));
        }
        Ok(vec![(
            "text/plain;charset=utf-8".to_string(),
            perm.body.as_bytes().to_vec(),
        )])
    }

    /// Every permanent clip chord, then the reserved chords that are set.
    fn permanent_hotkeys(&self) -> Result<Vec<(uuid::Uuid, String)>, IpcError> {
        // Never an error while locked: the hotkey owner would drop every chord.
        let mut rows = match self.store_read() {
            Err(error) if error.code == "locked" => self.side_hotkeys(),
            guard => guard?
                .as_ref()
                .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
                .permanent_hotkeys()
                .map_err(|e| IpcError::new(e.code(), e.to_string()))?,
        };
        rows.extend(self.reserved_hotkeys());
        Ok(rows)
    }

    /// Permanent clips with a chord, with their names, for the portal
    /// session (`(id, chord, name, is_macro)`); empty when the store is unavailable.
    #[cfg(linux_wayland)]
    pub(crate) fn portal_permanents(&self) -> Vec<(uuid::Uuid, String, String, bool)> {
        let Ok(rows) = self.permanent_hotkeys() else {
            return Vec::new();
        };
        let guard = self.store_read().ok();
        let store = guard.as_ref().and_then(|guard| guard.as_ref());
        if store.is_none() && !self.history_locked() {
            return Vec::new();
        }
        rows.into_iter()
            .map(|(id, chord)| {
                if id == PLAIN_PASTE_ID {
                    return (id, chord, "as plain text".to_string(), false);
                }
                if id == IGNORE_NEXT_ID {
                    return (id, chord, "Ignore next copy".to_string(), false);
                }
                if id == PASTE_QUEUE_ID {
                    return (id, chord, "next queued clip".to_string(), false);
                }
                let Some(store) = store else {
                    return (id, chord, String::new(), self.side_is_macro(id));
                };
                let perm = store.get_permanent(id).ok().flatten();
                let is_macro = perm
                    .as_ref()
                    .is_some_and(|perm| perm.kind == clipmonger_core::model::PermanentKind::Macro);
                let name = perm.map(|perm| perm.name).unwrap_or_default();
                (id, chord, name, is_macro)
            })
            .collect()
    }

    /// Paste a permanent clip whose portal shortcut fired. Its key was
    /// released, but its modifiers may still be held, and a Wayland client
    /// cannot read them. `KWin` forwards modifier keys to X11 clients by
    /// default, so `XWayland` reports them: wait until they are released,
    /// and skip the paste if they stay held. Without `XWayland` a short
    /// fixed pause stands in.
    #[cfg(linux_wayland)]
    pub(crate) fn press_permanent_portal(&self, id: uuid::Uuid, chord: &str) {
        if self.ask_to_unlock(id) {
            return;
        }
        if id == IGNORE_NEXT_ID {
            self.arm_ignore_next(Some(chord));
            return;
        }
        if id == PASTE_QUEUE_ID && !self.paste_queue_ready() {
            return;
        }
        if let Some(clip) = self.macro_clip(id) {
            self.press_macro(&clip, chord);
            return;
        }
        if !wait_portal_modifiers() {
            eprintln!("daemon: permanent hotkey paste skipped: modifiers stayed held");
            return;
        }
        let params = serde_json::json!({"picked_ms": now_ms(), "queue": id == PASTE_QUEUE_ID});
        let result = self.execute_hotkey_with(id, Some(chord), |clip, payloads| {
            self.paste_payloads_nonempty(clip, payloads, &params)
        });
        if let Err(e) = result {
            eprintln!("daemon: permanent hotkey paste failed: {}", e.message);
        }
    }

    /// macOS permanent hotkey: paste into the frontmost app once the
    /// hotkey's modifiers are released.
    #[cfg(macos_backend)]
    fn press_permanent_macos(&self, id: uuid::Uuid, chord: &str, pause: &mut dyn FnMut() -> bool) {
        let Some(pid) = clipmonger_backend_macos::MacForeground::focused_pid() else {
            return;
        };
        if !pause() {
            return;
        }
        if clipmonger_backend_macos::wait_modifiers_released(std::time::Duration::from_millis(1500))
            .is_err()
        {
            eprintln!("daemon: permanent hotkey paste skipped: modifiers stayed held");
            return;
        }
        let params = serde_json::json!({"target": pid, "picked_ms": now_ms(), "queue": id == PASTE_QUEUE_ID});
        let result = self.execute_hotkey_with(id, Some(chord), |clip, payloads| {
            self.paste_payloads_nonempty(clip, payloads, &params)
        });
        if let Ok(delivered) = &result {
            self.note_group_paste(id, delivered, &params);
        }
        if let Err(e) = result {
            eprintln!("daemon: permanent hotkey paste failed: {}", e.message);
        }
    }

    /// Deliver a permanent from a trusted native hotkey owner.
    #[allow(clippy::too_many_lines)] // one branch per platform
    pub fn press_permanent(
        &self,
        id: uuid::Uuid,
        chord: &str,
        backend: &str,
        pause: &mut dyn FnMut() -> bool,
    ) {
        if self.ask_to_unlock(id) {
            return;
        }
        if id == IGNORE_NEXT_ID {
            self.arm_ignore_next(Some(chord));
            return;
        }
        if id == PASTE_QUEUE_ID && !self.paste_queue_ready() {
            return;
        }
        if self.press_if_macro(id, chord, pause) {
            return;
        }
        #[cfg(macos_backend)]
        if backend == "macos" {
            self.press_permanent_macos(id, chord, pause);
            return;
        }
        let pause = std::cell::RefCell::new(pause);
        #[cfg(macos_backend)]
        let _ = &pause;
        // Wayland and backend-less builds have nothing to deliver with here.
        #[cfg(not(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend)))]
        let _ = (chord, &pause);
        Self::route_permanent(
            backend,
            || {
                #[cfg(all(windows, feature = "backend-windows"))]
                {
                    let Some(hwnd) = clipmonger_backend_windows::foreground_window_id() else {
                        return;
                    };
                    let target = hwnd.cast_unsigned();
                    let Ok(gesture) = self.mint_gesture_token(Some(target)) else {
                        return;
                    };
                    let params = serde_json::json!({"target": target, "gesture": gesture, "picked_ms": now_ms(), "queue": id == PASTE_QUEUE_ID});
                    if !(*pause.borrow_mut())() {
                        return;
                    }
                    if clipmonger_backend_windows::sys::wait_modifiers_released(
                        std::time::Duration::from_millis(750),
                    )
                    .is_err()
                    {
                        return;
                    }
                    if clipmonger_backend_windows::foreground_window_id().map(i64::cast_unsigned)
                        != Some(target)
                    {
                        return;
                    }
                    let result = self.execute_hotkey_with(id, Some(chord), |clip, payloads| {
                        self.paste_payloads_nonempty(clip, payloads, &params)
                    });
                    if let Ok(delivered) = &result {
                        self.note_group_paste(id, delivered, &params);
                    }
                }
            },
            || {
                #[cfg(linux_x11)]
                self.press_x11_with(
                    id,
                    chord,
                    || clipmonger_backend_x11::X11Foreground::connect(None)?.capture_target(),
                    &mut **pause.borrow_mut(),
                    || {
                        use clipmonger_backend_x11::paste;
                        // The queue chord stays grabbed, and X sends typed
                        // input to the grab until the key itself is up.
                        if id == PASTE_QUEUE_ID {
                            paste::wait_keys_released(None, std::time::Duration::from_secs(5))
                        } else {
                            paste::wait_modifiers_released(
                                None,
                                std::time::Duration::from_millis(750),
                            )
                        }
                    },
                    |target| {
                        clipmonger_backend_x11::X11Foreground::connect(None)
                            .and_then(|fg| fg.capture_target())
                            .is_ok_and(|current| {
                                clipmonger_platform::paste_policy::check_target(
                                    target,
                                    Some(&current),
                                )
                                .is_ok()
                            })
                    },
                    |clip, target, payloads| {
                        self.deliver_x11_resolved_with_factory(
                            clip.0,
                            target,
                            payloads,
                            self.x11_paste_method(target),
                            id == PASTE_QUEUE_ID,
                            || Ok(Box::new(clipmonger_backend_x11::X11Paste::connect(None)?)),
                        )
                    },
                );
            },
        );
        let _ = id;
    }

    #[cfg(all(test, linux_x11))]
    fn deliver_x11_with_factory(
        &self,
        id: uuid::Uuid,
        target: &clipmonger_platform::types::PasteTarget,
        payloads: &[(String, Vec<u8>)],
        factory: impl FnOnce() -> clipmonger_platform::types::Result<Box<dyn PermanentX11Engine>>,
    ) -> clipmonger_platform::types::Result<()> {
        self.deliver_x11_resolved_with_factory(
            id,
            target,
            payloads,
            self.x11_paste_method(target),
            false,
            factory,
        )
    }

    #[cfg(linux_x11)]
    fn deliver_x11_resolved_with_factory(
        &self,
        id: uuid::Uuid,
        target: &clipmonger_platform::types::PasteTarget,
        payloads: &[(String, Vec<u8>)],
        method: clipmonger_platform::paste_policy::PasteMethod,
        queue: bool,
        factory: impl FnOnce() -> clipmonger_platform::types::Result<Box<dyn PermanentX11Engine>>,
    ) -> clipmonger_platform::types::Result<()> {
        // Before the engine is locked: the wait asks it what was read.
        self.await_left_paste(&|| true);
        let restore = self.paste_budget().3;
        let mut engine = self.permanent_x11_engine.lock().map_err(|_| {
            clipmonger_platform::types::Error::Unavailable(
                "permanent X11 engine state unavailable".into(),
            )
        })?;
        if let Some(existing) = engine.engine.as_mut() {
            if !existing.serving_health()? {
                existing.close_dead_serving()?;
                engine.engine.take();
            }
        }
        if engine.engine.is_none() {
            engine.engine = Some(factory()?);
        }
        let engine = engine.engine.as_deref_mut().ok_or_else(|| {
            clipmonger_platform::types::Error::Unavailable(
                "permanent X11 engine unavailable".into(),
            )
        })?;
        engine.set_method(method);
        engine.leave_unrestored(self.captured_native_formats());
        let select = self.select_count(
            payloads,
            method,
            &paste_methods::x11_target_ids(target)
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            queue,
        );
        engine.select_after_paste(select);
        if method == clipmonger_platform::paste_policy::PasteMethod::None {
            let result = engine.copy(payloads, &mut |_, payload, write| {
                self.x11_self_write(payload, write)
            });
            if result.is_ok() {
                self.manual_paste_hint();
            }
            return result;
        }
        let mut primary_window = None;
        // The selection the target makes is not a copy.
        let _selection_window = select.and_then(|_| {
            self.primary_capture_window(clipmonger_platform::paste_policy::PasteMethod::ShiftInsert)
        });
        // The second write to a selection is the restore.
        let mut written = [false; 2];
        // The restore may put a refused copy back.
        let writer = engine.restore_writer();
        self.keeping_refusal(|| {
            let delivered = engine.deliver_with(
                target,
                id,
                payloads,
                restore,
                &mut |primary, payload, write| {
                    let restoring = std::mem::replace(&mut written[usize::from(primary)], true);
                    let write =
                        &mut || self.x11_hooked_write(primary, &mut primary_window, payload, write);
                    if restoring {
                        self.restore_write(payload, !primary, write)
                    } else {
                        write()
                    }
                },
            );
            // Also after a failed chord, which still restores.
            if let Some(writer) = writer {
                self.restore_written_by(writer);
            }
            delivered
        })
    }

    /// One of the PRIMARY writes of a paste; `written` says that an earlier
    /// one was made.
    #[cfg(linux_wayland)]
    fn primary_paste_write<E>(
        &self,
        written: &mut bool,
        payloads: &[(String, Vec<u8>)],
        write: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        if std::mem::replace(written, true) {
            self.restore_write(payloads, false, write)
        } else {
            write()
        }
    }

    /// One of our own clipboard writes, kept out of the history.
    #[cfg(linux_x11)]
    fn x11_hooked_write<'a>(
        &'a self,
        primary: bool,
        window: &mut Option<paste_methods::PrimaryCaptureWindow<'a>>,
        payload: &[(String, Vec<u8>)],
        write: &mut dyn FnMut() -> clipmonger_platform::types::Result<()>,
    ) -> clipmonger_platform::types::Result<()> {
        if primary {
            let projected = Self::x11_projection(payload);
            self.primary_write_window(window, || {
                self.self_write_with(&projected, Some(payload), "x11-primary", write)
            })
        } else {
            self.x11_self_write(payload, write)
        }
    }

    fn route_permanent(backend: &str, windows: impl FnOnce(), x11: impl FnOnce()) {
        match backend {
            "windows" => windows(),
            "x11" => x11(),
            _ => {}
        }
    }

    #[cfg(linux_x11)]
    #[expect(
        clippy::too_many_arguments,
        reason = "capture, pause, wait and delivery are distinct injected boundaries"
    )]
    fn press_x11_with(
        &self,
        id: uuid::Uuid,
        chord: &str,
        capture: impl FnOnce() -> clipmonger_platform::types::Result<
            clipmonger_platform::types::PasteTarget,
        >,
        pause: &mut dyn FnMut() -> bool,
        wait: impl FnOnce() -> clipmonger_platform::types::Result<()>,
        focused: impl FnOnce(&clipmonger_platform::types::PasteTarget) -> bool,
        deliver: impl FnOnce(
            clipmonger_platform::types::ClipRef,
            &clipmonger_platform::types::PasteTarget,
            &[(String, Vec<u8>)],
        ) -> clipmonger_platform::types::Result<()>,
    ) {
        let Ok(target) = capture() else {
            return;
        };
        let clipmonger_platform::types::PlatformHandle::X11Window(window) = &target.handle else {
            return;
        };
        let Ok(gesture) = self.mint_gesture_token(Some(*window)) else {
            return;
        };
        if !pause() || wait().is_err() || !focused(&target) {
            return;
        }
        if !self.consume_gesture_token(gesture, now_ms(), Some(*window)) {
            return;
        }
        let result = self.execute_hotkey_with(id, Some(chord), |clip, payloads| {
            deliver(clip, &target, payloads)
                .map_err(|e| IpcError::new("unavailable", e.to_string()))?;
            // A queued clip moves up as any pasted one; other ids match none.
            self.bump_recency(clip.0);
            Ok(())
        });
        if result.is_ok() {
            self.remember_group_paste(id, target.app.exe.clone());
        }
    }

    /// Dispatch `paste.execute` through the live Windows backend, or refuse
    /// with `unavailable` when no live backend is compiled in.
    #[allow(clippy::unused_self)] // self used only in backend cfg branches
    fn handle_paste_execute(&self, params: &Value) -> Result<Value, IpcError> {
        #[cfg(test)]
        {
            let delivery = self.paste_delivery.lock().unwrap().clone();
            if let Some(deliver) = delivery {
                // Resolve and validate the same history request before replacing
                // desktop delivery, so lock tests cannot pass on backend errors.
                return self.paste_execute_with(params, |clip, payloads| deliver(clip, payloads));
            }
        }
        #[cfg(any(
            all(windows, feature = "backend-windows"),
            linux_x11,
            linux_wayland,
            macos_backend
        ))]
        {
            self.paste_execute_with(params, |clip, payloads| {
                self.paste_payloads(clip, payloads, params)
            })
        }
        #[cfg(not(any(
            all(windows, feature = "backend-windows"),
            linux_x11,
            linux_wayland,
            macos_backend
        )))]
        {
            let _ = params;
            Err(IpcError::new(
                "unavailable",
                format!("paste unavailable: {SKELETON_NOTE}"),
            ))
        }
    }

    #[cfg(any(
        all(windows, feature = "backend-windows"),
        linux_x11,
        linux_wayland,
        macos_backend,
        test
    ))]
    fn paste_execute_with(
        &self,
        params: &Value,
        deliver: impl FnOnce(
            clipmonger_platform::types::ClipRef,
            &[(String, Vec<u8>)],
        ) -> Result<Value, IpcError>,
    ) -> Result<Value, IpcError> {
        if let Some(ids) = params.get("clips") {
            // No single clip to move to the top: the nil id matches none.
            return deliver(clipmonger_platform::types::ClipRef(uuid::Uuid::nil()), &{
                let joined = self.joined_payloads(ids)?;
                let ids: Vec<_> = self.requested_clips(ids)?.into_iter().flatten().collect();
                self.remember_written(&ids, &joined);
                joined
            });
        }
        let unknown = || IpcError::new("backend", "paste.execute: unknown clip".to_string());
        let found = self.requested_clip(params)?.ok_or_else(unknown)?;
        let (_, payloads) = self
            .store_read()?
            .as_ref()
            .ok_or_else(|| IpcError::new("unavailable", "store unavailable".to_string()))?
            .get_clip(found)
            .map_err(|e| IpcError::new("backend", e.to_string()))?
            .filter(|(clip, _)| !clip.removed)
            .ok_or_else(unknown)?;
        with_pasteable_payloads(&payloads, || {
            let payloads = paste_transforms::transform_payloads(&payloads, params)?;
            self.remember_written(&[found], &payloads);
            deliver(clipmonger_platform::types::ClipRef(found), &payloads)
        })
    }

    /// Deliver already-resolved payloads through the live backend.
    ///
    /// High-integrity targets take the elevated-helper route ONLY, gated on
    /// a fresh single-use gesture token (`gesture` param). Generic IPC
    /// callers cannot mint tokens, so tokenless elevated requests are
    /// refused without ever spawning.
    #[cfg(any(
        all(windows, feature = "backend-windows"),
        linux_x11,
        linux_wayland,
        macos_backend,
        test
    ))]
    fn paste_payloads(
        &self,
        clip: clipmonger_platform::types::ClipRef,
        payloads: &[(String, Vec<u8>)],
        params: &Value,
    ) -> Result<Value, IpcError> {
        with_pasteable_payloads(payloads, || {
            self.paste_payloads_nonempty(clip, payloads, params)
        })
    }

    fn paste_payloads_nonempty(
        &self,
        clip: clipmonger_platform::types::ClipRef,
        payloads: &[(String, Vec<u8>)],
        params: &Value,
    ) -> Result<Value, IpcError> {
        self.await_left_paste(&|| true);
        dispatch_delivery(
            params,
            || self.copy_clip_with(clip, || self.copy_payloads(payloads)),
            || self.paste_payloads_to_target(clip, payloads, params),
        )
    }

    // `self` is only used by the Windows arm; other backends are stateless.
    #[allow(clippy::unused_self)]
    #[expect(
        clippy::too_many_lines,
        reason = "keep paste transaction and its error logging together"
    )]
    fn paste_payloads_to_target(
        &self,
        clip: clipmonger_platform::types::ClipRef,
        payloads: &[(String, Vec<u8>)],
        params: &Value,
    ) -> Result<Value, IpcError> {
        #[cfg(all(windows, feature = "backend-windows"))]
        {
            use clipmonger_backend_windows::Integrity;
            use clipmonger_platform::traits::PasteEngine as _;
            // Only a daemon running the live Windows backend pastes: a state
            // without it (tests, headless) must never type into a desktop.
            if !self.caps.has_backend("windows") {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "paste.failed",
                    &[
                        ("operation", "paste_delivery"),
                        ("class", "backend_unavailable"),
                    ],
                );
                return Err(IpcError::new(
                    "unavailable",
                    format!("paste unavailable: {SKELETON_NOTE}"),
                ));
            }
            let settings @ (unicode_limit, dwell_ms, delivery, restore) = self.paste_budget();
            let paste = clipmonger_backend_windows::WinPaste::new(
                usize::try_from(unicode_limit).unwrap_or(65536),
            )
            .with_dwell_ms(dwell_ms)
            .with_clipboard_first(delivery == clipmonger_core::PasteDelivery::ClipboardRestore)
            .with_restore_clipboard(restore);
            // Deadline counted from the pick in the popup (or from this
            // request): a paste that cannot happen promptly is refused, never
            // performed late into whatever window has focus by then.
            let now = now_ms();
            let deadline_ms = params
                .get("picked_ms")
                .and_then(Value::as_i64)
                .map_or(now, |picked| picked.min(now))
                + PASTE_DEADLINE_MS;
            if now > deadline_ms {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "paste.failed",
                    &[("operation", "paste_deadline"), ("class", "expired")],
                );
                return Err(IpcError::new(
                    "unavailable",
                    format!("paste.execute: {PASTE_EXPIRED}"),
                ));
            }
            let target = match requested_target(params)? {
                // The window that was foreground when the popup opened; the
                // foreground right now may still be settling after the hide.
                Some(hwnd) => {
                    clipmonger_backend_windows::foreground::target_for_hwnd(hwnd.cast_signed())
                }
                None => paste.capture_target(),
            }
            .map_err(|e| {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "paste.failed",
                    &[
                        ("operation", "paste_target_or_delivery"),
                        ("class", runtime_platform_class(&e)),
                    ],
                );
                IpcError::new("unavailable", format!("paste.execute: {e}"))
            })?;
            let selection = self.paste_selection(&[target.app.exe.as_str()], false);
            let method = selection.method;
            if method == clipmonger_platform::paste_policy::PasteMethod::None {
                return self.copy_for_paste(clip, payloads);
            }
            let select = self.select_count(
                payloads,
                method,
                &[
                    target.app.exe.as_str(),
                    clipmonger_backend_windows::window_class(&target.handle).as_str(),
                ],
                paste_select::from_queue(params),
            );
            let paste = paste.with_method(method).with_select_back(select);
            if clipmonger_backend_windows::target_integrity(&target.handle) == Integrity::High {
                let target_id = match target.handle {
                    clipmonger_platform::types::PlatformHandle::WinHwnd(hwnd) => {
                        Some(hwnd.cast_unsigned())
                    }
                    _ => None,
                };
                let token = params.get("gesture").and_then(Value::as_u64);
                let token_ok =
                    token.is_some_and(|t| self.consume_gesture_token(t, now_ms(), target_id));
                if !token_ok {
                    daemon_runtime_emit(
                        clipmonger_core::runtime_log::Severity::Warn,
                        "paste.failed",
                        &[("operation", "paste_gesture"), ("class", "denied")],
                    );
                    self.audit_elevation_refused("missing or invalid gesture token");
                    return Err(IpcError::new(
                        "denied",
                        "paste.execute: elevation refused (gesture required)".to_string(),
                    ));
                }
                // An elevated daemon (built-in Administrator, or started as
                // administrator) already runs at the target's level: it pastes
                // directly, and the helper would refuse it as requester anyway.
                if clipmonger_backend_windows::current_process_integrity() != Integrity::High {
                    if paste_methods::helper_method_unsupported(selection) {
                        static WARNED: std::sync::Once = std::sync::Once::new();
                        WARNED.call_once(|| {
                            daemon_runtime_emit(
                                clipmonger_core::runtime_log::Severity::Warn,
                                "paste.method_unsupported",
                                &[("backend", "windows_helper")],
                            );
                        });
                    }
                    let helper_delivery =
                        if method == clipmonger_platform::paste_policy::PasteMethod::Type {
                            clipmonger_core::PasteDelivery::UnicodeInject
                        } else {
                            clipmonger_core::PasteDelivery::ClipboardRestore
                        };
                    let helper_settings = (settings.0, settings.1, helper_delivery, settings.3);
                    let res = self.keeping_refusal(|| {
                        self.paste_via_helper(&target, payloads, deadline_ms, helper_settings)
                    });
                    if res.is_err() {
                        daemon_runtime_emit(
                            clipmonger_core::runtime_log::Severity::Warn,
                            "paste.failed",
                            &[
                                ("operation", "paste_helper_route"),
                                ("class", "helper_unavailable_or_refused"),
                            ],
                        );
                    }
                    if res.is_ok() {
                        self.bump_recency(clip.0);
                    }
                    return res;
                }
            }
            let observer = WindowsWriteObserver(self);
            self.keeping_refusal(|| {
                paste.paste_payloads_with(&target, &clip, payloads, Some(&observer))
            })
            .map_err(|e| {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "paste.failed",
                    &[
                        ("operation", "paste_delivery"),
                        ("class", runtime_platform_class(&e)),
                    ],
                );
                let message = e.to_string();
                if message.starts_with("denied") || message.contains("refused") {
                    IpcError::new("denied", format!("paste.execute: {e}"))
                } else {
                    IpcError::new("backend", format!("paste.execute: {e}"))
                }
            })?;
            self.bump_recency(clip.0);
            Ok(serde_json::json!({"pasted": true}))
        }
        // Only a daemon running the live X11 backend pastes through it: a
        // state without it (tests, headless) must never type into a desktop.
        #[cfg(linux_x11)]
        if x11_session() && self.caps.has_backend("x11") {
            return self.paste_x11_popup(clip, payloads, params);
        }
        #[cfg(linux_wayland)]
        {
            if let Some(result) = self.paste_via_extension(payloads) {
                if result.is_ok() {
                    self.wrote_by_extension(payloads);
                    self.bump_recency(clip.0);
                }
                return result;
            }
            let _ = params;
            let result = self.paste_wayland_payloads(payloads, params);
            if result.is_ok() {
                self.bump_recency(clip.0);
            }
            result
        }
        // Only a daemon running the live macOS backend pastes through it.
        #[cfg(macos_backend)]
        if self.caps.has_backend("macos") {
            return self.keeping_refusal(|| self.paste_macos_popup(clip, payloads, params));
        }
        #[cfg(not(any(all(windows, feature = "backend-windows"), linux_wayland)))]
        {
            let _ = (self, clip, payloads, params);
            daemon_runtime_emit(
                clipmonger_core::runtime_log::Severity::Warn,
                "paste.failed",
                &[
                    ("operation", "paste_delivery"),
                    ("class", "backend_unavailable"),
                ],
            );
            Err(IpcError::new(
                "unavailable",
                format!("paste unavailable: {SKELETON_NOTE}"),
            ))
        }
    }

    /// Popup paste on macOS: into the app that was frontmost at the press
    /// (`target` = its pid), or the current frontmost app for a targetless
    /// paste (CLI), refused once the pick is older than the paste deadline.
    /// An app that cannot be brought back in front is refused (`denied`).
    #[cfg(macos_backend)]
    fn paste_macos_popup(
        &self,
        clip: clipmonger_platform::types::ClipRef,
        payloads: &[(String, Vec<u8>)],
        params: &Value,
    ) -> Result<Value, IpcError> {
        use clipmonger_backend_macos::{MacForeground, MacPaste};
        let failed = |class: &str| {
            daemon_runtime_emit(
                clipmonger_core::runtime_log::Severity::Warn,
                "paste.failed",
                &[("operation", "paste_delivery"), ("class", class)],
            );
        };
        let now = now_ms();
        let deadline_ms = params
            .get("picked_ms")
            .and_then(Value::as_i64)
            .map_or(now, |picked| picked.min(now))
            + PASTE_DEADLINE_MS;
        if now > deadline_ms {
            failed("expired");
            return Err(IpcError::new(
                "unavailable",
                format!("paste.execute: {PASTE_EXPIRED}"),
            ));
        }
        let unavailable = |e: clipmonger_platform::types::Error| {
            failed(runtime_platform_class(&e));
            if matches!(e, clipmonger_platform::types::Error::Denied(_)) {
                IpcError::new("denied", format!("paste.execute: {e}"))
            } else {
                IpcError::new("unavailable", format!("paste.execute: {e}"))
            }
        };
        let foreground = MacForeground::new().map_err(unavailable)?;
        let target = match requested_target(params)? {
            Some(pid) => {
                let pid = i32::try_from(pid).map_err(|_| {
                    IpcError::new("invalid_params", "paste.execute: bad target".to_string())
                })?;
                foreground.target_for_pid(pid)
            }
            None => foreground.capture_target(),
        }
        .map_err(unavailable)?;
        let (unicode_limit, _dwell, _delivery, restore) = self.paste_budget();
        let ids = foreground.identities_for_target(&target);
        let refs: Vec<_> = ids.iter().map(String::as_str).collect();
        let selection = self.paste_selection(&refs, true);
        let method = selection.method;
        if method == clipmonger_platform::paste_policy::PasteMethod::None {
            return self.copy_for_paste(clip, payloads);
        }
        let select = self.select_count(payloads, method, &refs, paste_select::from_queue(params));
        let paste = MacPaste::new()
            .map_err(unavailable)?
            .with_method(method)
            .with_select_back(select)
            .with_still(Box::new(plugins::paste_window_kept));
        if let Some(text) = paste_methods::macos_typing_text(selection, payloads, unicode_limit) {
            let pid = clipmonger_backend_macos::pid_of(&target).unwrap_or_default();
            paste_methods::type_macos_after_wait(&paste, pid, text).map_err(unavailable)?;
            paste.select_typed(&target);
        } else {
            // The second write is the restore.
            let mut written = false;
            let restored = paste
                .paste_payloads_restoring(
                    &target,
                    &clip,
                    payloads,
                    restore,
                    &mut |payload, write| {
                        let restoring = std::mem::replace(&mut written, true);
                        let write =
                            &mut || self.self_write_with(payload, None, "macos", &mut *write);
                        if restoring {
                            self.restore_write(payload, true, write)
                        } else {
                            write()
                        }
                    },
                )
                .map_err(unavailable)?;
            if let Some(sequence) = restored {
                self.restore_numbered(sequence);
            }
        }
        self.bump_recency(clip.0);
        Ok(serde_json::json!({"pasted": true}))
    }

    /// Popup paste on an X11 session through the cached X11 engine: into the
    /// window captured at the press (`target`/`target_hwnd`), or the current
    /// foreground for a targetless paste (CLI), refused once the pick is
    /// older than the paste deadline. A target that cannot be brought back in
    /// front is refused (`denied`), never pasted elsewhere.
    #[cfg(linux_x11)]
    fn paste_x11_popup(
        &self,
        clip: clipmonger_platform::types::ClipRef,
        payloads: &[(String, Vec<u8>)],
        params: &Value,
    ) -> Result<Value, IpcError> {
        let failed = |class: &str| {
            daemon_runtime_emit(
                clipmonger_core::runtime_log::Severity::Warn,
                "paste.failed",
                &[("operation", "paste_delivery"), ("class", class)],
            );
        };
        let now = now_ms();
        let deadline_ms = params
            .get("picked_ms")
            .and_then(Value::as_i64)
            .map_or(now, |picked| picked.min(now))
            + PASTE_DEADLINE_MS;
        if now > deadline_ms {
            failed("expired");
            return Err(IpcError::new(
                "unavailable",
                format!("paste.execute: {PASTE_EXPIRED}"),
            ));
        }
        let unavailable = |e: clipmonger_platform::types::Error| {
            failed(runtime_platform_class(&e));
            IpcError::new("unavailable", format!("paste.execute: {e}"))
        };
        let foreground =
            clipmonger_backend_x11::X11Foreground::connect(None).map_err(unavailable)?;
        let target = match requested_target(params)? {
            Some(window) => foreground.target_for_window(window),
            None => foreground.capture_target(),
        }
        .map_err(unavailable)?;
        let method = self.x11_paste_method(&target);
        if method == clipmonger_platform::paste_policy::PasteMethod::None {
            return self.copy_for_paste(clip, payloads);
        }
        // The UI sends the pick as it hides the popup, which may still be in
        // front: give the target a moment to come back before the engine
        // revalidates it (and refuses anything else).
        let settle = std::time::Instant::now() + X11_TARGET_SETTLE;
        while std::time::Instant::now() < settle
            && !foreground
                .capture_target()
                .is_ok_and(|current| current.handle == target.handle)
        {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let queue = paste_select::from_queue(params);
        self.deliver_x11_resolved_with_factory(clip.0, &target, payloads, method, queue, || {
            Ok(Box::new(clipmonger_backend_x11::X11Paste::connect(None)?))
        })
        .map_err(|e| {
            failed(runtime_platform_class(&e));
            if matches!(e, clipmonger_platform::types::Error::Denied(_)) {
                IpcError::new("denied", format!("paste.execute: {e}"))
            } else {
                IpcError::new("unavailable", format!("paste.execute: {e}"))
            }
        })?;
        self.bump_recency(clip.0);
        Ok(serde_json::json!({"pasted": true}))
    }

    /// Whether the window that `params` name by its activation count is still
    /// in front; true where they name none.
    #[cfg(linux_wayland)]
    pub(crate) fn focus_kept(&self, params: &Value) -> bool {
        let Some(since) = params.get("focus").and_then(Value::as_u64) else {
            return true;
        };
        self.focus
            .lock()
            .is_ok_and(|focus| !focus.own_active && focus.changes == since)
    }

    /// Deliver payloads through the Wayland backend and report its toast.
    #[cfg(linux_wayland)]
    fn paste_wayland_payloads(
        &self,
        payloads: &[(String, Vec<u8>)],
        params: &Value,
    ) -> Result<Value, IpcError> {
        let method = self.wayland_paste_method();
        paste_methods::route_wayland_method(
            method,
            || {
                let mut result = self.copy_payloads(payloads)?;
                result["toast"] = Value::from("paste.manual");
                self.manual_paste_hint();
                Ok(result)
            },
            || {
                self.paste_wayland_injected(payloads, method, &|| self.focus_kept(params))
                    .map(|(result, _)| result)
            },
        )
    }

    /// A macro's paste; whether the chord was pressed.
    #[cfg(linux_wayland)]
    fn paste_wayland_macro(
        &self,
        payloads: &[(String, Vec<u8>)],
        still: &dyn Fn() -> bool,
    ) -> Result<bool, IpcError> {
        self.paste_wayland_injected(payloads, self.wayland_paste_method(), still)
            .map(|(_, injected)| injected)
    }

    #[cfg(linux_wayland)]
    fn paste_wayland_injected(
        &self,
        payloads: &[(String, Vec<u8>)],
        method: clipmonger_platform::paste_policy::PasteMethod,
        still: &dyn Fn() -> bool,
    ) -> Result<(Value, bool), IpcError> {
        use clipmonger_backend_wayland::{probe_current, WlPaste};
        let probe = probe_current();
        let has_data = probe.protocol != clipmonger_backend_wayland::probe::Protocol::None;
        paste_methods::warn_primary_unsupported(method, probe.primary_supported);
        let paste = WlPaste::new(has_data);
        // Register and write the same set, so the capture of this write is
        // recognised as ours.
        let offered = clipmonger_backend_wayland::transfer::with_text_twin(payloads);
        let outcome = self
            .wayland_self_write(&offered, || paste.paste_payloads(&offered))
            .map_err(|e| {
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "paste.failed",
                    &[
                        ("operation", "paste_target_or_delivery"),
                        ("class", runtime_platform_class(&e)),
                    ],
                );
                IpcError::new("unavailable", format!("paste.execute: {e}"))
            })?;
        let restore = self.paste_budget().3;
        let mut primary_window = None;
        // The second write to PRIMARY is the restore.
        let mut written = false;
        let mut primary_write = |payload: &[(String, Vec<u8>)],
                                 write: &mut dyn FnMut()
            -> clipmonger_platform::types::Result<()>| {
            #[cfg(linux_x11)]
            let projected = Self::x11_projection(payload);
            #[cfg(linux_x11)]
            let alternate = Some(projected.as_slice());
            #[cfg(not(linux_x11))]
            let alternate = None;
            self.primary_paste_write(&mut written, payload, || {
                self.primary_write_window(&mut primary_window, || {
                    self.self_write_with(payload, alternate, "wayland-primary", write)
                })
            })
        };
        let primary_write = std::cell::RefCell::new(&mut primary_write);

        let injected = paste_methods::with_wayland_primary(
            method,
            probe.primary_supported,
            restore,
            self.wayland_builtin_paste_method(),
            || {
                clipmonger_backend_wayland::paste::PrimaryPaste::begin(
                    &offered,
                    restore,
                    *primary_write.borrow_mut(),
                )
                .map_err(|e| e.to_string())
            },
            |method| crate::kwin::auto_paste(&self.focus, payloads, method, still),
            |primary, injected| {
                primary
                    .finish_after_injection(*primary_write.borrow_mut(), injected)
                    .map_err(|e| e.to_string())
            },
        );
        let mut result = serde_json::json!({"pasted": true});
        match injected {
            Ok(true) => return Ok((result, true)),
            Ok(false) => {}
            Err(reason) => {
                eprintln!("daemon: auto-paste skipped: {reason}");
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "paste.failed",
                    &[("operation", "paste_chord"), ("class", "focus")],
                );
            }
        }
        if let Some(toast) = outcome.toast {
            self.press_ctrl_v_hint();
            result["toast"] = Value::from(toast);
        }
        Ok((result, false))
    }

    /// Paste into a high-integrity target via the elevated helper
    /// (Windows only): resolve the target pid, hand one job to the
    /// supervisor thread, and wait bounded for its result. Without a
    /// connected helper this fails at once, before the clipboard is touched.
    /// Refusals latch caps paste Degraded.
    #[cfg(all(windows, feature = "backend-windows"))]
    fn paste_via_helper(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
        payloads: &[(String, Vec<u8>)],
        deadline_ms: i64,
        settings: (u64, u64, clipmonger_core::PasteDelivery, bool),
    ) -> Result<Value, IpcError> {
        use clipmonger_platform::types::PlatformHandle;
        let hwnd = match &target.handle {
            PlatformHandle::WinHwnd(hwnd) => *hwnd,
            _ => {
                return Err(IpcError::new(
                    "unavailable",
                    "paste.execute: helper route needs a window target".to_string(),
                ));
            }
        };
        let pid = clipmonger_backend_windows::hwnd_owner_pid(hwnd).ok_or_else(|| {
            IpcError::new(
                "unavailable",
                "paste.execute: helper route cannot resolve target".to_string(),
            )
        })?;
        if !self.helper_connected() {
            return Err(helper_ipc_error(self, target, HELPER_NOT_RUNNING));
        }
        let (_, dwell_ms, delivery, restore) = settings;
        if delivery == clipmonger_core::PasteDelivery::ClipboardRestore {
            let observer = WindowsWriteObserver(self);
            let swap = clipmonger_backend_windows::paste::ClipboardSwap::begin_with(
                payloads,
                restore,
                Some(&observer),
            )
            .map_err(|e| IpcError::new("backend", format!("paste.execute: {e}")))?;
            let outcome = self.send_helper_job(
                target,
                pid,
                hwnd,
                deadline_ms,
                clipmonger_backend_windows::helper::JobOp::PasteChord,
                String::new(),
            );
            let dwell = if restore {
                if outcome.is_ok() {
                    dwell_ms
                } else {
                    0
                }
            } else {
                0
            };
            swap.finish_with(dwell, restore, Some(&observer));
            return outcome;
        }
        let payload = paste_transforms::helper_text(payloads)?;
        self.send_helper_job(
            target,
            pid,
            hwnd,
            deadline_ms,
            clipmonger_backend_windows::helper::JobOp::SendInputBatch,
            payload,
        )
    }

    /// Hand one job to the supervisor thread and wait bounded for its result
    /// (the job carries its own deadline, so a slow answer never turns into
    /// a late paste).
    #[cfg(all(windows, feature = "backend-windows"))]
    fn send_helper_job(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
        pid: u32,
        hwnd: i64,
        deadline_ms: i64,
        op: clipmonger_backend_windows::helper::JobOp,
        payload: String,
    ) -> Result<Value, IpcError> {
        let jobs_tx = self
            .helper
            .lock()
            .map_err(|_| {
                IpcError::new(
                    "internal",
                    "paste.execute: helper state poisoned".to_string(),
                )
            })?
            .jobs
            .clone();
        let Some(jobs_tx) = jobs_tx else {
            return Err(helper_ipc_error(self, target, HELPER_NOT_RUNNING));
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let job = SupervisorJob {
            target_pid: pid,
            target_hwnd: Some(hwnd),
            op,
            payload,
            expires_ms: deadline_ms,
            reply: reply_tx,
        };
        if jobs_tx.send(job).is_err() {
            return Err(helper_ipc_error(self, target, HELPER_NOT_RUNNING));
        }
        // The supervisor answers by the deadline plus its 1.5 s result grace.
        let remaining_ms = u64::try_from(deadline_ms - now_ms()).unwrap_or(0);
        match reply_rx.recv_timeout(std::time::Duration::from_millis(remaining_ms + 2_500)) {
            Ok(Ok(())) => Ok(serde_json::json!({"pasted": true})),
            Ok(Err(e)) => Err(helper_ipc_error(self, target, &e)),
            Err(_) => Err(helper_ipc_error(self, target, HELPER_TIMED_OUT)),
        }
    }

    /// The `status` reply: health, capabilities and monitoring state.
    fn status_reply(&self) -> Value {
        serde_json::json!({
            "caps": self.caps_snapshot(),
            "helper": self.helper_route_state(),
            "portal_bind_pending": self.portal_bind_pending(),
            "up": true,
            "running": true,
            "version": DAEMON_VERSION,
            "monitoring_paused": self.paused(),
            "locked": self.history_locked(),
            "held": self.held_count(),
            "settings_file": self.settings_file_status(),
            "restart_needed": self.restart_needed(),
            "extension_update": self.extension_update_status(),
            "retention_failed": self.retention_failed.load(std::sync::atomic::Ordering::SeqCst),
            "skip_next": self.skip_next_armed(),
            "paste_queue": self.refresh_paste_queue(now_ms()),
            "clear_refused": self.refusal().is_some(),
            "last_skip": self.last_skip.lock().ok().and_then(|slot| {
                slot.map(|note| serde_json::json!({"reason": note.reason, "at_ms": note.at_ms}))
            }),
            "suppressed_self_writes": self.self_writes.lock().ok().map(|registry| registry.suppressed_count()),
            "autostart_portable": self.autostart_is_portable(),
            "paste_select": self.paste_select_available(),
            "target_program": self.target_program_known(),
            "capture_program": self.capture_program_known(),
            "paste_params": clipmonger_ipc::proto::methods::PASTE_EXTRA_PARAMS,
        })
    }

    fn handle_clipboard(&self, method: &str, params: &Value) -> Result<Value, IpcError> {
        match method {
            "clipboard.clear_done" => Ok(self.clear_done(params)),
            "clipboard.clear_refused" => Ok(self.clear_refused()),
            other => Err(IpcError::new(
                "unknown_method",
                format!("unknown method: {other}"),
            )),
        }
    }

    /// A copy the extension's report names as one from an ignored app.
    fn skip_app_report(&self, params: &Value) -> Result<(), IpcError> {
        let _push = self.hold_note_push();
        self.record_capture_privacy_skip("app")?;
        self.note_refused_report(params);
        Ok(())
    }

    /// `hotkey.fired`: the GNOME extension reporting a press.
    #[cfg_attr(
        all(windows, feature = "backend-windows"),
        allow(unused_variables, clippy::unused_self)
    )]
    fn hotkey_fired(&self, params: &Value) -> Value {
        // On Windows the daemon
        // owns the chord, so a report proves no press: ignored.
        #[cfg(not(all(windows, feature = "backend-windows")))]
        {
            let id = params.get("id").and_then(Value::as_u64);
            if id.is_none() || id == Some(1) {
                let focused_popup_pid = params
                    .get("focused_popup_pid")
                    .and_then(Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok());
                // Every identity of the focused window; the first
                // is the one pastes are remembered by.
                let program = params["programs"][0].as_str().map(str::to_string);
                let delivered = self.trigger_extension_press(focused_popup_pid, program);
                return serde_json::json!({"ok": true, "delivered": delivered});
            }
        }
        serde_json::json!({"ok": true})
    }

    /// Dispatch one IPC method to a JSON result or typed wire error.
    ///
    /// # Errors
    ///
    /// Returns the store's error for failing history methods, or the
    /// skeleton `unavailable` error for `paste.execute` without a backend.
    pub fn handle(&self, method: &str, params: &Value) -> Result<Value, IpcError> {
        if self.history_locked() && history_lock::needs_history(method) {
            return Err(history_lock::locked_error());
        }
        match method {
            method if method.starts_with("encryption.") => self.handle_encryption(method, params),
            "status" => Ok(self.status_reply()),
            "caps.get" | "caps.refresh" => Ok(self.caps_snapshot()),
            "ping" => Ok(serde_json::json!({"pong": true})),
            "paste.execute" => self.handle_paste_execute(params),
            "paste.queue_start" | "paste.queue_cancel" => self.handle_paste_queue(method, params),
            "history.add" => self.handle_history_add(params),
            method if method.starts_with("history.") => self.handle_queued_history(method, params),
            method if method.starts_with("permanent.") => {
                let result = self.handle_permanent(method, params);
                if result.is_ok()
                    && (matches!(
                        method,
                        "permanent.create"
                            | "permanent.from_clip"
                            | "permanent.update"
                            | "permanent.delete"
                            | "permanent.group_delete"
                            | "permanent.move"
                            | "permanent.group_move"
                    ) || method == "permanent.group_create"
                        && result.as_ref().is_ok_and(|r| r["created"] == true))
                {
                    self.notify_permanents_changed();
                }
                result
            }
            "monitor.set" => self.handle_monitor(params),
            "db.info" => self.handle_db_info(params),
            "db.compact" => self.handle_db_compact(),
            "capture.report" => self.handle_capture(params),
            "blob.put" => self.handle_blob_put(params),
            "hotkey.fired" => Ok(self.hotkey_fired(params)),
            "paste.assist_done" => Ok(self.assist_done(params)),
            "macro.stop" => Ok(self.stop_macro()),
            "macro.test" => self.test_macro(params),
            "macro.confirm_answer" => self.answer_macro(params),
            _ if method.starts_with("clipboard.") => self.handle_clipboard(method, params),
            #[cfg(linux_wayland)]
            "paste.assist_chunk" => self.assist_chunk(params),
            "popup.open" => {
                // Only the CLI asks for the target: a second launch would
                // capture the Start menu or Explorer instead.
                let source = if params.get("capture_target").and_then(Value::as_bool) == Some(true)
                {
                    popup::PopupSource::CliRequest
                } else {
                    popup::PopupSource::Request
                };
                let delivered = self.trigger_popup(source);
                Ok(serde_json::json!({"delivered": delivered}))
            }
            "hotkey.conflict" => {
                let chord = params
                    .get("chord")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let reason = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let cleared = params
                    .get("cleared")
                    .and_then(Value::as_bool)
                    .unwrap_or_default();
                let note = if cleared {
                    None
                } else if reason.is_empty() {
                    Some(format!("hotkey conflict: {chord}"))
                } else {
                    Some(format!("hotkey conflict: {chord}: {reason}"))
                };
                if let Ok(mut slot) = self.hotkey_conflict_note.lock() {
                    *slot = note;
                }
                self.notify_caps_changed();
                Ok(serde_json::json!({"ok": true}))
            }
            "config.get" => Ok(self.handle_config_get(params)),
            "config.set" => self.handle_config_set(params),
            "config.export" => self.handle_config_export(params),
            "config.import" => self.handle_config_import(params),
            "config.reset" => self.handle_config_reset(params),
            method if method.starts_with("transfer.") => self.handle_transfer(method, params),
            method if method.starts_with("plugin.") => self.handle_plugin(method, params),
            "backup.create" => self.handle_backup_create(params),
            "backup.restore" => self.restore_backup(params.clone()),
            "logs.tail" => self.handle_logs_tail(params),
            other => Err(IpcError::new(
                "unknown_method",
                format!("unknown method: {other}"),
            )),
        }
    }
}

#[cfg(test)]
mod test_dir {
    use std::path::{Path, PathBuf};

    /// A test profile, removed when the test that made it ends.
    pub(crate) struct TestDir(pub(crate) PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TestDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for TestDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::test_dir::TestDir;

    use super::{now_ms, CapsAggregator, DaemonState};

    #[test]
    fn gesture_token_spends_once_and_only_for_its_target() {
        let dir = TestDir(std::env::temp_dir().join(format!("cm-gesture-{}", std::process::id())));
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        assert!(
            !state.consume_gesture_token(12345, now_ms(), None),
            "an unknown token never spends"
        );
        let bound = state.mint_gesture_token(Some(0x30838)).expect("mint");
        assert!(
            !state.consume_gesture_token(bound, now_ms(), Some(0x99)),
            "a token minted for one window refuses another"
        );
        let bound = state.mint_gesture_token(Some(0x30838)).expect("mint");
        assert!(state.consume_gesture_token(bound, now_ms(), Some(0x30838)));
        assert!(
            !state.consume_gesture_token(bound, now_ms(), Some(0x30838)),
            "single use only"
        );
        let unbound = state.mint_gesture_token(None).expect("mint");
        assert!(state.consume_gesture_token(unbound, now_ms(), Some(0x77)));
        let expired = state.mint_gesture_token(None).expect("mint");
        assert!(
            !state.consume_gesture_token(expired, now_ms() + super::GESTURE_TTL_MS + 1, None),
            "an expired token never spends"
        );
    }

    #[test]
    fn gesture_entropy_failure_leaves_no_entry() {
        let dir =
            TestDir(std::env::temp_dir().join(format!("cm-gesture-fail-{}", std::process::id())));
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        let mut failing = || Err(clipmonger_core::entropy::Error::UNSUPPORTED);
        assert!(state
            .mint_gesture_token_with(None, 1000, &mut failing)
            .is_err());
        assert!(state.gesture_tokens.lock().unwrap().is_empty());
    }

    #[test]
    fn gesture_zero_then_success_retries() {
        let dir = TestDir(
            std::env::temp_dir().join(format!("cm-gesture-zero-ok-{}", std::process::id())),
        );
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        let mut draws = vec![0u64, 42u64].into_iter();
        let token = state
            .mint_gesture_token_with(Some(1), 1000, &mut || {
                draws
                    .next()
                    .ok_or(clipmonger_core::entropy::Error::UNSUPPORTED)
            })
            .expect("retry zero");
        assert_eq!(token, 42);
        assert!(state.gesture_tokens.lock().unwrap().contains_key(&42));
    }

    #[test]
    fn gesture_repeated_zero_exhausts() {
        let dir = TestDir(
            std::env::temp_dir().join(format!("cm-gesture-zero-ex-{}", std::process::id())),
        );
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        let mut calls = 0;
        let mut draws = || {
            calls += 1;
            Ok(0u64)
        };
        assert!(state
            .mint_gesture_token_with(None, 1000, &mut draws)
            .is_err());
        assert_eq!(calls, 8);
        assert!(state.gesture_tokens.lock().unwrap().is_empty());
    }

    #[test]
    fn gesture_collision_then_success_preserves_original() {
        let dir = TestDir(
            std::env::temp_dir().join(format!("cm-gesture-coll-ok-{}", std::process::id())),
        );
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        let first = state
            .mint_gesture_token_with(Some(10), 1000, &mut || Ok(100))
            .expect("first");
        assert_eq!(first, 100);
        let mut draws = vec![100u64, 200u64].into_iter();
        let second = state
            .mint_gesture_token_with(Some(20), 1001, &mut || {
                draws
                    .next()
                    .ok_or(clipmonger_core::entropy::Error::UNSUPPORTED)
            })
            .expect("second");
        assert_eq!(second, 200);
        let map = state.gesture_tokens.lock().unwrap();
        assert_eq!(map.get(&100), Some(&(1000, Some(10))));
        assert_eq!(map.get(&200), Some(&(1001, Some(20))));
    }

    #[test]
    fn gesture_collision_exhaustion_leaves_existing_untouched() {
        let dir = TestDir(
            std::env::temp_dir().join(format!("cm-gesture-coll-ex-{}", std::process::id())),
        );
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        state
            .mint_gesture_token_with(Some(1), 1000, &mut || Ok(55))
            .expect("first");
        let mut draws = || Ok(55);
        assert!(state
            .mint_gesture_token_with(Some(2), 1001, &mut draws)
            .is_err());
        let map = state.gesture_tokens.lock().unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(&55), Some(&(1000, Some(1))));
    }

    #[test]
    fn gesture_collision_then_entropy_failure_no_fallback() {
        let dir = TestDir(
            std::env::temp_dir().join(format!("cm-gesture-coll-fail-{}", std::process::id())),
        );
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        state
            .mint_gesture_token_with(Some(1), 1000, &mut || Ok(77))
            .expect("first");
        let mut calls = 0;
        let mut draw = || {
            calls += 1;
            if calls == 1 {
                Ok(77)
            } else {
                Err(clipmonger_core::entropy::Error::UNSUPPORTED)
            }
        };
        assert!(state
            .mint_gesture_token_with(Some(2), 1001, &mut draw)
            .is_err());
        let map = state.gesture_tokens.lock().unwrap();
        assert_eq!(map.len(), 1);
        assert!(map.contains_key(&77));
    }

    #[test]
    fn gesture_poisoned_map_fails_without_authority() {
        let dir =
            TestDir(std::env::temp_dir().join(format!("cm-gesture-poison-{}", std::process::id())));
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        let _ = std::panic::catch_unwind(|| {
            let _guard = state.gesture_tokens.lock().unwrap();
            panic!("poison");
        });
        let mut draw = || panic!("poisoned map must not draw");
        assert!(state
            .mint_gesture_token_with(None, 1000, &mut draw)
            .is_err());
        assert!(state.gesture_tokens.is_poisoned());
    }

    #[test]
    fn gesture_exact_ttl_and_backward_and_wrong_target_burn() {
        let dir =
            TestDir(std::env::temp_dir().join(format!("cm-gesture-ttl-{}", std::process::id())));
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let state = DaemonState::new(store);
        let token = state
            .mint_gesture_token_with(Some(0xAAA), 1000, &mut || Ok(12345))
            .expect("mint");
        assert!(state.consume_gesture_token(token, 1000 + super::GESTURE_TTL_MS, Some(0xAAA)));
        let token2 = state
            .mint_gesture_token_with(Some(0xBBB), 2000, &mut || Ok(23456))
            .expect("mint2");
        assert!(!state.consume_gesture_token(
            token2,
            2000 + super::GESTURE_TTL_MS + 1,
            Some(0xBBB)
        ));
        let token3 = state
            .mint_gesture_token_with(Some(0xCCC), 3000, &mut || Ok(34567))
            .expect("mint3");
        assert!(!state.consume_gesture_token(token3, 2999, Some(0xCCC)));
        let bound = state
            .mint_gesture_token_with(Some(0x30838), 4000, &mut || Ok(45678))
            .expect("mint4");
        assert!(!state.consume_gesture_token(bound, 4001, Some(0x99)));
        assert!(!state.consume_gesture_token(bound, 4002, Some(0x30838)));
        let unknown = 99999u64;
        assert!(!state.consume_gesture_token(unknown, 5000, None));
        let single = state
            .mint_gesture_token_with(None, 6000, &mut || Ok(56789))
            .expect("mint5");
        assert!(state.consume_gesture_token(single, 6001, None));
        assert!(!state.consume_gesture_token(single, 6002, None));
        let extreme = state
            .mint_gesture_token_with(None, i64::MIN, &mut || Ok(67890))
            .unwrap();
        assert!(!state.consume_gesture_token(extreme, i64::MAX, None));
        state
            .mint_gesture_token_with(None, i64::MIN, &mut || Ok(78901))
            .unwrap();
        assert!(state
            .mint_gesture_token_with(None, i64::MAX, &mut || Ok(89012))
            .is_ok());
    }

    /// Pins today's behaviour: an over-long name is not a capture format even
    /// when configured, and offering it among many others loses no copy.
    #[test]
    fn forty_offers_with_an_overlong_name_store_the_text_and_never_read_that_name() {
        use clipmonger_platform::types::{Affinity, FormatOffer, PayloadMap};
        struct Recording(std::cell::RefCell<Vec<String>>);
        impl clipmonger_platform::traits::ClipboardTransfer for Recording {
            const AFFINITY: Affinity = Affinity::Worker;
            fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
                Ok(Vec::new())
            }
            fn read(&self, mime: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
                self.0.borrow_mut().push(mime.to_string());
                Ok(b"forty formats".to_vec())
            }
            fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
                Ok(())
            }
            fn unchanged_indicator(&self) -> Option<String> {
                None
            }
        }
        let (_dir, state) = fresh_state("forty-offers");
        let long = format!("text/plain;x={}", "a".repeat(128));
        let texts = ["text/plain;charset=utf-8", "text/plain"];
        state.config.lock().unwrap().monitor.formats = texts
            .iter()
            .map(ToString::to_string)
            .chain([long.clone()])
            .collect();
        let mut names = vec![long.clone()];
        names.extend((0..37).map(|index| format!("application/x-other-{index}")));
        names.extend(texts.map(str::to_string));
        assert_eq!(names.len(), 40);
        let event = clipmonger_platform::types::CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: names
                .into_iter()
                .map(|mime| FormatOffer {
                    mime,
                    bytes_hint: None,
                })
                .collect(),
            origin: clipmonger_platform::types::CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let transfer = Recording(std::cell::RefCell::new(Vec::new()));
        assert!(state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(*transfer.0.borrow(), texts);
        let clips = super::office_split_tests::rows(&state);
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].formats, texts);
    }

    #[test]
    fn a_permanent_shortcut_that_an_import_refuses_is_refused_by_hand_too() {
        use serde_json::json;
        let (_dir, state) = fresh_state("perm-hotkey");
        let create = |name: &str, hotkey: &str| {
            let params = json!({"group": "g", "name": name, "body": "b", "hotkey": hotkey});
            state.handle("permanent.create", &params)
        };
        for hotkey in ["a", "shift+a", "ctrl+c", "ctrl+v", "ctrl+insert", "ctrl+"] {
            assert!(create(hotkey, hotkey).is_err(), "{hotkey}");
        }
        let listed = state.handle("permanent.list", &json!({})).unwrap();
        assert_eq!(listed["permanents"].as_array().unwrap().len(), 0);
        create("function", "f5").unwrap();
        let mut clip = create("chord", "ctrl+alt+j").unwrap()["permanent"].clone();
        let update = |clip: &Value| state.handle("permanent.update", &json!({ "permanent": clip }));
        for hotkey in ["a", "ctrl+x", "ctrl+"] {
            clip["hotkey"] = json!(hotkey);
            assert!(update(&clip).is_err(), "{hotkey}");
        }

        // One saved by an older version stays through an unrelated edit.
        let old = state
            .with_store(|store| {
                store
                    .create_permanent("g", "old", Some("z"), "b")
                    .map_err(|e| super::IpcError::new(e.code(), e.to_string()))
            })
            .unwrap();
        let mut old = serde_json::to_value(old).unwrap();
        old["name"] = json!("renamed");
        update(&old).unwrap();
        let listed = state.handle("permanent.list", &json!({})).unwrap();
        assert!(listed["permanents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|clip| clip["name"] == "renamed" && clip["hotkey"] == "z"));
    }

    pub(super) fn fresh_state(name: &str) -> (TestDir, DaemonState) {
        let name: String = name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let dir = std::env::temp_dir().join(format!("cm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = clipmonger_core::Store::open(&dir).expect("store");
        (TestDir(dir), DaemonState::new(store))
    }

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn delivery_dwell_has_a_runtime_floor_without_changing_the_setting() {
        let (_dir, state) = fresh_state("dwell-floor");
        let mut config = clipmonger_core::Config::default();
        config.popup.delivery_dwell_ms = 0;
        state.set_config(config);
        assert_eq!(state.paste_budget().1, 100);
        assert_eq!(state.config.lock().unwrap().popup.delivery_dwell_ms, 0);
        state.set_paste_limits(42, 99);
        assert_eq!(state.paste_budget().1, 100);
        state.set_paste_limits(42, 150);
        assert_eq!(state.paste_budget().1, 150);
    }

    #[test]
    fn paste_budget_poisoned_settings_keep_selected_clipboard() {
        let (_dir, state) = fresh_state("paste-budget-poison");
        let _ = std::panic::catch_unwind(|| {
            let _settings = state.paste_limits.lock().unwrap();
            panic!("poison paste settings");
        });
        assert!(state.paste_limits.is_poisoned());
        assert_eq!(
            state.paste_budget(),
            (
                65536,
                1000,
                clipmonger_core::PasteDelivery::ClipboardRestore,
                false,
            )
        );
    }

    #[test]
    fn self_write_is_dropped_at_real_capture_boundary_once() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-capture");
        let payloads = vec![("text/plain".to_string(), b"temporary value".to_vec())];
        let hash = clipmonger_core::hash::content_hash(&payloads);
        state
            .self_writes
            .lock()
            .unwrap()
            .register(hash, None, state.self_write_now());
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            payloads.into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        assert!(!state
            .capture_event("wayland", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
        assert_eq!(
            state.handle("status", &serde_json::json!({})).unwrap()["suppressed_self_writes"],
            1
        );
        assert!(state
            .capture_event("wayland", &event, &transfer, |_| {})
            .unwrap());
    }

    #[test]
    fn format_limit_drop_preserves_paste_echo_suppression() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        struct LimitedTransfer(FakeTransfer);
        impl clipmonger_platform::traits::ClipboardTransfer for LimitedTransfer {
            const AFFINITY: clipmonger_platform::types::Affinity =
                clipmonger_platform::types::Affinity::Worker;
            fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
                self.0.formats()
            }
            fn read(&self, mime: &str, cap: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
                if mime == "text/html" {
                    return Err(clipmonger_platform::types::Error::ReadLimit(
                        "class read cap".into(),
                    ));
                }
                self.0.read(mime, cap)
            }
            fn write(
                &self,
                _: &clipmonger_platform::types::PayloadMap,
            ) -> clipmonger_platform::types::Result<()> {
                unreachable!()
            }
            fn unchanged_indicator(&self) -> Option<String> {
                None
            }
        }
        let (_dir, state) = fresh_state("limited-self-write");
        state
            .config
            .lock()
            .unwrap()
            .monitor
            .format_limits
            .insert("html".into(), 4);
        let payloads = vec![("text/plain".to_string(), b"temporary value".to_vec())];
        state.self_writes.lock().unwrap().register(
            clipmonger_core::hash::content_hash(&payloads),
            None,
            state.self_write_now(),
        );
        let mut data = payloads;
        data.push(("text/html".into(), b"<b>temporary value</b>".to_vec()));
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: data
                .iter()
                .map(|(mime, _)| FormatOffer {
                    mime: mime.clone(),
                    bytes_hint: None,
                })
                .collect(),
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let transfer = LimitedTransfer(FakeTransfer::new(
            data.iter().map(|(mime, _)| mime.clone()).collect(),
            data.into_iter().collect(),
            None,
        ));
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
    }

    #[cfg(any(
        linux_wayland,
        linux_x11,
        macos_backend,
        all(windows, feature = "backend-windows")
    ))]
    fn assert_all_limited_echo(state: &DaemonState, origin: &str, sequence: Option<u32>) {
        use clipmonger_platform::traits::ClipboardTransfer;
        use clipmonger_platform::types::{Affinity, Error, PayloadMap};
        struct Limited;
        impl ClipboardTransfer for Limited {
            const AFFINITY: Affinity = Affinity::Worker;
            fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
                unreachable!()
            }
            fn read(&self, _: &str, limit: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
                assert_eq!(limit, 4, "never read a refused payload to compare it");
                Err(Error::ReadLimit("over class limit".into()))
            }
            fn write(&self, _: &PayloadMap) -> clipmonger_platform::types::Result<()> {
                unreachable!()
            }
            fn unchanged_indicator(&self) -> Option<String> {
                None
            }
        }
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: sequence,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let transfer = Limited;
        let before = state.status_reply()["last_skip"].clone();
        let read_before = state
            .last_capture_read
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(!state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.status_reply()["last_skip"], before);
        assert_eq!(
            state
                .last_capture_read
                .load(std::sync::atomic::Ordering::SeqCst),
            read_before
        );
        assert!(state.skip_next_armed());
    }

    #[cfg(any(linux_wayland, linux_x11, macos_backend))]
    #[test]
    fn all_limited_self_write_keeps_capture_status() {
        for (index, read_before) in [false, true].into_iter().enumerate() {
            let (_dir, state) = fresh_state(&format!("all-limited-echo-{index}"));
            let payloads = [("text/plain".into(), b"stored value".to_vec())];
            assert!(state
                .ingest_capture_checked("test", false, &payloads)
                .unwrap());
            state
                .config
                .lock()
                .unwrap()
                .monitor
                .format_limits
                .insert("text".into(), 4);
            state.note_skip("private");
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
            state
                .last_capture_read
                .store(read_before, std::sync::atomic::Ordering::SeqCst);
            state
                .self_write_with(&payloads, None, "x11", || -> Result<(), ()> {
                    assert_all_limited_echo(&state, "x11", None);
                    Ok(())
                })
                .unwrap();
            assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
            // A subsequent real copy still reports the limit and preserves Ignore-next.
            assert_all_limited_real_copy(&state);
        }
    }

    #[cfg(any(linux_wayland, linux_x11, macos_backend))]
    #[test]
    fn all_limited_different_copy_is_not_an_echo() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("limited-different-copy");
        state
            .config
            .lock()
            .unwrap()
            .monitor
            .format_limits
            .insert("text".into(), 4);
        let own = [("text/plain".into(), b"stored value".to_vec())];
        state
            .self_write_with(&own, None, "x11", || Ok::<_, ()>(()))
            .unwrap();
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            [("text/plain".into(), b"a different value".to_vec())]
                .into_iter()
                .collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: vec![],
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: Some(17),
            }],
        };
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.status_reply()["last_skip"]["reason"], "format_limit");
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 0);
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        state.config.lock().unwrap().monitor.format_limits.clear();
        // Seed history through script input, which leaves Ignore next armed.
        state.ingest_capture_id("test", false, &own, false).unwrap();
        state
            .config
            .lock()
            .unwrap()
            .monitor
            .format_limits
            .insert("text".into(), 4);
        // Expire the original expectation without sleeping or consuming its echo.
        state.self_writes.lock().unwrap().should_suppress(
            "unmatched",
            None,
            state.self_write_now() + 10_001,
        );
        assert_all_limited_real_copy(&state);
    }

    #[cfg(any(linux_wayland, linux_x11, macos_backend))]
    fn assert_all_limited_real_copy(state: &DaemonState) {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: Some(12),
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            [("text/plain".into(), b"stored value".to_vec())]
                .into_iter()
                .collect(),
            None,
        );
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.status_reply()["last_skip"]["reason"], "format_limit");
        assert!(state.skip_next_armed());
        assert_eq!(
            state
                .handle("history.list", &serde_json::json!({}))
                .unwrap()["clips"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    #[test]
    fn all_limited_windows_write_and_restore_keep_capture_status() {
        use clipmonger_backend_windows::paste::ClipboardWriteObserver as _;
        let (_dir, state) = fresh_state("all-limited-windows");
        state
            .config
            .lock()
            .unwrap()
            .monitor
            .format_limits
            .insert("text".into(), 4);
        state.note_skip("private");
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let observer = super::WindowsWriteObserver(&state);
        let id = observer
            .begin(&[("text/plain".into(), b"stored value".to_vec())])
            .unwrap();
        observer.written(id, Some(42), 0);
        assert_all_limited_echo(&state, "windows", Some(42));
        let raw: Vec<u8> = "stored value\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let id = observer
            .begin_restore(&[(13, raw)], &|_| None, None)
            .unwrap();
        observer.written(id, Some(43), 0);
        assert_all_limited_echo(&state, "windows", Some(43));
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 2);
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    #[test]
    fn a_restore_that_cannot_be_described_is_still_expected() {
        use clipmonger_backend_windows::paste::ClipboardWriteObserver as _;
        let (_dir, state) = fresh_state("undescribed-restore");
        let observer = super::WindowsWriteObserver(&state);
        // A format with no portable description.
        let id = observer
            .begin_restore(&[(2, vec![0; 4])], &|_| None, None)
            .unwrap();
        observer.written(id, Some(10), 2);
        state
            .skip_next_copy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_all_limited_echo(&state, "windows", Some(12));
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    #[test]
    fn a_put_back_that_cannot_be_described_is_still_expected() {
        use clipmonger_platform::live::{LiveClipboard, LiveSelection, Replaced};
        struct Unopened;
        impl LiveClipboard for Unopened {
            fn open(
                &self,
                _: std::time::Instant,
            ) -> clipmonger_platform::types::Result<Option<Box<dyn LiveSelection + '_>>>
            {
                Ok(None)
            }
        }
        for whole in [true, false] {
            let (_dir, state) = fresh_state("undescribed-put-back");
            // Lowered after the clip was stored.
            state.config.lock().unwrap().monitor.max_bytes = 4;
            let payloads = [("text/plain".into(), b"stored value".to_vec())];
            state.write_back("windows", &Unopened, &payloads, |numbered| {
                numbered(10, 2, whole);
                Replaced::Unknown
            });
            state
                .skip_next_copy
                .store(true, std::sync::atomic::Ordering::SeqCst);
            assert_all_limited_echo(&state, "windows", Some(12));
            assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
        }
    }

    #[test]
    fn picture_retention_mapping_includes_strict_halving() {
        let mut cfg = clipmonger_core::Config::default();
        assert_eq!(super::retention_limits(&cfg).max_images, 0);
        cfg.privacy.strict = true;
        assert_eq!(super::retention_limits(&cfg).max_images, 0);
        for (images, strict, expected) in [(7, false, 7), (7, true, 3), (1, true, 1)] {
            cfg.history.max_images = images;
            cfg.privacy.strict = strict;
            assert_eq!(super::retention_limits(&cfg).max_images, expected);
        }
    }

    #[test]
    fn many_advertised_formats_still_capture_the_wanted_ones() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("qt-image-offers");
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&[0; 32]);
        let mut offers: Vec<FormatOffer> = (0..36)
            .map(|i| FormatOffer {
                mime: format!("x-os/image/variant{i}"),
                bytes_hint: None,
            })
            .collect();
        offers.push(FormatOffer {
            mime: "image/png".into(),
            bytes_hint: None,
        });
        let transfer = FakeTransfer::new(
            vec!["image/png".into()],
            vec![("image/png".to_string(), png)].into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers,
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        assert!(state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
    }

    /// Capture one copy offering `offers`, served `data`, and return the
    /// stored row's formats (`None` when nothing was stored).
    fn office_capture_formats(
        name: &str,
        origin: &str,
        offers: &[&str],
        data: &[(&str, &[u8])],
    ) -> Option<Vec<String>> {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (dir, state) = fresh_state(name);
        let transfer = FakeTransfer::new(
            data.iter().map(|(mime, _)| (*mime).to_string()).collect(),
            data.iter()
                .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
                .collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: offers
                .iter()
                .map(|mime| FormatOffer {
                    mime: (*mime).to_string(),
                    bytes_hint: None,
                })
                .collect(),
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let stored = state
            .capture_event(origin, &event, &transfer, |_| {})
            .unwrap();
        let formats = stored.then(|| {
            let guard = state.store.read().unwrap();
            let row = guard.as_ref().unwrap().list_history(1, 0, false).unwrap();
            row[0].formats.clone()
        });
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
        formats
    }

    const OFFICE_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\0rendering";

    #[test]
    fn office_cell_copy_is_stored_as_text_without_its_rendering() {
        // LibreOffice Calc on Windows, one numeric cell (seen 2026-12-12):
        // pasting the stored bitmap back made Calc insert a picture.
        let formats = office_capture_formats(
            "office-cell-windows",
            "windows",
            &[
                "x-os/DataObject",
                "x-os/Star Embed Source (XML)",
                "x-os/Star Object Descriptor (XML)",
                "x-os/GDIMetaFile",
                "image/png",
                "image/png",
                "text/html",
                "text/plain",
                "text/rtf",
            ],
            &[
                ("image/png", OFFICE_PNG),
                ("text/html", b"<table><tr><td>67890</td></tr></table>"),
                ("text/plain", b"67890"),
                ("text/rtf", b"{\\rtf1 67890}"),
            ],
        )
        .expect("the text copy is stored");
        assert_eq!(formats, ["text/html", "text/plain", "text/rtf"]);
    }

    #[test]
    fn office_copy_markers_cover_linux_and_microsoft_office() {
        let formats = office_capture_formats(
            "office-cell-linux",
            "x11",
            &[
                "application/x-openoffice-embed-source-xml;windows_formatname=\"Star Embed Source (XML)\"",
                "image/png",
                "text/plain;charset=utf-8",
            ],
            &[
                ("image/png", OFFICE_PNG),
                ("text/plain;charset=utf-8", b"67890"),
            ],
        )
        .expect("the text copy is stored");
        assert_eq!(formats, ["text/plain;charset=utf-8"]);
        for name in [
            "x-os/Embed Source",
            "x-os/Object Descriptor",
            "x-os/Star Object Descriptor (XML)",
            "application/x-openoffice-objectdescriptor-xml;windows_formatname=\"Star Object Descriptor (XML)\"",
        ] {
            assert!(super::office_document_offer(name), "{name}");
        }
        for name in [
            "x-os/DataObject",
            "x-os/Ole Private Data",
            "image/png",
            "text/html",
        ] {
            assert!(!super::office_document_offer(name), "{name}");
        }
    }

    #[test]
    fn office_document_offer_accepts_gnome_stand_in() {
        assert!(super::office_document_offer(
            "application/x-openoffice-objectdescriptor-xml"
        ));
    }

    #[test]
    fn office_copy_with_blank_text_keeps_its_picture() {
        // An office picture copy can come with empty text: the picture is
        // then the copy itself.
        let formats = office_capture_formats(
            "office-picture",
            "windows",
            &["x-os/Embed Source", "image/png", "text/plain"],
            &[("image/png", OFFICE_PNG), ("text/plain", b" \r\n\0")],
        )
        .expect("the picture copy is stored");
        assert!(
            formats.iter().any(|mime| mime == "image/png"),
            "{formats:?}"
        );
    }

    #[test]
    fn drop_blank_office_zero_width_text_keeps_its_picture() {
        for (index, text) in ["\u{200b}", "\u{feff}"].iter().enumerate() {
            let formats = office_capture_formats(
                &format!("office-zero-width-{index}"),
                "windows",
                &["x-os/Embed Source", "image/png", "text/plain", "text/html"],
                &[
                    ("image/png", OFFICE_PNG),
                    ("text/plain", text.as_bytes()),
                    ("text/html", b"<meta charset=utf-8><span> </span>"),
                ],
            )
            .expect("the picture copy is stored");
            assert!(
                formats.iter().any(|mime| mime == "image/png"),
                "{formats:?}"
            );
        }
    }

    #[test]
    fn office_copy_with_invisible_text_keeps_its_picture_unless_drop_blank_is_off() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        const OFFER: &str = "application/x-openoffice-objectdescriptor-xml";
        for (index, (text, drop_blank, gnome)) in ["\u{200b}", "\u{feff} \u{200b}\r\n\0"]
            .iter()
            .flat_map(|text| {
                [(true, false), (true, true), (false, false), (false, true)]
                    .map(|(drop_blank, gnome)| (*text, drop_blank, gnome))
            })
            .enumerate()
        {
            let (dir, state) = fresh_state(&format!("office-invisible-{index}"));
            state.config.lock().unwrap().monitor.drop_blank = drop_blank;
            let data: [(&str, &[u8]); 3] = [
                ("image/png", OFFICE_PNG),
                ("text/plain", text.as_bytes()),
                ("text/html", b"<hr>"),
            ];
            let mimes = [OFFER, "image/png", "text/plain", "text/html"];
            if gnome {
                let payloads: serde_json::Map<String, Value> = data
                    .iter()
                    .map(|(mime, bytes)| {
                        let data = super::encode_thumbnail_png(bytes);
                        ((*mime).to_string(), data.into())
                    })
                    .collect();
                let offers: Vec<Value> = mimes
                    .iter()
                    .map(|mime| serde_json::json!({ "mime": mime }))
                    .collect();
                let report = serde_json::json!({
                    "event": {"sensitive": false, "offers": offers},
                    "payloads": payloads
                });
                let reply = state.handle("capture.report", &report).unwrap();
                assert_eq!(reply["accepted"], true);
            } else {
                let transfer = FakeTransfer::new(
                    data.iter().map(|(mime, _)| (*mime).to_string()).collect(),
                    data.iter()
                        .map(|(mime, bytes)| ((*mime).to_string(), bytes.to_vec()))
                        .collect(),
                    None,
                );
                let event = CaptureEvent {
                    ignored_app: false,
                    source_apps: Vec::new(),
                    native_sequence: None,
                    initial: false,
                    selection_indicator: None,
                    offers: mimes
                        .iter()
                        .map(|mime| FormatOffer {
                            mime: (*mime).to_string(),
                            bytes_hint: None,
                        })
                        .collect(),
                    origin: CaptureOrigin::Clipboard,
                    sensitive: false,
                };
                assert!(state
                    .capture_event("windows", &event, &transfer, |_| {})
                    .unwrap());
            }
            let formats = {
                let guard = state.store.read().unwrap();
                let rows = guard.as_ref().unwrap().list_history(1, 0, false).unwrap();
                rows[0].formats.clone()
            };
            assert_eq!(
                formats.iter().any(|mime| mime == "image/png"),
                drop_blank,
                "{text:?} drop_blank={drop_blank} gnome={gnome}: {formats:?}"
            );
            drop(state);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn short_windows_copy_with_an_html_picture_is_not_short() {
        let copy = |html: &str| {
            [
                ("text/plain".to_string(), b"a".to_vec()),
                ("text/html".to_string(), html.as_bytes().to_vec()),
            ]
        };
        for html in [
            "<img src=x>",
            "<p><IMG\r\nsrc=x></p>",
            "<img/src=x>",
            "<img>",
        ] {
            assert!(
                !super::short_windows_capture("windows", 8, &copy(html)),
                "{html}"
            );
        }
        for html in ["<b>a</b>", "<imgx>", "<img", "img src=x"] {
            assert!(
                super::short_windows_capture("windows", 8, &copy(html)),
                "{html}"
            );
        }
        let (dir, state) = fresh_state("short-html-picture");
        state.config.lock().unwrap().monitor.min_len = 8;
        assert!(state
            .ingest_capture_checked("windows", false, &copy("<img src=x>"))
            .unwrap());
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn text_and_picture_without_office_marker_keeps_both() {
        let formats = office_capture_formats(
            "browser-image",
            "windows",
            &[
                "x-os/Ole Private Data",
                "image/png",
                "text/html",
                "text/plain",
            ],
            &[
                ("image/png", OFFICE_PNG),
                ("text/html", b"<img src=\"a.png\">"),
                ("text/plain", b"https://example.com/a.png"),
            ],
        )
        .expect("the copy is stored");
        assert_eq!(formats, ["image/png", "text/html", "text/plain"]);
    }

    #[test]
    fn klipper_refill_is_not_captured() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("klipper-refill");
        let payloads = vec![("text/plain".to_string(), b"older item".to_vec())];
        let transfer = FakeTransfer::new(
            vec![
                "text/plain".into(),
                "application/x-kde-onlyReplaceEmpty".into(),
            ],
            payloads.into_iter().collect(),
            None,
        );
        let offer = |mime: &str| FormatOffer {
            mime: mime.into(),
            bytes_hint: None,
        };
        let refill = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![
                offer("text/plain"),
                offer("application/x-kde-onlyReplaceEmpty"),
            ],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        assert!(!state
            .capture_event("wayland", &refill, &transfer, |_| {})
            .unwrap());
        let copy = CaptureEvent {
            ignored_app: false,
            offers: vec![offer("text/plain")],
            ..refill.clone()
        };
        assert!(state
            .capture_event("wayland", &copy, &transfer, |_| {})
            .unwrap());
        let x11_refill = CaptureEvent {
            ignored_app: false,
            offers: vec![
                offer("text/plain"),
                offer("x-os/application/x-kde-onlyReplaceEmpty"),
            ],
            ..copy
        };
        assert!(
            super::klipper_refill(&x11_refill),
            "X11 spelling of the marker"
        );
        // The copy before the refill could not be read (its app quit at
        // once): the refill is then the only copy, and it is stored.
        let unreadable = FakeTransfer::new(
            vec!["image/png".into()],
            vec![("image/png".to_string(), b"cut short".to_vec())]
                .into_iter()
                .collect(),
            None,
        );
        let lost = CaptureEvent {
            ignored_app: false,
            offers: vec![offer("image/png")],
            ..refill.clone()
        };
        assert!(!state
            .capture_event("x11", &lost, &unreadable, |_| {})
            .unwrap());
        let screenshot = FakeTransfer::new(
            vec![
                "text/plain".into(),
                "application/x-kde-onlyReplaceEmpty".into(),
            ],
            vec![("text/plain".to_string(), b"only via klipper".to_vec())]
                .into_iter()
                .collect(),
            None,
        );
        assert!(state
            .capture_event("wayland", &refill, &screenshot, |_| {})
            .unwrap());
    }

    #[cfg(linux_wayland)]
    #[test]
    fn wayland_write_registers_before_reentrant_capture() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-reentrant");
        let payloads = vec![("text/plain".to_string(), b"temporary value".to_vec())];
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            payloads.clone().into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        state
            .wayland_self_write(&payloads, || -> Result<(), ()> {
                assert!(!state
                    .capture_event("wayland", &event, &transfer, |_| {})
                    .unwrap());
                Ok(())
            })
            .unwrap();
    }

    #[cfg(linux_wayland)]
    #[test]
    fn unwanted_text_does_not_drop_wanted_companions_from_paste_hash() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("limited-unwanted-text-paste");
        {
            let mut cfg = state.config.lock().unwrap();
            cfg.monitor.formats = vec!["text/html".into()];
            cfg.monitor.format_limits.insert("text".into(), 2);
        }
        let payloads = vec![
            ("text/plain".to_string(), b"large".to_vec()),
            ("text/html".to_string(), b"<b>value</b>".to_vec()),
        ];
        let transfer = FakeTransfer::new(
            vec!["text/html".into()],
            payloads.clone().into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/html".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        state
            .wayland_self_write(&payloads, || -> Result<(), ()> {
                assert!(!state
                    .capture_event("wayland", &event, &transfer, |_| {})
                    .unwrap());
                Ok(())
            })
            .unwrap();
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
    }

    #[cfg(linux_wayland)]
    #[test]
    fn failed_wayland_write_does_not_suppress_later_copy() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-failure");
        let payloads = vec![("text/plain".to_string(), b"temporary value".to_vec())];
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            payloads.clone().into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let result: Result<(), ()> = state.wayland_self_write(&payloads, || Err(()));
        assert!(result.is_err());
        assert!(state
            .capture_event("wayland", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 0);
    }

    #[cfg(linux_wayland)]
    #[test]
    fn bridged_write_is_dropped_in_either_monitor_order() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        for (name, first, second) in [
            ("self-bridge-x", "x11", "wayland"),
            ("self-bridge-w", "wayland", "x11"),
        ] {
            let (_dir, state) = fresh_state(name);
            let payloads = vec![("text/plain".to_string(), b"temporary value".to_vec())];
            let transfer = FakeTransfer::new(
                vec!["text/plain".into()],
                payloads.clone().into_iter().collect(),
                None,
            );
            let event = CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: vec![FormatOffer {
                    mime: "text/plain".into(),
                    bytes_hint: None,
                }],
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
            };
            state
                .wayland_self_write(&payloads, || -> Result<(), ()> {
                    assert!(!state
                        .capture_event(first, &event, &transfer, |_| {})
                        .unwrap());
                    assert!(!state
                        .capture_event(second, &event, &transfer, |_| {})
                        .unwrap());
                    Ok(())
                })
                .unwrap();
            assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 2);
            assert!(state
                .capture_event(second, &event, &transfer, |_| {})
                .unwrap());
        }
    }

    #[cfg(linux_x11)]
    #[test]
    fn x11_write_projection_handles_text_aliases_during_write() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-x11-alias");
        let payloads = vec![
            ("text/plain".to_string(), b"plain".to_vec()),
            ("text/plain;charset=utf-8".to_string(), b"utf8".to_vec()),
        ];
        let transfer = FakeTransfer::new(
            payloads.iter().map(|(mime, _)| mime.clone()).collect(),
            payloads.clone().into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: payloads
                .iter()
                .map(|(mime, _)| FormatOffer {
                    mime: mime.clone(),
                    bytes_hint: None,
                })
                .collect(),
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        state
            .x11_self_write(&payloads, || -> Result<(), ()> {
                assert!(!state
                    .capture_event("x11", &event, &transfer, |_| {})
                    .unwrap());
                Ok(())
            })
            .unwrap();
    }

    #[cfg(linux_x11)]
    #[test]
    fn x11_utf8_only_write_matches_its_capture() {
        use clipmonger_backend_x11::mime::{
            canonical_to_x11, offered_mimes, served_target, targets_for,
        };
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-x11-utf8");
        let payloads = vec![(
            "text/plain;charset=utf-8".to_string(),
            b"permanent text".to_vec(),
        )];
        let mut data = std::collections::HashMap::new();
        let mut offers = Vec::new();
        for mime in offered_mimes(&targets_for(&[payloads[0].0.clone()])) {
            let target = canonical_to_x11(&mime).unwrap();
            let (_, bytes) =
                served_target(target, &payloads).expect("every offered text alias is readable");
            data.insert(mime.clone(), bytes.to_vec());
            offers.push(FormatOffer {
                mime,
                bytes_hint: None,
            });
        }
        assert_eq!(data.len(), 1);
        let transfer = FakeTransfer::new(data.keys().cloned().collect(), data, None);
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers,
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        state
            .x11_self_write(&payloads, || -> Result<(), ()> {
                assert!(!state
                    .capture_event("x11", &event, &transfer, |_| {})
                    .unwrap());
                Ok(())
            })
            .unwrap();
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
    }

    /// A raw type is the one thing an X11 capture names differently
    /// (`x-os/`), so it takes a configured one to tell the two apart.
    #[cfg(all(linux_x11, linux_wayland))]
    fn capture_raw_pdf(state: &DaemonState) {
        let mut config = clipmonger_core::Config::default();
        config.monitor.formats.push("application/pdf".into());
        state.set_config(config);
    }

    #[cfg(all(linux_x11, linux_wayland))]
    #[test]
    fn bridge_matches_distinct_whole_capture_projections_in_both_orders() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        for (name, x11_first) in [("self-bridge-proj-x", true), ("self-bridge-proj-w", false)] {
            let (_dir, state) = fresh_state(name);
            capture_raw_pdf(&state);
            let payloads = vec![
                (
                    "text/plain;charset=utf-8".to_string(),
                    b"permanent text".to_vec(),
                ),
                ("application/pdf".to_string(), b"%PDF".to_vec()),
            ];
            let x11 = DaemonState::x11_projection(&payloads);
            assert_eq!(x11[1].0, "x-os/application/pdf");
            assert_ne!(
                clipmonger_core::hash::content_hash(&payloads),
                clipmonger_core::hash::content_hash(&x11)
            );
            let make_event = |items: &[(String, Vec<u8>)]| CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: items
                    .iter()
                    .map(|(mime, _)| FormatOffer {
                        mime: mime.clone(),
                        bytes_hint: None,
                    })
                    .collect(),
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
            };
            let make_transfer = |items: &[(String, Vec<u8>)]| {
                FakeTransfer::new(
                    items.iter().map(|(mime, _)| mime.clone()).collect(),
                    items.iter().cloned().collect(),
                    None,
                )
            };
            let xevent = make_event(&x11);
            let wevent = make_event(&payloads);
            let xfer = make_transfer(&x11);
            let wfer = make_transfer(&payloads);
            state
                .x11_self_write(&payloads, || -> Result<(), ()> {
                    let order = if x11_first {
                        [("x11", &xevent, &xfer), ("wayland", &wevent, &wfer)]
                    } else {
                        [("wayland", &wevent, &wfer), ("x11", &xevent, &xfer)]
                    };
                    for (origin, event, transfer) in order {
                        assert!(!state
                            .capture_event(origin, event, transfer, |_| {})
                            .unwrap());
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 2);
        }
    }

    #[cfg(all(linux_x11, linux_wayland))]
    #[test]
    fn bridge_swapped_backend_representation_is_a_user_capture() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        for (name, companion) in [("swapped-initial", false), ("swapped-companion", true)] {
            let (_dir, state) = fresh_state(name);
            capture_raw_pdf(&state);
            let payloads = vec![
                (
                    "text/plain;charset=utf-8".to_string(),
                    b"same text".to_vec(),
                ),
                ("application/pdf".to_string(), b"%PDF".to_vec()),
            ];
            let event = CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: payloads
                    .iter()
                    .map(|(mime, _)| FormatOffer {
                        mime: mime.clone(),
                        bytes_hint: None,
                    })
                    .collect(),
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
            };
            let transfer = FakeTransfer::new(
                payloads.iter().map(|(mime, _)| mime.clone()).collect(),
                payloads.clone().into_iter().collect(),
                None,
            );
            state
                .x11_self_write(&payloads, || -> Result<(), ()> {
                    if companion {
                        assert!(!state
                            .capture_event("wayland", &event, &transfer, |_| {})
                            .unwrap());
                    }
                    assert!(state
                        .capture_event("x11", &event, &transfer, |_| {})
                        .unwrap());
                    Ok(())
                })
                .unwrap();
        }
    }

    #[cfg(all(linux_x11, linux_wayland))]
    #[test]
    fn bridge_wayland_rejects_x11_representation_before_and_after_companion() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        for (name, companion) in [
            ("swapped-wayland-initial", false),
            ("swapped-wayland-companion", true),
        ] {
            let (_dir, state) = fresh_state(name);
            capture_raw_pdf(&state);
            let payloads = vec![
                (
                    "text/plain;charset=utf-8".to_string(),
                    b"same text".to_vec(),
                ),
                ("application/pdf".to_string(), b"%PDF".to_vec()),
            ];
            let projected = DaemonState::x11_projection(&payloads);
            let transfer = FakeTransfer::new(
                projected.iter().map(|(mime, _)| mime.clone()).collect(),
                projected.clone().into_iter().collect(),
                None,
            );
            let event = CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: projected
                    .iter()
                    .map(|(mime, _)| FormatOffer {
                        mime: mime.clone(),
                        bytes_hint: None,
                    })
                    .collect(),
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
            };
            state
                .x11_self_write(&payloads, || -> Result<(), ()> {
                    if companion {
                        assert!(!state
                            .capture_event("x11", &event, &transfer, |_| {})
                            .unwrap());
                    }
                    assert!(state
                        .capture_event("wayland", &event, &transfer, |_| {})
                        .unwrap());
                    Ok(())
                })
                .unwrap();
        }
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    #[test]
    fn windows_pending_write_binds_capture_to_post_write_sequence() {
        use clipmonger_backend_windows::paste::ClipboardWriteObserver as _;
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-win-seq");
        let payloads = vec![(
            "text/plain;charset=utf-8".to_string(),
            b"temporary value".to_vec(),
        )];
        let observer = super::WindowsWriteObserver(&state);
        let id = observer.begin(&payloads).unwrap();
        observer.written(id, Some(42), 0);
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            [("text/plain".into(), b"temporary value".to_vec())]
                .into_iter()
                .collect(),
            None,
        );
        let mut event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: Some(41),
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        assert!(state
            .capture_event("windows", &event, &transfer, |_| {})
            .unwrap());
        event.native_sequence = Some(42);
        assert!(!state
            .capture_event("windows", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
    }

    #[cfg(all(windows, feature = "backend-windows"))]
    #[test]
    fn windows_file_write_and_raw_restore_suppress_at_capture_boundary() {
        use clipmonger_backend_windows::paste::ClipboardWriteObserver as _;
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-win-files");
        let observer = super::WindowsWriteObserver(&state);
        let paths = vec![r"C:\Users\A B.txt".to_string()];
        let uri = clipmonger_backend_windows::uri::paths_to_uri_list(&paths).into_bytes();
        let payloads = vec![("text/uri-list".to_string(), uri.clone())];
        let transfer = FakeTransfer::new(
            vec!["text/uri-list".into()],
            payloads.clone().into_iter().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: Some(42),
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/uri-list".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        let id = observer.begin(&payloads).unwrap();
        observer.written(id, Some(42), 0);
        assert!(!state
            .capture_event("windows", &event, &transfer, |_| {})
            .unwrap());
        let mut raw = vec![0u8; 20];
        raw[0..4].copy_from_slice(&20u32.to_le_bytes());
        raw[16..20].copy_from_slice(&1u32.to_le_bytes());
        for unit in "C:\\Users\\A B.txt\0\0".encode_utf16() {
            raw.extend_from_slice(&unit.to_le_bytes());
        }
        let id = observer
            .begin_restore(&[(15, raw)], &|_| None, None)
            .unwrap();
        observer.written(id, Some(42), 0);
        assert!(!state
            .capture_event("windows", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 2);
    }

    #[cfg(linux_x11)]
    #[test]
    fn own_primary_write_is_suppressed_without_consuming_clipboard() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("primary-self-write");
        let payloads = vec![(
            "text/plain".to_string(),
            b"temporary PRIMARY value".to_vec(),
        )];
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            payloads.clone().into_iter().collect(),
            None,
        );
        let mut event = CaptureEvent {
            ignored_app: false,
            native_sequence: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Primary,
            sensitive: false,
            initial: false,
            source_apps: Vec::new(),
            selection_indicator: None,
        };
        state
            .self_write_with(&payloads, None, "x11-primary", || -> Result<(), ()> {
                Ok(())
            })
            .unwrap();
        state
            .x11_self_write(&payloads, || -> Result<(), ()> { Ok(()) })
            .unwrap();
        assert!(
            !state
                .capture_event("x11", &event, &transfer, |_| {})
                .unwrap(),
            "own PRIMARY must not become history"
        );
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
        event.origin = CaptureOrigin::Clipboard;
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 2);
        event.origin = CaptureOrigin::Primary;
        assert!(
            state
                .capture_event("x11", &event, &transfer, |_| {})
                .unwrap(),
            "ordinary user selections still capture"
        );
    }

    #[test]
    fn self_write_expectation_does_not_bypass_privacy_or_consume_primary() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (_dir, state) = fresh_state("self-write-privacy-primary");
        let payloads = vec![("text/plain".to_string(), b"temporary value".to_vec())];
        state.self_writes.lock().unwrap().register(
            clipmonger_core::hash::content_hash(&payloads),
            None,
            state.self_write_now(),
        );
        let transfer = FakeTransfer::new(
            vec!["text/plain".into()],
            payloads.into_iter().collect(),
            None,
        );
        let mut event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: "text/plain".into(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: true,
        };
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        event.sensitive = false;
        event.origin = CaptureOrigin::Primary;
        assert!(state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 0);
        event.origin = CaptureOrigin::Clipboard;
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(state.self_writes.lock().unwrap().suppressed_count(), 1);
    }

    fn selection_event(
        origin: clipmonger_platform::types::CaptureOrigin,
        bytes_hint: Option<u64>,
    ) -> clipmonger_platform::types::CaptureEvent {
        clipmonger_platform::types::CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![clipmonger_platform::types::FormatOffer {
                mime: "text/plain".into(),
                bytes_hint,
            }],
            origin,
            sensitive: false,
        }
    }

    fn capture_text(
        state: &DaemonState,
        event: &clipmonger_platform::types::CaptureEvent,
        text: &str,
    ) -> bool {
        let transfer = clipmonger_platform::fakes::FakeTransfer::new(
            vec!["text/plain".into()],
            [("text/plain".into(), text.as_bytes().to_vec())]
                .into_iter()
                .collect(),
            None,
        );
        state
            .capture_event("x11", event, &transfer, |_| {})
            .unwrap()
    }

    fn arm_ignore_next(state: &DaemonState) {
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
    }

    /// The Windows transfer, which finds the owner refused only when it
    /// reads: `error` for the formats in `refused`.
    struct RefusingRead {
        refused: &'static str,
        error: fn() -> clipmonger_platform::types::Error,
    }

    impl clipmonger_platform::traits::ClipboardTransfer for RefusingRead {
        const AFFINITY: clipmonger_platform::types::Affinity =
            clipmonger_platform::types::Affinity::Worker;
        fn formats(&self) -> clipmonger_platform::types::Result<Vec<String>> {
            Ok(Vec::new())
        }
        fn read(&self, mime: &str, _: u64) -> clipmonger_platform::types::Result<Vec<u8>> {
            if mime.starts_with(self.refused) {
                Err((self.error)())
            } else {
                Ok(b"text".to_vec())
            }
        }
        fn write(
            &self,
            _: &clipmonger_platform::types::PayloadMap,
        ) -> clipmonger_platform::types::Result<()> {
            unreachable!()
        }
        fn unchanged_indicator(&self) -> Option<String> {
            None
        }
    }

    #[test]
    fn a_refusal_at_read_time_keeps_its_reason() {
        use clipmonger_platform::types::{CaptureOrigin, Error};
        let (_dir, state) = fresh_state("read-refusal-reason");
        for (error, expected) in [
            ((|| Error::CaptureAppExcluded) as fn() -> Error, "app"),
            (|| Error::CaptureExcluded, "private"),
        ] {
            state.clear_skip();
            arm_ignore_next(&state);
            let mut event = selection_event(CaptureOrigin::Clipboard, None);
            event.native_sequence = Some(7);
            let transfer = RefusingRead {
                refused: "text/plain",
                error,
            };
            assert!(!state
                .capture_event("windows", &event, &transfer, |_| {})
                .unwrap());
            assert_eq!(state.status_reply()["last_skip"]["reason"], expected);
            assert!(!state.skip_next_armed(), "{expected}");

            // The same when only the office picture, read last, is refused.
            state.clear_skip();
            let outcome = state
                .ingest_capture_with(
                    "windows",
                    false,
                    &[("text/plain".into(), b"slide".to_vec())],
                    true,
                    super::CaptureExtras {
                        deferred: Some(Box::new(move || Err(error()))),
                        ..super::CaptureExtras::default()
                    },
                )
                .unwrap();
            assert!(matches!(outcome, super::IngestOutcome::Skipped(reason) if reason == expected));
            assert_eq!(state.status_reply()["last_skip"]["reason"], expected);
        }
    }

    #[test]
    fn a_denylisted_program_is_reported_as_an_ignored_app() {
        use clipmonger_platform::types::CaptureOrigin;
        let (dir, state) = fresh_state("ignored-app-reason");
        state.set_profile_dir(&dir);
        state
            .handle(
                "config.set",
                &serde_json::json!({"key": "popup.plain_paste_hotkey", "value": "ctrl+alt+v"}),
            )
            .expect("set chord");
        let privacy_skips = || -> String {
            rusqlite::Connection::open(dir.join("clipstore.sqlite3"))
                .unwrap()
                .query_row("SELECT v FROM meta WHERE k='privacy_skips'", [], |row| {
                    row.get(0)
                })
                .unwrap()
        };
        let reason = || state.status_reply()["last_skip"]["reason"].clone();

        for (ignored_app, origin, initial, expected) in [
            (true, CaptureOrigin::Clipboard, false, "app"),
            (false, CaptureOrigin::Clipboard, false, "private"),
            (true, CaptureOrigin::Primary, false, "app"),
        ] {
            state.clear_skip();
            arm_ignore_next(&state);
            let mut event = selection_event(origin, None);
            event.sensitive = true;
            event.ignored_app = ignored_app;
            event.initial = initial;
            assert!(!capture_text(&state, &event, "refused"));
            assert_eq!(reason(), expected, "{ignored_app} {origin:?}");
            assert_eq!(
                state.skip_next_armed(),
                origin == CaptureOrigin::Primary,
                "{ignored_app} {origin:?}: a refused copy uses up Ignore next"
            );
            // A refused mouse selection leaves the clipboard as it was.
            if origin == CaptureOrigin::Clipboard {
                let refused = state
                    .permanent_payloads(crate::PLAIN_PASTE_ID, None)
                    .expect_err("the copy was not stored");
                assert!(refused.message.contains("not stored"));
            }
        }
        assert_eq!(privacy_skips(), "3");

        state.clear_skip();
        let mut event = selection_event(CaptureOrigin::Clipboard, None);
        event.sensitive = true;
        event.ignored_app = true;
        event.initial = true;
        assert!(!capture_text(&state, &event, "refused"));
        assert_eq!(reason(), serde_json::Value::Null, "a startup observation");
    }

    fn oversize_report(
        state: &DaemonState,
        origin: &str,
        now: i64,
        primary: bool,
    ) -> super::IngestOutcome {
        // A selection in another format cannot pass for the clipboard stub.
        let mime = if primary { "text/html" } else { "text/plain" };
        state
            .ingest_oversize_observed_id(
                origin,
                &[super::OversizeEntry {
                    mime: mime.into(),
                    bytes_hint: Some(1 << 40),
                }],
                now,
                clipmonger_core::entropy::random_u64,
                true,
                super::OversizeObservation {
                    primary,
                    ..super::OversizeObservation::default()
                },
            )
            .unwrap()
    }

    #[test]
    fn ignore_next_waits_for_the_clipboard_copy_after_a_selection() {
        use clipmonger_platform::types::CaptureOrigin::{Clipboard, Primary};
        let (_dir, state) = fresh_state("ignore-next-selection");
        arm_ignore_next(&state);
        let mut selection = selection_event(Primary, None);
        assert!(!capture_text(&state, &selection, "selected"));
        assert!(state.skip_next_armed(), "a selection is not a copy");
        assert!(state.status_reply()["last_skip"].is_null());
        assert!(!capture_text(
            &state,
            &selection_event(Clipboard, None),
            "selected"
        ));
        assert!(!state.skip_next_armed());
        assert_eq!(state.status_reply()["last_skip"]["reason"], "skip_next");
        selection.initial = true;
        assert!(!capture_text(&state, &selection, "selected"));
        assert_eq!(history_texts(&state), Vec::<String>::new());
    }

    #[test]
    fn a_selection_skipped_under_ignore_next_stays_skipped_after_reconnect() {
        use clipmonger_platform::types::CaptureOrigin::Primary;
        let (_dir, state) = fresh_state("ignore-next-selection-reconnect");
        arm_ignore_next(&state);
        let mut selection = selection_event(Primary, None);
        assert!(!capture_text(&state, &selection, "only selected"));
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": false}))
            .unwrap();
        selection.initial = true;
        assert!(!capture_text(&state, &selection, "only selected"));
        assert_eq!(history_texts(&state), Vec::<String>::new());
    }

    #[test]
    fn an_oversized_selection_leaves_ignore_next_for_the_clipboard_copy() {
        use clipmonger_platform::types::CaptureOrigin::{Clipboard, Primary};
        let (_dir, state) = fresh_state("ignore-next-oversize-selection");
        arm_ignore_next(&state);
        let huge = Some(1 << 40);
        assert!(!capture_text(&state, &selection_event(Primary, huge), ""));
        assert!(state.skip_next_armed(), "a selection is not a copy");
        assert!(state.status_reply()["last_skip"].is_null());
        assert!(state.last_stub.lock().unwrap().is_none());
        assert!(!capture_text(&state, &selection_event(Clipboard, huge), ""));
        assert!(!state.skip_next_armed());
        assert_eq!(history_texts(&state), Vec::<String>::new());
    }

    #[test]
    fn a_sensitive_selection_leaves_ignore_next_armed() {
        use clipmonger_platform::types::CaptureOrigin::{Clipboard, Primary};
        let (_dir, state) = fresh_state("ignore-next-sensitive-selection");
        arm_ignore_next(&state);
        let mut selection = selection_event(Primary, None);
        selection.sensitive = true;
        assert!(!capture_text(&state, &selection, "secret"));
        assert!(state.skip_next_armed(), "a selection is not a copy");
        assert_eq!(state.status_reply()["last_skip"]["reason"], "private");
        assert!(!capture_text(
            &state,
            &selection_event(Clipboard, None),
            "next copy"
        ));
        assert_eq!(history_texts(&state), Vec::<String>::new());
    }

    #[test]
    fn a_stored_selection_keeps_the_oversize_repeat_record() {
        assert_selection_keeps_stub_record("stored");
    }

    #[test]
    fn a_selection_of_the_newest_clip_keeps_the_oversize_repeat_record() {
        assert_selection_keeps_stub_record("newest");
    }

    #[test]
    fn an_oversized_selection_keeps_the_oversize_repeat_record() {
        assert_selection_keeps_stub_record("oversized");
    }

    fn assert_selection_keeps_stub_record(between: &str) {
        use clipmonger_platform::types::CaptureOrigin::Primary;
        let (_dir, state) = fresh_state(&format!("stub-repeat-{between}"));
        assert!(matches!(
            oversize_report(&state, "x11", 1_000, false),
            super::IngestOutcome::Stored(_)
        ));
        if between == "oversized" {
            oversize_report(&state, "x11", 1_050, true);
        } else {
            if between == "newest" {
                let payloads = [("text/plain".into(), b"selected".to_vec())];
                state
                    .ingest_capture_id("test", false, &payloads, false)
                    .unwrap();
            }
            state.note_skip("blank");
            capture_text(&state, &selection_event(Primary, None), "selected");
            assert_eq!(state.status_reply()["last_skip"]["reason"], "blank");
        }
        arm_ignore_next(&state);
        assert!(
            matches!(
                oversize_report(&state, "gnome", 1_150, false),
                super::IngestOutcome::Skipped("duplicate monitor observation")
            ),
            "{between}"
        );
        assert!(state.skip_next_armed(), "{between}");
    }

    #[test]
    fn a_clipboard_stub_does_not_hide_an_oversized_selection() {
        let (_dir, state) = fresh_state("stub-hides-selection");
        oversize_report(&state, "x11", 1_000, false);
        // The same formats as the clipboard stub, from the other capture path.
        let outcome = state
            .ingest_oversize_observed_id(
                "gnome",
                &[super::OversizeEntry {
                    mime: "text/plain".into(),
                    bytes_hint: Some(1 << 40),
                }],
                1_150,
                clipmonger_core::entropy::random_u64,
                true,
                super::OversizeObservation {
                    primary: true,
                    ..super::OversizeObservation::default()
                },
            )
            .unwrap();
        assert!(!matches!(
            outcome,
            super::IngestOutcome::Skipped("duplicate monitor observation")
        ));
    }

    // Pins today's behaviour.
    #[test]
    fn a_selection_is_captured_when_ignore_next_is_not_armed() {
        use clipmonger_platform::types::CaptureOrigin::Primary;
        let (_dir, state) = fresh_state("selection-unarmed");
        state.note_skip("blank");
        assert!(capture_text(
            &state,
            &selection_event(Primary, None),
            "selected"
        ));
        assert_eq!(state.status_reply()["last_skip"]["reason"], "blank");
        assert_eq!(history_texts(&state), ["selected"]);
    }

    fn flag(state: &DaemonState) -> bool {
        state
            .last_capture_read
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn a_selection_leaves_the_record_of_the_clipboard_read_alone() {
        use clipmonger_platform::types::CaptureOrigin::Primary;
        let (_dir, state) = fresh_state("selection-read-record");
        let set = |read| {
            state
                .last_capture_read
                .store(read, std::sync::atomic::Ordering::SeqCst);
        };
        set(false);
        assert!(capture_text(
            &state,
            &selection_event(Primary, None),
            "selected"
        ));
        assert!(!flag(&state), "a stored selection");
        set(true);
        let unreadable = clipmonger_platform::fakes::FakeTransfer::new(
            Vec::new(),
            std::collections::HashMap::new(),
            None,
        );
        assert!(!state
            .capture_event("x11", &selection_event(Primary, None), &unreadable, |_| {})
            .unwrap());
        assert!(flag(&state), "an unreadable selection");
    }

    #[test]
    fn a_refused_selection_leaves_the_note_about_the_clipboard() {
        use clipmonger_platform::types::CaptureOrigin::Primary;
        let (dir, state) = fresh_state("selection-refusal-note");
        state.set_profile_dir(&dir);
        state
            .handle(
                "config.set",
                &serde_json::json!({"key": "privacy.ignore_patterns", "value": ["hidden"]}),
            )
            .expect("patterns");
        let reason = || state.status_reply()["last_skip"]["reason"].clone();
        let mut private = selection_event(Primary, None);
        private.sensitive = true;
        let blank = selection_event(Primary, None);
        let refused = [
            (private, "secret", "private"),
            (blank.clone(), "  ", "blank"),
            (blank, "hidden", "pattern"),
        ];
        for (event, text, _) in &refused {
            state.note_skip("skip_next");
            assert!(!capture_text(&state, event, text), "{text}");
            assert_eq!(reason(), "skip_next", "{text}");
        }
        // With no note about the clipboard, the latest refusal is reported.
        state.clear_skip();
        for (event, text, expected) in &refused {
            assert!(!capture_text(&state, event, text), "{text}");
            assert_eq!(reason(), *expected, "{text}");
        }
        assert_eq!(history_texts(&state), Vec::<String>::new());
    }

    #[test]
    fn capture_ids_are_distinct_in_a_tight_loop() {
        let ids: Vec<_> = (0..10_000).map(|_| super::new_id()).collect();
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
    }

    #[test]
    fn captures_in_the_same_millisecond_keep_both_payloads() {
        let (_dir, state) = fresh_state("same-millisecond-captures");
        let guard = state.store.read().unwrap();
        let store = guard.as_ref().unwrap();
        let capture_ms = 1_700_000_000_000;
        for text in ["first copy", "second copy"] {
            let (decision, failure) = super::store_payloads(
                store,
                "test",
                false,
                &[("text/plain".into(), text.as_bytes().to_vec())],
                capture_ms,
            );
            assert!(matches!(decision, super::StoreDecision::Stored(_)));
            assert!(failure.is_none());
        }
        let rows = store.list_history(10, 0, false).unwrap();
        assert_eq!(rows.len(), 2, "distinct copies must not replace each other");
        assert_ne!(rows[0].id, rows[1].id);
        let previews: Vec<&str> = rows.iter().map(|row| row.preview.as_str()).collect();
        assert_eq!(previews, ["second copy", "first copy"]);
        for row in rows {
            assert_eq!(row.created_ms, capture_ms);
            assert_eq!(row.last_used_ms, capture_ms);
            let (stored, payloads) = store.get_clip(row.id).unwrap().unwrap();
            assert_eq!(stored.preview, row.preview);
            assert_eq!(
                payloads,
                [("text/plain".to_string(), row.preview.as_bytes().to_vec())]
            );
        }
    }

    #[test]
    fn legacy_capture_id_remains_readable_after_reopen() {
        let (dir, state) = fresh_state("legacy-capture-id");
        let id = uuid::Uuid::parse_str("01900000-0000-7000-8000-000000000001").unwrap();
        let payloads = vec![("text/plain".to_string(), b"legacy copy".to_vec())];
        let clip = serde_json::from_value(serde_json::json!({
            "id": id,
            "created_ms": 1234,
            "source_os": "windows",
            "preview": "legacy copy",
            "search_text": "legacy copy",
            "formats": ["text/plain"],
            "rev": {"wall_ms": 1234, "dev": "test"},
            "last_used_ms": 5678,
        }))
        .unwrap();
        state
            .with_store(|store| {
                store.insert_clip(&clip, &payloads).unwrap();
                Ok(())
            })
            .unwrap();
        drop(state);
        let reopened = clipmonger_core::Store::open(&dir).unwrap();
        let (stored, stored_payloads) = reopened.get_clip(id).unwrap().unwrap();
        assert_eq!(stored.id, id);
        assert_eq!(stored.created_ms, 1234);
        assert_eq!(stored.last_used_ms, 5678);
        assert_eq!(stored_payloads, payloads);
        assert_eq!(reopened.list_history(10, 0, false).unwrap()[0].id, id);
        drop(reopened);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn uri_capture_preserves_plain_text_and_labels_file_only() {
        let (dir, state) = fresh_state("uri-capture");
        let guard = state.store.read().unwrap();
        let store = guard.as_ref().unwrap();
        let uri = (
            "text/uri-list".to_string(),
            b"file:///tmp/caf%C3%A9.txt".to_vec(),
        );
        let (result, error) =
            super::store_payloads(store, "test", false, std::slice::from_ref(&uri), 1);
        assert!(matches!(result, super::StoreDecision::Stored(_)));
        assert!(error.is_none());
        assert_eq!(
            store.list_history(10, 0, false).unwrap()[0].preview,
            "café.txt"
        );
        let (result, error) = super::store_payloads(
            store,
            "test",
            false,
            &[("text/plain".into(), b"plain".to_vec()), uri],
            2,
        );
        assert!(matches!(result, super::StoreDecision::Stored(_)));
        assert!(error.is_none());
        let rows = store.list_history(10, 0, false).unwrap();
        assert!(rows
            .iter()
            .any(|row| row.preview == "plain" && row.search_text == "plain"));
        drop(guard);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn put_blob(state: &DaemonState, clip: &str) -> Result<Value, super::IpcError> {
        state.handle(
            "blob.put",
            &serde_json::json!({"clip":clip,"mime":"text/plain","seq":0,"eof":true,"data_b64":"eA=="}),
        )
    }

    #[test]
    fn poisoned_upload_lock_still_takes_and_releases_uploads() {
        let (_dir, state) = fresh_state("poisoned-uploads");
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    let _guard = state.blob_buf.lock().unwrap();
                    panic!("poison the upload lock");
                })
                .join();
        });
        assert!(state.blob_buf.is_poisoned());
        put_blob(&state, "upload").unwrap();
        state
            .handle(
                "history.add",
                &serde_json::json!({"upload":"upload","mime":"text/plain","bytes":1}),
            )
            .unwrap();
        // A retried report answered from the cache releases its new blobs.
        let report = serde_json::json!({"report_key":"shell:poison","event":{"clip":"retry","sensitive":true}});
        state.handle("capture.report", &report).unwrap();
        put_blob(&state, "retry").unwrap();
        state.handle("capture.report", &report).unwrap();
        assert!(state
            .blob_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty());
    }

    #[test]
    fn abandoned_uploads_expire_without_another_upload() {
        let (_dir, state) = fresh_state("expired-uploads");
        put_blob(&state, "abandoned").unwrap();
        let put_ms = state
            .blob_buf
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .updated_ms;
        state.expire_uploads(put_ms + 60_000);
        assert_eq!(state.blob_buf.lock().unwrap().len(), 1);
        state.expire_uploads(put_ms + 60_001);
        assert!(state.blob_buf.lock().unwrap().is_empty());
    }

    #[test]
    fn compact_maintenance_prepares_replaced_store_and_joins() {
        let (dir, state) = fresh_state("compact-maintenance");
        let state = std::sync::Arc::new(state);
        let worker = super::CompactMaintenance::start(&state);
        let wait_for_index = |state: &DaemonState| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                let guard = state.store.read().unwrap();
                if let Ok(token) = guard.as_ref().unwrap().begin_compact_scan(1, "") {
                    guard
                        .as_ref()
                        .unwrap()
                        .cancel_compact_scan(1, token)
                        .unwrap();
                    break;
                }
                drop(guard);
                assert!(
                    std::time::Instant::now() < deadline,
                    "maintenance did not prepare index"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        wait_for_index(&state);
        let replacement_dir = dir.join("replacement");
        let replacement = clipmonger_core::Store::open(&replacement_dir).unwrap();
        let (decision, failure) = super::store_payloads(
            &replacement,
            "test",
            false,
            &[("text/uri-list".into(), b"file:///restored.txt".to_vec())],
            3,
        );
        assert!(matches!(decision, super::StoreDecision::Stored(_)));
        assert!(failure.is_none());
        let connection =
            rusqlite::Connection::open(replacement_dir.join("clipstore.sqlite3")).unwrap();
        connection.execute("DELETE FROM uri_search", []).unwrap();
        drop(connection);
        *state.store.write().unwrap() = Some(replacement);
        wait_for_index(&state);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            let connection =
                rusqlite::Connection::open(replacement_dir.join("clipstore.sqlite3")).unwrap();
            let count: i64 = connection
                .query_row(
                    "SELECT count(*) FROM uri_search WHERE names='restored.txt'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            if count == 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "replacement was not indexed"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(worker);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One end-to-end recovery script checks all status readers.
    fn capture_recovery_updates_actual_status_and_caps_readers() {
        use clipmonger_platform::traits::ClipboardMonitor;
        use clipmonger_platform::types::{
            Affinity, BackendCaps, CaptureEvent, CaptureOrigin, Error, Level, PasteCaps,
            PasteStrategy, SubscribeKind,
        };
        use std::collections::VecDeque;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        struct Monitor {
            subscribe_fails: bool,
            subscribed: bool,
            polls: VecDeque<clipmonger_platform::types::Result<Vec<CaptureEvent>>>,
        }
        impl ClipboardMonitor for Monitor {
            const AFFINITY: Affinity = Affinity::Worker;
            fn subscribe(
                &mut self,
                kinds: &[SubscribeKind],
            ) -> clipmonger_platform::types::Result<()> {
                assert_eq!(kinds, &[SubscribeKind::Clipboard]);
                if self.subscribe_fails {
                    return Err(Error::Unavailable("subscribe refused".into()));
                }
                self.subscribed = true;
                Ok(())
            }
            fn poll(
                &mut self,
                _: Duration,
            ) -> clipmonger_platform::types::Result<Vec<CaptureEvent>> {
                assert!(self.subscribed, "failed subscription entered capture owner");
                self.polls
                    .pop_front()
                    .expect("finite poll script exhausted")
            }
        }
        for backend in ["windows", "x11", "wayland"] {
            let (_dir, state) = fresh_state(&format!("capture-status-{backend}"));
            let base = BackendCaps {
                monitor: Level::Unavailable,
                transfer: Level::Degraded,
                hotkey: Level::Full,
                paste: PasteCaps {
                    level: Level::Degraded,
                    strategy: PasteStrategy::ElevatedRoute,
                    reason: "helper policy".into(),
                },
                tray: Level::Unavailable,
                autostart: false,
                primary_selection: true,
                notes: vec![
                    "privacy policy retained".into(),
                    "helper policy retained".into(),
                ],
            };
            state.register_backend(backend, base);
            state.register_backend(
                "unrelated",
                BackendCaps {
                    monitor: Level::Unavailable,
                    transfer: Level::Unavailable,
                    hotkey: Level::Unavailable,
                    paste: PasteCaps {
                        level: Level::Unavailable,
                        strategy: PasteStrategy::Unavailable,
                        reason: "other session".into(),
                    },
                    tray: Level::Unavailable,
                    autostart: false,
                    primary_selection: false,
                    notes: Vec::new(),
                },
            );
            let before = state.caps_snapshot();
            let check = |level: &str| {
                let status = state.handle("status", &serde_json::json!({})).unwrap();
                let caps = state.handle("caps.get", &serde_json::json!({})).unwrap();
                assert_eq!(status["caps"], caps);
                assert_eq!(
                    state
                        .handle("caps.refresh", &serde_json::json!({}))
                        .unwrap(),
                    caps
                );
                assert_eq!(caps["backends"][backend]["monitor"]["level"], level);
                for key in ["paste", "autostart", "primary_selection"] {
                    assert_eq!(
                        caps["backends"][backend][key], before["backends"][backend][key],
                        "{backend} changed unrelated {key}"
                    );
                }
                for key in ["transfer", "tray"] {
                    assert_eq!(
                        caps["backends"][backend][key]["level"],
                        before["backends"][backend][key]["level"]
                    );
                }
                assert_eq!(
                    caps["backends"]["unrelated"],
                    before["backends"]["unrelated"]
                );
                let notes = caps["backends"][backend]["notes"].as_array().unwrap();
                assert!(notes.contains(&Value::from("privacy policy retained")));
                assert!(notes.contains(&Value::from("helper policy retained")));
            };
            let stop = AtomicBool::new(false);
            let mut attempts = 0;
            let mut captures = 0;
            crate::capture::run_backend(
                None,
                Duration::ZERO,
                &stop,
                &state,
                backend,
                || {
                    attempts += 1;
                    check("degraded");
                    if attempts == 1 {
                        return Err(Error::Unavailable("factory unavailable".into()));
                    }
                    if attempts == 5 {
                        assert_eq!(
                            state.caps_snapshot()["backends"][backend]["hotkey"]["level"],
                            "degraded"
                        );
                        stop.store(true, Ordering::Relaxed);
                        return Err(Error::Unavailable("still unavailable at shutdown".into()));
                    }
                    crate::capture::subscribed(
                        || {
                            Ok(Monitor {
                                subscribe_fails: attempts == 2,
                                subscribed: false,
                                polls: VecDeque::from([
                                    Ok(vec![CaptureEvent {
                                        ignored_app: false,
                                        source_apps: Vec::new(),
                                        native_sequence: None,
                                        initial: false,
                                        selection_indicator: None,
                                        offers: Vec::new(),
                                        origin: CaptureOrigin::Clipboard,
                                        sensitive: true,
                                    }]),
                                    Err(Error::Unavailable("worker exited after delivery".into())),
                                ]),
                            })
                        },
                        &[SubscribeKind::Clipboard],
                    )
                },
                |events| {
                    assert_eq!(events.len(), 1);
                    assert!(events[0].sensitive);
                    captures += 1;
                    check("full");
                    if captures > 1 {
                        assert_eq!(
                            state.caps_snapshot()["backends"][backend]["hotkey"]["level"],
                            "degraded",
                            "monitor recovery overwrote hotkey state"
                        );
                    }
                    state.set_hotkey_status(
                        backend,
                        &crate::popup::ChordStatus::Refused("held elsewhere".into()),
                    );
                },
                |_| {},
            );
            assert_eq!(attempts, 5);
            assert_eq!(captures, 2);
            check("degraded");
            assert_eq!(
                state.caps_snapshot()["backends"][backend]["hotkey"]["level"],
                "degraded"
            );
        }
    }

    #[test]
    fn hotkey_recovery_publishes_status_without_restoring_monitor_or_paste() {
        use clipmonger_platform::fakes::FakeHotkeys;
        use clipmonger_platform::types::{
            BackendCaps, Error, HotkeyId, Level, PasteCaps, PasteStrategy,
        };
        use std::sync::atomic::{AtomicBool, Ordering};
        for backend in ["windows", "x11"] {
            let (_dir, state) = fresh_state(&format!("hotkey-status-{backend}"));
            state.register_backend(
                backend,
                BackendCaps {
                    monitor: Level::Full,
                    transfer: Level::Degraded,
                    hotkey: Level::Full,
                    paste: PasteCaps {
                        level: Level::Degraded,
                        strategy: PasteStrategy::ElevatedRoute,
                        reason: "helper routing retained".into(),
                    },
                    tray: Level::Unavailable,
                    autostart: false,
                    primary_selection: true,
                    notes: vec!["privacy retained".into()],
                },
            );
            state.set_monitor_available(backend, false);
            let before = state.caps_snapshot();
            let stop = AtomicBool::new(false);
            let mut attempts = 0;
            let mut levels = Vec::new();
            crate::popup::run_hotkeys(
                None,
                &stop,
                || {
                    attempts += 1;
                    if attempts == 1 {
                        return Err(Error::Unavailable("initial manager unavailable".into()));
                    }
                    Ok(FakeHotkeys::new(vec![vec![HotkeyId(1)]]))
                },
                || "ctrl+alt+h".to_string(),
                || {},
                |status| {
                    state.set_hotkey_status(backend, &status);
                    let actual =
                        state.handle("status", &serde_json::json!({})).unwrap()["caps"].clone();
                    assert_eq!(
                        actual,
                        state.handle("caps.get", &serde_json::json!({})).unwrap()
                    );
                    for key in ["paste", "autostart", "primary_selection"] {
                        assert_eq!(
                            actual["backends"][backend][key],
                            before["backends"][backend][key]
                        );
                    }
                    for key in ["monitor", "transfer", "tray"] {
                        assert_eq!(
                            actual["backends"][backend][key]["level"],
                            before["backends"][backend][key]["level"]
                        );
                    }
                    levels.push(actual["backends"][backend]["hotkey"]["level"].clone());
                },
                || {
                    assert_eq!(
                        state.caps_snapshot()["backends"][backend]["hotkey"]["level"],
                        "full"
                    );
                    stop.store(true, Ordering::Relaxed);
                },
                |_| {},
                None,
                |_, _, _| {},
            );
            assert_eq!(levels, [Value::from("degraded"), Value::from("full")]);
            assert_eq!(attempts, 2);
        }
    }

    fn history_texts(state: &DaemonState) -> Vec<String> {
        let list = state
            .handle("history.list", &serde_json::json!({}))
            .expect("history.list");
        list.get("clips")
            .and_then(Value::as_array)
            .map(|clips| {
                clips
                    .iter()
                    .map(|clip| {
                        clip.get("search_text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn drop_blank_browser_copy_reports_blank() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        let (dir, state) = fresh_state("drop-blank-browser");
        let payloads = [
            ("text/plain".to_string(), b" ".to_vec()),
            (
                "text/html".to_string(),
                b"<meta charset=\"utf-8\"><span> </span>".to_vec(),
            ),
        ];
        let transfer = FakeTransfer::new(
            payloads.iter().map(|(mime, _)| mime.clone()).collect(),
            payloads.iter().cloned().collect(),
            None,
        );
        let event = CaptureEvent {
            ignored_app: false,
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: payloads
                .iter()
                .map(|(mime, _)| FormatOffer {
                    mime: mime.clone(),
                    bytes_hint: None,
                })
                .collect(),
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
        };
        assert!(!state
            .capture_event("x11", &event, &transfer, |_| {})
            .unwrap());
        assert_eq!(history_texts(&state), Vec::<String>::new());
        assert_eq!(
            state.handle("status", &serde_json::json!({})).unwrap()["last_skip"]["reason"],
            "blank"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn drop_blank_shared_ingest_policy() {
        for (index, text) in ["   ", "\t\n", "\u{a0}", "", "\u{200b}", "\u{feff}"]
            .iter()
            .enumerate()
        {
            let (dir, state) = fresh_state(&format!("drop-blank-{index}"));
            let payloads = [("text/plain".to_string(), text.as_bytes().to_vec())];
            assert!(!state.ingest_capture("test", false, &payloads), "{text:?}");
            assert_eq!(history_texts(&state), Vec::<String>::new());
            assert_eq!(
                state.handle("status", &serde_json::json!({})).unwrap()["last_skip"]["reason"],
                "blank"
            );
            drop(state);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn drop_blank_preserves_nonblank_mixed_and_disabled_copies() {
        for (index, (text, extra, enabled)) in [
            (" x ", None, true),
            (
                " ",
                Some(("image/png", b"\x89PNG\r\n\x1a\nimage".as_slice())),
                true,
            ),
            (
                " ",
                Some(("text/uri-list", b"file:///tmp/a".as_slice())),
                true,
            ),
            ("", None, false),
            ("   ", None, false),
        ]
        .iter()
        .enumerate()
        {
            let (dir, state) = fresh_state(&format!("drop-blank-keep-{index}"));
            super::apply_config_key(
                &mut state.config.lock().unwrap(),
                "monitor.drop_blank",
                &serde_json::json!(enabled),
            )
            .unwrap();
            let mut payloads = vec![("text/plain".to_string(), text.as_bytes().to_vec())];
            if let Some((mime, bytes)) = extra {
                payloads.push(((*mime).to_string(), bytes.to_vec()));
            }
            assert!(state.ingest_capture("test", false, &payloads));
            assert_eq!(history_texts(&state), [*text]);
            let guard = state.store.read().unwrap();
            let store = guard.as_ref().unwrap();
            let clip = &store.list_history(1, 0, false).unwrap()[0];
            let mut stored = store.get_clip(clip.id).unwrap().unwrap().1;
            stored.sort();
            payloads.sort();
            assert_eq!(stored, payloads);
            drop(guard);
            drop(state);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn drop_blank_monitor_paths() {
        use clipmonger_platform::fakes::FakeTransfer;
        use clipmonger_platform::types::{CaptureEvent, CaptureOrigin, FormatOffer};
        for (origin, min_len) in [
            ("windows", 0),
            ("windows", 100),
            ("x11", 0),
            ("wayland", 0),
            ("macos", 0),
        ] {
            let (dir, state) = fresh_state(&format!("drop-blank-monitor-{origin}-{min_len}"));
            state.config.lock().unwrap().monitor.min_len = min_len;
            let mime = "text/plain".to_string();
            let transfer = FakeTransfer::new(
                vec![mime.clone()],
                [(mime.clone(), b" \t\n".to_vec())].into_iter().collect(),
                None,
            );
            let event = CaptureEvent {
                ignored_app: false,
                source_apps: Vec::new(),
                native_sequence: None,
                initial: false,
                selection_indicator: None,
                offers: vec![FormatOffer {
                    mime,
                    bytes_hint: None,
                }],
                origin: CaptureOrigin::Clipboard,
                sensitive: false,
            };
            assert!(!state
                .capture_event(origin, &event, &transfer, |_| {})
                .unwrap());
            assert_eq!(history_texts(&state), Vec::<String>::new());
            assert_eq!(
                state.handle("status", &serde_json::json!({})).unwrap()["last_skip"]["reason"],
                "blank"
            );
            drop(state);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn drop_blank_gnome_report_and_config_type() {
        let (dir, state) = fresh_state("drop-blank-report");
        let report =
            serde_json::json!({"event": {"sensitive": false}, "payloads": {"text/plain": "ICA="}});
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            false
        );
        assert_eq!(history_texts(&state), Vec::<String>::new());
        assert_eq!(
            state.handle("status", &serde_json::json!({})).unwrap()["last_skip"]["reason"],
            "blank"
        );
        let mut cfg = state.config.lock().unwrap();
        assert!(super::apply_config_key(
            &mut cfg,
            "monitor.drop_blank",
            &serde_json::json!("false")
        )
        .is_err());
        super::apply_config_key(&mut cfg, "monitor.drop_blank", &serde_json::json!(false)).unwrap();
        drop(cfg);
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            true
        );
        assert_eq!(history_texts(&state), ["  "]);
        assert!(state.handle("status", &serde_json::json!({})).unwrap()["last_skip"].is_null());
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn language_settings_take_only_language_tags() {
        let set = |key: &str, value: Value| {
            super::apply_config_key(&mut clipmonger_core::Config::default(), key, &value)
        };
        for (key, value) in [
            ("ui.locale", serde_json::json!("system")),
            ("ui.locale", serde_json::json!("sk")),
            ("ui.fallback_locale", serde_json::json!("de-AT")),
            ("ui", serde_json::json!({"locale": "sk", "other": 1})),
        ] {
            assert_eq!(set(key, value.clone()), Ok(()), "{key} = {value}");
        }
        for (key, value) in [
            ("ui.locale", serde_json::json!(5)),
            ("ui.locale", serde_json::json!("not a tag")),
            ("ui.fallback_locale", serde_json::json!("system")),
            ("ui.fallback_locale", serde_json::json!(5)),
            ("ui", serde_json::json!({"locale": 5})),
            ("ui", serde_json::json!({"fallback_locale": "a b"})),
        ] {
            assert!(set(key, value.clone()).is_err(), "{key} = {value}");
        }
    }

    fn keyed_report(key: Option<&str>, text: &[u8]) -> Value {
        let mut report = serde_json::json!({
            "event": {"sensitive": false, "initial": false},
            "payloads": {"text/plain": super::encode_thumbnail_png(text)}
        });
        if let Some(key) = key {
            report["report_key"] = key.into();
        }
        report
    }

    #[test]
    fn t24_initial_report_honours_ignore_next_and_reconnect_is_a_noop() {
        let (_dir, state) = fresh_state("t24-initial-skip");
        let known = keyed_report(None, b"already stored");
        assert_eq!(
            state.handle("capture.report", &known).unwrap()["accepted"],
            true
        );
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        let mut initial = known.clone();
        initial["event"]["initial"] = true.into();
        assert_eq!(
            state.handle("capture.report", &initial).unwrap()["accepted"],
            false
        );
        assert!(state.skip_next_armed());
        let mut new = keyed_report(None, b"new skipped clipboard");
        new["event"]["initial"] = true.into();
        assert_eq!(
            state.handle("capture.report", &new).unwrap()["accepted"],
            false
        );
        assert!(!state.skip_next_armed());
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        assert_eq!(
            state.handle("capture.report", &new).unwrap()["accepted"],
            false
        );
        assert!(state.skip_next_armed());
        assert_eq!(history_texts(&state), ["already stored"]);
    }

    #[test]
    fn round2_capture_report_skip_memory_never_writes_to_profile() {
        fn files(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
            let mut found = std::collections::BTreeMap::new();
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    found.extend(files(&path));
                } else {
                    found.insert(path.clone(), std::fs::read(path).unwrap());
                }
            }
            found
        }
        let (dir, state) = fresh_state("round2-skip-memory");
        state.set_profile_dir(&dir);
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        let before = files(&dir);
        assert!(
            !before.is_empty(),
            "the real store must be under this profile"
        );
        let mut report = keyed_report(None, b"skipped only in memory");
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            false
        );
        assert!(!state.skip_next_armed());
        assert!(
            files(&dir) == before,
            "skip identities must write no profile files"
        );
        report["event"]["initial"] = true.into();
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            false
        );
        assert_eq!(history_texts(&state), Vec::<String>::new());
        assert!(
            files(&dir) == before,
            "reconnect must write no skip identities"
        );
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn round1_initial_skipped_report_is_forgotten_after_daemon_restart() {
        let (dir, state) = fresh_state("t24-skip-restart");
        state.set_profile_dir(&dir);
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        let mut report = keyed_report(None, b"skipped before restart");
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            false
        );
        drop(state);
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).unwrap());
        state.set_profile_dir(&dir);
        report["event"]["initial"] = true.into();
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            true
        );
        assert_eq!(history_texts(&state), ["skipped before restart"]);
    }

    #[test]
    fn capture_report_key_skip_next_is_idempotent() {
        let (_dir, state) = fresh_state("report-key-skip");
        let report = keyed_report(Some("shell:1"), b"skipped copy");
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        let reply = state.handle("capture.report", &report).unwrap();
        assert_eq!(reply["accepted"], false);
        assert_eq!(state.handle("capture.report", &report).unwrap(), reply);
        assert_eq!(history_texts(&state), Vec::<String>::new());
        assert!(!state.skip_next_armed());
        let next = keyed_report(Some("shell:2"), b"later copy");
        assert_eq!(
            state.handle("capture.report", &next).unwrap()["accepted"],
            true
        );
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        assert_eq!(state.handle("capture.report", &report).unwrap(), reply);
        assert!(
            state.skip_next_armed(),
            "a retry cannot consume a newly armed skip"
        );
        assert_eq!(history_texts(&state), ["later copy"]);
    }

    #[test]
    fn capture_report_key_bumps_existing_content_once() {
        let (_dir, state) = fresh_state("report-key-bump");
        for text in [b"first".as_slice(), b"second"] {
            assert_eq!(
                state
                    .handle("capture.report", &keyed_report(None, text))
                    .unwrap()["accepted"],
                true
            );
        }
        // Expire the native merge window without sleeping: retries must still
        // be idempotent after unrelated copies and the normal dedupe window.
        #[cfg(linux_wayland)]
        {
            *state.merger.lock().unwrap() = clipmonger_backend_wayland::merge::Merger::new(2000);
        }
        let report = keyed_report(Some("shell:bump"), b"first");
        let reply = state.handle("capture.report", &report).unwrap();
        assert_eq!(reply["accepted"], true);
        assert_eq!(history_texts(&state), ["first", "second"]);
        state
            .handle("capture.report", &keyed_report(None, b"third"))
            .unwrap();
        let before = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        #[cfg(linux_wayland)]
        {
            *state.merger.lock().unwrap() = clipmonger_backend_wayland::merge::Merger::new(2000);
        }
        assert_eq!(state.handle("capture.report", &report).unwrap(), reply);
        assert_eq!(
            state
                .handle("history.list", &serde_json::json!({}))
                .unwrap(),
            before
        );
        assert_eq!(history_texts(&state), ["third", "first", "second"]);
    }

    #[test]
    fn next_recency_is_strictly_increasing_unless_the_clock_went_back() {
        use super::next_recency;
        assert_eq!(next_recency(0, 5_000), 5_000);
        assert_eq!(next_recency(5_000, 5_000), 5_001, "tie");
        assert_eq!(next_recency(5_999, 5_000), 6_000, "slightly ahead");
        assert_eq!(next_recency(6_000, 5_000), 5_000, "clock set back");
        assert_eq!(next_recency(i64::MAX, 5_000), 5_000, "far future");
    }

    #[test]
    fn alternating_captures_keep_the_latest_first() {
        let (_dir, state) = fresh_state("alternating-recency");
        for round in 0..200 {
            let text = if round % 2 == 0 { "first" } else { "second" };
            // The merge window would swallow a recopy this soon.
            #[cfg(linux_wayland)]
            {
                *state.merger.lock().unwrap() =
                    clipmonger_backend_wayland::merge::Merger::new(2000);
            }
            assert!(state.ingest_capture("gnome", false, &[("text/plain".into(), text.into())]));
            assert_eq!(history_texts(&state)[0], text, "round {round}");
        }
    }

    #[test]
    fn back_to_back_bumps_keep_the_latest_first() {
        let (_dir, state) = fresh_state("back-to-back-bumps");
        for text in ["older", "newer"] {
            assert!(state.ingest_capture("gnome", false, &[("text/plain".into(), text.into())]));
        }
        let rows = state
            .store_read()
            .unwrap()
            .as_ref()
            .unwrap()
            .list_history(2, 0, false)
            .unwrap();
        let bump = |id| {
            state
                .copy_clip_with(clipmonger_platform::types::ClipRef(id), || Ok(Value::Null))
                .unwrap();
        };
        for round in 0..200 {
            bump(rows[0].id);
            bump(rows[1].id);
            assert_eq!(history_texts(&state)[0], "older", "round {round}");
        }
    }

    #[test]
    fn capture_report_key_private_marker_counts_once() {
        let (dir, state) = fresh_state("report-key-private");
        let report =
            serde_json::json!({"report_key": "shell:private", "event": {"sensitive": true}});
        let reply = state.handle("capture.report", &report).unwrap();
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        assert_eq!(state.handle("capture.report", &report).unwrap(), reply);
        assert!(state.skip_next_armed());
        let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
        let skips: String = db
            .query_row("SELECT v FROM meta WHERE k='privacy_skips'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(skips, "1");
    }

    #[test]
    fn capture_report_key_absent_keeps_legacy_behavior() {
        let (_dir, state) = fresh_state("report-key-legacy");
        let report = keyed_report(None, b"legacy copy");
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            false
        );
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            true
        );
        let mut initial = report.clone();
        initial["event"]["initial"] = true.into();
        assert_eq!(
            state.handle("capture.report", &initial).unwrap()["accepted"],
            false
        );
        assert_eq!(history_texts(&state), ["legacy copy"]);
    }

    #[test]
    fn capture_report_key_rejects_invalid_values_before_side_effects() {
        let (_dir, state) = fresh_state("report-key-invalid");
        for key in [
            Value::Null,
            true.into(),
            7.into(),
            serde_json::json!([]),
            serde_json::json!({}),
            "".into(),
            "x".repeat(129).into(),
        ] {
            let mut report = keyed_report(None, b"invalid key copy");
            report["report_key"] = key;
            state
                .handle("monitor.set", &serde_json::json!({"skip_next": true}))
                .unwrap();
            assert_eq!(
                state.handle("capture.report", &report).unwrap_err().code,
                "bad_params"
            );
            assert!(state.skip_next_armed());
            assert_eq!(history_texts(&state), Vec::<String>::new());
        }
        let mut valid = keyed_report(Some(&"x".repeat(128)), b"valid key copy");
        valid["event"]["initial"] = true.into();
        assert_eq!(
            state.handle("capture.report", &valid).unwrap()["accepted"],
            false
        );
    }

    #[test]
    fn capture_report_key_cache_is_bounded() {
        let (_dir, state) = fresh_state("report-key-bounded");
        let first = serde_json::json!({"report_key": "shell:0", "event": {"sensitive": true, "initial": true}});
        let reply = state.handle("capture.report", &first).unwrap();
        let mut changed = first.clone();
        changed["event"]["initial"] = "invalid".into();
        assert_eq!(state.handle("capture.report", &changed).unwrap(), reply);
        for index in 1..=128 {
            let mut report = first.clone();
            report["report_key"] = format!("shell:{index}").into();
            state.handle("capture.report", &report).unwrap();
        }
        assert_eq!(
            state.handle("capture.report", &changed).unwrap_err().code,
            "backend"
        );
    }

    #[test]
    fn capture_report_key_blob_retry_returns_reply_and_releases_uploads() {
        let (_dir, state) = fresh_state("report-key-blob");
        let mut report = keyed_report(Some("shell:blob"), b"");
        report["payloads"] = serde_json::json!({});
        report["event"]["offers"] =
            serde_json::json!([{"mime": "text/plain", "bytes_hint": 5, "blob": true}]);
        let mut first_reply = None;
        for clip in ["original-upload", "retry-upload"] {
            state.handle("blob.put", &serde_json::json!({
                "clip": clip, "mime": "text/plain", "seq": 0, "data_b64": "aGVsbG8=", "eof": true
            })).unwrap();
            report["event"]["clip"] = clip.into();
            let reply = state.handle("capture.report", &report).unwrap();
            assert_eq!(reply["accepted"], true);
            if let Some(first) = &first_reply {
                assert_eq!(&reply, first);
            } else {
                first_reply = Some(reply);
            }
            assert!(
                state.blob_buf.lock().unwrap().is_empty(),
                "unused retry uploads must be released"
            );
        }
        assert_eq!(history_texts(&state), ["hello"]);
        // A retry also succeeds if the upload vanished or was already claimed.
        assert_eq!(
            state.handle("capture.report", &report).unwrap(),
            first_reply.unwrap()
        );
    }

    #[test]
    fn capture_report_key_concurrent_connections_count_private_copy_once() {
        let (dir, state) = fresh_state("report-key-concurrent");
        let report =
            serde_json::json!({"report_key": "shell:concurrent", "event": {"sensitive": true}});
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let state = &state;
                let report = &report;
                scope.spawn(move || {
                    assert_eq!(
                        state.handle("capture.report", report).unwrap()["accepted"],
                        false
                    );
                });
            }
        });
        let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).unwrap();
        let skips: String = db
            .query_row("SELECT v FROM meta WHERE k='privacy_skips'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(skips, "1");
    }

    #[test]
    fn capture_report_key_recovers_poisoned_cache() {
        let (_dir, state) = fresh_state("report-key-poison");
        let report = keyed_report(Some("shell:before-panic"), b"already processed");
        let reply = state.handle("capture.report", &report).unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = state.capture_reports.lock().unwrap();
            panic!("capture handler panic");
        }));
        assert_eq!(state.handle("capture.report", &report).unwrap(), reply);
        assert_eq!(
            state
                .handle(
                    "capture.report",
                    &keyed_report(Some("shell:after-panic"), b"after panic")
                )
                .unwrap()["accepted"],
            true
        );
        assert_eq!(history_texts(&state), ["after panic", "already processed"]);
    }

    #[test]
    fn capture_report_key_retries_unavailable_store() {
        let (_dir, state) = fresh_state("report-key-unavailable");
        let report = keyed_report(Some("shell:retry-store"), b"retry after store recovers");
        let store = state.store.write().unwrap().take();
        assert_eq!(
            state.handle("capture.report", &report).unwrap_err().code,
            "unavailable"
        );
        assert!(state.capture_reports.lock().unwrap().is_empty());
        *state.store.write().unwrap() = store;
        // A lost-response retry follows the request timeout, beyond the native
        // merge window. Expire that window without sleeping in the test.
        #[cfg(linux_wayland)]
        {
            *state.merger.lock().unwrap() = clipmonger_backend_wayland::merge::Merger::new(2000);
        }
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            true
        );
        assert_eq!(history_texts(&state), ["retry after store recovers"]);
    }

    #[test]
    fn capture_report_key_does_not_cache_invalid_metadata_errors() {
        let (_dir, state) = fresh_state("report-key-errors");
        let mut report = keyed_report(Some("shell:backend-error"), b"invalid metadata");
        report["event"]["initial"] = "invalid".into();
        assert_eq!(
            state.handle("capture.report", &report).unwrap_err().code,
            "backend"
        );
        assert!(state.capture_reports.lock().unwrap().is_empty());
        report["event"]["initial"] = false.into();
        assert_eq!(
            state.handle("capture.report", &report).unwrap()["accepted"],
            true
        );
    }

    #[test]
    fn capture_report_stores_real_payload_not_replay() {
        let (_dir, state) = fresh_state("capture-real");
        let got = state
            .handle(
                "capture.report",
                &serde_json::json!({
                    "event": {"sensitive": false, "origin": "Clipboard"},
                    "payloads": {"text/plain": "aGVsbG8gZ25vbWU="}
                }),
            )
            .expect("capture.report");
        assert_eq!(got.get("accepted").and_then(Value::as_bool), Some(true));
        let texts = history_texts(&state);
        assert!(
            texts.iter().any(|t| t == "hello gnome"),
            "real payload must be stored, got {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("headless replay")),
            "no synthetic replay rows, got {texts:?}"
        );
        let sensitive = state
            .handle(
                "capture.report",
                &serde_json::json!({
                    "event": {"sensitive": true},
                    "payloads": {"text/plain": "aGVsbG8gZ25vbWU="}
                }),
            )
            .expect("sensitive capture.report");
        assert_eq!(
            sensitive.get("accepted").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(history_texts(&state).len(), 1, "sensitive stores nothing");
    }

    #[test]
    fn captured_png_compact_row_retains_capture_identity() {
        let (_dir, state) = fresh_state("compact-capture-hash");
        let capture = state
            .handle(
                "capture.report",
                &serde_json::json!({
                    "event": {"sensitive": false, "origin": "Clipboard"},
                    "payloads": {"image/png": "YQ=="}
                }),
            )
            .unwrap();
        assert_eq!(capture["accepted"], true);
        state
            .with_store(|store| {
                store
                    .prepare_compact_history_index(
                        std::time::Duration::from_secs(10),
                        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        let result = state
            .handle(
                "history.compact",
                &serde_json::json!({
                    "owner": 1, "generation": 1, "query": "", "cursor": null,
                    "byte_budget": 65536, "candidate_budget": 32, "row_budget": 50
                }),
            )
            .unwrap();
        assert_eq!(result["rows"].as_array().unwrap().len(), 1);
        assert_eq!(result["rows"][0]["kind"], "image");
        let expected =
            clipmonger_core::hash::content_hash(&[("image/png".to_string(), b"a".to_vec())]);
        assert_eq!(result["rows"][0]["thumbnail_hash"], expected.as_str());
    }

    #[test]
    fn compact_search_modes_validate_regex_before_opening_a_scan() {
        let (_dir, state) = fresh_state("compact-search-modes");
        let request = serde_json::json!({"owner": 1, "generation": 1, "query": "[", "search_mode": "regex", "byte_budget": 65536, "candidate_budget": 32, "row_budget": 50});
        // No compact index is prepared: a regex error must precede any store scan.
        let error = state.handle("history.compact", &request).unwrap_err();
        assert_eq!(error.code, "invalid_regex");
        assert!(error.message.contains("unclosed"));
        for (key, value) in [
            ("popup.search_mode", serde_json::json!("words")),
            ("popup.search_fuzzy_fallback", serde_json::json!(false)),
        ] {
            let mut config = clipmonger_core::Config::default();
            super::apply_config_key(&mut config, key, &value).unwrap();
            assert_eq!(
                serde_json::to_value(config)
                    .unwrap()
                    .pointer(&format!("/{}", key.replace('.', "/"))),
                Some(&value)
            );
        }
        assert!(super::apply_config_key(
            &mut clipmonger_core::Config::default(),
            "popup.search_mode",
            &serde_json::json!("invalid")
        )
        .is_err());
    }

    #[test]
    fn pinned_first_compact_scan_reports_the_unpinned_total() {
        let (_dir, state) = fresh_state("compact-pinned-first");
        let text = |t: &str| {
            vec![(
                "text/plain;charset=utf-8".to_string(),
                t.as_bytes().to_vec(),
            )]
        };
        for t in ["one", "two", "three"] {
            assert!(state
                .ingest_capture_checked("x11", false, &text(t))
                .unwrap());
        }
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        // history.list is newest first: pin the oldest ("one").
        let oldest = listed["clips"][2]["id"].as_str().unwrap().to_string();
        state
            .handle(
                "history.pin",
                &serde_json::json!({"clip": oldest, "pinned": true}),
            )
            .unwrap();
        state
            .with_store(|store| {
                store
                    .prepare_compact_history_index(
                        std::time::Duration::from_secs(10),
                        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        let result = state
            .handle(
                "history.compact",
                &serde_json::json!({
                    "owner": 1, "generation": 1, "query": "", "cursor": null,
                    "byte_budget": 65536, "candidate_budget": 32, "row_budget": 50,
                    "pinned_first": true
                }),
            )
            .unwrap();
        assert_eq!(result["unpinned_total"], 2);
        let previews: Vec<&str> = result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["preview"].as_str().unwrap())
            .collect();
        assert_eq!(previews, ["one", "three", "two"]);
        assert_eq!(result["rows"][0]["pinned"], true);
    }

    #[test]
    fn a_blob_and_the_inline_payloads_of_one_report_are_one_row() {
        let (_dir, state) = fresh_state("blob-join");
        let clip = "01900000-0000-7000-8000-0000000000aa";
        let png = b"\x89PNG\r\n\x1a\nimage-bytes".to_vec();
        state
            .handle(
                "blob.put",
                &serde_json::json!({"clip": clip, "mime": "image/png", "seq": 0,
                                    "data_b64": "iVBORw0KGgppbWFnZS1ieXRlcw==", "eof": true}),
            )
            .expect("blob");
        assert_eq!(
            state
                .handle("history.list", &serde_json::json!({}))
                .unwrap()["clips"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let html = "<img src=x>";
        state
            .handle(
                "capture.report",
                &serde_json::json!({
                    "event": {"clip": clip, "origin": "Clipboard", "source_app": null,
                              "sensitive": false, "truncated": [],
                              "offers": [{"mime": "image/png", "bytes_hint": png.len(), "blob": true},
                                         {"mime": "text/html", "bytes_hint": html.len(),
                                          "inline_b64": "PGltZyBzcmM9eD4="}]},
                    "payloads": {"text/html": "PGltZyBzcmM9eD4="}
                }),
            )
            .expect("report");
        let clips = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap()["clips"]
            .clone();
        let clips = clips.as_array().unwrap();
        assert_eq!(clips.len(), 1, "one row for the copy: {clips:?}");
        let formats: Vec<String> = serde_json::from_value(clips[0]["formats"].clone()).unwrap();
        assert_eq!(formats, ["image/png", "text/html"]);
    }

    #[test]
    fn gnome_report_inline_array_and_legacy_object_keep_offer_order() {
        for array in [true, false] {
            let (_dir, state) = fresh_state(&format!("gnome-inline-{array}"));
            let payloads = if array {
                serde_json::json!([
                    {"mime": "text/plain", "inline_b64": "aGk="},
                    {"mime": "text/html", "inline_b64": "PGI+aGk8L2I+"}
                ])
            } else {
                serde_json::json!({"text/html": "PGI+aGk8L2I+", "text/plain": "aGk="})
            };
            let reply = state.handle_capture(&serde_json::json!({
                "report_key": "inline-copy",
                "event": {"clip": "01900000-0000-7000-8000-0000000000ab",
                    "origin": "Clipboard", "source_app": null, "sensitive": false, "initial": false,
                    "offers": [{"mime": "text/plain", "bytes_hint": 2},
                               {"mime": "text/html", "bytes_hint": 9}], "truncated": []},
                "payloads": payloads
            })).expect("valid report shape");
            assert_eq!(reply, serde_json::json!({"accepted": true}));
            let clips = state
                .handle("history.list", &serde_json::json!({}))
                .unwrap();
            assert_eq!(clips["clips"].as_array().unwrap().len(), 1);
            assert_eq!(
                clips["clips"][0]["formats"],
                serde_json::json!(["text/plain", "text/html"])
            );
            assert_eq!(history_texts(&state), ["hi"]);
        }
    }

    #[test]
    fn gnome_report_inline_array_and_large_blob_keep_offer_order() {
        let (_dir, state) = fresh_state("gnome-array-blob");
        let clip = "01900000-0000-7000-8000-0000000000ac";
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.resize(262_145, 0);
        for (seq, bytes) in png.chunks(262_144).enumerate() {
            state
                .handle(
                    "blob.put",
                    &serde_json::json!({
                        "clip": clip, "mime": "image/png", "seq": seq,
                        "data_b64": super::encode_thumbnail_png(bytes), "eof": seq == 1
                    }),
                )
                .expect("extension-sized blob chunk");
        }
        let reply = state
            .handle_capture(&serde_json::json!({
                "report_key": "mixed-copy",
                "event": {"clip": clip, "origin": "Clipboard", "source_app": null,
                    "sensitive": false, "initial": false,
                    "offers": [{"mime": "image/png", "bytes_hint": png.len(), "blob": true},
                               {"mime": "text/plain", "bytes_hint": 2},
                               {"mime": "text/html", "bytes_hint": 9}], "truncated": []},
                "payloads": [{"mime": "text/plain", "inline_b64": "aGk="},
                             {"mime": "text/html", "inline_b64": "PGI+aGk8L2I+"}]
            }))
            .expect("valid mixed array report");
        assert_eq!(reply, serde_json::json!({"accepted": true}));
        let clips = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        assert_eq!(clips["clips"].as_array().unwrap().len(), 1);
        assert_eq!(
            clips["clips"][0]["formats"],
            serde_json::json!(["image/png", "text/plain", "text/html"])
        );
        assert!(state.blob_buf.lock().unwrap().is_empty());
    }

    #[test]
    fn gnome_report_empty_inline_array_accepts_metadata_without_storing_a_row() {
        let (_dir, state) = fresh_state("gnome-array-empty");
        let reply = state
            .handle_capture(&serde_json::json!({
                "report_key": "empty-copy",
                "event": {"clip": "01900000-0000-7000-8000-0000000000ad",
                    "origin": "Clipboard", "source_app": null, "sensitive": false, "initial": false,
                    "offers": [{"mime": "text/plain", "bytes_hint": null}], "truncated": []},
                "payloads": []
            }))
            .expect("empty array is valid metadata");
        assert_eq!(reply, serde_json::json!({"accepted": false}));
        let clips = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        assert_eq!(clips["clips"], serde_json::json!([]));
    }

    #[test]
    fn blob_put_assembles_and_verifies_sha() {
        let (_dir, state) = fresh_state("blob-asm");
        let clip = "01900000-0000-7000-8000-000000000001";
        state
            .handle(
                "blob.put",
                &serde_json::json!({"clip": clip, "mime": "text/plain", "seq": 0, "data_b64": "aGVsbG8=", "eof": false}),
            )
            .expect("chunk 0");
        assert!(history_texts(&state).is_empty(), "no ingest before eof");
        state
            .handle(
                "blob.put",
                &serde_json::json!({"clip": clip, "mime": "text/plain", "seq": 1, "data_b64": "IGJsb2I=", "eof": true, "sha256": "e997afd18e5f6be004fc193aed2c90291e68ab2c7599a62538c935b7fca6ab0f"}),
            )
            .expect("chunk 1");
        assert!(
            history_texts(&state).is_empty(),
            "a finished blob waits for its capture.report"
        );
        state
            .handle(
                "capture.report",
                &serde_json::json!({
                    "event": {"clip": clip, "origin": "Clipboard", "source_app": null,
                              "sensitive": false, "truncated": [],
                              "offers": [{"mime": "text/plain", "bytes_hint": 10, "blob": true}]},
                    "payloads": {}
                }),
            )
            .expect("report");
        assert!(
            history_texts(&state).iter().any(|t| t == "hello blob"),
            "assembled payload must be ingested with its report"
        );
        // Bad seq and bad hash are backend errors, not silent ok.
        let bad_seq = state.handle(
            "blob.put",
            &serde_json::json!({"clip": clip, "mime": "text/plain", "seq": 5, "data_b64": "aGk=", "eof": true}),
        );
        assert_eq!(
            bad_seq.expect_err("bad seq").code,
            "backend",
            "non-contiguous seq must fail"
        );
        let bad_hash = state.handle(
            "blob.put",
            &serde_json::json!({"clip": clip, "mime": "text/plain", "seq": 0, "data_b64": "aGk=", "eof": true, "sha256": "00"}),
        );
        assert_eq!(bad_hash.expect_err("bad hash").code, "backend");
    }

    #[test]
    fn copies_matching_an_ignore_pattern_are_not_stored() {
        let (dir, state) = fresh_state("ignore-patterns");
        state.set_profile_dir(&dir);
        let set = |value: serde_json::Value| {
            state.handle(
                "config.set",
                &serde_json::json!({"key": "privacy.ignore_patterns", "value": value}),
            )
        };
        let refused = set(serde_json::json!(["ok", "(bad"])).expect_err("invalid pattern");
        assert_eq!(refused.code, "backend");
        assert!(refused.message.contains("pattern 2"), "{}", refused.message);
        set(serde_json::json!([r"^\d{6}$"])).expect("valid pattern");
        let text = |t: &[u8]| vec![("text/plain;charset=utf-8".to_string(), t.to_vec())];
        assert!(!state
            .ingest_capture_checked("x11", false, &text(b"123456"))
            .unwrap());
        let status = state.handle("status", &serde_json::json!({})).unwrap();
        assert_eq!(status["last_skip"]["reason"], "pattern");
        assert!(status["last_skip"]["at_ms"].as_i64().unwrap() > 0);
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"call 123456"))
            .unwrap());
        assert_eq!(history_texts(&state), vec!["call 123456".to_string()]);
        let status = state.handle("status", &serde_json::json!({})).unwrap();
        assert!(
            status["last_skip"].is_null(),
            "a stored copy clears the note"
        );
        let skips: String = rusqlite::Connection::open(dir.join("clipstore.sqlite3"))
            .unwrap()
            .query_row("SELECT v FROM meta WHERE k='privacy_skips'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(skips, "1", "counted as a privacy skip");
        set(serde_json::json!([])).expect("clear patterns");
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"654321"))
            .unwrap());
    }

    #[test]
    fn plain_paste_hotkey_binds_with_permanents_and_pastes_the_newest_text() {
        let (dir, state) = fresh_state("plain-paste");
        state.set_profile_dir(&dir);
        assert!(
            state.permanent_hotkeys().unwrap().is_empty(),
            "off by default: nothing bound"
        );
        state
            .handle(
                "config.set",
                &serde_json::json!({"key": "popup.plain_paste_hotkey", "value": "ctrl+alt+v"}),
            )
            .expect("set chord");
        assert_eq!(
            state.permanent_hotkeys().unwrap(),
            vec![(crate::PLAIN_PASTE_ID, "ctrl+alt+v".to_string())]
        );
        let listed = state
            .handle("permanent.list", &serde_json::json!({}))
            .unwrap();
        assert_eq!(listed["extra_hotkeys"][0]["hotkey"], "ctrl+alt+v");
        assert_eq!(
            listed["extra_hotkeys"][0]["id"],
            crate::PLAIN_PASTE_ID.to_string()
        );

        let refused = state
            .permanent_payloads(crate::PLAIN_PASTE_ID, Some("ctrl+alt+v"))
            .expect_err("empty history");
        assert_eq!(refused.code, "unavailable");
        let rich = vec![
            ("text/html".to_string(), b"<b>Hello</b>".to_vec()),
            ("text/plain;charset=utf-8".to_string(), b"Hello".to_vec()),
        ];
        assert!(state.ingest_capture_checked("x11", false, &rich).unwrap());
        assert_eq!(
            state
                .permanent_payloads(crate::PLAIN_PASTE_ID, Some("ctrl+alt+v"))
                .unwrap(),
            vec![("text/plain;charset=utf-8".to_string(), b"Hello".to_vec())]
        );
        assert!(
            state
                .permanent_payloads(crate::PLAIN_PASTE_ID, Some("ctrl+alt+b"))
                .is_err(),
            "a press of a chord since changed is dropped"
        );

        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        let text = vec![("text/plain;charset=utf-8".to_string(), b"secret".to_vec())];
        assert!(!state.ingest_capture_checked("x11", false, &text).unwrap());
        let refused = state
            .permanent_payloads(crate::PLAIN_PASTE_ID, None)
            .expect_err("the clipboard holds a copy that was not stored");
        assert!(
            refused.message.contains("not stored"),
            "{}",
            refused.message
        );
    }

    #[test]
    fn history_get_opt_in_plain_text_preserves_text_and_file_paths() {
        for (mime, bytes) in [
            (
                "text/plain;charset=utf-8",
                format!("first line\n{}", "full text".repeat(100)),
            ),
            (
                "text/uri-list",
                "file:///tmp/My%20Notes.txt\r\nfile:///tmp/b\r\n".to_string(),
            ),
        ] {
            let (_dir, state) = fresh_state("qr-history-get");
            let payloads = [(mime.to_string(), bytes.into_bytes())];
            assert!(state
                .ingest_capture_checked("x11", false, &payloads)
                .unwrap());
            let listed = state
                .handle("history.list", &serde_json::json!({}))
                .unwrap();
            let id = &listed["clips"][0]["id"];
            let reply = state
                .handle(
                    "history.get",
                    &serde_json::json!({"clip":id,"plain_text":true}),
                )
                .unwrap();
            assert_eq!(
                reply["plain_text"].as_str(),
                clipmonger_core::plain_text::plain_text(&payloads).as_deref()
            );
            assert!(!state
                .handle("history.get", &serde_json::json!({"clip":id}))
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("plain_text"));
        }
    }

    fn captured(state: &DaemonState, text: &str) -> String {
        let payloads = [("text/plain".to_string(), text.as_bytes().to_vec())];
        assert!(state
            .ingest_capture_checked("x11", false, &payloads)
            .unwrap());
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        listed["clips"][0]["id"].as_str().unwrap().to_string()
    }

    #[test]
    fn history_update_changes_title_and_text_and_history_get_reports_them() {
        let (_dir, state) = fresh_state("history-update");
        let id = captured(&state, "before");
        let get = |state: &DaemonState| {
            state
                .handle(
                    "history.get",
                    &serde_json::json!({"clip":id,"plain_text":true}),
                )
                .unwrap()
        };
        let reply = get(&state);
        assert_eq!(reply["title"], "");
        let hash = reply["clip"]["content_hash"].clone();

        let updated = state
            .handle(
                "history.update",
                &serde_json::json!({"clip":id,"title":"name","text":"after","expected_hash":hash}),
            )
            .unwrap();
        assert_eq!(
            updated,
            serde_json::json!({"updated":true,"merged_into":null})
        );
        let reply = get(&state);
        assert_eq!(reply["title"], "name");
        assert_eq!(reply["plain_text"], "after");

        let other = captured(&state, "target");
        let merged = state
            .handle(
                "history.update",
                &serde_json::json!({"clip":id,"text":"target"}),
            )
            .unwrap();
        assert_eq!(merged["merged_into"], other.as_str());
        assert_eq!(history_texts(&state).len(), 1);
    }

    #[test]
    fn history_update_reports_each_refusal_and_changes_nothing() {
        let (dir, state) = fresh_state("history-update-errors");
        let id = captured(&state, "kept");
        let missing = uuid::Uuid::now_v7().to_string();
        let long_title = "t".repeat(201);
        let long_text = "x".repeat(clipmonger_core::store::MAX_EDIT_TEXT_BYTES + 1);
        let refused = |params: Value| state.handle("history.update", &params).unwrap_err().code;
        for (params, code) in [
            (serde_json::json!({"clip":id}), "bad_params"),
            (serde_json::json!({"title":"t"}), "bad_params"),
            (serde_json::json!({"clip":"nope","title":"t"}), "bad_params"),
            (serde_json::json!({"clip":id,"title":7}), "bad_params"),
            (serde_json::json!({"clip":id,"text":""}), "bad_params"),
            (
                serde_json::json!({"clip":id,"text":long_text}),
                "bad_params",
            ),
            (
                serde_json::json!({"clip":id,"title":long_title}),
                "bad_params",
            ),
            (serde_json::json!({"clip":missing,"title":"t"}), "not_found"),
            (
                serde_json::json!({"clip":id,"text":"new","expected_hash":"other"}),
                "conflict",
            ),
        ] {
            assert_eq!(refused(params), code);
        }
        state.config.lock().unwrap().monitor.max_bytes = 3;
        assert_eq!(
            refused(serde_json::json!({"clip":id,"text":"four"})),
            "bad_params"
        );
        assert_eq!(history_texts(&state), ["kept"]);

        let files = [("text/uri-list".to_string(), b"file:///tmp/a\r\n".to_vec())];
        state.config.lock().unwrap().monitor.max_bytes = 1024;
        assert!(state.ingest_capture_checked("x11", false, &files).unwrap());
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        assert_eq!(
            refused(serde_json::json!({"clip":listed["clips"][0]["id"],"text":"new"})),
            "bad_params"
        );

        *state.store.write().unwrap() =
            Some(clipmonger_core::Store::open_readonly_recovery(&dir).unwrap());
        assert_eq!(
            refused(serde_json::json!({"clip":id,"title":"t"})),
            "unsupported"
        );
        *state.store.write().unwrap() = None;
        assert_eq!(
            refused(serde_json::json!({"clip":id,"title":"t"})),
            "unavailable"
        );
    }

    #[test]
    fn compact_search_finds_a_clip_by_its_title() {
        let (_dir, state) = fresh_state("compact-title");
        let id = captured(&state, "body");
        captured(&state, "another");
        state
            .handle(
                "history.update",
                &serde_json::json!({"clip":id,"title":"Quarterly"}),
            )
            .unwrap();
        state
            .with_store(|store| {
                store
                    .prepare_compact_history_index(
                        std::time::Duration::from_secs(10),
                        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        let result = state
            .handle(
                "history.compact",
                &serde_json::json!({
                    "owner": 1, "generation": 1, "query": "quarter", "cursor": null,
                    "byte_budget": 65536, "candidate_budget": 32, "row_budget": 50
                }),
            )
            .unwrap();
        assert_eq!(result["rows"].as_array().unwrap().len(), 1);
        assert_eq!(result["rows"][0]["id"], id.as_str());
        assert_eq!(result["rows"][0]["title"], "Quarterly");
    }

    #[test]
    fn status_lists_the_newer_paste_params() {
        let (_dir, state) = fresh_state("status-paste-params");
        let status = state.handle("status", &serde_json::json!({})).unwrap();
        assert_eq!(
            status["paste_params"],
            serde_json::json!(["transform", "deliver", "clips"])
        );
    }

    #[test]
    fn history_get_plain_text_does_not_read_picture_payloads() {
        let (dir, state) = fresh_state("qr-history-picture");
        let payloads = [
            ("image/png".to_string(), vec![7_u8; 512 * 1024]),
            ("text/plain".to_string(), b"caption".to_vec()),
        ];
        assert!(state
            .ingest_capture_checked("x11", false, &payloads)
            .unwrap());
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        let id = &listed["clips"][0]["id"];
        let mut removed = 0;
        for blob in std::fs::read_dir(dir.0.join("blobs")).unwrap() {
            let path = blob.unwrap().path();
            if std::fs::metadata(&path).unwrap().len() == 512 * 1024 {
                std::fs::remove_file(path).unwrap();
                removed += 1;
            }
        }
        assert_eq!(removed, 1, "the picture is stored outside the database");
        let reply = state
            .handle(
                "history.get",
                &serde_json::json!({"clip": id, "plain_text": true}),
            )
            .unwrap();
        assert_eq!(reply["plain_text"], "caption");
        assert_eq!(
            reply["clip"]["formats"],
            serde_json::json!(["image/png", "text/plain"])
        );
    }

    #[test]
    fn history_get_plain_text_cap_bounds_reply_and_preserves_legacy_shape() {
        let (_dir, state) = fresh_state("qr-history-cap");
        // Short enough that the line holds it whole.
        let text = "é".repeat(450_000);
        let payloads = [("text/plain".to_string(), text.as_bytes().to_vec())];
        assert!(state
            .ingest_capture_checked("x11", false, &payloads)
            .unwrap());
        let id = state
            .store_read()
            .unwrap()
            .as_ref()
            .unwrap()
            .list_history(1, 0, false)
            .unwrap()[0]
            .id;
        for cap in [0, 2953, text.len() - 1, text.len(), text.len() + 1] {
            let reply = state
                .handle(
                    "history.get",
                    &serde_json::json!({
                        "clip": id, "plain_text": true, "plain_text_max_bytes": cap
                    }),
                )
                .unwrap();
            if cap < text.len() {
                assert_eq!(reply["plain_text_len"], text.len());
                assert!(reply.get("plain_text").is_none());
                assert!(serde_json::to_vec(&reply).unwrap().len() < 4096);
            } else {
                assert_eq!(reply["plain_text"].as_str().map(str::len), Some(text.len()));
                assert!(reply.get("plain_text_len").is_none());
            }
        }
        let old = state
            .handle(
                "history.get",
                &serde_json::json!({
                    "clip": id, "plain_text": true
                }),
            )
            .unwrap();
        // Longer than the default limit.
        assert_eq!(old["plain_text_len"], text.len());
        assert!(old.get("plain_text").is_none());
        for plain_text in [None, Some(false)] {
            let mut params = serde_json::json!({"clip": id, "plain_text_max_bytes": 1});
            if let Some(flag) = plain_text {
                params["plain_text"] = serde_json::json!(flag);
            }
            let reply = state.handle("history.get", &params).unwrap();
            assert_eq!(reply.as_object().unwrap().len(), 2);
            assert!(reply.get("clip").is_some());
            assert_eq!(reply["title"], "");
        }
    }

    #[test]
    fn history_get_plain_text_sends_the_text_once_and_caps_it_unasked() {
        let (_dir, state) = fresh_state("plain-default-cap");
        for text in ["word\n".repeat(100), "line\n".repeat(200_000)] {
            let payloads = [("text/plain".to_string(), text.as_bytes().to_vec())];
            assert!(state
                .ingest_capture_checked("x11", false, &payloads)
                .unwrap());
            let id = state
                .store_read()
                .unwrap()
                .as_ref()
                .unwrap()
                .list_history(1, 0, false)
                .unwrap()[0]
                .id;
            let reply = state
                .handle(
                    "history.get",
                    &serde_json::json!({"clip": id, "plain_text": true}),
                )
                .unwrap();
            assert_eq!(reply["clip"]["search_text"], "");
            assert!(serde_json::to_vec(&reply).unwrap().len() < 1_048_576);
            if text.len() <= super::HISTORY_LIST_BUDGET {
                assert_eq!(reply["plain_text"], text);
            } else {
                assert_eq!(reply["plain_text_len"], text.len());
                assert!(reply.get("plain_text").is_none());
            }
        }
    }

    #[test]
    fn a_history_clip_becomes_a_permanent_clip_in_a_new_group() {
        let (_dir, state) = fresh_state("from-clip");
        let rich = vec![
            ("text/html".to_string(), b"<b>Best regards</b>".to_vec()),
            (
                "text/plain;charset=utf-8".to_string(),
                b"Best regards".to_vec(),
            ),
        ];
        assert!(state.ingest_capture_checked("x11", false, &rich).unwrap());
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        let clip = listed["clips"][0]["id"].as_str().unwrap().to_string();
        let made = state
            .handle(
                "permanent.from_clip",
                &serde_json::json!({"clip": clip, "group": "Mail", "name": "Sign-off"}),
            )
            .expect("from_clip");
        assert_eq!(made["permanent"]["body"], "Best regards");
        assert_eq!(made["permanent"]["group"], "Mail");
        let perms = state
            .handle("permanent.list", &serde_json::json!({}))
            .unwrap();
        assert_eq!(perms["permanents"].as_array().unwrap().len(), 1);
        let missing = state
            .handle(
                "permanent.from_clip",
                &serde_json::json!({"clip": uuid::Uuid::nil().to_string(), "group": "Mail", "name": "x"}),
            )
            .expect_err("unknown clip");
        assert_eq!(missing.code, "not_found");
    }

    #[test]
    fn drop_blank_preserves_ignore_next_for_real_copy() {
        let (dir, state) = fresh_state("drop-blank-ignore-next");
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        let blank = [("text/plain".to_string(), b"  ".to_vec())];
        assert!(!state.ingest_capture_checked("x11", false, &blank).unwrap());
        assert_eq!(history_texts(&state), Vec::<String>::new());
        let status = state.handle("status", &serde_json::json!({})).unwrap();
        assert_eq!(status["last_skip"]["reason"], "blank");
        assert_eq!(status["skip_next"], true);

        let secret = [("text/plain".to_string(), b"secret".to_vec())];
        assert!(!state.ingest_capture_checked("x11", false, &secret).unwrap());
        assert_eq!(history_texts(&state), Vec::<String>::new());
        let status = state.handle("status", &serde_json::json!({})).unwrap();
        assert_eq!(status["last_skip"]["reason"], "skip_next");
        assert_eq!(status["skip_next"], false);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ignore_next_copy_drops_one_copy_then_disarms() {
        let (_dir, state) = fresh_state("skip-next");
        let text = |t: &[u8]| vec![("text/plain;charset=utf-8".to_string(), t.to_vec())];
        let armed = state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        assert_eq!(armed["skip_next"], true);
        assert_eq!(armed["monitoring_paused"], false, "arming does not pause");
        assert_eq!(
            state.handle("status", &serde_json::json!({})).unwrap()["skip_next"],
            true
        );
        assert!(!state
            .ingest_capture_checked("x11", false, &text(b"secret"))
            .unwrap());
        assert_eq!(
            state.handle("status", &serde_json::json!({})).unwrap()["skip_next"],
            false
        );
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"kept"))
            .unwrap());
        assert_eq!(history_texts(&state), vec!["kept".to_string()]);

        // A private copy is the copy Ignore next was armed for.
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        assert!(!state
            .ingest_capture_checked("x11", true, &text(b"pw"))
            .unwrap());
        assert!(!state.skip_next_armed());
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"after"))
            .unwrap());

        // Cancelled before any copy.
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": true}))
            .unwrap();
        state
            .handle("monitor.set", &serde_json::json!({"skip_next": false}))
            .unwrap();
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"normal"))
            .unwrap());
    }

    #[test]
    fn history_clear_keeps_pinned_clips() {
        let (_dir, state) = fresh_state("history-clear");
        let text = |t: &[u8]| vec![("text/plain;charset=utf-8".to_string(), t.to_vec())];
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"one"))
            .unwrap());
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"two"))
            .unwrap());
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        let keep = listed["clips"][0]["id"].as_str().unwrap().to_string();
        state
            .handle(
                "history.pin",
                &serde_json::json!({"clip": keep, "pinned": true}),
            )
            .unwrap();
        let cleared = state
            .handle("history.clear", &serde_json::json!({}))
            .unwrap();
        assert_eq!(cleared["cleared"], 1);
        assert_eq!(history_texts(&state), vec!["two".to_string()]);
    }

    #[test]
    fn config_get_set_roundtrip_and_persist() {
        let (dir, state) = fresh_state("config-rt");
        // No profile dir yet: set is unavailable.
        let unavailable = state.handle(
            "config.set",
            &serde_json::json!({"key": "popup.hotkey", "value": "ctrl+alt+x"}),
        );
        assert_eq!(unavailable.expect_err("no profile").code, "unavailable");
        state.set_profile_dir(&dir);
        state
            .handle(
                "config.set",
                &serde_json::json!({"key": "popup.hotkey", "value": "ctrl+alt+x"}),
            )
            .expect("config.set known");
        let one = state
            .handle("config.get", &serde_json::json!({"key": "popup.hotkey"}))
            .expect("config.get key");
        assert_eq!(
            one.get("config").and_then(Value::as_str),
            Some("ctrl+alt+x")
        );
        state
            .handle(
                "config.set",
                &serde_json::json!({"key": "custom.thing", "value": 123}),
            )
            .expect("config.set unknown preserved");
        let unknown = state
            .handle("config.get", &serde_json::json!({"key": "custom.thing"}))
            .expect("config.get unknown");
        assert_eq!(unknown.get("config").and_then(Value::as_i64), Some(123));
        let loaded = clipmonger_core::Config::load(&dir.join("config.toml")).expect("reload");
        assert_eq!(
            loaded.popup.hotkey, "ctrl+alt+x",
            "set must persist config.toml"
        );
    }

    #[test]
    fn paste_target_is_an_integer_or_refused() {
        use super::requested_target;
        use serde_json::json;
        assert_eq!(requested_target(&json!({})).expect("none"), None);
        assert_eq!(requested_target(&json!({"target": 7})).expect("t"), Some(7));
        assert_eq!(
            requested_target(&json!({"target_hwnd": 7})).expect("alias"),
            Some(7)
        );
        assert_eq!(
            requested_target(&json!({"target": 7, "target_hwnd": 7})).expect("same"),
            Some(7)
        );
        for bad in [
            json!({"target": {"app": "xterm"}}),
            json!({"target": "7"}),
            json!({"target": -7}),
            json!({"target": 7, "target_hwnd": 8}),
        ] {
            let err = requested_target(&bad).expect_err("never a silent fallback");
            assert_eq!(err.code, "invalid_params", "{bad}");
        }
    }

    #[test]
    fn hotkey_fired_and_conflict_notes_caps() {
        let (_dir, state) = fresh_state("hotkey-ipc");
        let fired = state
            .handle("hotkey.fired", &serde_json::json!({"id": 1}))
            .expect("hotkey.fired");
        // Windows: the daemon owns the chord; a report mints nothing.
        #[cfg(all(windows, feature = "backend-windows"))]
        assert_eq!(fired, serde_json::json!({"ok": true}));
        // Elsewhere it is the extension's press report: it triggers the
        // popup (no event hub here, so nothing is delivered).
        #[cfg(not(all(windows, feature = "backend-windows")))]
        assert_eq!(fired, serde_json::json!({"ok": true, "delivered": false}));
        state
            .handle(
                "hotkey.conflict",
                &serde_json::json!({"chord": "ctrl+alt+h", "reason": "already grabbed"}),
            )
            .expect("hotkey.conflict");
        let status = state
            .handle("status", &serde_json::json!({}))
            .expect("status");
        let notes = status
            .pointer("/caps/notes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            notes
                .iter()
                .any(|n| n.as_str().unwrap_or_default().contains("ctrl+alt+h")),
            "conflict must surface in caps notes, got {notes:?}"
        );
        state
            .handle(
                "hotkey.conflict",
                &serde_json::json!({"chord": "ctrl+alt+j", "cleared": true}),
            )
            .expect("hotkey.conflict cleared");
        let status = state
            .handle("status", &serde_json::json!({}))
            .expect("status");
        let notes = status
            .pointer("/caps/notes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            !notes
                .iter()
                .any(|n| n.as_str().unwrap_or_default().contains("hotkey conflict")),
            "a cleared conflict must leave caps notes, got {notes:?}"
        );
    }

    #[cfg(linux_wayland)]
    #[test]
    fn extension_paste_caps_report_the_extension_path_on_wayland() {
        let mut snapshot = serde_json::json!({
            "paste": {"level": "full", "strategy": "clipboard_restore", "reason": ""},
            "backends": {
                "wayland": {"paste": {"level": "unavailable", "strategy": "unavailable",
                    "reason": "no data-control and no extension write path"}},
                "x11": {"paste": {"level": "full", "strategy": "clipboard_restore", "reason": ""}},
            },
        });
        super::extension_paste_caps(&mut snapshot);
        assert_eq!(snapshot["backends"]["wayland"]["paste"]["level"], "full");
        assert_eq!(snapshot["paste"], snapshot["backends"]["wayland"]["paste"]);
        assert_eq!(
            snapshot["backends"]["x11"]["paste"]["strategy"], "clipboard_restore",
            "the X11 backend row is untouched"
        );
        let mut x11_only = serde_json::json!({"paste": {"level": "full"}, "backends": {"x11": {}}});
        super::extension_paste_caps(&mut x11_only);
        assert_eq!(
            x11_only["paste"],
            serde_json::json!({"level": "full"}),
            "no Wayland backend: unchanged"
        );
    }

    #[cfg(linux_x11)]
    #[test]
    fn nul_terminated_x11_text_merges_with_the_extension_copy() {
        // Live gap (GNOME 46 Xorg): GNOME Text Editor's X11 text/plain
        // carries a trailing NUL, its charset target and the extension do not.
        let (_dir, state) = fresh_state("nul-terminated");
        let x11 = [
            ("text/plain;charset=utf-8".to_string(), b"jklsajlk".to_vec()),
            ("text/plain".to_string(), b"jklsajlk\0".to_vec()),
        ];
        let gnome = [("text/plain".to_string(), b"jklsajlk".to_vec())];
        assert!(state.ingest_capture("x11", false, &x11));
        let stored = history_texts(&state).len();
        let merged = !state.ingest_capture("gnome", false, &gnome);
        #[cfg(linux_wayland)]
        assert!(merged, "the extension copy merges into the X11 row");
        let _ = merged;
        assert_eq!(history_texts(&state).len(), stored, "one row for one copy");
        let binary = [("image/png".to_string(), b"png\0".to_vec())];
        assert_eq!(
            super::trim_text_terminators(&binary).as_ref(),
            &binary[..],
            "non-text bytes are untouched"
        );
        assert_eq!(
            super::trim_text_terminators(&[("text/plain".to_string(), b"a\0\0".to_vec())])[0].1,
            b"a"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_leaves_the_tray_to_the_ui_process() {
        use clipmonger_platform::types::{BackendCaps, Level, PasteCaps, PasteStrategy};
        let aggregator = super::CapsAggregator::for_desktop(false);
        let skeleton = aggregator.snapshot();
        assert_eq!(skeleton.get("tray"), None);
        aggregator.register_backend(
            "x11",
            BackendCaps {
                monitor: Level::Full,
                transfer: Level::Full,
                hotkey: Level::Full,
                paste: PasteCaps {
                    level: Level::Full,
                    strategy: PasteStrategy::ClipboardRestore,
                    reason: String::new(),
                },
                tray: Level::Unavailable,
                autostart: false,
                primary_selection: true,
                notes: Vec::new(),
            },
        );
        let live = aggregator.snapshot();
        assert_eq!(live.get("tray"), None);
        assert_eq!(live["backends"]["x11"].get("tray"), None);
        assert_eq!(live["backends"]["x11"]["monitor"]["level"], "full");
    }

    #[test]
    fn paste_refresh_lifts_a_start_up_degrade_and_keeps_the_rest() {
        use clipmonger_platform::types::{BackendCaps, Level, PasteCaps, PasteStrategy};
        let backend = |paste: Level, notes: &[&str]| BackendCaps {
            monitor: Level::Full,
            transfer: Level::Full,
            hotkey: Level::Full,
            paste: PasteCaps {
                level: paste,
                strategy: PasteStrategy::ClipboardRestore,
                reason: String::new(),
            },
            tray: Level::Unavailable,
            autostart: false,
            primary_selection: true,
            notes: notes.iter().map(ToString::to_string).collect(),
        };
        let (tray, xtest) = (
            "tray hosted by app-ui via KSNI",
            "paste Degraded: XTest missing, no synthetic input",
        );
        let (_dir, state) = fresh_state("paste-refresh");
        state.register_backend("x11", backend(Level::Degraded, &[tray, xtest]));
        state
            .caps
            .set_paste_strategy("x11", PasteStrategy::UnicodeInject);
        state.set_hotkey_status(
            "x11",
            &crate::popup::ChordStatus::Refused("starting".into()),
        );
        state.refresh_paste_caps("x11", &backend(Level::Full, &[tray]));
        let caps = state.caps_snapshot();
        assert_eq!(caps["paste"]["level"], "full");
        assert_eq!(
            caps["paste"]["strategy"], "unicode_inject",
            "the chosen strategy stays"
        );
        assert_eq!(caps["monitor"]["level"], "full");
        let notes = caps["notes"].to_string();
        assert!(!notes.contains("XTest missing"), "{notes}");
        assert!(notes.contains("hotkey Degraded: starting"), "{notes}");
        assert_eq!(notes.matches("tray hosted").count(), 1, "{notes}");
        state.refresh_paste_caps("x11", &backend(Level::Degraded, &[tray, xtest]));
        let caps = state.caps_snapshot();
        assert_eq!(caps["paste"]["level"], "degraded");
        assert_eq!(
            caps["notes"].to_string().matches("XTest missing").count(),
            1
        );
    }

    #[cfg(linux_wayland)]
    #[test]
    fn wlroots_sessions_publish_the_popup_command() {
        assert_eq!(
            super::shell_quote("/opt/clipmonger/clipmonger-cli"),
            "/opt/clipmonger/clipmonger-cli"
        );
        assert_eq!(super::shell_quote("/home/a b/it's"), "'/home/a b/it'\\''s'");
        assert_eq!(super::shell_quote(""), "''");
        let mut snapshot = serde_json::json!({
            "hotkey": {"level": "full", "reason": ""},
            "paste": {"level": "full", "strategy": "clipboard_restore"},
            "backends": {
                "wayland": {"hotkey": {"level": "full"}, "paste": {"level": "degraded", "strategy": "write_and_toast"}},
                "x11": {"hotkey": {"level": "full"}},
            },
        });
        super::manual_hotkey_caps(&mut snapshot, "cli --profile-dir p show-popup");
        assert_eq!(snapshot["hotkey"]["level"], "degraded");
        assert_eq!(
            snapshot["backends"]["wayland"]["hotkey"]["level"],
            "degraded"
        );
        assert_eq!(
            snapshot["backends"]["x11"]["hotkey"]["level"],
            "unavailable"
        );
        assert_eq!(
            snapshot["popup_hotkey_command"],
            "cli --profile-dir p show-popup"
        );
        assert_eq!(
            snapshot["paste"]["strategy"], "write_and_toast",
            "paste follows Wayland"
        );
    }

    #[cfg(linux_x11)]
    #[test]
    fn x11_watcher_stays_off_on_a_wayland_session() {
        use super::skip_x11_capture as skip;
        assert!(
            skip("x11", false, true),
            "Wayland session with the live Wayland backend"
        );
        assert!(
            !skip("x11", true, true),
            "an X11 session keeps the X11 watcher"
        );
        assert!(
            !skip("x11", false, false),
            "no live Wayland backend (tests, headless)"
        );
        assert!(!skip("gnome", false, true), "the extension always captures");
        assert!(!skip("wayland", false, true));
    }

    #[cfg(linux_x11)]
    #[test]
    fn extension_reports_are_dropped_only_on_a_live_x11_session() {
        use super::skip_extension_capture as skip;
        assert!(skip(true, true), "X11 session: the X11 watcher captures");
        assert!(
            !skip(false, true),
            "Wayland session: the extension captures"
        );
        assert!(!skip(true, false), "no live X11 backend (tests, headless)");
    }

    #[test]
    fn popup_hotkey_conflict_names_only_a_held_chord() {
        use clipmonger_platform::types::{BackendCaps, Level, PasteCaps, PasteStrategy};
        let (_dir, state) = fresh_state("hotkey-conflict-field");
        let field = |state: &DaemonState| state.caps_snapshot()["popup_hotkey_conflict"].clone();
        assert_eq!(field(&state), Value::Null);
        state.register_backend(
            "x11",
            BackendCaps {
                monitor: Level::Full,
                transfer: Level::Full,
                hotkey: Level::Full,
                paste: PasteCaps {
                    level: Level::Full,
                    strategy: PasteStrategy::ClipboardRestore,
                    reason: String::new(),
                },
                tray: Level::Unavailable,
                autostart: false,
                primary_selection: true,
                notes: Vec::new(),
            },
        );
        state.set_hotkey_status(
            "x11",
            &crate::popup::ChordStatus::Refused("popup hotkey starting".into()),
        );
        assert_eq!(field(&state), Value::Null, "starting is no conflict");
        state.set_hotkey_status(
            "x11",
            &crate::popup::ChordStatus::Refused(
                "ctrl+alt+k: denied: hotkey chord already registered (ctrl+alt+k)".into(),
            ),
        );
        assert_eq!(field(&state), serde_json::json!("ctrl+alt+k"));
        state.set_hotkey_status("x11", &crate::popup::ChordStatus::Held);
        assert_eq!(field(&state), Value::Null, "held again");
        state
            .handle(
                "hotkey.conflict",
                &serde_json::json!({"chord": "super+v", "reason": "accel already grabbed"}),
            )
            .expect("hotkey.conflict");
        assert_eq!(field(&state), serde_json::json!("super+v"));
        state
            .handle(
                "hotkey.conflict",
                &serde_json::json!({"chord": "super+v", "cleared": true}),
            )
            .expect("hotkey.conflict cleared");
        assert_eq!(field(&state), Value::Null);
    }

    #[test]
    fn unknown_history_method_is_unknown_method_and_never_purges() {
        let (_dir, state) = fresh_state("unknown-history");
        let before = history_texts(&state).len();
        let err = state
            .handle("history.bogus", &serde_json::json!({}))
            .expect_err("unknown history method must fail");
        assert_eq!(err.code, "unknown_method");
        assert_eq!(history_texts(&state).len(), before, "history untouched");
        for method in [
            "ui.show_popup",
            "events.subscribe",
            "permanent.bogus",
            "hotkey.register",
            "hotkey.unregister",
        ] {
            let err = state
                .handle(method, &serde_json::json!({}))
                .expect_err("unknown method must fail");
            assert_eq!(err.code, "unknown_method", "{method}");
        }
    }

    #[test]
    fn hotkey_owner_registers_stored_permanent_alongside_popup() {
        use clipmonger_platform::traits::HotkeyManager;
        use clipmonger_platform::types::{Affinity, HotkeyId, Result};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        struct RecordingKeys {
            registrations: Arc<Mutex<Vec<(HotkeyId, String)>>>,
            stop: Arc<AtomicBool>,
        }
        impl HotkeyManager for RecordingKeys {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, id: HotkeyId, chord: &str) -> Result<()> {
                self.registrations.lock().unwrap().push((id, chord.into()));
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                self.stop.store(true, Ordering::Relaxed);
                Ok(Vec::new())
            }
        }

        let (_dir, state) = fresh_state("permanent-hotkey-owner");
        state
            .handle(
                "permanent.create",
                &serde_json::json!({
                    "group": "Work", "name": "Greeting", "hotkey": "ctrl+alt+j", "body": "hello"
                }),
            )
            .expect("create permanent");
        let stop = Arc::new(AtomicBool::new(false));
        let registrations = Arc::new(Mutex::new(Vec::new()));
        crate::popup::run_hotkeys(
            Some(RecordingKeys {
                registrations: Arc::clone(&registrations),
                stop: Arc::clone(&stop),
            }),
            &stop,
            || unreachable!("initial manager is available"),
            || state.popup_hotkey(),
            || {},
            |_| {},
            || {},
            |_| {},
            Some(&state),
            |_, _, _| {},
        );
        let registered = registrations.lock().unwrap();
        assert!(registered
            .iter()
            .any(|(id, chord)| *id == HotkeyId(1) && chord == "ctrl+alt+h"));
        assert!(
            registered
                .iter()
                .any(|(id, chord)| *id != HotkeyId(1) && chord == "ctrl+alt+j"),
            "the same native owner must register the stored permanent: {registered:?}"
        );
    }

    #[test]
    fn permanent_owner_dispatches_live_fire_but_not_a_deleted_queued_fire() {
        use clipmonger_platform::traits::HotkeyManager;
        use clipmonger_platform::types::{Affinity, HotkeyId, Result};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        struct ScriptedKeys {
            state: Arc<DaemonState>,
            stop: Arc<AtomicBool>,
            phase: Arc<AtomicUsize>,
            clip: String,
            id: Option<HotkeyId>,
        }
        impl HotkeyManager for ScriptedKeys {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, id: HotkeyId, _: &str) -> Result<()> {
                if id != HotkeyId(1) {
                    self.id = Some(id);
                }
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn discard_pending(&mut self) -> Result<()> {
                Ok(())
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                match self.phase.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(vec![self.id.unwrap()]),
                    1 => {
                        self.state
                            .handle("permanent.delete", &serde_json::json!({"id": self.clip}))
                            .unwrap();
                        Ok(vec![self.id.unwrap()])
                    }
                    _ => {
                        self.stop.store(true, Ordering::Relaxed);
                        Ok(Vec::new())
                    }
                }
            }
        }
        let (_dir, state) = fresh_state("permanent-hotkey-dispatch");
        let state = Arc::new(state);
        let created = state
            .handle(
                "permanent.create",
                &serde_json::json!({
                    "group": "Work", "name": "Greeting", "hotkey": "ctrl+alt+j", "body": "hello"
                }),
            )
            .unwrap();
        let clip = created["permanent"]["id"].as_str().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let phase = Arc::new(AtomicUsize::new(0));
        let make = || ScriptedKeys {
            state: Arc::clone(&state),
            stop: Arc::clone(&stop),
            phase: Arc::clone(&phase),
            clip: clip.clone(),
            id: None,
        };
        let mut fired = Vec::new();
        crate::popup::run_hotkeys(
            Some(make()),
            &stop,
            || Ok(make()),
            || state.popup_hotkey(),
            || {},
            |_| {},
            || panic!("permanent opened popup"),
            |_| {},
            Some(&state),
            |id, _, pause| {
                if pause() {
                    fired.push(id);
                }
            },
        );
        assert_eq!(fired, [uuid::Uuid::parse_str(&clip).unwrap()]);
    }

    #[test]
    fn permanent_owner_rebinds_update_and_drains_old_events() {
        use clipmonger_platform::traits::HotkeyManager;
        use clipmonger_platform::types::{Affinity, HotkeyId, Result};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        struct Keys {
            state: Arc<DaemonState>,
            stop: Arc<AtomicBool>,
            phase: Arc<AtomicUsize>,
            registrations: Arc<Mutex<Vec<String>>>,
            update: Value,
            id: Option<HotkeyId>,
        }
        impl HotkeyManager for Keys {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, id: HotkeyId, chord: &str) -> Result<()> {
                if id != HotkeyId(1) {
                    self.id = Some(id);
                    self.registrations.lock().unwrap().push(chord.into());
                }
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn discard_pending(&mut self) -> Result<()> {
                if self.id.is_none() {
                    self.poll(Duration::ZERO).map(|_| ())
                } else {
                    Ok(())
                }
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                match self.phase.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        self.state
                            .handle(
                                "permanent.update",
                                &serde_json::json!({"permanent": self.update}),
                            )
                            .unwrap();
                        Ok(vec![self.id.unwrap()])
                    }
                    1 => Ok(vec![HotkeyId(2)]), // stale event drained before rebind
                    2 => Ok(vec![self.id.unwrap()]),
                    _ => {
                        self.stop.store(true, Ordering::Relaxed);
                        Ok(Vec::new())
                    }
                }
            }
        }
        let (_dir, state) = fresh_state("permanent-hotkey-update");
        let state = Arc::new(state);
        let created = state
            .handle(
                "permanent.create",
                &serde_json::json!({
                    "group": "Work", "name": "Greeting", "hotkey": "ctrl+alt+j", "body": "hello"
                }),
            )
            .unwrap();
        let mut update = created["permanent"].clone();
        let id = uuid::Uuid::parse_str(update["id"].as_str().unwrap()).unwrap();
        update["hotkey"] = serde_json::json!("ctrl+alt+k");
        let stop = Arc::new(AtomicBool::new(false));
        let phase = Arc::new(AtomicUsize::new(0));
        let registrations = Arc::new(Mutex::new(Vec::new()));
        let make = || Keys {
            state: Arc::clone(&state),
            stop: Arc::clone(&stop),
            phase: Arc::clone(&phase),
            registrations: Arc::clone(&registrations),
            update: update.clone(),
            id: None,
        };
        let mut fired = Vec::new();
        crate::popup::run_hotkeys(
            Some(make()),
            &stop,
            || Ok(make()),
            || state.popup_hotkey(),
            || {},
            |_| {},
            || panic!("permanent opened popup"),
            |_| {},
            Some(&state),
            |clip, chord, pause| {
                if pause() {
                    fired.push((clip, chord.to_string()));
                }
            },
        );
        assert_eq!(*registrations.lock().unwrap(), ["ctrl+alt+j", "ctrl+alt+k"]);
        assert_eq!(fired, [(id, "ctrl+alt+k".to_string())]);
    }

    #[cfg(linux_x11)]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "keep the real owner and engine lifecycle in one regression"
    )]
    fn permanent_owner_reuses_x11_engine_across_manager_recreations() {
        use clipmonger_platform::traits::HotkeyManager;
        use clipmonger_platform::types::{
            Affinity, AppId, Error, HotkeyId, PasteTarget, PlatformHandle, Result,
        };
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        struct Keys {
            id: Option<HotkeyId>,
        }
        impl HotkeyManager for Keys {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, id: HotkeyId, _: &str) -> Result<()> {
                if id != HotkeyId(1) {
                    self.id = Some(id);
                }
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn discard_pending(&mut self) -> Result<()> {
                Ok(())
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                Ok(vec![self.id.ok_or_else(|| {
                    Error::Unavailable("not registered".into())
                })?])
            }
        }
        struct Engine {
            identity: usize,
            deliveries: Arc<Mutex<Vec<usize>>>,
        }
        impl super::PermanentX11Engine for Engine {
            fn serving_health(&self) -> Result<bool> {
                Ok(true)
            }
            fn deliver(
                &self,
                target: &PasteTarget,
                _: uuid::Uuid,
                payloads: &[(String, Vec<u8>)],
            ) -> Result<()> {
                assert_eq!(target.handle, PlatformHandle::X11Window(42));
                assert_eq!(payloads[0].1, b"hello");
                self.deliveries.lock().unwrap().push(self.identity);
                Ok(())
            }
        }
        let (_dir, state) = fresh_state("permanent-engine-reuse");
        state.handle("permanent.create", &serde_json::json!({"group":"Work","name":"One","hotkey":"ctrl+alt+j","body":"hello"})).unwrap();
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let stop = AtomicBool::new(false);
        let constructions = AtomicUsize::new(0);
        let owners = AtomicUsize::new(0);
        let deliveries = Arc::new(Mutex::new(Vec::new()));
        crate::popup::run_hotkeys(
            None,
            &stop,
            || {
                owners.fetch_add(1, Ordering::SeqCst);
                Ok(Keys { id: None })
            },
            || state.popup_hotkey(),
            || {},
            |_| {},
            || panic!("popup"),
            |_| {},
            Some(&state),
            |id, chord, pause| {
                state.press_x11_with(
                    id,
                    chord,
                    || Ok(target.clone()),
                    pause,
                    || Ok(()),
                    |_| true,
                    |_, target, payloads| {
                        state.deliver_x11_with_factory(id, target, payloads, || {
                            let identity = constructions.fetch_add(1, Ordering::SeqCst) + 1;
                            Ok(Box::new(Engine {
                                identity,
                                deliveries: Arc::clone(&deliveries),
                            }))
                        })
                    },
                );
                if deliveries.lock().unwrap().len() == 3 {
                    stop.store(true, Ordering::Relaxed);
                }
            },
        );
        assert_eq!(
            owners.load(Ordering::SeqCst),
            3,
            "native owner is recreated after each press"
        );
        assert_eq!(
            constructions.load(Ordering::SeqCst),
            1,
            "all three deliveries must share one engine"
        );
        assert_eq!(*deliveries.lock().unwrap(), [1, 1, 1]);
    }

    #[cfg(linux_x11)]
    #[test]
    fn x11_engine_delivery_follows_popup_restore_clipboard() {
        use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle, Result};
        use std::sync::{Arc, Mutex};
        struct Engine(Arc<Mutex<Vec<bool>>>);
        impl super::PermanentX11Engine for Engine {
            fn serving_health(&self) -> Result<bool> {
                Ok(true)
            }
            fn deliver(
                &self,
                _: &PasteTarget,
                _: uuid::Uuid,
                _: &[(String, Vec<u8>)],
            ) -> Result<()> {
                unreachable!("deliver_with carries the restore flag")
            }
            fn deliver_with(
                &self,
                _: &PasteTarget,
                _: uuid::Uuid,
                _: &[(String, Vec<u8>)],
                restore: bool,
                _: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
            ) -> Result<()> {
                self.0.lock().unwrap().push(restore);
                Ok(())
            }
        }
        let (_dir, state) = fresh_state("x11-restore-flag");
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let payloads = [("text/plain;charset=utf-8".to_string(), b"hello".to_vec())];
        let seen = Arc::new(Mutex::new(Vec::new()));
        let engine = Arc::clone(&seen);
        let mut config = clipmonger_core::Config::default();
        config.popup.restore_clipboard = false;
        state.set_config(config.clone());
        state
            .deliver_x11_with_factory(uuid::Uuid::now_v7(), &target, &payloads, move || {
                Ok(Box::new(Engine(engine)))
            })
            .expect("deliver");
        config.popup.restore_clipboard = true;
        state.set_config(config);
        state
            .deliver_x11_with_factory(uuid::Uuid::now_v7(), &target, &payloads, || {
                panic!("the engine stays cached")
            })
            .expect("deliver");
        assert_eq!(*seen.lock().unwrap(), [false, true]);
    }

    #[cfg(linux_x11)]
    #[test]
    fn permanent_x11_engine_retries_factory_after_failure_and_retains_on_delivery_error() {
        use clipmonger_platform::types::{AppId, Error, PasteTarget, PlatformHandle, Result};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        struct Engine(Arc<AtomicUsize>);
        impl super::PermanentX11Engine for Engine {
            fn serving_health(&self) -> Result<bool> {
                Ok(true)
            }
            fn deliver(
                &self,
                _: &PasteTarget,
                _: uuid::Uuid,
                _: &[(String, Vec<u8>)],
            ) -> Result<()> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(Error::Denied("temporary refusal".into()))
                } else {
                    Ok(())
                }
            }
        }
        let (_dir, state) = fresh_state("permanent-engine-retry");
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let id = uuid::Uuid::now_v7();
        let payloads = [("text/plain;charset=utf-8".to_string(), b"hello".to_vec())];
        let calls = Arc::new(AtomicUsize::new(0));
        assert!(state
            .deliver_x11_with_factory(id, &target, &payloads, || Err(Error::Unavailable(
                "factory".into()
            )))
            .is_err());
        assert!(state
            .deliver_x11_with_factory(id, &target, &payloads, || Ok(Box::new(Engine(Arc::clone(
                &calls
            )))))
            .is_err());
        assert!(state
            .deliver_x11_with_factory(id, &target, &payloads, || panic!(
                "successful engine must remain cached"
            ))
            .is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[cfg(linux_x11)]
    #[test]
    fn permanent_x11_engine_reconnects_once_after_io_failure() {
        use clipmonger_platform::types::{AppId, Error, PasteTarget, PlatformHandle, Result};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        struct Engine {
            id: usize,
            calls: Arc<AtomicUsize>,
            dead: AtomicBool,
        }
        impl super::PermanentX11Engine for Engine {
            fn serving_health(&self) -> Result<bool> {
                Ok(!self.dead.load(Ordering::SeqCst))
            }
            fn close_dead_serving(&mut self) -> Result<()> {
                Ok(())
            }
            fn deliver(
                &self,
                _: &PasteTarget,
                _: uuid::Uuid,
                _: &[(String, Vec<u8>)],
            ) -> Result<()> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if self.id == 1 {
                    self.dead.store(true, Ordering::SeqCst);
                }
                if self.id == 1 || call == 1 {
                    Err(Error::Io("connection lost".into()))
                } else {
                    Ok(())
                }
            }
        }
        let (_dir, state) = fresh_state("permanent-engine-reconnect");
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let id = uuid::Uuid::now_v7();
        let payloads = [("text/plain;charset=utf-8".into(), b"hello".to_vec())];
        let calls = Arc::new(AtomicUsize::new(0));
        let builds = AtomicUsize::new(0);
        let make = || {
            let id = builds.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Box::new(Engine {
                id,
                calls: Arc::clone(&calls),
                dead: AtomicBool::new(false),
            }) as Box<dyn super::PermanentX11Engine>)
        };
        assert!(state
            .deliver_x11_with_factory(id, &target, &payloads, make)
            .is_err());
        assert!(state
            .deliver_x11_with_factory(id, &target, &payloads, make)
            .is_err());
        assert!(state
            .deliver_x11_with_factory(id, &target, &payloads, make)
            .is_ok());
        assert!(state
            .deliver_x11_with_factory(id, &target, &payloads, make)
            .is_ok());
        assert_eq!(
            builds.load(Ordering::SeqCst),
            2,
            "the replacement must be reused after recovery"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[cfg(linux_x11)]
    #[test]
    fn permanent_x11_cache_recovers_after_multiple_dead_generations() {
        use clipmonger_platform::types::{AppId, Error, PasteTarget, PlatformHandle, Result};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        struct Engine {
            id: usize,
            dead: AtomicBool,
            closed: Arc<AtomicUsize>,
            calls: Arc<AtomicUsize>,
        }
        impl super::PermanentX11Engine for Engine {
            fn serving_health(&self) -> Result<bool> {
                Ok(!self.dead.load(Ordering::SeqCst))
            }
            fn close_dead_serving(&mut self) -> Result<()> {
                assert!(self.dead.load(Ordering::SeqCst));
                self.closed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn deliver(
                &self,
                _: &PasteTarget,
                _: uuid::Uuid,
                _: &[(String, Vec<u8>)],
            ) -> Result<()> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if self.id <= 2 {
                    self.dead.store(true, Ordering::SeqCst);
                    Err(Error::Io("serving connection dead".into()))
                } else {
                    Ok(())
                }
            }
        }
        let (_dir, state) = fresh_state("permanent-multiple-dead");
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let id = uuid::Uuid::now_v7();
        let data = [("text/plain;charset=utf-8".into(), b"hello".to_vec())];
        let builds = AtomicUsize::new(0);
        let closed = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let make = || {
            Ok(Box::new(Engine {
                id: builds.fetch_add(1, Ordering::SeqCst) + 1,
                dead: AtomicBool::new(false),
                closed: Arc::clone(&closed),
                calls: Arc::clone(&calls),
            }) as Box<dyn super::PermanentX11Engine>)
        };
        assert!(state
            .deliver_x11_with_factory(id, &target, &data, make)
            .is_err());
        assert!(state
            .deliver_x11_with_factory(id, &target, &data, make)
            .is_err());
        assert!(
            state
                .deliver_x11_with_factory(id, &target, &data, make)
                .is_ok(),
            "a third healthy engine must recover without prior successful paste"
        );
        assert_eq!(builds.load(Ordering::SeqCst), 3);
        assert_eq!(
            closed.load(Ordering::SeqCst),
            2,
            "each confirmed-dead worker is closed"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "each press is delivered at most once"
        );
    }

    #[cfg(linux_x11)]
    #[test]
    fn permanent_x11_cache_retains_healthy_owner_across_input_errors() {
        use clipmonger_platform::types::{AppId, Error, PasteTarget, PlatformHandle, Result};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        struct Engine(Arc<AtomicUsize>, Arc<AtomicUsize>);
        impl Drop for Engine {
            fn drop(&mut self) {
                self.1.fetch_add(1, Ordering::SeqCst);
            }
        }
        impl super::PermanentX11Engine for Engine {
            fn serving_health(&self) -> Result<bool> {
                Ok(true)
            }
            fn deliver(
                &self,
                _: &PasteTarget,
                _: uuid::Uuid,
                _: &[(String, Vec<u8>)],
            ) -> Result<()> {
                if self.0.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                    Ok(())
                } else {
                    Err(Error::Io("synthetic input unavailable".into()))
                }
            }
        }
        let (_dir, state) = fresh_state("permanent-healthy-input-errors");
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let id = uuid::Uuid::now_v7();
        let data = [("text/plain;charset=utf-8".into(), b"hello".to_vec())];
        let builds = AtomicUsize::new(0);
        let calls = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let make = || {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Engine(Arc::clone(&calls), Arc::clone(&drops)))
                as Box<dyn super::PermanentX11Engine>)
        };
        for i in 0..6 {
            assert_eq!(
                state
                    .deliver_x11_with_factory(id, &target, &data, make)
                    .is_ok(),
                i % 2 == 0
            );
        }
        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "input errors must not retire a healthy clipboard owner"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 6, "one attempt per press");
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "healthy selection owner must stay alive"
        );
    }

    #[cfg(linux_x11)]
    #[test]
    fn permanent_x11_unknown_health_retains_owner_and_skips_delivery() {
        use clipmonger_platform::types::{AppId, Error, PasteTarget, PlatformHandle, Result};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        struct Engine {
            unknown: Arc<AtomicBool>,
            calls: Arc<AtomicUsize>,
            drops: Arc<AtomicUsize>,
        }
        impl Drop for Engine {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }
        impl super::PermanentX11Engine for Engine {
            fn serving_health(&self) -> Result<bool> {
                if self.unknown.load(Ordering::SeqCst) {
                    Err(Error::Unavailable("unknown".into()))
                } else {
                    Ok(true)
                }
            }
            fn deliver(
                &self,
                _: &PasteTarget,
                _: uuid::Uuid,
                _: &[(String, Vec<u8>)],
            ) -> Result<()> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }
        let (_dir, state) = fresh_state("permanent-engine-unknown");
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let id = uuid::Uuid::now_v7();
        let data = [("text/plain;charset=utf-8".into(), b"hello".to_vec())];
        let unknown = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        state
            .deliver_x11_with_factory(id, &target, &data, || {
                Ok(Box::new(Engine {
                    unknown: Arc::clone(&unknown),
                    calls: Arc::clone(&calls),
                    drops: Arc::clone(&drops),
                }))
            })
            .unwrap();
        unknown.store(true, Ordering::SeqCst);
        assert!(state
            .deliver_x11_with_factory(id, &target, &data, || panic!(
                "unknown must not replace owner"
            ))
            .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        unknown.store(false, Ordering::SeqCst);
        state
            .deliver_x11_with_factory(id, &target, &data, || {
                panic!("existing owner must be reused")
            })
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn permanent_owner_drops_presses_queued_during_blocking_delivery() {
        use clipmonger_platform::traits::HotkeyManager;
        use clipmonger_platform::types::{Affinity, HotkeyId, Result};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        #[derive(Default)]
        struct Scenario {
            registered: Vec<HotkeyId>,
            first_poll: bool,
            queued: Option<HotkeyId>,
            foreground: char,
        }
        struct Keys(Arc<Mutex<Scenario>>);
        impl HotkeyManager for Keys {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, id: HotkeyId, _: &str) -> Result<()> {
                if id != HotkeyId(1) {
                    self.0.lock().unwrap().registered.push(id);
                }
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn discard_pending(&mut self) -> Result<()> {
                self.0.lock().unwrap().queued = None;
                Ok(())
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                let mut scenario = self.0.lock().unwrap();
                if !scenario.first_poll {
                    scenario.first_poll = true;
                    return Ok(scenario.registered.clone());
                }
                if let Some(id) = scenario.queued.take() {
                    return Ok(vec![id]);
                }
                scenario.foreground = 'C';
                Ok(vec![scenario.registered[0]])
            }
        }
        let (_dir, state) = fresh_state("permanent-hotkey-busy-target");
        for (name, chord) in [("First", "ctrl+alt+j"), ("Second", "ctrl+alt+k")] {
            state.handle("permanent.create", &serde_json::json!({"group": "Work", "name": name, "hotkey": chord, "body": "secret"})).unwrap();
        }
        let stop = AtomicBool::new(false);
        let scenario = Arc::new(Mutex::new(Scenario {
            foreground: 'A',
            ..Scenario::default()
        }));
        let mut delivered = Vec::new();
        crate::popup::run_hotkeys(
            Some(Keys(Arc::clone(&scenario))),
            &stop,
            || Ok(Keys(Arc::clone(&scenario))),
            || state.popup_hotkey(),
            || {},
            |_| {},
            || panic!("popup"),
            |_| {},
            Some(&state),
            |_, _, pause| {
                let guard = scenario.lock().unwrap();
                let target = u64::from(u32::from(guard.foreground));
                let gesture = state.mint_gesture_token(Some(target)).unwrap();
                drop(guard);
                assert!(pause());
                let mut scenario = scenario.lock().unwrap();
                assert!(state.consume_gesture_token(gesture, now_ms(), Some(target)));
                delivered.push(scenario.foreground);
                if delivered.len() == 1 {
                    // A real press during the blocking paste is delivered after focus moves.
                    scenario.queued = Some(scenario.registered[0]);
                    scenario.foreground = 'B';
                } else if scenario.foreground == 'C' {
                    stop.store(true, Ordering::Relaxed);
                }
            },
        );
        assert_eq!(
            delivered,
            ['A', 'C'],
            "only a fresh later press may mint a gesture after delivery"
        );
    }

    #[test]
    fn permanent_owner_drain_failure_drops_manager_and_recovers() {
        use clipmonger_platform::traits::HotkeyManager;
        use clipmonger_platform::types::{Affinity, Error, HotkeyId, Result};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        struct Keys {
            fail_drain: bool,
            live: Arc<AtomicUsize>,
            id: Option<HotkeyId>,
        }
        impl Drop for Keys {
            fn drop(&mut self) {
                self.live.fetch_sub(1, Ordering::SeqCst);
            }
        }
        impl HotkeyManager for Keys {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, id: HotkeyId, _: &str) -> Result<()> {
                if id != HotkeyId(1) {
                    self.id = Some(id);
                }
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn discard_pending(&mut self) -> Result<()> {
                if self.fail_drain {
                    Err(Error::Unavailable("queue failed".into()))
                } else {
                    Ok(())
                }
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                Ok(vec![self.id.unwrap()])
            }
        }
        let (_dir, state) = fresh_state("permanent-hotkey-drain-failure");
        state.handle("permanent.create", &serde_json::json!({"group": "Work", "name": "One", "hotkey": "ctrl+alt+j", "body": "hello"})).unwrap();
        let stop = AtomicBool::new(false);
        let live = Arc::new(AtomicUsize::new(1));
        let mut attempts = 0;
        let mut statuses = Vec::new();
        let mut delivered = 0;
        crate::popup::run_hotkeys(
            Some(Keys {
                fail_drain: true,
                live: Arc::clone(&live),
                id: None,
            }),
            &stop,
            || {
                assert_eq!(
                    live.load(Ordering::SeqCst),
                    0,
                    "failed owner must be dropped before replacement"
                );
                live.fetch_add(1, Ordering::SeqCst);
                attempts += 1;
                Ok(Keys {
                    fail_drain: false,
                    live: Arc::clone(&live),
                    id: None,
                })
            },
            || state.popup_hotkey(),
            || {},
            |status| statuses.push(status),
            || panic!("popup"),
            |_| {},
            Some(&state),
            |_, _, pause| {
                if !pause() {
                    return;
                }
                delivered += 1;
                if delivered == 1 {
                    stop.store(true, Ordering::Relaxed);
                }
            },
        );
        assert_eq!(attempts, 1);
        assert_eq!(delivered, 1);
        assert!(statuses.iter().any(
            |s| matches!(s, crate::popup::ChordStatus::Refused(why) if why.contains("queue failed"))
        ));
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn permanent_delivery_runs_without_active_native_bindings() {
        use clipmonger_platform::traits::HotkeyManager;
        use clipmonger_platform::types::{Affinity, HotkeyId, Result};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;
        struct Keys {
            live: Arc<AtomicUsize>,
            id: Option<HotkeyId>,
        }
        impl Drop for Keys {
            fn drop(&mut self) {
                self.live.fetch_sub(1, Ordering::SeqCst);
            }
        }
        impl HotkeyManager for Keys {
            const AFFINITY: Affinity = Affinity::Worker;
            fn register(&mut self, id: HotkeyId, _: &str) -> Result<()> {
                if id != HotkeyId(1) {
                    self.id = Some(id);
                }
                Ok(())
            }
            fn unregister(&mut self, _: HotkeyId) -> Result<()> {
                Ok(())
            }
            fn discard_pending(&mut self) -> Result<()> {
                Ok(())
            }
            fn poll(&mut self, _: Duration) -> Result<Vec<HotkeyId>> {
                Ok(vec![self.id.unwrap()])
            }
        }
        let (_dir, state) = fresh_state("permanent-pause-bindings");
        state
            .handle(
                "permanent.create",
                &serde_json::json!({"group":"Work","name":"One","hotkey":"ctrl+alt+v","body":"hello"}),
            )
            .unwrap();
        let stop = AtomicBool::new(false);
        let live = Arc::new(AtomicUsize::new(1));
        crate::popup::run_hotkeys(
            Some(Keys {
                live: Arc::clone(&live),
                id: None,
            }),
            &stop,
            || unreachable!(),
            || state.popup_hotkey(),
            || {},
            |_| {},
            || panic!("popup"),
            |_| {},
            Some(&state),
            |_, _, pause| {
                assert_eq!(
                    live.load(Ordering::SeqCst),
                    1,
                    "press target is captured while the owner is live"
                );
                assert!(pause());
                assert_eq!(
                    live.load(Ordering::SeqCst),
                    0,
                    "native bindings must be gone before delivery"
                );
                stop.store(true, Ordering::Relaxed);
            },
        );
    }

    #[test]
    fn permanent_exec_refuses_hand_seeded_macro_row() {
        let (dir, state) = fresh_state("perm-macro-exec");
        let macro_id = uuid::Uuid::now_v7();
        let conn = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).expect("raw db");
        conn.execute_batch("INSERT OR IGNORE INTO perm_groups(name, system) VALUES('Work', 0);")
            .expect("seed group");
        conn.execute(
            "INSERT INTO permanents(id, grp, name, hotkey, kind, body, js, rev_ms, rev_dev, rev_ctr) \
             VALUES(?1, 'Work', 'OldMacro', NULL, 'Macro', 'MACRO-BODY-SECRET', NULL, 1, 'dev', 0)",
            [macro_id.to_string()],
        )
        .expect("seed macro row");
        drop(conn);
        let err = state
            .handle(
                "permanent.exec",
                &serde_json::json!({"id": macro_id.to_string()}),
            )
            .expect_err("a macro needs the macro runner, which this state has not");
        assert_eq!(err.code, "unavailable", "got {err:?}");
        assert!(
            !err.message.contains("MACRO-BODY-SECRET"),
            "stored body must never appear in error text: {}",
            err.message
        );
    }

    #[test]
    fn permanent_delivery_uses_literal_payload_and_releases_store_before_paste() {
        let (_dir, state) = fresh_state("permanent-delivery-snapshot");
        let created = state.handle("permanent.create", &serde_json::json!({
            "group": "Work", "name": "Literal", "hotkey": "ctrl+alt+j", "body": "[RUN] literal"
        })).unwrap();
        let id_text = created["permanent"]["id"].as_str().unwrap();
        let id = uuid::Uuid::parse_str(id_text).unwrap();
        assert!(state
            .execute_permanent_with(id, Some("ctrl+alt+k"), |_| -> Result<(), _> {
                panic!("a stale registration must not reach the paste engine")
            })
            .is_err());
        state
            .execute_permanent_with(id, Some("ctrl+alt+j"), |payloads| {
                assert_eq!(
                    payloads,
                    &[(
                        "text/plain;charset=utf-8".to_string(),
                        b"[RUN] literal".to_vec()
                    )]
                );
                assert_eq!(
                    state
                        .handle("permanent.delete", &serde_json::json!({"id": id_text}))
                        .unwrap()["deleted"],
                    true
                );
                Ok(())
            })
            .unwrap();
        let mut delivered = false;
        assert!(state
            .execute_permanent_with(id, Some("ctrl+alt+j"), |_| {
                delivered = true;
                Ok(())
            })
            .is_err());
        assert!(
            !delivered,
            "a deleted permanent must not reach the paste engine"
        );
    }

    #[cfg(linux_x11)]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercise the same captured target across delivery refusal paths"
    )]
    fn permanent_x11_route_delivers_foreground_target_and_literal_payload() {
        use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle};
        use std::cell::Cell;
        let (_dir, state) = fresh_state("permanent-x11-route");
        let created = state.handle("permanent.create", &serde_json::json!({
            "group": "Work", "name": "Greeting", "hotkey": "ctrl+alt+j", "body": "[RUN] literal"
        })).unwrap();
        let id = uuid::Uuid::parse_str(created["permanent"]["id"].as_str().unwrap()).unwrap();
        let target = PasteTarget {
            app: AppId {
                exe: "editor".into(),
                title_hash: 12,
            },
            window_title_hash: 12,
            handle: PlatformHandle::X11Window(42),
            captured_ms: now_ms(),
        };
        let delivered = Cell::new(false);
        DaemonState::route_permanent(
            "x11",
            || panic!("wrong backend"),
            || {
                state.press_x11_with(
                    id,
                    "ctrl+alt+j",
                    || Ok(target.clone()),
                    &mut || true,
                    || Ok(()),
                    |_| true,
                    |_, actual, payloads| {
                        assert_eq!(actual, &target);
                        assert_eq!(
                            payloads,
                            &[(
                                "text/plain;charset=utf-8".to_string(),
                                b"[RUN] literal".to_vec()
                            )]
                        );
                        delivered.set(true);
                        Ok(())
                    },
                );
            },
        );
        assert!(
            delivered.get(),
            "X11 hotkey must reach its engine with the captured target"
        );
        delivered.set(false);
        let focus = Cell::new(true);
        state.press_x11_with(
            id,
            "ctrl+alt+j",
            || Ok(target.clone()),
            &mut || true,
            || {
                focus.set(false);
                Ok(())
            },
            |_| focus.get(),
            |_, _, _| {
                delivered.set(true);
                Ok(())
            },
        );
        assert!(
            !delivered.get(),
            "focus change while waiting must cancel delivery"
        );
        state.press_x11_with(
            id,
            "ctrl+alt+j",
            || Ok(target.clone()),
            &mut || true,
            || Err(clipmonger_platform::types::Error::Denied("held".into())),
            |_| true,
            |_, _, _| {
                delivered.set(true);
                Ok(())
            },
        );
        assert!(
            !delivered.get(),
            "modifier timeout must cancel before delivery"
        );
        state.press_x11_with(
            id,
            "ctrl+alt+j",
            || Ok(target.clone()),
            &mut || false,
            || panic!("wait after failed pause"),
            |_| true,
            |_, _, _| {
                delivered.set(true);
                Ok(())
            },
        );
        assert!(!delivered.get(), "failed pause must cancel before delivery");
        let mut updated = created["permanent"].clone();
        updated["hotkey"] = serde_json::json!("ctrl+alt+k");
        state.press_x11_with(
            id,
            "ctrl+alt+j",
            || {
                state
                    .handle(
                        "permanent.update",
                        &serde_json::json!({"permanent": updated}),
                    )
                    .unwrap();
                Ok(target.clone())
            },
            &mut || true,
            || Ok(()),
            |_| true,
            |_, _, _| {
                delivered.set(true);
                Ok(())
            },
        );
        assert!(
            !delivered.get(),
            "a chord changed during target capture cannot fire"
        );
    }

    #[test]
    fn caps_extension_note_only_on_gnome() {
        use clipmonger_platform::types::{BackendCaps, Level, PasteCaps, PasteStrategy};
        let caps = CapsAggregator::for_desktop(false);
        caps.set_extension_connected(false);
        let gnome_noted = |snapshot: &Value| {
            snapshot
                .to_string()
                .contains("gnome extension disconnected")
        };
        assert!(!gnome_noted(&caps.snapshot()), "skeleton snapshot");
        caps.register_backend(
            "wayland",
            BackendCaps {
                monitor: Level::Full,
                transfer: Level::Full,
                hotkey: Level::Full,
                paste: PasteCaps {
                    level: Level::Full,
                    strategy: PasteStrategy::WriteAndToast,
                    reason: String::new(),
                },
                tray: Level::Unavailable,
                autostart: true,
                primary_selection: false,
                notes: Vec::new(),
            },
        );
        assert!(!gnome_noted(&caps.snapshot()), "typed snapshot");
        let gnome = CapsAggregator::for_desktop(true);
        gnome.set_extension_connected(false);
        assert!(gnome_noted(&gnome.snapshot()));
    }

    #[test]
    fn caps_extension_flip_marks_gnome_unavailable() {
        let caps = CapsAggregator::for_desktop(cfg!(target_os = "linux"));
        assert_eq!(
            caps.snapshot()
                .get("extension_connected")
                .and_then(Value::as_bool),
            Some(false),
            "no extension has connected yet"
        );
        caps.set_extension_connected(true);
        let connected = caps.snapshot();
        assert_eq!(
            connected
                .get("extension_connected")
                .and_then(Value::as_bool),
            Some(true)
        );
        caps.set_extension_connected(false);
        let flipped = caps.snapshot();
        assert_eq!(
            flipped.get("extension_connected").and_then(Value::as_bool),
            Some(false)
        );
        let gnome_noted = flipped
            .get("notes")
            .and_then(Value::as_array)
            .is_some_and(|notes| {
                notes
                    .iter()
                    .any(|note| note.as_str().unwrap_or_default().contains("gnome"))
            });
        if cfg!(target_os = "linux") {
            assert!(
                gnome_noted,
                "flipped snapshot must note the gnome entry, got: {flipped}"
            );
        } else {
            assert!(
                !gnome_noted,
                "non-Linux snapshot must not note gnome, got: {flipped}"
            );
        }
        assert_eq!(
            flipped
                .get("monitor")
                .and_then(|m| m.get("level"))
                .and_then(Value::as_str),
            Some("degraded")
        );
    }

    #[test]
    fn retention_limits_halve_under_strict_and_never_zero() {
        let mut config = clipmonger_core::Config::default();
        let limits = super::retention_limits(&config);
        assert_eq!(
            (
                limits.max_items,
                limits.max_store_bytes,
                limits.max_age_days
            ),
            (750, 512 * 1024 * 1024, 0)
        );
        config.privacy.strict = true;
        config.history.max_age_days = 1;
        let limits = super::retention_limits(&config);
        assert_eq!(
            (
                limits.max_items,
                limits.max_store_bytes,
                limits.max_age_days
            ),
            (375, 256 * 1024 * 1024, 1)
        );
        config.history.max_items = 0;
        config.history.max_store_bytes = 0;
        config.history.max_age_days = 0;
        let limits = super::retention_limits(&config);
        assert!(limits.max_items > 1 << 60 && limits.max_store_bytes > 1 << 60);
        assert_eq!(limits.max_age_days, 0);
    }

    #[test]
    fn ingest_enforces_max_items_oldest_first() {
        let dir =
            TestDir(std::env::temp_dir().join(format!("cm-retention-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir);
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let mut config = clipmonger_core::Config::default();
        config.history.max_items = 2;
        let state = DaemonState::with_config(store, config);
        for text in ["first", "second", "third"] {
            assert!(state.ingest_capture(
                "windows",
                false,
                &[("text/plain".to_string(), text.as_bytes().to_vec())]
            ));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut texts = history_texts(&state);
        texts.sort();
        assert_eq!(texts, vec!["second".to_string(), "third".to_string()]);
    }

    #[test]
    fn scheduled_retention_expires_old_clips_without_a_capture() {
        let dir = TestDir(
            std::env::temp_dir().join(format!("cm-retention-scheduled-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir);
        let store = clipmonger_core::Store::open(&dir).expect("store");
        let mut config = clipmonger_core::Config::default();
        config.history.max_age_days = 1;
        let state = DaemonState::with_config(store, config);
        for text in ["old", "new"] {
            assert!(state.ingest_capture(
                "windows",
                false,
                &[("text/plain".to_string(), text.as_bytes().to_vec())]
            ));
        }
        // Age one clip past the cap behind the daemon's back.
        let db = rusqlite::Connection::open(dir.join("clipstore.sqlite3")).expect("db");
        let three_days = 3 * 86_400_000_i64;
        // Age counts from the last use; the first capture is the oldest. Both
        // captures can share a millisecond, and ids are creation-ordered.
        db.execute(
            "UPDATE clips SET last_used_ms = last_used_ms - ?1 WHERE id = \
             (SELECT id FROM clips ORDER BY created_ms ASC, id ASC LIMIT 1)",
            rusqlite::params![three_days],
        )
        .expect("backdate");
        drop(db);
        assert_eq!(state.enforce_retention_now().expect("retention"), 1);
        assert_eq!(history_texts(&state), vec!["new".to_string()]);
        assert_eq!(state.enforce_retention_now().expect("retention"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn db_info_and_compact_over_ipc() {
        let (dir, state) = fresh_state("db-info");
        assert!(state.ingest_capture(
            "windows",
            false,
            &[("text/plain".to_string(), b"hello".to_vec())]
        ));
        let info = state.handle("db.info", &serde_json::json!({})).unwrap();
        assert_eq!(info["clips"], 1);
        assert!(info["schema"].as_u64().unwrap() >= 1);
        assert!(info.get("health").is_none(), "no check unless asked");
        let checked = state
            .handle("db.info", &serde_json::json!({"check": true}))
            .unwrap();
        assert_eq!(checked["health"], "ok");
        let compacted = state.handle("db.compact", &serde_json::json!({})).unwrap();
        assert!(compacted["after"].as_u64().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_list_stays_under_the_frame_limit_with_large_texts() {
        let (dir, state) = fresh_state("list-budget");
        for n in 0..40 {
            let text = format!("{n} {}", "x".repeat(60 * 1024));
            assert!(state.ingest_capture(
                "windows",
                false,
                &[("text/plain".to_string(), text.into_bytes())]
            ));
        }
        let reply = state
            .handle("history.list", &serde_json::json!({}))
            .expect("list");
        let size = serde_json::to_vec(&reply).unwrap().len();
        assert!(size <= super::HISTORY_LIST_BUDGET + 64, "{size} bytes");
        assert_eq!(reply["truncated"], true);
        let clips = reply["clips"].as_array().unwrap();
        assert!(!clips.is_empty() && clips.len() < 40, "{}", clips.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Store `texts`, oldest first.
    fn store_texts(state: &super::DaemonState, texts: &[&str]) {
        for text in texts {
            assert!(state.ingest_capture(
                "windows",
                false,
                &[("text/plain".to_string(), text.as_bytes().to_vec())]
            ));
        }
    }

    /// The row is a marked prefix of `text` that fills the budget.
    fn assert_cut_row(row: &serde_json::Value, text: &str) {
        assert_eq!(row["search_text_cut"], true);
        let cut = row["search_text"].as_str().unwrap();
        assert!(text.starts_with(cut) && cut.len() < text.len());
        // Still longer than the preview, so no reader takes it for complete.
        assert!(cut.len() > row["preview"].as_str().unwrap().len());
        let size = serde_json::to_vec(row).unwrap().len();
        assert!(size <= super::HISTORY_LIST_BUDGET, "{size} bytes");
        assert!(size > super::HISTORY_LIST_BUDGET - 8, "{size} bytes");
    }

    #[test]
    fn history_list_cuts_a_clip_too_large_for_a_page_and_pages_past_it() {
        // Plain, and text that grows several times over when escaped.
        for (name, text) in [
            ("list-cut", "x".repeat(900 * 1024)),
            (
                "list-cut-escaped",
                "\u{1}\"\\\n\u{e9}\u{20ac}".repeat(60 * 1024),
            ),
        ] {
            let (_dir, state) = fresh_state(name);
            store_texts(&state, &["older", &text]);
            let first = state
                .handle("history.list", &serde_json::json!({}))
                .expect("list");
            assert_eq!(first["clips"].as_array().unwrap().len(), 1, "{name}");
            assert_eq!(first["truncated"], true);
            assert_cut_row(&first["clips"][0], &text);
            assert!(serde_json::to_vec(&first).unwrap().len() < 1_048_576);
            let next = state
                .handle("history.list", &serde_json::json!({"offset": 1}))
                .expect("list");
            assert_eq!(next["clips"][0]["search_text"], "older");
            assert!(next["clips"][0].get("search_text_cut").is_none());
            assert_eq!(next["truncated"], false);
        }
    }

    #[test]
    fn history_get_without_plain_text_stays_under_the_frame_limit() {
        let (_dir, state) = fresh_state("get-cut");
        let text = "line\n".repeat(2 * 1024 * 1024 / 5);
        store_texts(&state, &[&text]);
        // Not through `history.list`, whose own bound is tested above.
        let id = state
            .store_read()
            .unwrap()
            .as_ref()
            .unwrap()
            .list_history(1, 0, false)
            .unwrap()[0]
            .id;
        let reply = state
            .handle("history.get", &serde_json::json!({"clip": id}))
            .expect("get");
        let size = serde_json::to_vec(&reply).unwrap().len();
        assert!(size < 1_048_576, "{size} bytes");
        assert_cut_row(&reply["clip"], &text);
    }

    /// Bytes of the response line carrying `result`.
    fn line_len(result: &serde_json::Value) -> usize {
        serde_json::to_vec(&clipmonger_ipc::proto::Envelope {
            v: "ipc/v1".into(),
            id: uuid::Uuid::nil().to_string(),
            kind: clipmonger_ipc::proto::FrameKind::Res,
            method: None,
            params: None,
            result: Some(result.clone()),
            error: None,
            seq: Some(u64::MAX),
        })
        .unwrap()
        .len()
    }

    fn assert_fits(reply: &serde_json::Value) {
        let size = line_len(reply);
        assert!(
            size <= clipmonger_ipc::proto::MAX_LINE_BYTES,
            "{size} bytes"
        );
    }

    #[test]
    fn permanent_groups_are_paged_under_the_frame_limit() {
        let (dir, state) = fresh_state("group-pages");
        let groups = |params: serde_json::Value| state.handle("permanent.groups", &params).unwrap();
        state
            .handle("permanent.group_create", &serde_json::json!({"name": "a"}))
            .unwrap();
        assert_eq!(
            groups(serde_json::json!({})),
            serde_json::json!({"groups": [{"name": "a", "system": false, "count": 0}]})
        );
        for n in 0..40 {
            let name = format!("g{n:02}{}", "x".repeat(30 * 1024));
            as_saved_before(
                &dir,
                "INSERT INTO perm_groups(name, system) VALUES(?1, 0)",
                &name,
            );
        }
        let mut reply = groups(serde_json::json!({}));
        let mut names = Vec::new();
        let mut offset = 0;
        loop {
            assert_fits(&reply);
            let page = reply["groups"].as_array().unwrap();
            names.extend(page.iter().map(|g| g["name"].as_str().unwrap().to_string()));
            let Some(next) = reply["next_offset"].as_u64() else {
                break;
            };
            assert!(next > offset);
            offset = next;
            reply = groups(serde_json::json!({"offset": offset}));
        }
        assert!(offset > 0);
        assert_eq!(names.len(), 41);
        names.dedup();
        assert_eq!(names.len(), 41);
    }

    #[test]
    fn an_omitted_macro_still_says_whether_it_needs_a_clicked_clip() {
        let (dir, state) = fresh_state("omit-needs-clip");
        let filler = "x".repeat(2 * 1024 * 1024);
        for (name, start) in [("Menu", "[INDEX=$i]"), ("Anywhere", "[TAB]")] {
            let created = state
                .handle(
                    "permanent.create",
                    &serde_json::json!({"group": "Work", "name": name, "body": "x"}),
                )
                .unwrap();
            let mut clip = created["permanent"].clone();
            clip["kind"] = "Macro".into();
            state
                .handle("permanent.update", &serde_json::json!({"permanent": clip}))
                .unwrap();
            as_saved_before(
                &dir,
                &format!("UPDATE permanents SET body=?1 WHERE name='{name}'"),
                &format!("{start}{filler}"),
            );
        }
        let listed = state
            .handle(
                "permanent.list",
                &serde_json::json!({"omit_large_bodies": true}),
            )
            .unwrap();
        let needs: Vec<_> = listed["permanents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (row["name"].clone(), row["needs_clip"].clone()))
            .collect();
        assert_eq!(
            needs,
            [
                ("Anywhere".into(), false.into()),
                ("Menu".into(), true.into())
            ]
        );
    }

    #[test]
    fn a_body_too_large_to_list_is_omitted_on_request_and_never_overwritten() {
        // Too large as stored, and only once escaped.
        for (tag, body) in [
            ("omit-plain", "x".repeat(2 * 1024 * 1024)),
            ("omit-escaped", "\u{1}".repeat(200 * 1024)),
        ] {
            let (dir, state) = fresh_state(tag);
            let created = state
                .handle(
                    "permanent.create",
                    &serde_json::json!({
                        "group": "Work", "name": "Big", "hotkey": "ctrl+alt+1", "body": "x"
                    }),
                )
                .unwrap();
            as_saved_before(&dir, "UPDATE permanents SET body=?1", &body);
            let id = created["permanent"]["id"].as_str().unwrap().to_string();
            let old = state
                .handle("permanent.list", &serde_json::json!({}))
                .unwrap();
            assert_eq!(old["permanents"], serde_json::json!([]), "{tag}");
            assert_eq!(old["oversized"], 1);

            let listed = state
                .handle(
                    "permanent.list",
                    &serde_json::json!({"omit_large_bodies": true}),
                )
                .unwrap();
            assert_fits(&listed);
            assert_eq!(listed["oversized"], 0, "{tag}");
            let row = &listed["permanents"][0];
            assert_eq!(row["id"], id.as_str());
            assert_eq!(row["name"], "Big");
            assert_eq!(row["body"], "");
            assert_eq!(row["body_omitted"], true);
            // Enough of it to search, cut between two characters.
            let search = row["search_body"].as_str().unwrap_or_default();
            assert!(
                body.starts_with(search) && search.len() <= 64 * 1024,
                "{tag}"
            );
            assert!(search.len() > 60 * 1024, "{tag}: {}", search.len());
            assert_eq!(listed["extra_hotkeys"], serde_json::json!([]));

            let mut edited = row.clone();
            edited["body"] = "replaced".into();
            state
                .handle(
                    "permanent.update",
                    &serde_json::json!({"permanent": edited}),
                )
                .expect_err("the body was never sent");
            let stored = state
                .store_read()
                .unwrap()
                .as_ref()
                .unwrap()
                .get_permanent(id.parse().unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(stored.body, body, "{tag}");
            let deleted = state
                .handle("permanent.delete", &serde_json::json!({"id": id}))
                .unwrap();
            assert_eq!(deleted["deleted"], true);
        }
    }

    /// Runs `sql` on the profile, for what only an older version saved.
    fn as_saved_before(profile: &std::path::Path, sql: &str, value: &str) {
        rusqlite::Connection::open(profile.join("clipstore.sqlite3"))
            .unwrap()
            .execute(sql, [value])
            .unwrap();
    }

    /// A clip whose metadata alone is too large for one line.
    fn store_huge_metadata(state: &super::DaemonState, text: &str) -> uuid::Uuid {
        let id = uuid::Uuid::now_v7();
        let clip: clipmonger_core::model::Clip = serde_json::from_value(serde_json::json!({
            "id": id,
            "created_ms": 1,
            "source_app": "\u{1}".repeat(300 * 1024),
            "source_os": "linux",
            "preview": "p",
            "search_text": text,
            "rev": {"wall_ms": 1, "dev": "d", "ctr": 1},
            "last_used_ms": i64::MAX,
        }))
        .unwrap();
        let mut payloads = vec![("text/plain".to_string(), b"hello".to_vec())];
        payloads.extend((0..2000).map(|n| {
            (
                format!("application/x-{n:04}-{}", "f".repeat(600)),
                b"z".to_vec(),
            )
        }));
        state
            .store_read()
            .unwrap()
            .as_ref()
            .unwrap()
            .insert_clip(&clip, &payloads)
            .unwrap();
        id
    }

    #[test]
    fn history_get_and_list_answer_for_a_clip_with_huge_metadata() {
        let (_dir, state) = fresh_state("huge-metadata");
        store_texts(&state, &["older"]);
        let id = store_huge_metadata(&state, "hello");
        for params in [
            serde_json::json!({"clip": id}),
            serde_json::json!({"clip": id, "plain_text": true}),
        ] {
            let reply = state.handle("history.get", &params).unwrap();
            assert_fits(&reply);
            assert_eq!(reply["fields_cut"], true);
            assert_eq!(reply["clip"]["id"], serde_json::json!(id));
            let formats = reply["clip"]["formats"].as_array().unwrap();
            assert!(!formats.is_empty() && formats.len() < 2001);
            assert!(formats.iter().any(|f| f == "text/plain"));
            serde_json::from_value::<clipmonger_core::model::Clip>(reply["clip"].clone()).unwrap();
        }
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        assert_fits(&listed);
        let row = &listed["clips"][0];
        assert_eq!(row["id"], serde_json::json!(id));
        assert_eq!(row["fields_cut"], true);
        assert_eq!(row["search_text"], "hello");
        assert_eq!(listed["clips"][1]["search_text"], "older");
        assert!(listed["clips"][1].get("fields_cut").is_none());
    }

    #[test]
    fn a_clip_with_huge_metadata_and_text_does_not_stop_the_paging() {
        let (_dir, state) = fresh_state("huge-metadata-text");
        store_texts(&state, &["older"]);
        let id = store_huge_metadata(&state, &"x".repeat(2 * 1024 * 1024));
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        assert_fits(&listed);
        let row = &listed["clips"][0];
        assert_eq!(row["id"], serde_json::json!(id));
        assert_eq!(row["fields_cut"], true);
        assert_eq!(row["search_text_cut"], true);
        let next = state
            .handle("history.list", &serde_json::json!({"offset": 1}))
            .unwrap();
        assert_eq!(next["clips"][0]["search_text"], "older");
    }

    #[test]
    fn history_get_reports_the_length_of_a_text_that_escapes_past_the_line() {
        let (_dir, state) = fresh_state("get-escaped-text");
        let text = "\u{1}".repeat(200 * 1024);
        store_texts(&state, &[&text]);
        let listed = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        let reply = state
            .handle(
                "history.get",
                &serde_json::json!({
                    "clip": listed["clips"][0]["id"],
                    "plain_text": true,
                    "plain_text_max_bytes": 256 * 1024
                }),
            )
            .unwrap();
        assert_fits(&reply);
        assert_eq!(reply["plain_text_len"], text.len());
        assert!(reply.get("plain_text").is_none());
    }

    #[test]
    fn missing_gesture_is_audited_without_degrading_paste() {
        let (dir, state) = fresh_state("gesture-refusal");
        state.set_profile_dir(&dir);
        let paste_level = |state: &DaemonState| {
            state.caps_snapshot()["paste"]["level"]
                .as_str()
                .map(str::to_string)
        };
        state.audit_elevation_refused("missing or invalid gesture token");
        assert!(!state.elevation_refused());
        assert_eq!(paste_level(&state).as_deref(), Some("unavailable"));
        let audit = std::fs::read_to_string(dir.join("audit.log")).expect("audit.log");
        assert!(
            audit.contains("\"action\":\"elevation_refused\"")
                && audit.contains("missing or invalid gesture token"),
            "refusal must still be audited, got: {audit}"
        );
        // A refused UAC prompt still latches caps paste Degraded.
        state.note_elevation_refused("elevation refused: UAC cancelled");
        assert!(state.elevation_refused());
        assert_eq!(paste_level(&state).as_deref(), Some("degraded"));
    }

    #[test]
    fn fnv_hex_vectors_include_leading_zero_padding() {
        assert_eq!(super::fnv_hex(b""), "cbf29ce484222325");
        assert_eq!(super::fnv_hex(b"a"), "af63dc4c8601ec8c");
        assert_eq!(super::fnv_hex(b"foobar"), "85944171f73967e8");
        assert_eq!(super::fnv_hex(b"fo"), "08985907b541d342");
        assert!(
            super::fnv_hex(b"fo").starts_with('0'),
            "fo vector must prove zero padding"
        );
        assert_eq!(
            super::fnv_hex(b"fo"),
            format!("{:016x}", clipmonger_core::hash::fnv1a64(b"fo"))
        );
    }

    #[test]
    fn fnv_hex_via_core_helper_matches_consumers() {
        for (input, expected) in [
            ("", "cbf29ce484222325"),
            ("a", "af63dc4c8601ec8c"),
            ("foobar", "85944171f73967e8"),
            ("fo", "08985907b541d342"),
        ] {
            assert_eq!(super::fnv_hex(input.as_bytes()), expected);
            assert_eq!(
                super::fnv_hex(input.as_bytes()),
                format!("{:016x}", clipmonger_core::hash::fnv1a64(input.as_bytes()))
            );
        }
    }
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod restore_tests;

#[cfg(test)]
mod oversize_source_controls {
    use super::test_dir::TestDir;
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn state() -> (TestDir, DaemonState) {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "cm-task71-private-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        let store = Store::open(&path).unwrap();
        let mut cfg = clipmonger_core::Config::default();
        cfg.monitor.max_bytes = 4;
        (TestDir(path), DaemonState::with_config(store, cfg))
    }

    fn entry(mime: &str) -> [OversizeEntry; 1] {
        [OversizeEntry {
            mime: mime.to_string(),
            bytes_hint: Some(5),
        }]
    }

    #[test]
    fn a_removed_oversized_copy_made_again_is_stored() {
        let (_path, state) = state();
        let copy = |origin: &str, now: i64| {
            state
                .ingest_oversize_with(origin, &entry("image/png"), now, || {
                    clipmonger_core::entropy::random_u64()
                })
                .unwrap()
        };
        assert!(copy("x11", 1_000));
        let list = state
            .handle("history.list", &serde_json::json!({"limit": 10}))
            .unwrap();
        state
            .handle(
                "history.delete",
                &serde_json::json!({"clip": list["clips"][0]["id"]}),
            )
            .unwrap();
        // The other capture path reports the new copy first.
        assert!(copy("gnome", 1_500));
        assert!(!copy("x11", 1_600), "one row for one copy");
    }

    #[test]
    fn same_millisecond_uses_entropy_and_collision_refuses_without_overwrite() {
        let (_path, state) = state();
        let now = 1234;
        let mut first = [1, 2].into_iter();
        assert!(state
            .ingest_oversize_with("windows", &entry("image/png"), now, || Ok(first
                .next()
                .expect("two entropy draws")))
            .unwrap());
        let original = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap()["clips"][0]
            .clone();
        let mut collision = [1, 2].into_iter();
        let error = state
            .ingest_oversize_with("windows", &entry("text/html"), now, || {
                Ok(collision.next().expect("two entropy draws"))
            })
            .expect_err("colliding stub ID must not overwrite");
        assert!(error.message.contains("ID already exists"));
        assert_eq!(
            state
                .handle("history.list", &serde_json::json!({}))
                .unwrap()["clips"],
            serde_json::json!([original])
        );
        let mut second = [3, 4].into_iter();
        assert!(state
            .ingest_oversize_with("windows", &entry("text/html"), now, || Ok(second
                .next()
                .expect("two entropy draws")))
            .unwrap());
        let rows = state
            .handle("history.list", &serde_json::json!({}))
            .unwrap();
        let rows = rows["clips"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["created_ms"], rows[1]["created_ms"]);
        assert_ne!(rows[0]["id"], rows[1]["id"]);
    }

    #[test]
    fn one_oversized_copy_reported_twice_stores_one_stub() {
        let (_path, state) = state();
        let ids = Cell::new(10);
        let draw = || {
            ids.set(ids.get() + 1);
            Ok(ids.get())
        };
        let ingest = |origin: &str, mime: &str, now: i64| {
            state
                .ingest_oversize_with(origin, &entry(mime), now, draw)
                .unwrap()
        };
        assert!(ingest("x11", "image/png", 1_000));
        assert!(
            !ingest("gnome", "image/png", 1_150),
            "the extension's report of the same copy"
        );
        assert!(
            ingest("x11", "image/png", 1_300),
            "the same path reporting again is a new copy"
        );
        assert!(
            ingest("gnome", "text/html", 1_400),
            "other formats are another copy"
        );
        assert!(ingest("gnome", "image/png", 9_000), "outside the window");
        assert_eq!(
            state
                .handle("history.list", &serde_json::json!({}))
                .unwrap()["clips"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn the_text_of_a_sensitive_copy_is_not_stored_when_offered_again() {
        let (_path, state) = state();
        state.sensitive_text.lock().unwrap().private[0] = Some(sensitive_text_hash(b"hunter2\0"));
        let text = |t: &[u8]| vec![("text/plain;charset=utf-8".to_string(), t.to_vec())];
        assert!(state.sensitive_text_echo("x11", &text(b"hunter2")));
        assert!(!state
            .ingest_capture_checked("gnome", false, &text(b"hunter2"))
            .unwrap());
        assert!(!state
            .ingest_capture_checked("x11", false, &text(b"hunter2\0"))
            .unwrap());
        assert!(state
            .ingest_capture_checked("x11", false, &text(b"ordinary"))
            .unwrap());
    }

    #[test]
    fn a_png_read_without_its_signature_is_refused() {
        assert!(plausible_payload("image/png", b"\x89PNG\r\n\x1a\nrest"));
        assert!(!plausible_payload("image/png", &[0x9d, 0x66, 0xd4, 0x9b]));
        assert!(!plausible_payload("image/png", b""));
        assert!(plausible_payload("text/plain", b"anything"));
    }

    #[test]
    fn repeat_stub_uses_copy_identity_metadata_and_the_bridge_window() {
        let seen = |origin: &str, mime: &str, at_ms: i64| StubSeen {
            origin: origin.to_string(),
            mimes: vec![mime.to_string()],
            metadata: mime.to_string(),
            copy: None,
            at_ms,
        };
        let last = seen("x11", "image/png", 1_000);
        assert!(!repeat_stub(None, &seen("gnome", "image/png", 1_000)));
        assert!(repeat_stub(Some(&last), &seen("gnome", "image/png", 1_000)));
        assert!(repeat_stub(Some(&last), &seen("gnome", "image/png", 2_999)));
        assert!(!repeat_stub(
            Some(&last),
            &seen("gnome", "image/png", 3_000)
        ));
        assert!(!repeat_stub(Some(&last), &seen("x11", "image/png", 1_100)));
        let identified = StubSeen {
            copy: Some("copy-1".into()),
            ..last.clone()
        };
        let later = StubSeen {
            at_ms: 10_000,
            ..identified.clone()
        };
        assert!(repeat_stub(Some(&identified), &later));
        let different = StubSeen {
            copy: Some("copy-2".into()),
            ..later
        };
        assert!(!repeat_stub(Some(&identified), &different));
        assert!(!repeat_stub(Some(&identified), &last));
        assert!(!repeat_stub(Some(&last), &identified));
        assert!(!repeat_stub(
            Some(&last),
            &seen("gnome", "text/html", 1_100)
        ));
        assert!(
            !repeat_stub(Some(&last), &seen("gnome", "image/png", 999)),
            "clock step back"
        );
    }

    #[test]
    fn repeat_stub_equal_identity_still_requires_metadata() {
        let last = StubSeen::new(
            "windows",
            &entry("text/plain"),
            Some("copy-1".into()),
            1_000,
        );
        let next = StubSeen {
            metadata: "different metadata".into(),
            ..last.clone()
        };
        assert!(!repeat_stub(Some(&last), &next));
    }

    #[test]
    fn repeat_stub_equal_identity_still_requires_mimes() {
        let last = StubSeen::new(
            "windows",
            &entry("text/plain"),
            Some("copy-1".into()),
            1_000,
        );
        // Keep metadata equal so this assertion independently guards the format check.
        let next = StubSeen {
            mimes: vec!["text/html".into()],
            ..last.clone()
        };
        assert!(!repeat_stub(Some(&last), &next));
    }

    #[test]
    fn entropy_failure_on_either_draw_has_no_store_write() {
        for fail_at in [0, 1] {
            let (path, state) = state();
            let draws = Cell::new(0);
            let error = state
                .ingest_oversize_with("windows", &entry("image/png"), 1234, || {
                    let at = draws.get();
                    draws.set(at + 1);
                    if at == fail_at {
                        Err(clipmonger_core::entropy::Error::UNSUPPORTED)
                    } else {
                        Ok(1)
                    }
                })
                .expect_err("entropy failure must propagate");
            assert_eq!(error.code, "unavailable");
            assert_eq!(
                state
                    .handle("history.list", &serde_json::json!({}))
                    .unwrap()["clips"]
                    .as_array()
                    .unwrap()
                    .as_slice(),
                [] as [serde_json::Value; 0]
            );
            let conn = rusqlite::Connection::open(path.join("clipstore.sqlite3")).unwrap();
            for table in ["clips", "clip_payloads", "clip_blobs", "clips_fts"] {
                assert_eq!(
                    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row
                        .get::<_, i64>(0))
                        .unwrap(),
                    0
                );
            }
        }
    }

    #[test]
    fn stored_stub_payload_reader_refuses_before_delivery_closure() {
        let (path, state) = state();
        assert!(state
            .ingest_oversize_checked("windows", &entry("image/png"))
            .unwrap());
        let store = Store::open(&path).unwrap();
        let clip = store.list_history(1, 0, false).unwrap().pop().unwrap();
        let (_, payloads) = store.get_clip(clip.id).unwrap().unwrap();
        let called = Cell::new(false);
        let error = with_pasteable_payloads(&payloads, || {
            called.set(true);
            Ok(())
        })
        .expect_err("actual shared paste gate refuses an empty stored clip");
        assert!(error.message.contains("no pasteable payload"));
        assert!(!called.get());
        state
            .paste_payloads(
                clipmonger_platform::types::ClipRef(clip.id),
                &payloads,
                &Value::Null,
            )
            .expect_err("production paste entry refuses on every feature set");
    }
}

#[cfg(test)]
mod thumbnail_endpoint_unit;

#[cfg(test)]
mod cli_add_tests;

#[cfg(test)]
mod clip_facts_tests;

mod cli_add;

#[cfg(test)]
mod cli_copy_tests;

#[cfg(test)]
mod office_split_tests;
#[cfg(test)]
mod owner_exit_tests;
#[cfg(all(test, linux_x11))]
mod primary_paste_tests;
#[cfg(test)]
mod startup_tests;

#[cfg(test)]
mod capture_minors_tests;

#[cfg(test)]
mod config_fallback_tests;
#[cfg(test)]
mod retention_status_tests;

#[cfg(test)]
mod status_note_tests;
