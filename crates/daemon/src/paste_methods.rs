//! Per-program policy at target capture boundaries, before any focus or input.
use super::DaemonState;
#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend
))]
use super::{IpcError, Value};
#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend,
    test
))]
use clipmonger_platform::paste_policy::{resolve_paste_delivery, PasteMethod, PasteSelection};

#[cfg(any(
    all(windows, feature = "backend-windows"),
    linux_x11,
    linux_wayland,
    macos_backend,
    test
))]
pub(super) fn warn_type_unsupported() {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        super::daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Warn,
            "paste.method_unsupported",
            &[("class", "type")],
        );
    }
}

#[cfg(linux_wayland)]
pub(super) fn warn_extension_outdated(
    methods: &Value,
    answer: &Value,
    warned: &std::sync::atomic::AtomicBool,
) -> bool {
    let unconfirmed = answer.get("paste_methods").and_then(Value::as_u64) != Some(1);
    // Older extensions do not report the chosen method or target identities.
    // Warn conservatively when their reply cannot confirm a non-default rule.
    let nondefault = methods.as_array().is_some_and(|rules| {
        rules.iter().any(|rule| {
            rule.get("chord")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<PasteMethod>().ok())
                .is_some_and(|method| {
                    let app = rule.get("app").and_then(Value::as_str).unwrap_or("*");
                    let legacy =
                        clipmonger_platform::paste_policy::resolve_paste_method(&[], &[app]);
                    method != legacy
                })
        })
    });
    if unconfirmed && nondefault && !warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
        super::daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Warn,
            "paste.extension_outdated",
            &[("class", "methods_unconfirmed")],
        );
        return true;
    }
    false
}

impl DaemonState {
    #[cfg(any(
        all(windows, feature = "backend-windows"),
        linux_x11,
        linux_wayland,
        macos_backend,
        test
    ))]
    pub(super) fn resolved_paste_method(&self, ids: &[&str], can_type: bool) -> PasteMethod {
        if can_type {
            return self.paste_selection(ids, cfg!(target_os = "macos")).method;
        }
        let selection = self.config.lock().map_or_else(
            |_| {
                resolve_paste_delivery(
                    &[],
                    ids,
                    clipmonger_core::PasteDelivery::ClipboardRestore,
                    cfg!(target_os = "macos"),
                )
            },
            |cfg| {
                resolve_paste_delivery(
                    &cfg.popup.paste_chords,
                    ids,
                    clipmonger_core::PasteDelivery::ClipboardRestore,
                    cfg!(target_os = "macos"),
                )
            },
        );
        if selection.method == PasteMethod::Type {
            warn_type_unsupported();
            resolve_paste_delivery(
                &[],
                ids,
                clipmonger_core::PasteDelivery::ClipboardRestore,
                cfg!(target_os = "macos"),
            )
            .method
        } else {
            selection.method
        }
    }

    #[cfg(any(
        all(windows, feature = "backend-windows"),
        linux_x11,
        linux_wayland,
        macos_backend,
        test
    ))]
    pub(super) fn paste_selection(&self, ids: &[&str], macos: bool) -> PasteSelection {
        self.config.lock().map_or_else(
            |_| {
                resolve_paste_delivery(
                    &[],
                    ids,
                    clipmonger_core::PasteDelivery::ClipboardRestore,
                    macos,
                )
            },
            |cfg| resolve_paste_delivery(&cfg.popup.paste_chords, ids, cfg.popup.delivery, macos),
        )
    }

    #[cfg(linux_x11)]
    pub(super) fn x11_paste_method(
        &self,
        target: &clipmonger_platform::types::PasteTarget,
    ) -> PasteMethod {
        let ids = x11_target_ids(target);
        let refs: Vec<_> = ids.iter().map(String::as_str).collect();
        self.resolved_paste_method(&refs, false)
    }

    #[cfg(linux_wayland)]
    pub(super) fn extension_paste_rules(&self) -> Value {
        let entries = self
            .config
            .lock()
            .map(|cfg| cfg.popup.paste_chords.clone())
            .unwrap_or_default();
        serde_json::to_value(clipmonger_platform::paste_policy::paste_delivery_rules(
            &entries,
            clipmonger_core::PasteDelivery::ClipboardRestore,
            false,
        ))
        .unwrap_or_default()
    }

    #[cfg(linux_wayland)]
    pub(super) fn warn_extension_outdated(
        &self,
        answer: &Value,
        warned: &std::sync::atomic::AtomicBool,
    ) -> bool {
        let user_rules = self
            .config
            .lock()
            .ok()
            .and_then(|cfg| serde_json::to_value(&cfg.popup.paste_chords).ok())
            .unwrap_or_default();
        warn_extension_outdated(&user_rules, answer, warned)
    }

    #[cfg(linux_wayland)]
    pub(super) fn wayland_builtin_paste_method(&self) -> PasteMethod {
        let ids = self
            .focus
            .lock()
            .ok()
            .and_then(|f| f.target.clone())
            .unwrap_or_default();
        let refs: Vec<_> = ids.iter().map(String::as_str).collect();
        clipmonger_platform::paste_policy::resolve_paste_method(&[], &refs)
    }

    #[cfg(linux_wayland)]
    pub(super) fn wayland_paste_method(&self) -> PasteMethod {
        let ids = self
            .focus
            .lock()
            .ok()
            .and_then(|f| f.target.clone())
            .unwrap_or_default();
        let refs: Vec<_> = ids.iter().map(String::as_str).collect();
        self.resolved_paste_method(&refs, false)
    }

    #[cfg(any(all(windows, feature = "backend-windows"), linux_x11, macos_backend))]
    pub(super) fn copy_for_paste(
        &self,
        clip: clipmonger_platform::types::ClipRef,
        payloads: &[(String, Vec<u8>)],
    ) -> Result<Value, IpcError> {
        let mut result = self.copy_clip_with(clip, || self.copy_payloads(payloads))?;
        result["toast"] = Value::from("paste.manual");
        #[cfg(any(linux_wayland, linux_x11))]
        self.manual_paste_hint();
        Ok(result)
    }
}

