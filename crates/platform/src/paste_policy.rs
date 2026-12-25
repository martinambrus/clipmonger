//! Paste policy: self-write suppression, guarded restore, target revalidation.

use clipmonger_core::config::PasteChord;
pub use clipmonger_core::config::PasteMethod;

use crate::types::{Error, PasteTarget, Result};

fn bridge_peer(origin: &str) -> Option<&'static str> {
    match origin {
        "x11" => Some("wayland"),
        "wayland" => Some("x11"),
        "x11-primary" => Some("wayland-primary"),
        "wayland-primary" => Some("x11-primary"),
        _ => None,
    }
}

/// Self-write expectation TTL: 2 s (D-F15).
pub const SUPPRESSION_TTL_MS: u64 = 2000;
/// Once one echo of a text is read, the echo of another finished write of it
/// follows at once or never, and the user may copy that text meanwhile.
const REPEAT_ECHO_MS: u64 = 500;

/// One outstanding daemon-initiated write expectation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Expectation {
    id: u64,
    ready: bool,
    bridge: bool,
    primary_origin: Option<String>,
    alternate_hash: Option<String>,
    /// Canonical content hash registered before the write; empty for a write
    /// known by its number alone ([`SuppressionRegistry::register_restore`]).
    hash: String,
    /// Backend pre-state (sequence number / changeCount / ...).
    pre_state: Option<String>,
    /// How many numbers above `pre_state` are this write too.
    span: u32,
    /// A restore that has been observed. It stays until it expires, so that a
    /// repeated report of it is left alone too.
    seen: bool,
    /// Once the write was made: the number the next expectation gets, so
    /// every later number belongs to a write that came after it.
    finished: Option<u64>,
    /// Expiry time in ms (injected clock).
    expires_ms: u64,
    /// Until when the monitor of the writing origin may still report it.
    own_echo_before_ms: u64,
}

impl Expectation {
    /// Whether `state` is one this write was bound to.
    fn numbered(&self, state: &str) -> bool {
        let Some(first) = self.pre_state.as_deref() else {
            return false;
        };
        first == state
            || matches!(
                (first.parse::<u32>(), state.parse::<u32>()),
                (Ok(first), Ok(state)) if state.wrapping_sub(first) <= self.span
            )
    }
}

/// Register-before-write suppression registry.
///
/// The daemon registers an expectation FIRST (content hash + backend
/// pre-state), then writes. The monitor consults the registry per event:
/// exact match suppresses once and consumes; anything else (including a
/// genuine user copy racing the write) is captured normally. One registry
/// is shared by dual X11+Wayland monitors. All times are caller-supplied
/// `now_ms`; no wall-clock reads inside.
#[derive(Debug, Default)]
pub struct SuppressionRegistry {
    /// Outstanding expectations.
    expectations: Vec<Expectation>,
    /// Suppressed-event counter for diagnostics.
    suppressed: u64,
    next_id: u64,
    companions: Vec<(u64, String, String, u64)>,
    primary_windows: Vec<(u64, Option<u64>)>,
    // Aliases share the write's lifetime and single consumption, including its bridge echo.
    hash_aliases: Vec<(u64, String, String)>,
}

impl SuppressionRegistry {
    /// Empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget every write still expected, so that the next capture is taken
    /// even when it equals one of them.
    pub fn forget_expected(&mut self) {
        self.expectations.clear();
        self.companions.clear();
        self.hash_aliases.clear();
    }

    /// Suppress selection capture until a paste completes and its debounce drains.
    ///
    /// # Panics
    /// Panics if the process exhausts all 64-bit expectation identifiers.
    pub fn begin_primary_window(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("suppression identifier exhausted");
        self.primary_windows.push((id, None));
        id
    }

    /// Keep a completed paste suppressed until its last capture event can arrive.
    pub fn end_primary_window(&mut self, id: u64, expires_ms: u64) {
        if let Some((_, expiry)) = self.primary_windows.iter_mut().find(|(key, _)| *key == id) {
            *expiry = Some(expires_ms);
        }
    }

    /// Whether a PRIMARY paste or its trailing debounce is still in progress.
    pub fn primary_capture_suppressed(&mut self, now_ms: u64) -> bool {
        self.primary_windows
            .retain(|(_, expiry)| expiry.is_none_or(|at| now_ms <= at));
        !self.primary_windows.is_empty()
    }

    /// Register an expectation before writing; call first, then write.
    pub fn register(&mut self, content_hash: String, pre_state: Option<String>, now_ms: u64) {
        self.register_tracked(content_hash, pre_state, now_ms);
    }

