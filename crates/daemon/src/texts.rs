//! The daemon's texts for people: notifications, shortcut descriptions and
//! the admin helper question. Each is looked up when it is shown.

use clipmonger_core::i18n::{self, messages};
use clipmonger_core::runtime_log;

/// Show the language `ui.locale` and `ui.fallback_locale` ask for.
pub(crate) fn apply_language(config: &clipmonger_core::Config) {
    let ui = config.extra.get("ui");
    let saved = |key| ui.and_then(|ui| ui.get(key)).and_then(|tag| tag.as_str());
    i18n::apply(saved("locale"), saved("fallback_locale"));
    log_warnings();
}

fn log_warnings() {
    for warning in i18n::take_warnings() {
        let _ = runtime_log::global_emit(
            runtime_log::Role::Daemon,
            runtime_log::Severity::Warn,
            "i18n.catalog",
            &[("code", &warning)],
        );
    }
}

/// A broken string is only found when it is asked for, so warnings are
/// logged here too.
pub(crate) fn shown(id: &'static str) -> &'static str {
    let text = messages::text(id);
    log_warnings();
    text
}

#[cfg(any(linux_wayland, linux_x11))]
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn failure_body(kind: crate::failure_notice::Kind) -> &'static str {
    shown(match kind {
        crate::failure_notice::Kind::Capture => "notice.capture",
        crate::failure_notice::Kind::Store => "notice.store",
    })
}

#[must_use]
pub fn manual_paste_body() -> &'static str {
    shown("paste.manual")
}

#[must_use]
pub fn press_ctrl_v_body() -> &'static str {
    shown("paste.press_ctrl_v")
}

#[cfg(linux_wayland)]
pub(crate) fn popup_shortcut() -> &'static str {
    shown("daemon.shortcut_popup")
}

/// The description of a permanent clip's shortcut; the reserved ids have
/// their own, whatever name they were given.
#[cfg(linux_wayland)]
pub(crate) fn permanent_shortcut(id: uuid::Uuid, name: &str, is_macro: bool) -> String {
    let fixed = match id {
        crate::IGNORE_NEXT_ID => "daemon.shortcut_ignore_next",
        crate::PLAIN_PASTE_ID => "daemon.shortcut_paste_plain",
        crate::PASTE_QUEUE_ID => "daemon.shortcut_paste_queued",
        _ => {
            let message = if is_macro {
                "daemon.shortcut_macro"
            } else {
                "daemon.shortcut_paste"
            };
            let text = messages::filled(message, &[("name", &name)]);
            log_warnings();
            return text;
        }
    };
    shown(fixed).to_string()
}

/// The question before the admin helper is installed or, in portable mode,
/// started.
#[must_use]
pub fn admin_consent(installed: bool) -> &'static str {
    shown(if installed {
        "daemon.admin_consent_install"
    } else {
        "daemon.admin_consent_portable"
    })
}