/// Global typing preserves rich clips; explicit typing intentionally takes plain text.
#[cfg(any(macos_backend, test))]
pub(super) fn macos_typing_text(
    selection: PasteSelection,
    payloads: &[(String, Vec<u8>)],
    limit: u64,
) -> Option<&str> {
    if selection.method != PasteMethod::Type || (!selection.explicit && payloads.len() != 1) {
        return None;
    }
    payloads
        .iter()
        .find(|(mime, _)| mime.starts_with("text/plain"))
        .and_then(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .filter(|text| text.chars().count() as u64 <= limit)
}

#[cfg(any(all(windows, feature = "backend-windows"), test))]
pub(super) fn helper_method_unsupported(selection: PasteSelection) -> bool {
    selection.explicit
        && !matches!(
            selection.method,
            PasteMethod::CtrlV | PasteMethod::Type | PasteMethod::None
        )
}

#[cfg(any(macos_backend, test))]
pub(super) trait MacTypingTarget {
    fn bring_to_front(&self, pid: i32) -> clipmonger_platform::types::Result<()>;
    fn type_unicode(&self, text: &str) -> clipmonger_platform::types::Result<()>;
}

#[cfg(macos_backend)]
impl MacTypingTarget for clipmonger_backend_macos::MacPaste {
    fn bring_to_front(&self, pid: i32) -> clipmonger_platform::types::Result<()> {
        Self::bring_to_front(self, pid)
    }

    fn type_unicode(&self, text: &str) -> clipmonger_platform::types::Result<()> {
        Self::type_unicode(self, text)
    }
}

#[cfg(any(macos_backend, test))]
pub(super) fn type_macos_after_wait(
    paste: &impl MacTypingTarget,
    pid: i32,
    text: &str,
) -> clipmonger_platform::types::Result<()> {
    paste.bring_to_front(pid)?;
    paste.type_unicode(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// What a terminal pastes with here.
    const TERMINAL: PasteMethod = if cfg!(target_os = "macos") {
        PasteMethod::CtrlV
    } else {
        PasteMethod::CtrlShiftV
    };

    #[test]
    fn fix3_macos_typing_calls_the_wait_even_when_it_is_a_noop() {
        use std::cell::Cell;
        struct Target {
            waited: Cell<bool>,
        }
        impl MacTypingTarget for Target {
            fn bring_to_front(&self, pid: i32) -> clipmonger_platform::types::Result<()> {
                assert_eq!(pid, 7);
                self.waited.set(true);
                Ok(())
            }
            fn type_unicode(&self, text: &str) -> clipmonger_platform::types::Result<()> {
                assert!(
                    self.waited.get(),
                    "typing must call the target activation wait"
                );
                assert_eq!(text, "text");
                Ok(())
            }
        }
        type_macos_after_wait(
            &Target {
                waited: Cell::new(false),
            },
            7,
            "text",
        )
        .unwrap();
    }

    #[test]
    fn fix3_macos_typing_failed_wait_sends_nothing() {
        struct Target;
        impl MacTypingTarget for Target {
            fn bring_to_front(&self, pid: i32) -> clipmonger_platform::types::Result<()> {
                assert_eq!(pid, 7);
                Err(clipmonger_platform::types::Error::Denied(
                    "activation timed out".into(),
                ))
            }
            fn type_unicode(&self, _: &str) -> clipmonger_platform::types::Result<()> {
                panic!("a failed activation wait must send no text")
            }
        }
        assert!(matches!(type_macos_after_wait(&Target, 7, "text"),
            Err(clipmonger_platform::types::Error::Denied(reason)) if reason == "activation timed out"));
    }

    #[test]
    fn macos_global_typing_preserves_rich_payloads_and_counts_characters() {
        use clipmonger_platform::paste_policy::PasteSelection;
        let global = PasteSelection {
            method: PasteMethod::Type,
            explicit: false,
        };
        let explicit = PasteSelection {
            explicit: true,
            ..global
        };
        let plain = [("text/plain".into(), "éé".as_bytes().to_vec())];
        let rich = [
            plain[0].clone(),
            ("text/html".into(), b"<b>hi</b>".to_vec()),
        ];
        assert_eq!(macos_typing_text(global, &plain, 2), Some("éé"));
        assert_eq!(macos_typing_text(global, &plain, 1), None);
        assert_eq!(macos_typing_text(global, &rich, 2), None);
        assert_eq!(macos_typing_text(explicit, &rich, 2), Some("éé"));
        assert_eq!(macos_typing_text(explicit, &rich, 1), None);
        assert_eq!(macos_typing_text(explicit, &rich[1..], 10), None);
    }

    #[test]
    fn daemon_selection_keeps_global_typing_and_specific_overrides_on_native_routes() {
        let dir = std::env::temp_dir().join(format!("cm-native-method-{}", uuid::Uuid::now_v7()));
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).unwrap());
        let mut cfg = clipmonger_core::Config::default();
        cfg.popup.delivery = clipmonger_core::PasteDelivery::UnicodeInject;
        state.set_config(cfg.clone());
        for macos in [false, true] {
            assert_eq!(
                state.paste_selection(&["kitty"], macos),
                PasteSelection {
                    method: PasteMethod::Type,
                    explicit: false
                }
            );
        }
        assert_eq!(
            state.resolved_paste_method(&["kitty"], true),
            PasteMethod::Type
        );
        assert_eq!(state.resolved_paste_method(&["kitty"], false), TERMINAL);
        cfg.popup.paste_chords.insert(
            0,
            clipmonger_core::config::PasteChord {
                app: "kitty".into(),
                chord: "ctrl+v".into(),
            },
        );
        state.set_config(cfg);
        for macos in [false, true] {
            assert_eq!(
                state.paste_selection(&["kitty"], macos),
                PasteSelection {
                    method: PasteMethod::CtrlV,
                    explicit: true
                }
            );
        }
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(linux_wayland)]
    #[test]
    fn old_extensions_warn_once_for_unconfirmed_nondefault_policy() {
        let warned = std::sync::atomic::AtomicBool::new(false);
        let old = serde_json::json!({"ok":true,"injected":true});
        let modern = serde_json::json!({"ok":true,"paste_methods":1});
        let standard = serde_json::json!([{"app":"*","chord":"ctrl+v"}]);
        let custom = serde_json::json!([{"app":"*","chord":"none"}]);
        assert!(!warn_extension_outdated(&standard, &old, &warned));
        assert!(!warn_extension_outdated(&custom, &modern, &warned));
        assert!(warn_extension_outdated(&custom, &old, &warned));
        assert!(!warn_extension_outdated(&custom, &old, &warned));
    }

    #[cfg(linux_wayland)]
    #[test]
    fn old_extensions_warn_for_explicit_terminal_ctrl_v_only_when_it_changes_legacy_policy() {
        let old = serde_json::json!({"ok": true});
        for (app, chord, expected) in [
            ("*", "ctrl+v", false),
            ("editor", "ctrl+v", false),
            ("KITTY.desktop", "ctrl+v", true),
            ("kitty", "ctrl+shift+v", false),
            ("editor", "ctrl+shift+v", true),
        ] {
            let warned = std::sync::atomic::AtomicBool::new(false);
            let rules = serde_json::json!([{ "app": app, "chord": chord }]);
            assert_eq!(
                warn_extension_outdated(&rules, &old, &warned),
                expected,
                "{app}: {chord}"
            );
            assert!(!warn_extension_outdated(&rules, &old, &warned));
        }
    }

    #[test]
    fn explicit_linux_typing_uses_terminal_fallback_and_extension_ignores_global_typing() {
        let dir = std::env::temp_dir().join(format!("cm-linux-method-{}", uuid::Uuid::now_v7()));
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).unwrap());
        let mut cfg = clipmonger_core::Config::default();
        cfg.popup.delivery = clipmonger_core::PasteDelivery::UnicodeInject;
        state.set_config(cfg.clone());
        #[cfg(linux_wayland)]
        {
            let rules = state.extension_paste_rules();
            assert!(!rules
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["chord"] == "type"));
        }
        cfg.popup.paste_chords = vec![clipmonger_core::config::PasteChord {
            app: "*".into(),
            chord: "type".into(),
        }];
        state.set_config(cfg);
        assert_eq!(state.resolved_paste_method(&["kitty"], false), TERMINAL);
        assert_eq!(
            state.resolved_paste_method(&["editor"], false),
            PasteMethod::CtrlV
        );
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(linux_wayland)]
    #[test]
    fn default_user_table_never_warns_for_builtin_extension_rules() {
        let dir =
            std::env::temp_dir().join(format!("cm-extension-warning-{}", uuid::Uuid::now_v7()));
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).unwrap());
        let warned = std::sync::atomic::AtomicBool::new(false);
        assert!(!state.warn_extension_outdated(&serde_json::json!({"ok":true}), &warned));
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn elevated_helper_warns_only_for_explicit_unsupported_methods() {
        for (method, explicit, unsupported) in [
            (PasteMethod::CtrlShiftV, false, false),
            (PasteMethod::CtrlShiftV, true, true),
            (PasteMethod::ShiftInsert, true, true),
            (PasteMethod::CtrlV, true, false),
            (PasteMethod::Type, true, false),
        ] {
            assert_eq!(
                helper_method_unsupported(PasteSelection { method, explicit }),
                unsupported
            );
        }
        assert_eq!(
            resolve_paste_delivery(
                &[],
                &["alacritty.exe"],
                clipmonger_core::PasteDelivery::ClipboardRestore,
                false
            )
            .method,
            PasteMethod::CtrlShiftV
        );
    }

    #[test]
    fn config_rejects_unknown_methods_without_changing_the_document() {
        let mut cfg = clipmonger_core::Config::default();
        let before = cfg.clone();
        assert!(super::super::apply_config_key(
            &mut cfg,
            "popup.paste_chords",
            &serde_json::json!([{"app":"x", "chord":"ctrl+x"}])
        )
        .is_err());
        assert_eq!(cfg, before);
        for chord in ["ctrl+v", "ctrl+shift+v", "shift+insert", "type", "none"] {
            super::super::apply_config_key(
                &mut cfg,
                "popup.paste_chords",
                &serde_json::json!([{"app":"x", "chord":chord}]),
            )
            .unwrap();
        }
    }
}

