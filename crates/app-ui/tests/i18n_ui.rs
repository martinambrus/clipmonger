//! The selected language reaches the popup, Settings and the tray at once.
//! One test in its own binary, because the language is shared by the whole
//! process.

use std::fs;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::config_model::enum_choices;
use clipmonger_app_ui::ipc_bridge::UiEvent;
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_app_ui::tray_logic::{TrayAction, TrayInputs};
use clipmonger_app_ui::{linux_tray, strings, tray_logic};
use clipmonger_core::i18n;
use serde_json::{json, Value};

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const CATALOG: &str = r#"[catalog]
name = "Xish"
[messages]
"popup.search_hint" = "xx search"
"config.title" = "xx title"
"config.apply" = "xx apply"
"config.ui_locale" = "xx language"
"config.ui_fallback_locale" = "xx fallback"
"locale.system" = "xx follow"
"tray.show" = "xx show"
"tray.quit" = "xx quit"
"#;

struct Rig {
    app: PopupApp,
    popup: egui::Context,
    settings: egui::Context,
    events: mpsc::Sender<UiEvent>,
    tray: Arc<Mutex<Vec<TrayAction>>>,
    tray_shown: Arc<Mutex<TrayInputs>>,
}

fn collect(shape: &egui::Shape, out: &mut Vec<String>) {
    match shape {
        egui::Shape::Text(text) => out.push(text.galley.text().to_string()),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, out)),
        _ => {}
    }
}

impl Rig {
    fn new(profile: PathBuf) -> Self {
        let (cmds, commands) = mpsc::channel();
        // Kept open so that sending never fails.
        std::mem::forget(commands);
        let (events, event_rx) = mpsc::channel();
        let tray = Arc::new(Mutex::new(Vec::new()));
        let tray_shown = Arc::new(Mutex::new(TrayInputs::default()));
        let (actions, shown) = (Arc::clone(&tray), Arc::clone(&tray_shown));
        let app = PopupApp::new(AppParts {
            profile,
            cmds,
            events: event_rx,
            tray: Box::new(move |inputs, _| {
                *shown.lock().unwrap() = inputs;
                std::mem::take(&mut *actions.lock().unwrap())
            }),
            hold: None,
            open: true,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        Self {
            app,
            popup: egui::Context::default(),
            settings: egui::Context::default(),
            events,
            tray,
            tray_shown,
        }
    }

    /// Two passes of one window; the texts of the second.
    fn paint(&mut self, kind: WindowKind) -> Vec<String> {
        let ctx = match kind {
            WindowKind::Popup => &self.popup,
            WindowKind::Settings => &self.settings,
            WindowKind::Bar => unreachable!("this rig has no bar"),
        }
        .clone();
        let app = &mut self.app;
        let mut texts = Vec::new();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 2000.0),
                )),
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                app.logic(ui.ctx(), kind);
                app.ui(ui, kind);
            });
            output.textures_delta.clear();
            texts.clear();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut texts);
            }
        }
        texts
    }

    fn reply(&mut self, config: &Value) -> Vec<String> {
        self.events
            .send(UiEvent::Config(json!({ "config": config })))
            .unwrap();
        self.paint(WindowKind::Popup)
    }

    fn tray_labels(&self) -> (Vec<String>, Vec<String>) {
        let inputs = *self.tray_shown.lock().unwrap();
        let linux = linux_tray::linux_menu(&inputs)
            .into_iter()
            .filter_map(|row| match row {
                linux_tray::LinuxMenuRow::Item(item) => Some(item.label),
                _ => None,
            })
            .collect();
        (linux, tray_logic::menu_model(&inputs))
    }
}

fn has(texts: &[String], wanted: &str) -> bool {
    texts.iter().any(|text| text == wanted)
}