    /// Register an individually cancellable write expectation.
    ///
    /// # Panics
    /// Panics if the process exhausts all 64-bit expectation identifiers.
    pub fn register_tracked(
        &mut self,
        content_hash: String,
        pre_state: Option<String>,
        now_ms: u64,
    ) -> u64 {
        self.prune(now_ms);
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("suppression identifier exhausted");
        self.expectations.push(Expectation {
            id,
            ready: true,
            bridge: false,
            primary_origin: None,
            alternate_hash: None,
            hash: content_hash,
            pre_state,
            span: 0,
            seen: false,
            finished: None,
            expires_ms: now_ms.saturating_add(SUPPRESSION_TTL_MS),
            own_echo_before_ms: u64::MAX,
        });
        id
    }

    /// Recognize a metadata-only representation without adding another expectation.
    pub fn register_hash_alias(&mut self, id: u64, hash: String, alias: String) {
        if self.expectations.iter().any(|entry| entry.id == id) {
            self.hash_aliases.push((id, hash, alias));
        }
    }

    /// Whether a write that a capture from `origin` could be the echo of is
    /// still expected. Only peeks.
    #[must_use]
    pub fn pending_for(&self, origin: &str, now_ms: u64) -> bool {
        self.expectations.iter().any(|entry| {
            entry.expires_ms >= now_ms
                && !entry.seen
                && match entry.primary_origin.as_deref() {
                    Some(writer) if entry.bridge => {
                        writer == origin || bridge_peer(writer) == Some(origin)
                    }
                    _ => !origin.ends_with("-primary"),
                }
        }) || self
            .companions
            .iter()
            .any(|(_, _, expected, expires)| *expires >= now_ms && expected == origin)
    }

    /// The write `id` was made.
    pub fn completed(&mut self, id: u64) {
        let next = self.next_id;
        if let Some(entry) = self.expectations.iter_mut().find(|entry| entry.id == id) {
            entry.finished = Some(next);
        }
    }

    /// Keep a tracked selection write alive through its capture debounce.
    pub fn extend_tracked(&mut self, id: u64, expires_ms: u64) {
        if let Some(entry) = self.expectations.iter_mut().find(|entry| entry.id == id) {
            entry.expires_ms = entry.expires_ms.max(expires_ms);
        }
    }

    /// Cancel only the expectation belonging to one failed write.
    pub fn cancel_tracked(&mut self, id: u64) {
        self.expectations.retain(|entry| entry.id != id);
        self.hash_aliases.retain(|(entry_id, _, _)| *entry_id != id);
        self.companions
            .retain(|(entry_id, _, _, _)| *entry_id != id);
    }

    /// Register before a write whose event sequence is known only at completion.
    pub fn register_pending(&mut self, content_hash: String, now_ms: u64) -> u64 {
        let id = self.register_tracked(content_hash, None, now_ms);
        if let Some(entry) = self.expectations.iter_mut().find(|entry| entry.id == id) {
            entry.ready = false;
        }
        id
    }

    /// Register a write that can be observed by both Linux monitors.
    /// Without event-bound provenance, an identical user copy on the other
    /// backend during the TTL is indistinguishable from a bridged observation.
    pub fn register_bridged(&mut self, content_hash: String, now_ms: u64) -> u64 {
        self.register_bridged_variants(content_hash, None, now_ms)
    }

    /// Register two complete capture representations of the same daemon write.
    pub fn register_bridged_variants(
        &mut self,
        content_hash: String,
        alternate_hash: Option<String>,
        now_ms: u64,
    ) -> u64 {
        let alternate_hash = alternate_hash.or_else(|| Some(content_hash.clone()));
        self.register_bridged_for("x11", content_hash, alternate_hash, now_ms)
    }

    /// Register complete representations bound to their respective backends.
    pub fn register_bridged_for(
        &mut self,
        origin: &str,
        content_hash: String,
        alternate_hash: Option<String>,
        now_ms: u64,
    ) -> u64 {
        let id = self.register_tracked(content_hash, None, now_ms);
        if let Some(entry) = self.expectations.iter_mut().find(|entry| entry.id == id) {
            entry.bridge = true;
            entry.primary_origin = Some(origin.to_string());
            entry.alternate_hash = alternate_hash;
        }
        id
    }

    /// Bind a pending write to the event sequence measured inside the write.
    pub fn finalize_pending(&mut self, id: u64, state: String) {
        if let Some(entry) = self.expectations.iter_mut().find(|entry| entry.id == id) {
            entry.pre_state = Some(state);
            entry.ready = true;
        }
    }

