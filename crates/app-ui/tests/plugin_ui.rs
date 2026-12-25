//! The Plugins tab of Settings and the question before a plugin is enabled:
//! what is sent, when, and what is shown of a plugin's own words.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::ipc_bridge::{method_for, params_for, UiCmd, UiEvent};
use clipmonger_app_ui::plugin_panel::{line, Action, Panel, Request, State, CODES, NAME_CHARS};
use clipmonger_app_ui::push::push_event;
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_app_ui::strings;
use clipmonger_app_ui::tray_logic::TrayAction;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};

fn listed(state: &str, name: &str) -> Value {
    json!({"enabled": true, "plugins": [{
        "id": "wc", "name": name, "version": "0.1.0", "state": state,
        "permissions": ["clips.read", "ui.contribute"], "items": []
    }]})
}

fn question(id: &str) -> Value {
    json!({
        "question": "q1", "id": id, "name": "Word count", "version": "0.1.0",
        "permissions": ["clips.read", "ui.contribute"]
    })
}

fn refusal(code: &str, message: &str) -> Result<Value, IpcError> {
    Err(IpcError::new(code, message.to_string()))
}

fn list() -> Request {
    Request::List { locale: None }
}

fn panel(state: &str) -> Panel {
    let mut panel = Panel::default();
    let request = panel.refresh(None).unwrap();
    panel.reply(&request, Ok(listed(state, "Word count")));
    panel
}

#[test]
fn each_state_offers_what_can_be_done_with_it() {
    use Action::{Disable, Enable, Remove, Start};
    for (wire, state, actions) in [
        ("invalid", State::Invalid, &[Remove][..]),
        ("not_enabled", State::NotEnabled, &[Enable, Remove][..]),
        ("changed", State::Changed, &[Enable, Remove][..]),
        ("off", State::Off, &[Disable, Remove][..]),
        ("starting", State::Starting, &[Disable, Remove][..]),
        ("running", State::Running, &[Disable, Remove][..]),
        ("restarting", State::Restarting, &[Disable, Remove][..]),
        ("stopped", State::Stopped, &[Start, Disable, Remove][..]),
    ] {
        let listed = panel(wire).plugins[0].clone();
        assert_eq!(listed.state, state, "{wire}");
        assert_eq!(listed.state.actions(), actions, "{wire}");
        assert_ne!(strings::text(state.text_id()), state.text_id());
    }
    for (code, id) in CODES {
        let mut panel = Panel::default();
        let request = panel.refresh(None).unwrap();
        panel.reply(
            &request,
            Ok(json!({"enabled": true, "plugins": [
                {"id": "wc", "state": "stopped", "problem": code}
            ]})),
        );
        let shown = panel.plugins[0].problem_text().unwrap();
        assert_eq!(shown, strings::text(id));
        assert_ne!(shown, *id, "{code}");
    }
}

#[test]
fn one_list_is_out_and_at_most_one_more_waits() {
    let mut panel = Panel::default();
    assert_eq!(panel.refresh(None), Some(list()));
    for _ in 0..5 {
        assert_eq!(panel.refresh(None), None);
    }
    assert_eq!(
        panel.reply(&list(), Ok(listed("running", "a"))),
        Some(list())
    );
    assert_eq!(panel.reply(&list(), Ok(listed("running", "a"))), None);
    assert_eq!(panel.refresh(None), Some(list()));
}

#[test]
fn a_service_without_plugins_shows_no_error() {
    // Listed before, then replaced by an older one.
    let mut panel = panel("running");
    panel.refresh(None);
    panel.reply(&list(), refusal("unknown_method", "unknown method"));
    assert_eq!(panel.enabled, None);
    assert_eq!(panel.plugins, []);
    assert!(panel.errors.is_empty() && panel.install_error.is_none());
}

#[test]
fn only_the_question_asked_for_is_shown_and_only_a_yes_enables() {
    let mut panel = panel("not_enabled");
    panel.pushed(&question("wc"));
    assert_eq!(panel.question, None, "nothing was asked");
    let asked = panel.ask("wc");
    assert_eq!(asked.method(), "plugin.permissions");
    panel.pushed(&question("other"));
    assert_eq!(panel.question, None, "another plugin");
    assert_eq!(panel.yes(), None);
    panel.pushed(&question("wc"));
    let yes = panel.yes().unwrap();
    assert_eq!(yes.params(), json!({"id": "wc", "question": "q1"}));
    assert_eq!(panel.yes(), None, "sent once");

    for code in ["changed", "unknown_confirm"] {
        panel.reply(&yes, refusal(code, "daemon words"));
        assert_eq!(panel.errors["wc"], strings::text("plugin.changed"));
    }
}

