//! Per-program capture rules on both capture routes. The matching itself is
//! [`clipmonger_platform::capture_rules`].

use clipmonger_core::config::ProgramRule;
use clipmonger_core::ignore_patterns::IgnorePatterns;
pub(super) use clipmonger_platform::capture_rules::CaptureDecision;
use clipmonger_platform::capture_rules::{decide, Refusal};
use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{CaptureEvent, CaptureOrigin};
use serde_json::Value;

use super::{
    limit_capture_offers, oversize_identity, sensitive_text_hash, trim_text_terminators,
    CaptureReportMetadata, DaemonState, IpcError, OversizeEntry, SENSITIVE_TEXT_MAX,
};

/// Hashes of the text of refused copies, so that a clipboard keeper offering
/// one again is recognised. One per selection, and one per kind of refusal:
/// a later refusal must not make an earlier secret storable.
#[derive(Default)]
pub(super) struct RefusedTexts {
    /// Private markers and the denylist.
    pub private: [Option<String>; 2],
    /// Capture rules.
    pub ruled: [Option<String>; 2],
    /// The latest refusal had no text, so the hash above is not what the
    /// clipboard holds now.
    pub private_textless: [bool; 2],
    pub ruled_textless: [bool; 2],
}

pub(super) fn slot(origin: CaptureOrigin) -> usize {
    usize::from(origin == CaptureOrigin::Primary)
}

/// The rules as last read from the config, with their compiled patterns.
#[derive(Default)]
pub(super) struct RuleCache {
    /// Only its `rules`, to see whether they changed.
    source: clipmonger_core::config::PrivacyConfig,
    rules: Vec<ProgramRule>,
    patterns: Vec<IgnorePatterns>,
}

/// Most windows a report may tell apart, and identities per window.
const MAX_REPORT_WINDOWS: usize = 16;

/// The windows a report's copy may have come from, each with its identities:
/// `source_windows`, or else one window with all of `ids`. A field that
/// cannot be read is ignored rather than failing the report.
pub(super) fn report_windows<'a>(event: &'a Value, ids: &[&'a str]) -> Vec<Vec<&'a str>> {
    let windows = event
        .get("source_windows")
        .and_then(Value::as_array)
        .filter(|windows| (1..=MAX_REPORT_WINDOWS).contains(&windows.len()))
        .and_then(|windows| {
            windows
                .iter()
                .map(|window| {
                    let window = window
                        .as_array()
                        .filter(|window| window.len() <= MAX_REPORT_WINDOWS)?;
                    Some(
                        window
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|id| id.len() <= 256 && !id.chars().any(char::is_control))
                            .collect(),
                    )
                })
                .collect::<Option<Vec<Vec<&str>>>>()
        });
    match windows {
        // The flat list too: what cannot be read above must not lift a rule.
        Some(mut windows) => {
            windows.push(ids.to_vec());
            windows
        }
        None => vec![ids.to_vec()],
    }
}

impl DaemonState {
    /// Whether captures name the program they came from, so that rules for a
    /// program and the ignore list can apply. Under Wayland only the GNOME
    /// extension can tell.
    #[allow(clippy::unused_self)] // self used only in backend cfg branches
    pub(super) fn capture_program_known(&self) -> bool {
        #[cfg(all(windows, feature = "backend-windows"))]
        if self.caps.has_backend("windows") {
            return true;
        }
        #[cfg(linux_x11)]
        if self.x11_session && self.caps.has_backend("x11") {
            return true;
        }
        #[cfg(macos_backend)]
        if self.caps.has_backend("macos") {
            return true;
        }
        self.extension_connected()
    }

    /// What the rules take away from a copy made from `windows`.
    pub(super) fn capture_decision(
        &self,
        windows: &[Vec<&str>],
    ) -> Result<CaptureDecision, IpcError> {
        self.capture_decision_for(windows, false)
    }

    fn capture_decision_for(
        &self,
        windows: &[Vec<&str>],
        unknown_macos_source: bool,
    ) -> Result<CaptureDecision, IpcError> {
        let config = self
            .config
            .lock()
            .map_err(|_| IpcError::new("internal", "config state poisoned".to_string()))?;
        let mut cache = self
            .rule_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.source.rules != config.privacy.rules {
            cache.source.rules.clone_from(&config.privacy.rules);
            cache.rules = config.privacy.program_rules();
            cache.patterns.clear();
        }
        let mut decision = decide(&cache.rules, config.privacy.only_listed_programs, windows);
        if unknown_macos_source {
            // A delayed writer may be any named program, regardless of which
            // rule would normally match first. Unknown copies cannot safely
            // lift any of those programs' restrictions.
            for rule in &cache.rules {
                if matches!(rule.app.trim(), "" | "*") {
                    continue;
                }
                if !rule.store {
                    decision.refusal = Some(Refusal::Rule);
                }
                for class in &rule.skip {
                    if !decision.skip.contains(class) {
                        decision.skip.push(class);
                    }
                }
                if !rule.ignore_patterns.is_empty()
                    && !decision.patterns.contains(&rule.ignore_patterns)
                {
                    decision.patterns.push(rule.ignore_patterns.clone());
                }
            }
        }
        Ok(decision)
    }