    /// Bind a pending write to the number it had while being written and the
    /// `span` numbers above it that finishing the write can take.
    pub fn finalize_pending_span(&mut self, id: u64, first: u32, span: u32) {
        if let Some(entry) = self.expectations.iter_mut().find(|entry| entry.id == id) {
            entry.pre_state = Some(first.to_string());
            entry.span = span;
            entry.ready = true;
        }
    }

    /// Make a pending write ready where no event sequence could be read: its
    /// content alone names it.
    pub fn finalize_unnumbered(&mut self, id: u64) {
        if let Some(entry) = self.expectations.iter_mut().find(|entry| entry.id == id) {
            entry.ready = true;
        }
    }

    /// Register, pending, a write that puts earlier content back. Only its
    /// number names it: content that cannot be described is ours as well.
    pub fn register_restore(&mut self, now_ms: u64) -> u64 {
        self.register_pending(String::new(), now_ms)
    }

    /// Whether the restore that was given the number `state` is what is
    /// observed. Its numbers stay ours, however often they are reported.
    pub fn consume_restore(&mut self, state: &str, now_ms: u64) -> bool {
        self.prune(now_ms);
        let Some(entry) = self
            .expectations
            .iter_mut()
            .find(|e| e.ready && e.hash.is_empty() && e.numbered(state))
        else {
            return false;
        };
        if !std::mem::replace(&mut entry.seen, true) {
            self.suppressed += 1;
        }
        true
    }

    /// Drop an expectation after a failed write (failed writes must not
    /// suppress later user copies).
    pub fn cancel(&mut self, content_hash: &str, pre_state: Option<&str>) {
        self.expectations
            .retain(|e| !(e.hash == content_hash && e.pre_state.as_deref() == pre_state));
    }

    /// Consult on each monitor event: exact match suppresses once and
    /// consumes; anything else is captured normally. Expired entries never
    /// match.
    pub fn should_suppress(
        &mut self,
        content_hash: &str,
        pre_state: Option<&str>,
        now_ms: u64,
    ) -> bool {
        self.should_suppress_from(content_hash, pre_state, now_ms, None)
    }

    /// Consume an expectation or its one exact observation from the other Linux monitor.
    pub fn should_suppress_from(
        &mut self,
        content_hash: &str,
        pre_state: Option<&str>,
        now_ms: u64,
        origin: Option<&str>,
    ) -> bool {
        self.prune(now_ms);
        let matches_hash = |id, hash: &str| {
            hash == content_hash
                || self
                    .hash_aliases
                    .iter()
                    .any(|(entry_id, canonical, alias)| {
                        *entry_id == id && canonical == hash && alias == content_hash
                    })
        };
        if let Some(pos) = self.expectations.iter().position(|e| {
            e.ready
                && (if e.bridge {
                    match (origin, e.primary_origin.as_deref()) {
                        // The origin that wrote it (any backend, e.g. macos).
                        (Some(actual), Some(primary)) if actual == primary => {
                            now_ms < e.own_echo_before_ms && matches_hash(e.id, &e.hash)
                        }
                        (Some(actual), Some(primary)) if bridge_peer(primary) == Some(actual) => e
                            .alternate_hash
                            .as_deref()
                            .is_some_and(|hash| matches_hash(e.id, hash)),
                        _ => false,
                    }
                } else {
                    !origin.is_some_and(|origin| origin.ends_with("-primary"))
                        && matches_hash(e.id, &e.hash)
                })
                && (e.pre_state.is_none() || pre_state.is_some_and(|state| e.numbered(state)))
        }) {
            let entry = self.expectations.remove(pos);
            // A monitor reports changes in order. An echo it has not given of
            // a write made before this one was registered never comes: that
            // write was replaced unread.
            if entry.bridge && origin == entry.primary_origin.as_deref() {
                self.expectations.retain(|older| {
                    !(older.bridge
                        && older.primary_origin == entry.primary_origin
                        && older.finished.is_some_and(|next| next <= entry.id))
                });
                if origin.is_some_and(|origin| !origin.ends_with("-primary")) {
                    for other in &mut self.expectations {
                        if other.bridge
                            && other.primary_origin == entry.primary_origin
                            && other.hash == entry.hash
                            && other.finished.is_some()
                        {
                            // The other Linux monitor keeps the whole time.
                            other.own_echo_before_ms = other
                                .own_echo_before_ms
                                .min(now_ms.saturating_add(REPEAT_ECHO_MS));
                        }
                    }
                }
            }
            if entry.bridge {
                if let Some(origin) = origin.filter(|origin| bridge_peer(origin).is_some()) {
                    let primary = entry.primary_origin.as_deref();
                    let (other_origin, other_hash) = if Some(origin) == primary {
                        (
                            bridge_peer(origin).unwrap_or_default(),
                            entry.alternate_hash,
                        )
                    } else {
                        (primary.unwrap_or(""), Some(entry.hash))
                    };
                    if let Some(hash) = other_hash {
                        self.companions.push((
                            entry.id,
                            hash,
                            other_origin.to_string(),
                            entry.expires_ms,
                        ));
                    }
                }
            }
            self.suppressed += 1;
            return true;
        }
        if let Some(origin) = origin.filter(|origin| bridge_peer(origin).is_some()) {
            if let Some(pos) = self
                .companions
                .iter()
                .position(|(id, hash, expected_origin, _)| {
                    matches_hash(*id, hash) && expected_origin == origin
                })
            {
                self.companions.remove(pos);
                self.suppressed += 1;
                return true;
            }
            // A subsequent unmatched observation may be a new user copy.
            self.companions.retain(|(_, _, expected, _)| {
                expected.ends_with("-primary") != origin.ends_with("-primary")
            });
        }
        false
    }