#[test]
fn a_start_that_needs_a_yes_asks_the_question() {
    let mut panel = panel("stopped");
    let start = panel.start("wc");
    assert_eq!(start.params(), json!({"id": "wc"}));
    let next = panel.reply(&start, refusal("confirm_required", "allow it"));
    assert_eq!(next.unwrap().method(), "plugin.permissions");
    assert!(panel.errors.is_empty());
    panel.pushed(&question("wc"));
    panel.refresh(None);
    panel.reply(&list(), Ok(listed("stopped", "Word count")));
    assert!(panel.question.is_some(), "a list does not take it away");
    panel.reply(&list(), Ok(json!({"enabled": true, "plugins": []})));
    assert_eq!(panel.question, None, "the plugin is gone");
}

#[test]
fn replace_and_remove_wait_for_a_yes() {
    let mut panel = panel("running");
    panel.path = " /tmp/a plugin ".to_string();
    let install = panel.install().unwrap();
    assert_eq!(
        install.params(),
        json!({"path": "/tmp/a plugin", "replace": false})
    );
    assert_eq!(panel.install(), None, "one at a time");
    assert_eq!(panel.replace_yes(), None, "nothing to replace yet");
    panel.reply(&install, refusal("exists", "installed"));
    assert!(panel.install_error.is_none());
    panel.path = "/tmp/another".to_string();
    let replace = panel.replace_yes().unwrap();
    assert_eq!(
        replace.params(),
        json!({"path": "/tmp/a plugin", "replace": true}),
        "the folder asked about, not what is typed since"
    );

    for (code, message, id) in [
        ("invalid", "inside_plugins", "plugin.inside"),
        ("invalid", "link", "plugin.code_link"),
        ("invalid_params", "path", "plugin.install_failed"),
        ("unavailable", "copy", "plugin.install_failed"),
    ] {
        panel.reply(&replace, refusal(code, message));
        assert_eq!(panel.install_error.as_deref(), Some(strings::text(id)));
    }

    assert_eq!(panel.remove_yes(), None);
    panel.ask_remove("wc");
    assert_eq!(panel.remove_yes().unwrap().method(), "plugin.remove");
    assert_eq!(panel.remove_yes(), None);
}

#[test]
fn a_plugins_words_stay_one_bounded_line() {
    for text in [
        "a\nb\r\u{2028}c",
        "evil\u{202e}txt.exe",
        &"x".repeat(10_000),
    ] {
        let shown = line(text, NAME_CHARS);
        assert!(shown.chars().count() <= NAME_CHARS + 1, "{shown}");
        assert!(
            !shown.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{202e}')),
            "{shown:?}"
        );
        let mut panel = Panel::default();
        panel.refresh(None);
        panel.reply(&list(), Ok(listed("running", text)));
        assert_eq!(panel.plugins[0].shown_name(), shown);
        panel.ask("wc");
        let mut push = question("wc");
        push["name"] = text.into();
        panel.pushed(&push);
        let title = panel.question.as_ref().unwrap().title();
        assert!(title.contains(&shown), "{title:?}");
        let start = panel.start("wc");
        panel.reply(&start, refusal("unavailable", text));
        assert!(!panel.errors["wc"].contains(['\n', '\u{202e}', '\u{2028}']));
        assert!(panel.errors["wc"].chars().count() <= 201);
    }
    assert_eq!(line("Word count", NAME_CHARS), "Word count");
}

