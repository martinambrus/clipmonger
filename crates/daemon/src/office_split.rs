//! Optional companion pictures share the text capture's whole-copy gates.
use super::{
    capture_store_error, daemon_runtime_emit, has_visible_text, limit_capture_offers,
    log_capture_read_skipped, nothing_plausible, store_payloads_from, DaemonState, FormatDrops,
    IpcError, OversizeEntry, StoreDecision,
};
use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{CaptureEvent, Error};

#[derive(Default)]
pub(super) struct OfficePicture {
    pub payloads: Vec<(String, Vec<u8>)>,
}

#[derive(Default)]
pub(super) struct CaptureExtras<'a> {
    /// The selection was already there when capture started (see `CaptureEvent::initial`).
    pub initial: bool,
    /// A mouse selection, which leaves the clipboard's last copy in place.
    pub primary: bool,
    pub source_app: Option<&'a str>,
    /// The program to keep with the clip, when known.
    pub program: Option<&'a str>,
    pub source_apps: Vec<&'a str>,
    pub picture: OfficePicture,
    /// What the per-program rules take away from this copy.
    pub rules: super::capture_rules::CaptureDecision,
    pub deferred:
        Option<Box<dyn FnOnce() -> clipmonger_platform::types::Result<OfficePicture> + 'a>>,
    /// Set once the plugin that adds this is stopped: a restore may have
    /// changed the history while the plugin's request waited for it.
    pub stopped: Option<&'a std::sync::atomic::AtomicBool>,
}

pub(super) fn source_app(event: &CaptureEvent) -> Option<&str> {
    event
        .source_apps
        .iter()
        .find(|app| !app.trim().is_empty())
        .map(String::as_str)
}

pub(super) fn requested(
    origin: &str,
    event: &CaptureEvent,
    monitor: &clipmonger_core::config::MonitorConfig,
    payloads: &[(String, Vec<u8>)],
) -> bool {
    has_visible_text(payloads, monitor.drop_blank) && program_requested(origin, event, monitor)
}

fn program_requested(
    origin: &str,
    event: &CaptureEvent,
    monitor: &clipmonger_core::config::MonitorConfig,
) -> bool {
    if event.origin != clipmonger_platform::types::CaptureOrigin::Clipboard {
        return false;
    }
    identities_requested(
        origin,
        &event
            .source_apps
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        monitor,
    )
}

pub(super) fn identities_requested(
    origin: &str,
    identities: &[&str],
    monitor: &clipmonger_core::config::MonitorConfig,
) -> bool {
    if origin == "gnome" {
        return clipmonger_platform::paste_policy::desktop_program_matches(
            identities,
            &monitor.office_picture_split,
        );
    }
    clipmonger_platform::paste_policy::program_matches(
        identities,
        &monitor
            .office_picture_split
            .iter()
            .map(|entry| {
                if origin == "x11" {
                    entry.clone()
                } else {
                    entry.trim().to_string()
                }
            })
            .collect::<Vec<_>>(),
    )
}

pub(super) fn deferred_picture<'a, T: ClipboardTransfer, F: FnMut(&str)>(
    origin: &'a str,
    event: &'a CaptureEvent,
    transfer: &'a T,
    monitor: &'a clipmonger_core::config::MonitorConfig,
    rendering: &'a [OversizeEntry],
    log: &'a mut F,
) -> CaptureExtras<'a> {
    CaptureExtras {
        source_app: source_app(event),
        source_apps: event.source_apps.iter().map(String::as_str).collect(),
        deferred: Some(Box::new(move || {
            let guarded = matches!(origin, "x11" | "wayland" | "macos");
            let selection = guarded
                .then(|| transfer.capture_event_indicator(event))
                .flatten();
            if guarded && selection.is_none() {
                picture_skipped("selection_unavailable_or_changed");
                return Ok(OfficePicture::default());
            }
            let picture =
                DaemonState::read_office_picture(origin, event, transfer, monitor, rendering, log)?;
            if guarded && transfer.capture_event_indicator(event) != selection {
                picture_skipped("selection_changed");
                return Ok(OfficePicture::default());
            }
            if !event.sensitive && transfer.capture_marked_secret(event) {
                picture_skipped("password_marked");
                return Ok(OfficePicture::default());
            }
            Ok(picture)
        })),
        ..CaptureExtras::default()
    }
}

fn picture_skipped(reason: &'static str) {
    static WARNINGS: std::sync::LazyLock<std::sync::Mutex<PictureWarnings>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(PictureWarnings::default()));
    if !WARNINGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .should_emit(reason, std::time::Instant::now())
    {
        return;
    }
    daemon_runtime_emit(
        clipmonger_core::runtime_log::Severity::Warn,
        "capture.office_picture_skipped",
        &[("class", reason)],
    );
}

pub(super) struct StoredPicture {
    pub(super) id: uuid::Uuid,
    previous: Option<clipmonger_core::model::Clip>,
    inserted: bool,
}