#[cfg(all(test, linux_x11))]
mod x11_tests {
    use super::*;
    use clipmonger_platform::types::{AppId, PasteTarget, PlatformHandle, Result};
    use std::sync::{Arc, Mutex};

    struct Engine {
        method: PasteMethod,
        calls: Arc<Mutex<Vec<(PasteMethod, bool)>>>,
    }
    impl super::super::PermanentX11Engine for Engine {
        fn serving_health(&self) -> Result<bool> {
            Ok(true)
        }
        fn set_method(&mut self, method: PasteMethod) {
            self.method = method;
        }
        fn deliver(&self, _: &PasteTarget, _: uuid::Uuid, _: &[(String, Vec<u8>)]) -> Result<()> {
            self.calls.lock().unwrap().push((self.method, false));
            Ok(())
        }
        fn copy(
            &self,
            _: &[(String, Vec<u8>)],
            _: &mut clipmonger_backend_x11::paste::ClipboardWriteHook<'_>,
        ) -> Result<()> {
            self.calls.lock().unwrap().push((self.method, true));
            Ok(())
        }
    }

    #[test]
    fn configured_app_reaches_cached_engine_and_none_uses_only_copy() {
        let dir = std::env::temp_dir().join(format!("cm-paste-method-{}", uuid::Uuid::now_v7()));
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let target = PasteTarget {
            app: AppId {
                exe: "Editor.EXE".into(),
                title_hash: 0,
            },
            window_title_hash: 0,
            handle: PlatformHandle::X11Window(42),
            captured_ms: 0,
        };
        let payloads = [("text/plain".into(), b"hello".to_vec())];
        for (index, chord) in ["shift+insert", "none", "ctrl+shift+v"]
            .into_iter()
            .enumerate()
        {
            let mut cfg = clipmonger_core::Config::default();
            cfg.popup.paste_chords = vec![clipmonger_core::config::PasteChord {
                app: "editor".into(),
                chord: chord.into(),
            }];
            state.set_config(cfg);
            state
                .deliver_x11_with_factory(uuid::Uuid::now_v7(), &target, &payloads, || {
                    assert_eq!(
                        index, 0,
                        "reuse the engine and apply the current table each time"
                    );
                    Ok(Box::new(Engine {
                        method: PasteMethod::CtrlV,
                        calls: calls.clone(),
                    }))
                })
                .unwrap();
        }
        assert_eq!(
            *calls.lock().unwrap(),
            [
                (PasteMethod::ShiftInsert, false),
                (PasteMethod::None, true),
                (PasteMethod::CtrlShiftV, false)
            ]
        );
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(linux_wayland)]
pub(super) fn warn_primary_unsupported(method: PasteMethod, supported: bool) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    warn_primary_unsupported_once(method, supported, &WARNED);
}