#[test]
fn the_selected_language_is_shown_everywhere_at_once() {
    let dir =
        TestDir(std::env::temp_dir().join(format!("clipmonger-i18n-ui-{}", uuid::Uuid::now_v7())));
    let locales = dir.0.join("locales");
    fs::create_dir_all(&locales).unwrap();
    fs::write(locales.join("xx.toml"), CATALOG).unwrap();
    i18n::init(Some(&dir.0), Vec::new());

    // At start the saved setting is read from the profile.
    fs::write(dir.0.join("config.toml"), "[ui]\nlocale = 'xx'\n").unwrap();
    strings::apply_saved_language(&dir.0);
    assert_eq!(strings::text("config.title"), "xx title");
    fs::write(dir.0.join("config.toml"), "[ui]\nlocale = 'not a tag'\n").unwrap();
    strings::apply_saved_language(&dir.0);
    assert_eq!(strings::text("config.title"), "Settings");

    let choices = enum_choices("ui.locale");
    assert_eq!(&choices[..2], ["system", "en"]);
    assert!(choices.iter().any(|choice| choice == "xx"));
    let fallbacks = enum_choices("ui.fallback_locale");
    assert_eq!(fallbacks[0], "en");
    assert!(!fallbacks.iter().any(|choice| choice == "system"));

    let mut rig = Rig::new(dir.0.clone());
    let english = rig.reply(&json!({}));
    assert!(
        has(&english, "Search history and permanents"),
        "{english:?}"
    );
    rig.tray.lock().unwrap().push(TrayAction::OpenConfig);
    rig.paint(WindowKind::Popup);
    rig.app.config().lock().unwrap().tab = "General".to_string();
    let english = rig.paint(WindowKind::Settings);
    for wanted in [
        "Language",
        "Fallback language",
        "Follow the system",
        "English",
    ] {
        assert!(has(&english, wanted), "{wanted}: {english:?}");
    }

    let fail = |rig: &Rig| {
        let mut config = rig.app.config().lock().unwrap();
        config.error = "old error".to_string();
        config
            .field_errors
            .insert("logging.level".to_string(), "old".to_string());
    };
    fail(&rig);
    let popup = rig.reply(&json!({"ui": {"locale": "xx"}}));
    assert!(has(&popup, "xx search"), "{popup:?}");
    {
        let config = rig.app.config().lock().unwrap();
        assert_eq!(config.error, "old error");
        assert!(config.field_errors.contains_key("logging.level"));
    }
    let settings = rig.paint(WindowKind::Settings);
    for wanted in ["xx apply", "xx language", "xx fallback", "Xish"] {
        assert!(has(&settings, wanted), "{wanted}: {settings:?}");
    }
    let (linux, model) = rig.tray_labels();
    for wanted in ["xx show", "xx quit"] {
        assert!(has(&linux, wanted), "{linux:?}");
        assert!(has(&model, wanted), "{model:?}");
    }
    assert_eq!(rig.app.settings_title(), Some("xx title"));

    // The same language again keeps what is on screen.
    fail(&rig);
    rig.reply(&json!({"ui": {"locale": "xx"}}));
    assert_eq!(rig.app.config().lock().unwrap().error, "old error");

    let popup = rig.reply(&json!({}));
    assert!(has(&popup, "Search history and permanents"), "{popup:?}");
    assert!(has(&rig.tray_labels().0, "Show popup"));
    assert_eq!(rig.app.settings_title(), Some("Settings"));

    // Values that are not languages are the default; a language that is not
    // installed is still shown.
    rig.reply(&json!({"ui": {"locale": 5, "fallback_locale": "xx"}}));
    rig.reply(&json!({"ui": {"locale": "zz"}}));
    let settings = rig.paint(WindowKind::Settings);
    assert!(has(&settings, "zz"), "{settings:?}");

    #[cfg(target_os = "linux")]
    {
        // No bus: the tray never starts, and never reaches the desktop's.
        std::env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/clipmonger-test",
        );
        i18n::apply(None, None);
        let tray = linux_tray::LinuxTray::spawn(&TrayInputs::default(), Arc::new(|| {}));
        assert!(!tray.is_stale());
        i18n::apply(Some("xx"), None);
        assert!(
            tray.is_stale(),
            "a change of language alone redraws the tray"
        );
    }
}