    /// Whether a completed, unexpired write is bound to this event sequence.
    /// Only peeks: the capture boundary still consumes the expectation, so
    /// a monitor can hold off reading our own write without changing what
    /// gets suppressed.
    #[must_use]
    pub fn expects_sequence(&self, state: &str, now_ms: u64) -> bool {
        self.expectations
            .iter()
            .any(|e| e.ready && !e.bridge && e.expires_ms > now_ms && e.numbered(state))
    }

    /// Suppressed-event count for diagnostics (events are counted, not stored).
    #[must_use]
    pub fn suppressed_count(&self) -> u64 {
        self.suppressed
    }

    /// Outstanding unexpired expectations (diagnostics).
    #[must_use]
    pub fn pending(&self, now_ms: u64) -> usize {
        self.expectations
            .iter()
            .filter(|e| e.expires_ms > now_ms && !e.seen)
            .count()
    }

    /// Drop expired expectations.
    fn prune(&mut self, now_ms: u64) {
        self.expectations.retain(|e| e.expires_ms > now_ms);
        self.companions
            .retain(|(_, _, _, expires)| *expires > now_ms);
        self.hash_aliases.retain(|(id, _, _)| {
            self.expectations.iter().any(|entry| entry.id == *id)
                || self
                    .companions
                    .iter()
                    .any(|(entry_id, _, _, _)| entry_id == id)
        });
    }
}

/// Guarded-restore predicate: restore the saved clipboard ONLY when it
/// still equals our temporary value (unchanged-indicator AND content-hash
/// match). User copies during the dwell always win.
#[must_use]
pub fn guarded_restore_decision(indicator_same: bool, hash_same: bool) -> bool {
    indicator_same && hash_same
}

/// Paste-target validation failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TargetError {
    /// Target moved: different app, handle, or title.
    #[error("stale target: {0}")]
    Stale(String),
    /// Target no longer exists.
    #[error("dead target")]
    Dead,
}

/// Revalidate a captured target against the current one.
///
/// # Errors
///
/// Returns [`TargetError::Dead`] when there is no current target and
/// [`TargetError::Stale`] when app, handle, or title changed.
pub fn validate_target(
    captured: &PasteTarget,
    current: Option<&PasteTarget>,
) -> std::result::Result<(), TargetError> {
    let Some(cur) = current else {
        return Err(TargetError::Dead);
    };
    if cur.app.exe != captured.app.exe {
        return Err(TargetError::Stale(format!(
            "app changed: {} -> {}",
            captured.app.exe, cur.app.exe
        )));
    }
    if cur.handle != captured.handle {
        return Err(TargetError::Stale("handle changed".to_string()));
    }
    if cur.window_title_hash != captured.window_title_hash {
        return Err(TargetError::Stale("window title changed".to_string()));
    }
    Ok(())
}

/// Like [`check_target`] without the title, which a macro's own keys and
/// pastes change (an editor's "modified" mark, a browser tab).
///
/// # Errors
///
/// Returns [`Error::Unavailable`] for dead targets and [`Error::Denied`]
/// for another app or window.
pub fn check_target_window(captured: &PasteTarget, current: Option<&PasteTarget>) -> Result<()> {
    let current = current.map(|current| PasteTarget {
        window_title_hash: captured.window_title_hash,
        ..current.clone()
    });
    check_target(captured, current.as_ref())
}