#[cfg(linux_wayland)]
fn warn_primary_unsupported_once(
    method: PasteMethod,
    supported: bool,
    warned: &std::sync::atomic::AtomicBool,
) -> bool {
    if method == PasteMethod::ShiftInsert
        && !supported
        && !warned.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        crate::daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Warn,
            "paste.primary_unsupported",
            &[("operation", "primary_write"), ("class", "unsupported")],
        );
        true
    } else {
        false
    }
}

/// Publish PRIMARY when the paste needs it. A paste that goes on without it
/// also gets the log class saying why.
#[cfg(linux_wayland)]
fn begin_wayland_primary<P>(
    method: PasteMethod,
    supported: bool,
    begin: impl FnOnce() -> Result<P, String>,
) -> (Option<P>, Option<&'static str>) {
    if method != PasteMethod::ShiftInsert {
        return (None, None);
    }
    if !supported {
        return (None, Some("unsupported"));
    }
    begin().map_or((None, Some("write")), |primary| (Some(primary), None))
}

#[cfg(linux_wayland)]
fn warn_primary_write_failed() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        super::daemon_runtime_emit(
            clipmonger_core::runtime_log::Severity::Warn,
            "paste.primary_unsupported",
            &[("operation", "primary_write"), ("class", "write")],
        );
    });
}

