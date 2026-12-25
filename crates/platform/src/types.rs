//! Shared platform types: handles, capture events, caps, errors.

/// Linux clipboard marker used by password managers to request private handling.
pub const PASSWORD_HINT: &str = "x-kde-passwordManagerHint";

/// Thread-affinity declared per platform trait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affinity {
    /// May run on any blocking worker thread.
    Worker,
    /// Must run on the OS event-loop (main) thread.
    MainThread,
}

/// Clipboard kinds a monitor can subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscribeKind {
    /// Clipboard buffer.
    Clipboard,
    /// X11/Wayland primary selection only.
    Primary,
}

/// Registered hotkey identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeyId(pub u32);

/// One hotkey firing and any activation authority supplied with that event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HotkeyActivation {
    /// X11 server timestamp, if supplied by the backend.
    pub x11_time: Option<u32>,
    /// Wayland activation token, if supplied by the compositor.
    pub activation_token: Option<String>,
}

/// A hotkey firing with its own activation metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyEvent {
    /// Registered hotkey.
    pub id: HotkeyId,
    /// Metadata associated with this firing.
    pub activation: HotkeyActivation,
}

/// Foreground application identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppId {
    /// Executable name or bundle id.
    pub exe: String,
    /// Hash of the window title at capture time.
    pub title_hash: u64,
}

/// Opaque OS window/element handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformHandle {
    /// Win32 `HWND` value.
    WinHwnd(i64),
    /// X11 window id.
    X11Window(u64),
    /// Anything else (AX element, Wayland token, tests).
    Opaque(String),
}

/// Reference to a stored clip by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClipRef(pub uuid::Uuid);

/// One offered clipboard format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOffer {
    /// MIME type name.
    pub mime: String,
    /// Size hint in bytes, when known.
    pub bytes_hint: Option<u64>,
}

/// Where a capture event came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureOrigin {
    /// Clipboard buffer.
    Clipboard,
    /// X11/Wayland primary selection.
    Primary,
}

/// One monitor observation; `sensitive=true` means record NOTHING.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureEvent {
    /// Program identities observed by the monitor; empty when unknown.
    pub source_apps: Vec<String>,
    /// Native clipboard sequence binding for lazy capture reads, when available.
    pub native_sequence: Option<u32>,
    /// Existing selection observed when subscribing, rather than a new copy.
    pub initial: bool,
    /// Selection owner and server timestamp observed by the monitor, when known.
    pub selection_indicator: Option<String>,
    /// Formats available for lazy read.
    pub offers: Vec<FormatOffer>,
    /// Buffer the event came from.
    pub origin: CaptureOrigin,
    /// Honor-and-drop when true (F-104).
    pub sensitive: bool,
    /// The refusal is only because the program is on the denylist: no
    /// password hint or opt-out marker. Changes the reported reason alone.
    pub ignored_app: bool,
}

/// The one offer of [`CaptureEvent::emptied`].
const EMPTIED_MARKER: &str = "application/x-clipmonger-emptied";

impl CaptureEvent {
    /// The clipboard was left empty. Not a copy: there is nothing to read.
    #[must_use]
    pub fn emptied() -> Self {
        Self {
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            offers: vec![FormatOffer {
                mime: EMPTIED_MARKER.to_string(),
                bytes_hint: None,
            }],
            origin: CaptureOrigin::Clipboard,
            sensitive: false,
            ignored_app: false,
        }
    }

    /// Whether this is [`Self::emptied`].
    #[must_use]
    pub fn is_emptied(&self) -> bool {
        self.origin == CaptureOrigin::Clipboard
            && matches!(&self.offers[..], [offer] if offer.mime == EMPTIED_MARKER)
    }
}

/// Multi-format clipboard payload: `(mime, bytes)` pairs.
pub type PayloadMap = Vec<(String, Vec<u8>)>;

/// Where the pointer is and what is around it, for the screen-edge trigger.
/// Physical pixels, points on macOS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PointerSample {
    pub x: i32,
    pub y: i32,
    /// Any mouse button is held.
    pub button_down: bool,
    /// `(x, y, width, height)` of at least the monitor under the pointer and
    /// of any that continues past one of its edges.
    pub monitors: Vec<(i32, i32, i32, i32)>,
}

