//! A settings reply that switches the language, in its own binary because the
//! selected language is shared by the whole process.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;

use clipmonger_app_ui::app::{AppParts, PopupApp, STATUS_PERIOD};
use clipmonger_app_ui::ipc_bridge::UiEvent;
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_core::i18n;
use serde_json::json;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_reply_that_switches_the_language_shows_the_banner_in_it() {
    let dir = TestDir(
        std::env::temp_dir().join(format!("clipmonger-i18n-reply-{}", uuid::Uuid::now_v7())),
    );
    let locales = dir.0.join("locales");
    fs::create_dir_all(&locales).unwrap();
    fs::write(
        locales.join("sk-XX.toml"),
        r#"[messages]
"settings_file.nothing" = "Nečitateľný {path}"
"popup.hotkey_conflict" = "Obsadené: {chord}"
"#,
    )
    .unwrap();
    i18n::init(Some(&dir.0), Vec::new());

    let (cmds, _sent) = mpsc::channel();
    let (events, received) = mpsc::channel();
    let mut app = PopupApp::new(AppParts {
        profile: dir.0.clone(),
        cmds,
        events: received,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: true,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    let ctx = egui::Context::default();
    let deliver = |app: &mut PopupApp, event: UiEvent| {
        events.send(event).unwrap();
        app.logic(&ctx, WindowKind::Popup);
    };
    let reply = |locale: &str, fallback: Option<&str>| {
        UiEvent::Config(json!({
            "config": {"ui": {"locale": locale}},
            "config_path": "/p/config.toml",
            "file_fallback": fallback,
        }))
    };

    deliver(
        &mut app,
        UiEvent::Status(json!({
            "settings_file": {"path": "/p/config.toml", "using": "nothing"},
            "caps": {"popup_hotkey_conflict": "Ctrl+Alt+V"},
        })),
    );
    assert!(app.vm().banner().starts_with("Clipmonger cannot read"));
    deliver(&mut app, reply("sk-XX", Some("nothing")));
    assert_eq!(app.vm().banner(), "Nečitateľný /p/config.toml");
    deliver(&mut app, reply("en", Some("nothing")));
    assert!(app.vm().banner().starts_with("Clipmonger cannot read"));
    // The banner behind it was recorded in English.
    deliver(&mut app, reply("sk-XX", None));
    assert_eq!(app.vm().banner(), "Obsadené: Ctrl+Alt+V");
}