#[cfg(all(test, linux_wayland))]
mod primary_routes {
    use super::*;
    use clipmonger_backend_wayland::probe::{probe_step, Globals, ProbeState};

    #[test]
    fn primary_routes_support_ext_and_wlr_v2_and_warn_once_for_fallbacks() {
        let warned = std::sync::atomic::AtomicBool::new(false);
        for (ext, wlr, supported) in [
            (Some(1), None, true),
            (None, Some(2), true),
            (None, Some(1), false),
            (None, None, false),
        ] {
            let probe = probe_step(
                &ProbeState::default(),
                &Globals {
                    ext,
                    wlr,
                    primary_ext: true,
                },
            );
            assert_eq!(probe.primary_supported, supported);
            let fresh = std::sync::atomic::AtomicBool::new(false);
            assert!(!warn_primary_unsupported_once(
                PasteMethod::CtrlV,
                supported,
                &fresh
            ));
            assert_eq!(
                warn_primary_unsupported_once(PasteMethod::ShiftInsert, supported, &fresh),
                !supported
            );
            assert!(!warn_primary_unsupported_once(
                PasteMethod::ShiftInsert,
                supported,
                &fresh
            ));
        }
        assert!(warn_primary_unsupported_once(
            PasteMethod::ShiftInsert,
            false,
            &warned
        ));
        assert!(!warn_primary_unsupported_once(
            PasteMethod::ShiftInsert,
            false,
            &warned
        ));
    }
}