    /// Whether a text format matches a pattern of a matched rule.
    pub(super) fn ignored_by_rule_pattern(
        &self,
        lists: &[Vec<String>],
        payloads: &[(String, Vec<u8>)],
    ) -> bool {
        let mut cache = self
            .rule_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        lists.iter().any(|list| {
            if let Some(compiled) = cache.patterns.iter().find(|p| p.compiled_from(list)) {
                return compiled.matches(payloads);
            }
            let compiled = IgnorePatterns::compile(list);
            let matched = compiled.matches(payloads);
            cache.patterns.push(compiled);
            matched
        })
    }

    pub(super) fn own_write_pending(&self, origin: &str, event: &CaptureEvent) -> bool {
        let primary = if event.origin == CaptureOrigin::Primary {
            "-primary"
        } else {
            ""
        };
        self.self_writes.lock().is_ok_and(|registry| {
            registry.pending_for(&format!("{origin}{primary}"), self.self_write_now())
        })
    }

    /// The rules for a native copy, or `None` once it is refused. A refusal
    /// is left in the decision while one of our own writes may be what was
    /// seen: that has to be read to be recognised.
    pub(super) fn native_rules<T: ClipboardTransfer>(
        &self,
        origin: &str,
        event: &CaptureEvent,
        transfer: &T,
    ) -> Result<Option<CaptureDecision>, IpcError> {
        let ids = event.source_apps.iter().map(String::as_str).collect();
        let rules =
            self.capture_decision_for(&[ids], origin == "macos" && event.source_apps.is_empty())?;
        let Some(refusal) = rules.refusal else {
            return Ok(Some(rules));
        };
        if self.own_write_pending(origin, event) {
            return Ok(Some(rules));
        }
        self.refuse_native(origin, event, transfer, (refusal, rules.named_refusal))?;
        Ok(None)
    }

    /// Count a copy of which the rules left nothing to store.
    pub(super) fn record_emptied(
        &self,
        named: bool,
        initial: bool,
        primary: bool,
    ) -> Result<(), IpcError> {
        self.record_rule_refusal((Refusal::Rule, named), initial, primary)
    }

    /// Refuse a native copy that holds only formats the rules skip.
    pub(super) fn refuse_emptied<T: ClipboardTransfer>(
        &self,
        origin: &str,
        event: &CaptureEvent,
        transfer: &T,
        named: bool,
    ) -> Result<(), IpcError> {
        self.refuse_native(origin, event, transfer, (Refusal::Rule, named))
    }

    /// Offer to empty the clipboard of a native copy that was read and then
    /// left with nothing to store.
    pub(super) fn note_emptied(&self, origin: &str, event: &CaptureEvent) {
        // Wayland could only compare a text, and there is none here.
        if origin != "wayland" && event.origin != CaptureOrigin::Primary && !event.initial {
            self.note_ruled_out(origin, event);
        }
    }

    pub(super) fn refuse_unless_own_write<T: ClipboardTransfer>(
        &self,
        origin: &str,
        event: &CaptureEvent,
        transfer: &T,
        monitor: &clipmonger_core::config::MonitorConfig,
        mut wanted: Vec<OversizeEntry>,
        refusal: (Refusal, bool),
    ) -> Result<bool, IpcError> {
        let identity = oversize_identity(&wanted);
        let dropped = limit_capture_offers(&mut wanted, monitor);
        let mut payloads: Vec<_> = wanted
            .into_iter()
            .filter_map(|entry| {
                transfer
                    .read_capture(event.origin, &entry.mime, monitor.max_bytes)
                    .ok()
                    .filter(|bytes| !monitor.exceeds_format_limit(&entry.mime, bytes.len() as u64))
                    .map(|bytes| (entry.mime, bytes))
            })
            .collect();
        payloads.retain(|(mime, _)| !dropped.companion(mime));
        let own = if payloads.is_empty() {
            self.suppress_capture_hash(origin, event, &identity)
        } else {
            self.suppress_capture(origin, event, &payloads)
        };
        if !own {
            self.refuse_native(origin, event, transfer, refusal)?;
        }
        Ok(false)
    }