impl DaemonState {
    pub(super) fn read_office_picture<T: ClipboardTransfer>(
        origin: &str,
        event: &CaptureEvent,
        transfer: &T,
        monitor: &clipmonger_core::config::MonitorConfig,
        rendering: &[OversizeEntry],
        log: &mut impl FnMut(&str),
    ) -> clipmonger_platform::types::Result<OfficePicture> {
        let mut entries = rendering.to_vec();
        limit_capture_offers(&mut entries, monitor);
        let mut picture = OfficePicture::default();
        for entry in entries {
            if entry
                .bytes_hint
                .is_some_and(|bytes| clipmonger_core::policy::needs_stub(bytes, monitor.max_bytes))
            {
                continue;
            }
            let own_limit = monitor
                .format_limits
                .get("image")
                .copied()
                .filter(|limit| *limit > 0);
            let read_limit =
                own_limit.map_or(monitor.max_bytes, |limit| limit.min(monitor.max_bytes));
            match transfer.read_capture(event.origin, &entry.mime, read_limit) {
                Ok(bytes) if monitor.exceeds_format_limit(&entry.mime, bytes.len() as u64) => {
                    FormatDrops::default().record(&entry.mime);
                }
                Ok(bytes)
                    if clipmonger_core::policy::needs_stub(
                        bytes.len() as u64,
                        monitor.max_bytes,
                    ) => {}
                Ok(bytes) => picture.payloads.push((entry.mime, bytes)),
                Err(
                    error @ (Error::CaptureExcluded
                    | Error::CaptureAppExcluded
                    | Error::CaptureChanged),
                ) if origin == "windows" && event.native_sequence.is_some() => return Err(error),
                Err(Error::ReadLimit(_))
                    if own_limit.is_some_and(|limit| limit <= monitor.max_bytes) =>
                {
                    FormatDrops::default().record(&entry.mime);
                }
                Err(error @ (Error::TooLarge(_) | Error::ReadLimit(_))) => {
                    log_capture_read_skipped(&error);
                }
                Err(error) => {
                    log_capture_read_skipped(&error);
                    log(&format!("payload read skipped ({}): {error}", entry.mime));
                    if origin == "wayland" && matches!(error, Error::Timeout(_)) {
                        return Err(error);
                    }
                }
            }
        }
        nothing_plausible(origin, &mut picture.payloads);
        Ok(picture)
    }

    pub(super) fn store_office_picture(
        store: &super::Store,
        origin: &str,
        mut picture: OfficePicture,
        source: Option<&str>,
        cfg: &clipmonger_core::Config,
        now: i64,
    ) -> Option<StoredPicture> {
        if cfg.privacy.strict {
            return None;
        }
        // Settings can change during a slow rendering read; apply the same
        // ingest-time limits as the text before storing its companion.
        picture.payloads.retain(|(mime, bytes)| {
            let drop = cfg.monitor.exceeds_format_limit(mime, bytes.len() as u64);
            if drop {
                FormatDrops::default().record(mime);
            }
            !drop
                && super::capture::wanted_format(mime, &cfg.monitor.formats)
                && !clipmonger_core::policy::needs_stub(bytes.len() as u64, cfg.monitor.max_bytes)
        });
        if picture.payloads.is_empty() {
            return None;
        }
        match Self::try_store_office_picture(store, origin, &picture.payloads, source, now) {
            Ok(stored) => Some(stored),
            Err(error) => {
                // A companion failure must not discard the original text capture.
                daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "capture.office_picture_failed",
                    &[("class", &error.code)],
                );
                None
            }
        }
    }

    fn try_store_office_picture(
        store: &super::Store,
        origin: &str,
        payloads: &[(String, Vec<u8>)],
        source: Option<&str>,
        now: i64,
    ) -> Result<StoredPicture, IpcError> {
        let previous = store
            .capture_checkpoint(payloads)
            .map_err(|error| IpcError::new(error.code(), error.to_string()))?;
        let (decision, reason) = store_payloads_from(store, origin, false, payloads, now, source);
        match decision {
            StoreDecision::Stored(id) | StoreDecision::MovedToTop(id) => Ok(StoredPicture {
                id,
                inserted: matches!(decision, StoreDecision::Stored(_)),
                previous: previous.filter(|clip| clip.id == id),
            }),
            _ => Err(capture_store_error(origin, reason)),
        }
    }

    pub(super) fn rollback_office_picture(
        store: &super::Store,
        picture: &StoredPicture,
    ) -> Result<(), IpcError> {
        store
            .rollback_capture(picture.id, picture.previous.as_ref(), picture.inserted)
            .map_err(|error| IpcError::new(error.code(), error.to_string()))
    }
}

#[derive(Default)]
struct PictureWarnings(std::collections::HashMap<&'static str, std::time::Instant>);

impl PictureWarnings {
    fn should_emit(&mut self, reason: &'static str, now: std::time::Instant) -> bool {
        if self.0.get(reason).is_some_and(|last| {
            now.saturating_duration_since(*last) < std::time::Duration::from_secs(60)
        }) {
            return false;
        }
        self.0.insert(reason, now);
        true
    }
}

#[cfg(test)]
#[path = "office_split_rollback_tests.rs"]
mod rollback_tests;

#[cfg(test)]
mod warning_tests {
    #[test]
    fn office_split_picture_warning_is_limited_per_reason_per_minute() {
        let mut warnings = super::PictureWarnings::default();
        let now = std::time::Instant::now();
        assert!(warnings.should_emit("selection_changed", now));
        assert!(!warnings.should_emit(
            "selection_changed",
            now + std::time::Duration::from_secs(59)
        ));
        assert!(warnings.should_emit("selection_unavailable_or_changed", now));
        assert!(warnings.should_emit(
            "selection_changed",
            now + std::time::Duration::from_secs(60)
        ));
    }
}