#[test]
fn an_older_service_keeps_the_topics_it_knows() {
    assert_eq!(
        format!("{:?}", push_event("plugins.changed", json!({}))),
        "Some(PluginsChanged)"
    );
    assert!(matches!(
        push_event("plugin.confirm", question("wc")),
        Some(UiEvent::PluginConfirm(_))
    ));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_service_without_plugins_still_pushes_the_macro_topics() {
    use std::sync::Arc;

    use clipmonger_app_ui::push::spawn_listener;
    use clipmonger_ipc::client::Client;
    use clipmonger_ipc::server::{EventHub, Handler, ServeOptions, Server, TopicRule};

    let macros = [
        "ui.show_popup",
        "history.changed",
        "caps.changed",
        "permanents.changed",
        "config.changed",
        "macro.confirm",
        "macro.state",
        "ui.open",
    ];
    let notices = ["ui.notice"];
    let plugins = ["plugins.changed", "plugin.confirm"];
    for (known, expected) in [
        (macros.to_vec(), vec!["MacroState"]),
        ([&macros[..], &notices[..]].concat(), vec!["MacroState"]),
        (
            [&macros[..], &notices[..], &plugins[..]].concat(),
            vec!["PluginsChanged", "MacroState"],
        ),
    ] {
        let dir = std::env::temp_dir().join(format!(
            "cm-plugin-push-{}-{}",
            std::process::id(),
            known.len()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("u.sock");
        let hub = EventHub::new(
            known
                .iter()
                .map(|topic| TopicRule {
                    topic: (*topic).to_string(),
                    exclusive: false,
                })
                .collect(),
        );
        let handler: Handler = Arc::new(|_, _| Ok(json!({})));
        let options = ServeOptions {
            hub: Some(hub.clone()),
            ..ServeOptions::default()
        };
        let server = Server::bind_with(&sock, "token".to_string(), handler, options)
            .await
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let path = sock.clone();
        spawn_listener(
            move || Client::connect(&path, "token").ok(),
            || {},
            json!({}),
            tx,
            Arc::new(|| {}),
        );
        let next = || {
            let event = rx.recv_timeout(Duration::from_secs(5)).expect("an event");
            format!("{event:?}")
        };
        assert_eq!(next(), "PermanentsChanged");
        assert_eq!(next(), "ConfigChanged");
        let _ = hub.publish("macro.state", json!({}));
        for wanted in expected {
            let event = next();
            assert!(event.starts_with(wanted), "{event} for {wanted}");
        }
        std::mem::forget(server);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn every_text_of_the_tab_has_a_slovak_entry() {
    let slovak = include_str!("../../../locales/sk.toml");
    let ids: Vec<&str> = strings::IDS
        .iter()
        .copied()
        .filter(|id| id.starts_with("plugin.") || *id == "config.tab_plugins")
        .collect();
    assert!(ids.len() > 50);
    for id in ids {
        assert!(slovak.contains(&format!("\n\"{id}\" = ")), "{id}");
    }
}

/// The Settings window, driven by clicks and read back as what it paints.
struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    input: Vec<egui::Event>,
    cmds: mpsc::Receiver<UiCmd>,
    events: mpsc::Sender<UiEvent>,
    sent: Vec<(&'static str, Value)>,
    texts: Vec<(String, egui::Rect)>,
}

impl Rig {
    /// Settings on the Plugins tab, with one plugin listed in `state`.
    fn new(state: &str) -> Self {
        let (cmd_tx, cmds) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let mut open = vec![TrayAction::OpenConfig];
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("plugin-rig"),
            cmds: cmd_tx,
            events: event_rx,
            tray: Box::new(move |_, _| std::mem::take(&mut open)),
            hold: None,
            open: false,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        let mut rig = Self {
            app,
            ctx: egui::Context::default(),
            input: Vec::new(),
            cmds,
            events,
            sent: Vec::new(),
            texts: Vec::new(),
        };
        rig.send(UiEvent::Config(json!({"config": {}})));
        rig.frame();
        rig.click(strings::text("config.tab_plugins"));
        rig.answer_list(state);
        rig
    }

    fn answer_list(&mut self, state: &str) {
        let request = Request::List { locale: None };
        self.send(UiEvent::Plugin(request, Ok(listed(state, "Word count"))));
        self.frame();
        self.frame();
    }

    fn send(&self, event: UiEvent) {
        self.events.send(event).unwrap();
    }

    fn frame(&mut self) {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 2000.0),
            )),
            events: std::mem::take(&mut self.input),
            ..egui::RawInput::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(raw, |ui| {
            // The runner drains the events in the popup's pass, shown or not.
            app.logic(ui.ctx(), WindowKind::Popup);
            app.logic(ui.ctx(), WindowKind::Settings);
            app.ui(ui, WindowKind::Settings);
        });
        output.textures_delta.clear();
        self.texts.clear();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut self.texts);
        }
        for cmd in self.cmds.try_iter() {
            self.sent.push((method_for(&cmd), params_for(&cmd)));
        }
    }

    fn click(&mut self, label: &str) {
        self.frame();
        let pos = self
            .texts
            .iter()
            .find(|(text, _)| text == label)
            .unwrap_or_else(|| panic!("{label:?} is not painted: {:?}", self.texts))
            .1
            .center();
        self.input.push(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.frame();
        }
        self.frame();
    }

    fn top(&self, label: &str) -> Option<f32> {
        self.texts
            .iter()
            .find(|(text, _)| text == label)
            .map(|(_, rect)| rect.top())
    }

    fn sent(&self, method: &str) -> Vec<Value> {
        self.sent
            .iter()
            .filter(|(sent, _)| *sent == method)
            .map(|(_, params)| params.clone())
            .collect()
    }
}

fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
    match shape {
        egui::Shape::Text(text) => out.push((
            text.galley.text().to_string(),
            text.galley.rect.translate(text.pos.to_vec2()),
        )),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}

#[test]
fn the_tab_reads_the_list_and_a_change_reads_it_again() {
    let mut rig = Rig::new("running");
    assert_ne!(rig.sent("plugin.list").len(), 0);
    for text in [
        "Word count",
        "0.1.0",
        strings::text("plugin.state_running"),
        strings::text("plugin.disable"),
    ] {
        assert!(rig.top(text).is_some(), "{text}");
    }
    let before = rig.sent("plugin.list").len();
    rig.send(UiEvent::PluginsChanged);
    rig.frame();
    assert_eq!(rig.sent("plugin.list").len(), before + 1);

    rig.click(strings::text("plugin.use"));
    assert_eq!(
        rig.sent("config.set"),
        [json!({"key": "plugins.enabled", "value": false})]
    );
}

#[test]
fn the_warning_stands_before_the_list_and_nothing_is_enabled_before_the_yes() {
    let mut rig = Rig::new("not_enabled");
    rig.click(strings::text("plugin.enable_ask"));
    assert_eq!(rig.sent("plugin.permissions").len(), 1);
    assert_eq!(rig.sent("plugin.permissions")[0]["id"], "wc");
    rig.send(UiEvent::PluginConfirm(question("wc")));
    rig.frame();
    rig.frame();
    let title = strings::text("plugin.prompt_title").replace("{name}", "Word count");
    let order = [
        title.clone(),
        strings::text("plugin.warning").to_string(),
        strings::text("plugin.asks").to_string(),
        format!("• {}", strings::text("plugin.cap_clips_read")),
        format!("• {}", strings::text("plugin.cap_ui_contribute")),
        strings::text("plugin.enable").to_string(),
    ];
    let tops: Vec<f32> = order
        .iter()
        .map(|text| rig.top(text).unwrap_or_else(|| panic!("{text}")))
        .collect();
    assert!(tops.windows(2).all(|pair| pair[0] < pair[1]), "{tops:?}");
    assert_eq!(rig.sent("plugin.enable").len(), 0, "no yes yet");
    rig.click(strings::text("plugin.enable"));
    assert_eq!(
        rig.sent("plugin.enable"),
        [json!({"id": "wc", "question": "q1"})]
    );
}

#[test]
fn cancel_enables_and_removes_nothing() {
    let mut rig = Rig::new("not_enabled");
    rig.click(strings::text("plugin.enable_ask"));
    rig.send(UiEvent::PluginConfirm(question("wc")));
    rig.frame();
    rig.click(strings::text("plugin.cancel"));
    assert!(rig.top(strings::text("plugin.warning")).is_none());
    rig.click(strings::text("plugin.remove_ask"));
    assert_eq!(rig.sent("plugin.remove").len(), 0);
    rig.click(strings::text("plugin.cancel"));
    assert_eq!(rig.sent("plugin.remove").len(), 0);
    assert_eq!(rig.sent("plugin.enable").len(), 0);
    rig.click(strings::text("plugin.remove_ask"));
    rig.click(strings::text("plugin.remove"));
    assert_eq!(rig.sent("plugin.remove"), [json!({"id": "wc"})]);
}