/// Map target validation into the platform error space.
impl From<TargetError> for Error {
    fn from(e: TargetError) -> Self {
        match e {
            TargetError::Stale(msg) => Error::Denied(msg),
            TargetError::Dead => Error::Unavailable("paste target dead".to_string()),
        }
    }
}

/// Revalidate and convert into [`Error`] in one step.
///
/// # Errors
///
/// Returns [`Error::Unavailable`] for dead targets and [`Error::Denied`]
/// for stale ones.
pub fn check_target(captured: &PasteTarget, current: Option<&PasteTarget>) -> Result<()> {
    validate_target(captured, current).map_err(Error::from)
}

/// Terminal emulators, by any identity a window reports (executable,
/// `WM_CLASS`, GTK/desktop app id). They paste with Ctrl+Shift+V: an
/// injected Ctrl+V is a control character there and pastes nothing. The
/// GNOME extension receives these rules from the daemon.
const SHIFT_PASTE_APPS: &[&str] = &[
    "gnome-terminal",
    "gnome-terminal-server",
    "org.gnome.terminal",
    "kgx",
    "org.gnome.console",
    "ptyxis",
    "org.gnome.ptyxis",
    "konsole",
    "org.kde.konsole",
    "xfce4-terminal",
    "tilix",
    "com.gexperts.tilix",
    "terminator",
    "alacritty",
    "kitty",
    "foot",
    "footclient",
    "wezterm",
    "wezterm-gui",
    "org.wezfurlong.wezterm",
    "guake",
    "tilda",
    "terminology",
    "st",
    "com.system76.cosmicterm",
    "cosmic-term",
];

/// Terminals and consoles that paste with another chord than the ones above.
const OTHER_TERMINALS: &[&str] = &[
    "xterm",
    "uxterm",
    "rxvt",
    "urxvt",
    "lxterminal",
    "mate-terminal",
    "qterminal",
    "deepin-terminal",
    "io.elementary.terminal",
    "sakura",
    "termite",
    "blackbox",
    "ghostty",
    "com.mitchellh.ghostty",
    "warp",
    "dev.warp.warp-stable",
    "hyper",
    "tabby",
    "windowsterminal",
    "wt",
    "cmd",
    "powershell",
    "pwsh",
    "conhost",
    "openconsole",
    "mintty",
    "putty",
    "conemu",
    "conemu64",
    "mobaxterm",
    "terminal",
    "com.apple.terminal",
    "iterm2",
    "com.googlecode.iterm2",
    // Window classes, for console programs that report their own name.
    "consolewindowclass",
    "cascadia_hosting_window_class",
    "pseudoconsolewindow",
];

/// Whether any identity names a terminal or console, where Shift+Left types an
/// escape sequence instead of selecting.
#[must_use]
pub fn is_terminal(ids: &[&str]) -> bool {
    ids.iter().any(|id| {
        let id = normalized_app(id);
        SHIFT_PASTE_APPS
            .iter()
            .chain(OTHER_TERMINALS)
            .any(|terminal| *terminal == id)
    })
}

pub(crate) fn normalized_app(id: &str) -> String {
    let id = id.trim().to_lowercase();
    id.strip_suffix(".desktop")
        .or_else(|| id.strip_suffix(".exe"))
        .unwrap_or(&id)
        .to_string()
}

/// A delivery choice retains whether a user rule overrode the global setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteSelection {
    /// Effective method, before backend capability fallback.
    pub method: PasteMethod,
    /// A specific rule or non-default wildcard matched.
    pub explicit: bool,
}

fn matches_app(entry: &PasteChord, ids: &[&str]) -> bool {
    entry.app.trim() == "*"
        || (!entry.app.trim().is_empty()
            && ids.iter().any(|id| {
                !id.trim().is_empty() && normalized_app(id) == normalized_app(&entry.app)
            }))
}

/// Expand specific rules, explicit wildcard, global delivery and native defaults.
#[must_use]
pub fn paste_delivery_rules(
    entries: &[PasteChord],
    delivery: clipmonger_core::PasteDelivery,
    macos: bool,
) -> Vec<PasteChord> {
    let valid = || {
        entries
            .iter()
            .filter(|e| e.chord.parse::<PasteMethod>().is_ok())
    };
    let mut rules: Vec<_> = valid().filter(|e| e.app.trim() != "*").cloned().collect();
    rules.extend(
        valid()
            .find(|e| e.app.trim() == "*")
            .filter(|e| e.chord.parse::<PasteMethod>() != Ok(PasteMethod::CtrlV))
            .cloned(),
    );
    if delivery == clipmonger_core::PasteDelivery::UnicodeInject {
        rules.push(PasteChord {
            app: "*".into(),
            chord: "type".into(),
        });
    }
    if !macos {
        rules.extend(SHIFT_PASTE_APPS.iter().map(|app| PasteChord {
            app: (*app).into(),
            chord: PasteMethod::CtrlShiftV.as_str().into(),
        }));
    }
    for rule in &mut rules {
        rule.chord = rule
            .chord
            .parse::<PasteMethod>()
            .unwrap_or_default()
            .as_str()
            .into();
    }
    rules
}