    /// Refuse a native copy the way a denylisted program's is.
    fn refuse_native<T: ClipboardTransfer>(
        &self,
        origin: &str,
        event: &CaptureEvent,
        transfer: &T,
        (refusal, named): (Refusal, bool),
    ) -> Result<(), IpcError> {
        let _push = self.hold_note_push();
        // The Windows clipboard has no keepers that offer a copy again.
        if origin != "windows" {
            let limit = self.refused_text_limit();
            let text = ["text/plain;charset=utf-8", "text/plain"]
                .iter()
                .find_map(|mime| transfer.read_capture(event.origin, mime, limit).ok())
                .filter(|bytes| !bytes.is_empty());
            self.remember_ruled_text(event.origin, text.as_deref());
        }
        let primary = event.origin == CaptureOrigin::Primary;
        self.record_rule_refusal((refusal, named), event.initial, primary)?;
        if !primary {
            if !event.initial {
                self.note_ruled_out(origin, event);
            }
            // A Klipper refill must never stand in for a refused copy.
            self.last_capture_read
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }

    /// How much of a refused copy's text is read to recognise it again: at
    /// least what a capture could store.
    pub(super) fn refused_text_limit(&self) -> u64 {
        self.config.lock().map_or(SENSITIVE_TEXT_MAX, |config| {
            config.monitor.max_bytes.max(SENSITIVE_TEXT_MAX)
        })
    }

    /// A refusal without a text, such as a picture, keeps the earlier one: a
    /// keeper may still offer that again.
    fn remember_ruled_text(&self, origin: CaptureOrigin, text: Option<&[u8]>) {
        if let Ok(mut slots) = self.sensitive_text.lock() {
            slots.ruled_textless[slot(origin)] = text.is_none();
            if let Some(text) = text {
                slots.ruled[slot(origin)] = Some(sensitive_text_hash(text));
            }
        }
    }

    /// Remember the text of a copy that a rule refused after reading it.
    pub(super) fn remember_ruled_payloads(&self, primary: bool, payloads: &[(String, Vec<u8>)]) {
        let origin = if primary {
            CaptureOrigin::Primary
        } else {
            CaptureOrigin::Clipboard
        };
        let text = payloads
            .iter()
            .find(|(mime, _)| mime.split(';').next().map(str::trim) == Some("text/plain"));
        self.remember_ruled_text(origin, text.map(|(_, bytes)| bytes.as_slice()));
    }

    /// Count and note a refusal. Only a rule that names the program uses up
    /// "ignore next copy": anything wider cannot tell a new copy from one a
    /// keeper offers again.
    fn record_rule_refusal(
        &self,
        (refusal, named): (Refusal, bool),
        initial: bool,
        primary: bool,
    ) -> Result<(), IpcError> {
        if named && !initial && !primary {
            self.disarm_ignore_next();
        }
        self.count_privacy_skip(refusal.reason(), true, initial, primary)?;
        Ok(())
    }

    /// Refuse a report's copy, unless it is the extension reading back our
    /// own paste.
    pub(super) fn refuse_report_unless_echo(
        &self,
        params: &Value,
        meta: &CaptureReportMetadata<'_>,
        cfg: &clipmonger_core::Config,
        refusal: (Refusal, bool),
        initial: bool,
    ) -> Result<(), IpcError> {
        let _push = self.hold_note_push();
        let clip = params["event"]["clip"].as_str().unwrap_or_default();
        // Read only for the hash and the paste check; a report that cannot
        // be decoded is refused all the same.
        let mut payloads =
            super::decode_report_payloads(meta, cfg, &mut false, false, &mut Vec::new())
                .unwrap_or_default();
        payloads.extend(self.claim_report_blobs(clip, meta, cfg));
        super::order_report_payloads(&mut payloads, meta.offers);
        if self.report_is_paste_echo(&payloads, &super::limited_report_identity(meta, cfg)) {
            return Ok(());
        }
        let text = trim_text_terminators(&payloads)
            .iter()
            .find(|(mime, _)| mime.split(';').next().map(str::trim) == Some("text/plain"))
            .map(|(_, bytes)| bytes.clone())
            .filter(|bytes| !bytes.is_empty());
        self.remember_ruled_text(CaptureOrigin::Clipboard, text.as_deref());
        self.record_rule_refusal(refusal, initial, false)?;
        if !initial {
            self.note_refused_report(params);
        }
        Ok(())
    }
}