#[cfg(all(test, linux_wayland))]
mod wayland_delivery_tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn wayland_none_copies_without_entering_the_paste_route() {
        let result = route_wayland_method(
            PasteMethod::None,
            || Ok(serde_json::json!({"copied":true,"toast":"paste.manual"})),
            || panic!("none must not probe, focus, begin PRIMARY or inject"),
        )
        .unwrap();
        assert_eq!(result["toast"], "paste.manual");
    }

    #[test]
    fn unavailable_primary_falls_back_before_any_wayland_injector() {
        for supported in [false, true] {
            for fallback in [PasteMethod::CtrlV, PasteMethod::CtrlShiftV] {
                let result = with_wayland_primary(
                    PasteMethod::ShiftInsert,
                    supported,
                    true,
                    fallback,
                    || Err::<(), _>("PRIMARY begin failed".into()),
                    |method| {
                        assert_eq!(method, fallback);
                        Ok(true)
                    },
                    |(), _| panic!("failed PRIMARY must not restore"),
                );
                assert_eq!(result, Ok(true));
            }
        }
    }

    #[test]
    fn a_failed_primary_publish_is_not_logged_as_unsupported() {
        let failed = || Err::<(), _>("PRIMARY begin failed".to_string());
        assert_eq!(
            begin_wayland_primary(PasteMethod::ShiftInsert, true, failed),
            (None, Some("write"))
        );
        assert_eq!(
            begin_wayland_primary(PasteMethod::ShiftInsert, false, failed),
            (None, Some("unsupported"))
        );
        assert_eq!(
            begin_wayland_primary(PasteMethod::ShiftInsert, true, || Ok(())),
            (Some(()), None)
        );
        assert_eq!(
            begin_wayland_primary(PasteMethod::CtrlV, true, failed),
            (None, None)
        );
    }

    #[test]
    fn ctrl_v_never_begins_primary_and_injection_precedes_restore() {
        for (method, injection) in [
            (PasteMethod::CtrlV, Ok(true)),
            (PasteMethod::ShiftInsert, Ok(true)),
            (PasteMethod::ShiftInsert, Ok(false)),
            (PasteMethod::ShiftInsert, Err("focus".into())),
        ] {
            let events = RefCell::new(Vec::new());
            let expected = injection.clone();
            let result = with_wayland_primary(
                method,
                true,
                true,
                PasteMethod::CtrlV,
                || {
                    events.borrow_mut().push("begin");
                    Ok(())
                },
                |_| {
                    events.borrow_mut().push("inject");
                    injection
                },
                |(), injected| {
                    events
                        .borrow_mut()
                        .push(if injected { "dwell+restore" } else { "restore" });
                    Err("restore failed".into())
                },
            );
            assert_eq!(
                result, expected,
                "restore errors must not overwrite the injection result"
            );
            assert_eq!(
                *events.borrow(),
                if method == PasteMethod::CtrlV {
                    vec!["inject"]
                } else if expected == Ok(true) {
                    vec!["begin", "inject", "dwell+restore"]
                } else {
                    vec!["begin", "inject", "restore"]
                }
            );
        }
        assert_eq!(
            with_wayland_primary(
                PasteMethod::ShiftInsert,
                true,
                true,
                PasteMethod::CtrlV,
                || Err::<(), _>("PRIMARY unavailable".into()),
                |_| Ok(true),
                |(), _| panic!("no PRIMARY to restore")
            ),
            Ok(true)
        );
    }
}

#[cfg(linux_wayland)]
pub(super) fn route_wayland_method(
    method: PasteMethod,
    copy: impl FnOnce() -> Result<Value, IpcError>,
    paste: impl FnOnce() -> Result<Value, IpcError>,
) -> Result<Value, IpcError> {
    if method == PasteMethod::None {
        copy()
    } else {
        paste()
    }
}