/// Ordered rules for consumers that own their target identities (GNOME).
#[must_use]
pub fn paste_method_rules(entries: &[PasteChord]) -> Vec<PasteChord> {
    paste_delivery_rules(
        entries,
        clipmonger_core::PasteDelivery::ClipboardRestore,
        cfg!(target_os = "macos"),
    )
}

/// Explicit user rules decide first; otherwise the global delivery is preserved.
#[must_use]
pub fn resolve_paste_delivery(
    entries: &[PasteChord],
    ids: &[&str],
    delivery: clipmonger_core::PasteDelivery,
    macos: bool,
) -> PasteSelection {
    let explicit = entries
        .iter()
        .filter(|e| e.chord.parse::<PasteMethod>().is_ok())
        .find(|e| e.app.trim() != "*" && matches_app(e, ids))
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.app.trim() == "*" && e.chord.parse::<PasteMethod>().is_ok())
                .filter(|e| e.chord.parse::<PasteMethod>() != Ok(PasteMethod::CtrlV))
        })
        .is_some();
    let method = paste_delivery_rules(entries, delivery, macos)
        .iter()
        .find(|e| matches_app(e, ids))
        .and_then(|e| e.chord.parse().ok())
        .unwrap_or_default();
    PasteSelection { method, explicit }
}

/// Resolve clipboard-route policy using the native platform's terminal defaults.
#[must_use]
pub fn resolve_paste_method(entries: &[PasteChord], app_ids: &[&str]) -> PasteMethod {
    resolve_paste_delivery(
        entries,
        app_ids,
        clipmonger_core::PasteDelivery::ClipboardRestore,
        cfg!(target_os = "macos"),
    )
    .method
}

/// Case-insensitive substring matching used by native capture exclusions.
#[must_use]
pub fn program_matches(app_ids: &[&str], programs: &[String]) -> bool {
    app_ids.iter().any(|id| {
        let id = id.to_lowercase();
        programs
            .iter()
            .any(|program| !program.is_empty() && id.contains(&program.to_lowercase()))
    })
}

/// GNOME app identities match exactly, ignoring case and desktop suffixes.
#[must_use]
pub fn desktop_program_matches(app_ids: &[&str], programs: &[String]) -> bool {
    app_ids.iter().any(|id| {
        let id = id.trim().to_ascii_lowercase();
        programs.iter().any(|program| {
            let program = program.trim().to_ascii_lowercase();
            let program = program.trim_end_matches(".desktop");
            // A blank list entry would otherwise match every unnamed app.
            !program.is_empty() && program == id.trim_end_matches(".desktop")
        })
    })
}

#[cfg(test)]
mod shift_paste_tests {
    #[test]
    fn primary_windows_cover_long_pastes_and_overlapping_debounces() {
        let mut registry = super::SuppressionRegistry::default();
        let first = registry.begin_primary_window();
        assert!(registry.primary_capture_suppressed(100_000));
        let second = registry.begin_primary_window();
        registry.end_primary_window(first, 101_500);
        assert!(registry.primary_capture_suppressed(102_000));
        registry.end_primary_window(second, 103_500);
        assert!(registry.primary_capture_suppressed(103_500));
        assert!(!registry.primary_capture_suppressed(103_501));
    }

    #[test]
    fn bridged_write_is_suppressed_for_its_own_non_linux_origin() {
        // macOS registers its paste writes like the Unix backends; the
        // capture from the same origin must be suppressed once.
        let mut registry = super::SuppressionRegistry::default();
        registry.register_bridged_for("macos", "h".into(), None, 0);
        assert!(registry.should_suppress_from("h", Some("7"), 10, Some("macos")));
        assert!(!registry.should_suppress_from("h", Some("8"), 20, Some("macos")));
    }
}

#[cfg(test)]
mod primary_suppression_tests {
    use super::*;