/// Paste destination captured BEFORE the popup opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteTarget {
    /// Application owning the target.
    pub app: AppId,
    /// Window title hash at capture time.
    pub window_title_hash: u64,
    /// OS window/element handle.
    pub handle: PlatformHandle,
    /// Capture time in ms.
    pub captured_ms: i64,
}

/// How a paste is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteStrategy {
    /// Synthetic keystrokes.
    UnicodeInject,
    /// Temporary clipboard write + restore guard.
    ClipboardRestore,
    /// Route via the elevated helper (Windows).
    ElevatedRoute,
    /// Write + toast when injection is impossible.
    WriteAndToast,
    /// GNOME extension assisted paste.
    ExtensionAssisted,
    /// No paste path on this backend.
    Unavailable,
}

/// Backend capability level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Fully working.
    Full,
    /// Working with limits (see `reason`/`notes`).
    Degraded,
    /// Not available (offline mode still serves history).
    Unavailable,
}

/// Paste capability: level + strategy, never mixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteCaps {
    /// Capability level.
    pub level: Level,
    /// Delivery strategy used at this level.
    pub strategy: PasteStrategy,
    /// Human-readable reason for degraded/unavailable.
    pub reason: String,
}

/// Full backend capability matrix reported at startup and on change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendCaps {
    /// Monitor capability.
    pub monitor: Level,
    /// Transfer capability.
    pub transfer: Level,
    /// Hotkey capability.
    pub hotkey: Level,
    /// Paste capability.
    pub paste: PasteCaps,
    /// Tray capability.
    pub tray: Level,
    /// OS autostart supported.
    pub autostart: bool,
    /// Primary selection supported.
    pub primary_selection: bool,
    /// Extra per-box notes.
    pub notes: Vec<String>,
}

/// Tray attention state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    /// Normal icon.
    Idle,
    /// Monitoring paused.
    Paused,
    /// Needs user attention.
    Attention,
}

/// Tray UI event surfaced to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    /// Icon activated (click).
    Activated,
    /// Menu item chosen.
    MenuItem(String),
}

/// Platform error; kinds mirror `core::CoreError::Backend` kinds.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Backend unavailable.
    #[error("backend unavailable: {0}")]
    Unavailable(String),
    /// Access denied by OS/policy.
    #[error("denied: {0}")]
    Denied(String),
    /// Capture source changed since the monitor observation.
    #[error("clipboard changed during capture")]
    CaptureChanged,
    /// Capture source was excluded by privacy policy.
    #[error("capture owner excluded")]
    CaptureExcluded,
    /// As [`Self::CaptureExcluded`], and the ignore list is what refused.
    #[error("capture owner excluded")]
    CaptureAppExcluded,
    /// Operation timed out.
    #[error("timeout: {0}")]
    Timeout(String),
    /// Payload over the size cap.
    #[error("too large: {0}")]
    TooLarge(String),
    /// A bounded read exceeded the caller's payload cap, rather than a native
    /// allocation or decoder safety guard.
    #[error("too large: {0}")]
    ReadLimit(String),
    /// Operation not supported by this backend.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// OS I/O failure.
    #[error("io: {0}")]
    Io(String),
    /// Anything else.
    #[error("internal: {0}")]
    Internal(String),
}

/// Platform result alias.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Map into the core backend error (seg-02 S5). `backend` names the source backend.
    #[must_use]
    pub fn into_core(self, backend: &str) -> clipmonger_core::CoreError {
        use clipmonger_core::error::BackendKind;
        let (kind, message) = match self {
            Self::Unavailable(m) => (BackendKind::Unavailable, m),
            Self::Denied(m) => (BackendKind::Denied, m),
            Self::CaptureChanged => (
                BackendKind::Unavailable,
                "clipboard changed during capture".into(),
            ),
            Self::CaptureExcluded | Self::CaptureAppExcluded => {
                (BackendKind::Denied, "capture owner excluded".into())
            }
            Self::Timeout(m) => (BackendKind::Timeout, m),
            Self::TooLarge(m) | Self::ReadLimit(m) => (BackendKind::TooLarge, m),
            Self::Unsupported(m) => (BackendKind::Unsupported, m),
            Self::Io(m) => (BackendKind::Io, m),
            Self::Internal(m) => (BackendKind::Internal, m),
        };
        clipmonger_core::CoreError::Backend {
            backend: backend.to_owned(),
            kind,
            message,
        }
    }
}