#[cfg(linux_wayland)]
pub(super) fn with_wayland_primary<P>(
    method: PasteMethod,
    supported: bool,
    restore: bool,
    fallback: PasteMethod,
    begin: impl FnOnce() -> Result<P, String>,
    inject: impl FnOnce(PasteMethod) -> Result<bool, String>,
    finish: impl FnOnce(P, bool) -> Result<(), String>,
) -> Result<bool, String> {
    let (primary, failure) = begin_wayland_primary(method, supported, begin);
    match failure {
        Some("write") => warn_primary_write_failed(),
        Some(_) => warn_primary_unsupported(method, false),
        None => {}
    }
    let effective = if method == PasteMethod::ShiftInsert && primary.is_none() {
        fallback
    } else {
        method
    };
    let injected = inject(effective);
    if restore {
        if let Some(primary) = primary {
            if finish(primary, matches!(injected, Ok(true))).is_err() {
                super::daemon_runtime_emit(
                    clipmonger_core::runtime_log::Severity::Warn,
                    "paste.primary_restore_failed",
                    &[("backend", "wayland"), ("class", "restore")],
                );
            }
        }
    }
    injected
}

/// All names the target window reports for its program.
#[cfg(linux_x11)]
pub(super) fn x11_target_ids(target: &clipmonger_platform::types::PasteTarget) -> Vec<String> {
    clipmonger_backend_x11::X11Foreground::connect(None).map_or_else(
        |_| vec![target.app.exe.clone()],
        |f| f.identities_for_target(target),
    )
}

#[cfg(any(linux_x11, linux_wayland))]
pub(super) struct PrimaryCaptureWindow<'a> {
    state: &'a DaemonState,
    id: u64,
}

#[cfg(any(linux_x11, linux_wayland))]
impl Drop for PrimaryCaptureWindow<'_> {
    fn drop(&mut self) {
        let debounce = self
            .state
            .config
            .lock()
            .map_or(500, |cfg| cfg.monitor.primary_debounce_ms);
        let until = self
            .state
            .self_write_now()
            .saturating_add(debounce)
            .saturating_add(500);
        if let Ok(mut registry) = self.state.self_writes.lock() {
            registry.end_primary_window(self.id, until);
        }
    }
}

#[cfg(any(linux_x11, linux_wayland))]
impl DaemonState {
    pub(super) fn primary_write_window<'a, T, E>(
        &'a self,
        window: &mut Option<PrimaryCaptureWindow<'a>>,
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let result = write();
        if result.is_ok() && window.is_none() {
            *window = self.primary_capture_window(PasteMethod::ShiftInsert);
        }
        result
    }

    pub(super) fn primary_capture_window(
        &self,
        method: PasteMethod,
    ) -> Option<PrimaryCaptureWindow<'_>> {
        if method != PasteMethod::ShiftInsert {
            return None;
        }
        let id = self.self_writes.lock().ok()?.begin_primary_window();
        Some(PrimaryCaptureWindow { state: self, id })
    }
}

#[cfg(all(test, any(linux_x11, linux_wayland)))]
mod primary_window_tests {
    use super::*;

    #[test]
    fn primary_window_opens_only_after_a_successful_write_and_closes_on_error() {
        let dir = std::env::temp_dir().join(format!(
            "cm-primary-window-control-{}",
            uuid::Uuid::now_v7()
        ));
        let state = DaemonState::new(clipmonger_core::Store::open(&dir).unwrap());
        let mut window = None;
        let failed = state.primary_write_window(&mut window, || Err::<(), _>("write failed"));
        assert!(failed.is_err());
        assert!(
            window.is_none(),
            "failed writes must never suppress capture"
        );
        let result = (|| {
            state.primary_write_window(&mut window, || Ok::<_, &str>(()))?;
            assert!(state
                .self_writes
                .lock()
                .unwrap()
                .primary_capture_suppressed(u64::MAX));
            Err::<(), _>("injection failed")
        })();
        assert!(result.is_err());
        drop(window);
        assert!(!state
            .self_writes
            .lock()
            .unwrap()
            .primary_capture_suppressed(u64::MAX));
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