    #[test]
    fn primary_and_clipboard_expectations_and_bridges_are_independent() {
        let mut registry = SuppressionRegistry::new();
        registry.register_bridged_for(
            "x11-primary",
            "x-primary".into(),
            Some("w-primary".into()),
            0,
        );
        registry.register_bridged_for("x11", "x-clipboard".into(), Some("w-clipboard".into()), 0);
        assert!(!registry.should_suppress_from("x-primary", None, 1, Some("x11")));
        assert!(!registry.should_suppress_from("w-primary", None, 2, Some("wayland")));
        assert!(registry.should_suppress_from("x-primary", None, 3, Some("x11-primary")));
        assert!(registry.should_suppress_from("x-clipboard", None, 4, Some("x11")));
        assert!(registry.should_suppress_from("w-primary", None, 5, Some("wayland-primary")));
        assert!(registry.should_suppress_from("w-clipboard", None, 6, Some("wayland")));
        assert!(!registry.should_suppress_from("x-primary", None, 7, Some("x11-primary")));
        assert!(!registry.should_suppress_from("x-clipboard", None, 8, Some("x11")));
    }

    #[test]
    fn primary_suppression_can_cover_a_long_capture_debounce() {
        let mut registry = SuppressionRegistry::new();
        let id = registry.register_bridged_for("x11-primary", "value".into(), None, 0);
        registry.extend_tracked(id, 7000);
        assert!(registry.should_suppress_from("value", None, 5000, Some("x11-primary")));
        let id = registry.register_bridged_for("x11-primary", "value".into(), None, 0);
        registry.extend_tracked(id, 7000);
        assert!(!registry.should_suppress_from("value", None, 7001, Some("x11-primary")));
    }
}

#[cfg(test)]
mod alias_tests {
    use super::*;

    #[test]
    fn metadata_alias_consumes_the_same_write_and_bridge_once() {
        let mut registry = SuppressionRegistry::new();
        let id = registry.register_bridged_for("x11", "sized".into(), Some("peer-sized".into()), 0);
        registry.register_hash_alias(id, "sized".into(), "mimes".into());
        registry.register_hash_alias(id, "peer-sized".into(), "peer-mimes".into());
        assert!(!registry.should_suppress_from("different-sized", None, 1, Some("x11")));
        assert!(registry.should_suppress_from("mimes", None, 1, Some("x11")));
        assert!(registry.should_suppress_from("peer-mimes", None, 2, Some("wayland")));
        assert!(!registry.should_suppress_from("sized", None, 3, Some("x11")));
        assert!(!registry.should_suppress_from("peer-sized", None, 3, Some("wayland")));
    }

    #[test]
    fn a_write_without_a_sequence_is_matched_by_its_content_once() {
        let mut registry = SuppressionRegistry::new();
        let id = registry.register_pending("left".into(), 0);
        assert!(!registry.should_suppress("left", Some("7"), 1));
        registry.finalize_unnumbered(id);
        assert!(!registry.should_suppress("other", Some("7"), 1));
        assert!(registry.should_suppress("left", Some("7"), 1));
        assert!(!registry.should_suppress("left", Some("7"), 1));
    }

    #[test]
    fn metadata_alias_respects_cancellation_expiry_and_pending_sequence() {
        let mut registry = SuppressionRegistry::new();
        let id = registry.register_pending("sized".into(), 0);
        registry.register_hash_alias(id, "sized".into(), "mimes".into());
        assert!(!registry.should_suppress("mimes", Some("42"), 1));
        registry.finalize_pending(id, "42".into());
        assert!(!registry.should_suppress("mimes", Some("43"), 1));
        assert!(registry.should_suppress("mimes", Some("42"), 1));
        let id = registry.register_tracked("sized".into(), None, 2);
        registry.register_hash_alias(id, "sized".into(), "mimes".into());
        registry.cancel_tracked(id);
        assert!(!registry.should_suppress("mimes", None, 3));
        let id = registry.register_tracked("sized".into(), None, 4);
        registry.register_hash_alias(id, "sized".into(), "mimes".into());
        assert!(!registry.should_suppress("mimes", None, 2005));
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::*;

    #[test]
    fn terminals_and_consoles_are_recognized_by_any_identity() {
        for id in [
            "gnome-terminal-server",
            "XTerm",
            "urxvt",
            "kitty",
            "WindowsTerminal.exe",
            "cmd.exe",
            "ConsoleWindowClass",
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "powershell.exe",
            "mintty.exe",
            "putty.exe",
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "com.mitchellh.ghostty",
        ] {
            assert!(is_terminal(&["something", id]), "{id}");
        }
        for id in ["gedit", "notepad.exe", "firefox", "com.apple.TextEdit", ""] {
            assert!(!is_terminal(&[id]), "{id}");
        }
    }
}

#[cfg(test)]
mod replaced_write_tests {
    use super::*;

    fn write(registry: &mut SuppressionRegistry, origin: &str, text: &str) -> u64 {
        registry.register_bridged_for(origin, text.to_string(), Some(text.to_string()), 0)
    }

    fn seen(registry: &mut SuppressionRegistry, origin: &str, text: &str) -> bool {
        registry.should_suppress_from(text, None, 10, Some(origin))
    }

    /// The first write was replaced before its echo was read.
    #[test]
    fn an_echo_drops_the_finished_writes_it_replaced() {
        let mut registry = SuppressionRegistry::default();
        let first = write(&mut registry, "x11", "first");
        registry.completed(first);
        let second = write(&mut registry, "x11", "second");
        registry.completed(second);
        assert!(seen(&mut registry, "x11", "second"));
        assert!(!seen(&mut registry, "x11", "first"), "a user's copy");
    }

    fn seen_at(registry: &mut SuppressionRegistry, origin: &str, text: &str, now_ms: u64) -> bool {
        registry.should_suppress_from(text, None, now_ms, Some(origin))
    }

    /// Two finished writes of one text, of which one echo has been read.
    fn echoed_once(origin: &str) -> SuppressionRegistry {
        let mut registry = SuppressionRegistry::default();
        for _ in 0..2 {
            let id = write(&mut registry, origin, "same");
            registry.completed(id);
        }
        assert!(seen_at(&mut registry, origin, "same", 100));
        registry
    }

    #[test]
    fn a_missing_second_echo_does_not_swallow_a_later_copy() {
        let mut registry = echoed_once("x11");
        assert!(!seen_at(&mut registry, "x11", "same", 601), "a user's copy");
    }

    /// The cut is for the writer's own monitor alone.
    #[test]
    fn the_other_monitor_still_reports_both_writes_late() {
        let mut registry = echoed_once("x11");
        assert!(seen_at(&mut registry, "wayland", "same", 900), "the first");
        assert!(seen_at(&mut registry, "wayland", "same", 900), "the second");
    }

    #[test]
    fn a_second_echo_that_follows_closely_is_ours() {
        let mut registry = echoed_once("x11");
        assert!(seen_at(&mut registry, "x11", "same", 599));
    }

    #[test]
    fn an_echo_never_prolongs_another_write() {
        let mut registry = SuppressionRegistry::default();
        for _ in 0..2 {
            let id = write(&mut registry, "x11", "same");
            registry.completed(id);
        }
        assert!(seen_at(&mut registry, "x11", "same", 1900));
        assert!(!seen_at(&mut registry, "x11", "same", 2000));
    }

    #[test]
    fn only_finished_writes_of_the_same_text_expire_sooner() {
        let mut registry = SuppressionRegistry::default();
        let first = write(&mut registry, "x11", "same");
        registry.completed(first);
        write(&mut registry, "x11", "same");
        let other = write(&mut registry, "x11", "other");
        registry.completed(other);
        assert!(seen_at(&mut registry, "x11", "same", 100));
        assert!(seen_at(&mut registry, "x11", "same", 1000), "under way");
        assert!(seen_at(&mut registry, "x11", "other", 1000));
    }

    /// Echoes of the selection are debounced, so they come late.
    #[test]
    fn a_selection_echo_leaves_the_other_writes_their_time() {
        let mut registry = echoed_once("x11-primary");
        assert!(seen_at(&mut registry, "x11-primary", "same", 1000));
    }

    #[test]
    fn a_write_still_under_way_keeps_its_expectation() {
        let mut registry = SuppressionRegistry::default();
        write(&mut registry, "x11", "first");
        let second = write(&mut registry, "x11", "second");
        registry.completed(second);
        assert!(seen(&mut registry, "x11", "second"));
        assert!(seen(&mut registry, "x11", "first"));
    }

    #[test]
    fn the_other_backends_echo_drops_nothing() {
        let mut registry = SuppressionRegistry::default();
        let first = write(&mut registry, "x11", "first");
        registry.completed(first);
        write(&mut registry, "x11", "second");
        assert!(seen(&mut registry, "wayland", "second"));
        assert!(seen(&mut registry, "x11", "first"));
    }

    #[test]
    fn the_clipboard_and_the_selection_are_separate() {
        let mut registry = SuppressionRegistry::default();
        let selection = write(&mut registry, "x11-primary", "selected");
        registry.completed(selection);
        write(&mut registry, "x11", "copied");
        assert!(seen(&mut registry, "x11", "copied"));
        assert!(seen(&mut registry, "x11-primary", "selected"));
    }
}
