//! Export, import and reset as the user reaches them: the group menus, the
//! Settings buttons and what a reply does to the window.
use std::sync::{mpsc, Arc, Mutex};

use serde_json::{json, Value};

use super::rules_test_rig::Window;
use super::{AppParts, ConfigWindowState, PopupApp, UiCmd, UiEvent, WindowKind, STATUS_PERIOD};
use crate::config_model::ConfigDoc;
use crate::reset_panel::{Request as Reset, Scope};
use crate::runner::App;
use crate::strings;
use crate::theme::ThemeMode;
use crate::transfer_panel::{Permanents, Request};

pub(super) fn groups() -> Value {
    json!({"groups": [{"name": "Work", "system": false, "count": 1}]})
}

pub(super) fn popup() -> (PopupApp, mpsc::Receiver<UiCmd>) {
    let (cmds, sent) = mpsc::channel();
    let (_events_tx, events) = mpsc::channel();
    let app = PopupApp::new(AppParts {
        profile: "transfer-rig".into(),
        cmds,
        events,
        tray: Box::new(|_, _| Vec::new()),
        hold: None,
        open: true,
        status_period: STATUS_PERIOD,
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    (app, sent)
}

pub(super) fn frame(
    app: &mut PopupApp,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Pos2)> {
    fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(text) => out.push((
                text.galley.job.text.clone(),
                text.pos + text.galley.size() / 2.0,
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800.0, 900.0),
        )),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.ui(ui, WindowKind::Popup));
    output.textures_delta.clear();
    let mut texts = Vec::new();
    output
        .shapes
        .iter()
        .for_each(|s| walk(&s.shape, &mut texts));
    texts
}

pub(super) fn click(
    app: &mut PopupApp,
    ctx: &egui::Context,
    label: &str,
    button: egui::PointerButton,
) {
    frame(app, ctx, Vec::new());
    let texts = frame(app, ctx, Vec::new());
    let at = texts
        .iter()
        .find(|(text, _)| text == label)
        .unwrap_or_else(|| panic!("no {label:?} in {texts:#?}"))
        .1;
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
}

#[test]
fn a_group_menu_opens_the_export_of_that_group_alone() {
    for (tabs, label) in [(false, "Work (1)"), (true, "Work")] {
        let (app, sent) = popup();
        let mut app = if tabs {
            app.with_tabs_layout()
        } else {
            app.with_sets_layout()
        };
        // The sets layout lists groups once the history has arrived.
        let tag = sent
            .try_iter()
            .filter_map(|cmd| match cmd {
                UiCmd::CompactHistory(tag) => Some(tag),
                _ => None,
            })
            .last()
            .expect("a history.compact request");
        let body = json!({
            "owner": tag.params.owner, "generation": tag.params.generation,
            "rows": [], "cursor": null, "done": true, "bytes_read": 0,
            "candidates": 0, "unpinned_total": 0
        });
        app.on_bridge(UiEvent::CompactHistory(tag, Ok(body)));
        app.on_bridge(UiEvent::PermGroups(groups()));
        app.on_bridge(UiEvent::Permanents(json!({"permanents": [{
            "id": uuid::Uuid::from_u128(1).to_string(), "group": "Work", "name": "Sig",
            "hotkey": null, "kind": "Paste", "body": "x", "js": null,
            "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
        }]})));
        app.sync_sets();
        let ctx = egui::Context::default();
        click(&mut app, &ctx, label, egui::PointerButton::Secondary);
        sent.try_iter().for_each(drop);
        click(
            &mut app,
            &ctx,
            "Export this group…",
            egui::PointerButton::Primary,
        );
        let want = app.shell.desired();
        assert!(want.settings_open && !want.popup_open, "tabs={tabs}");
        assert!(sent.try_iter().any(|cmd| cmd == UiCmd::DbInfo(false)));
        let config = app.config.lock().unwrap();
        assert_eq!(config.tab, "databases");
        let request = config.transfer.export_request(&["Work".to_string()]);
        assert!(
            matches!(&request, Some(Request::Export { history: false, settings: false,
                permanents: Permanents::Groups(names), path, .. })
                if names == &["Work".to_string()] && path.ends_with("clipmonger-Work.zip")),
            "{request:?}"
        );
    }
}

fn window(tab: &str) -> Window {
    let mut state = ConfigWindowState::new("transfer-rig".into());
    state.tab = tab.into();
    state.doc = Some(ConfigDoc::from_snapshot(&json!({"config": {}})));
    state.perm_vm.apply_groups(&groups());
    Window::over(Arc::new(Mutex::new(state)))
}

#[test]
fn the_permanent_editor_exports_its_group_and_counts_the_clips_it_cannot_list() {
    let window = window("PermanentClips");
    window
        .state
        .lock()
        .unwrap()
        .perm_vm
        .apply_list(&json!({"permanents": [], "oversized": 2}));
    assert!(window.shows("2 clips are too large to list here."));
    window.click("Export this group…", 0);
    let state = window.state.lock().unwrap();
    assert_eq!(state.tab, "databases");
    assert_eq!(state.transfer.groups.iter().collect::<Vec<_>>(), ["Work"]);
    assert!(!state.transfer.history);
}

#[test]
fn a_clip_listed_without_its_body_is_not_offered_for_editing() {
    let window = window("PermanentClips");
    let id = uuid::Uuid::from_u128(7);
    window
        .state
        .lock()
        .unwrap()
        .perm_vm
        .apply_list(&json!({"permanents": [
            {"id": id, "group": "Work", "name": "Big one", "kind": "Paste", "body": "",
             "body_omitted": true, "rev": {"wall_ms": 1, "dev": "d", "ctr": 1}}
        ]}));
    window.click("Big one", 0);
    window.frame(Vec::new());
    assert!(window.shows("Too large to edit here. It can still be pasted, copied and deleted."));
    assert!(window.shows("Delete permanent clip"));
    let mut state = window.state.lock().unwrap();
    assert!(state.perm_vm.draft.is_none());
    // A form opened before the body grew must not save over it.
    state.perm_vm.draft = Some(crate::permanents::PermanentDraft {
        id: Some(id),
        group: "Work".into(),
        name: "Big one".into(),
        hotkey: String::new(),
        body: "typed".into(),
        kind: clipmonger_core::model::PermanentKind::Paste,
        run_in_shell: false,
        js: String::new(),
        js_on: true,
    });
    assert!(state.perm_vm.validate_draft().is_err());
}

#[test]
fn the_databases_tab_starts_a_job_and_asks_about_it_on_any_tab() {
    let window = window("databases");
    window.click("Export", 1);
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    let [UiCmd::Transfer(export @ Request::Export { .. })] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    window.state.lock().unwrap().transfer.reply(
        export,
        Ok(json!({"job": 5})),
        std::time::Instant::now(),
    );
    window.state.lock().unwrap().tab = "History".into();
    window.frame(Vec::new());
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    assert_eq!(sent, [UiCmd::Transfer(Request::Status(5))]);
}

#[test]
fn a_reset_sends_nothing_that_writes_until_its_list_is_confirmed() {
    let window = window("Advanced");
    window.click("Reset everything…", 0);
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    let [UiCmd::ConfigReset(preview)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert!(preview.dry_run && preview.keys.is_none());
    window.state.lock().unwrap().reset.reply(
        preview,
        Ok(json!({"changes": [{"key": "popup.layout", "old": "tabs", "new": "sets"}]})),
    );
    let word = crate::strings::text;
    let layout = format!("{} → {}", word("layout.tabs"), word("layout.sets"));
    assert!(window.shows(&layout));
    window.click("Cancel", 0);
    assert_eq!(window.sent.try_iter().count(), 0);
    assert_eq!(window.state.lock().unwrap().reset.scope, None);
}

#[test]
fn a_reset_reads_the_form_again_and_drops_what_was_typed_over_it() {
    let (mut app, sent) = popup();
    let preview = {
        let mut config = app.config.lock().unwrap();
        config.doc = Some(ConfigDoc::from_snapshot(&json!({"config": {}})));
        config.edits.insert("history.max_items".into(), "7".into());
        config
            .edits
            .insert("popup.preview_lines".into(), "3".into());
        config.theme = ThemeMode::Light;
        config.reset.open(Scope::All).unwrap()
    };
    let listed = json!({"changes": [{"key": "history.max_items"}, {"key": "ui.theme"}]});
    app.on_bridge(UiEvent::ConfigReset(preview, Ok(listed.clone())));
    let confirm: Reset = app.config.lock().unwrap().reset.confirm().unwrap();
    sent.try_iter().for_each(drop);
    app.on_bridge(UiEvent::ConfigReset(confirm, Ok(listed)));
    assert!(sent.try_iter().any(|cmd| cmd == UiCmd::ConfigGet));
    let config = app.config.lock().unwrap();
    assert_eq!(config.theme, ThemeMode::Dark);
    assert!(!config.edits.contains_key("history.max_items"));
    assert!(config.edits.contains_key("popup.preview_lines"));
}

#[test]
fn every_hotkey_an_import_would_bind_is_listed_before_the_yes() {
    let window = window("databases");
    let added: Vec<Value> = (1..=25)
        .map(|n| json!({"group": "Work", "name": format!("clip {n}"), "hotkey": format!("ctrl+alt+{n}")}))
        .collect();
    let reply = json!({
        "history": {"new": 0}, "permanents": {"new": 26}, "digest": "d",
        "hotkeys_added": {"items": added, "count": 25},
        "hotkeys_dropped": {"items": [{"group": "Work", "name": "Paste", "hotkey": "ctrl+v",
            "why": "unsafe"}], "count": 1},
    });
    {
        let mut config = window.state.lock().unwrap();
        let panel = &mut config.transfer;
        panel.import_path = "/f.zip".into();
        let now = std::time::Instant::now();
        let request = panel.check_request().unwrap();
        let sent = panel.start(request, now).unwrap();
        panel.reply(&sent, Ok(json!({"job": 1})), now);
        let ask = panel.poll(now).unwrap();
        panel.reply(&ask, Ok(json!({"state": "done", "result": reply})), now);
    }
    let texts = window.texts();
    assert!(
        texts
            .iter()
            .any(|t| t == "Hotkeys that will work everywhere: 25"),
        "{texts:#?}"
    );
    assert!(
        texts.iter().any(|t| t == "Work / clip 25: ctrl+alt+25"),
        "all of them"
    );
    assert!(window.shows("would take a typing or clipboard key"));
}

#[test]
fn a_list_of_setting_changes_uses_the_words_of_the_settings() {
    let window = window("Advanced");
    window.click("Reset everything…", 0);
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    let [UiCmd::ConfigReset(preview)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    window.state.lock().unwrap().reset.reply(
        preview,
        Ok(json!({"changes": [
            {"key": "popup.delivery", "old": "unicode_inject", "new": "clipboard_restore"},
            {"key": "ui.theme", "old": {"font_scale": 1.5, "mode": "light"}, "new": null},
        ]})),
    );
    let word = crate::strings::text;
    let delivery = format!("{} → {}", word("delivery.type"), word("delivery.clipboard"));
    assert!(window.shows(&delivery), "{:#?}", window.texts());
    let theme = format!(
        "{}, {} 1.5 → ",
        word("config.theme_light"),
        word("config.font_scale")
    );
    assert!(window.shows(&theme), "{:#?}", window.texts());
}

/// A reset window showing the list `reply`.
fn listing(reply: Value) -> Window {
    let window = window("Advanced");
    window.click("Reset everything…", 0);
    let sent: Vec<UiCmd> = window.sent.try_iter().collect();
    let [UiCmd::ConfigReset(preview)] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    window.state.lock().unwrap().reset.reply(preview, Ok(reply));
    window
}

#[test]
fn a_long_change_of_a_list_can_be_read_to_the_end_before_the_yes() {
    // Longer than a single value is shown.
    let long = format!("{}end", "x".repeat(400));
    let mut added: Vec<Value> = (1..=11)
        .map(|n| json!({"value": format!("word {n}")}))
        .collect();
    added.push(json!({"value": long}));
    let window = listing(json!({"changes": [
        {"key": "privacy.ignore_patterns", "weakens": false, "hidden": 0,
            "added": added, "removed": [{"value": "old word"}]},
        {"key": "privacy.rules", "weakens": true, "hidden": 0, "removed": [],
            "added": [{"at": 2, "value": {"app": "bank", "store": false}}]},
    ], "digest": "d"}));
    for shown in [
        "Added: word 1",
        "Removed: old word",
        "bank, Store nothing (position 2)",
    ] {
        assert!(window.shows(shown), "{shown}: {:#?}", window.texts());
    }
    assert!(!window.shows(&long), "only the first ones at first");
    window.click("8 more", 0);
    // The list opens over some frames.
    for _ in 0..30 {
        window.frame(Vec::new());
    }
    assert!(
        window.shows(&format!("Added: {long}")),
        "{:#?}",
        window.texts()
    );
}

#[test]
fn a_change_that_cannot_be_shown_in_full_has_no_yes() {
    for weakens in [true, false] {
        let listed = json!({"changes": [{"key": "privacy.denylist", "weakens": weakens,
            "hidden": 1000, "added": [], "removed": [{"value": "one"}]}],
            "unshown": ["privacy.denylist"], "digest": "d"});
        let window = listing(listed.clone());
        assert!(window.shows("1000 more entries are not shown."));
        let message = format!(
            "{} is too long to show, so this reset cannot be applied. \
             Shorten it or set it by hand.",
            super::transfer_ui::setting_name("privacy.denylist")
        );
        assert!(window.shows(&message), "{:#?}", window.texts());
        let state = window.state.lock().unwrap();
        assert!(state.reset.confirm_request().is_none());

        let mut panel = crate::transfer_panel::Panel::new("/home/u".into());
        panel.import_path = "/s.toml".into();
        let now = std::time::Instant::now();
        let request = panel.check_request().unwrap();
        let sent = panel.start(request, now).unwrap();
        panel.reply(&sent, Ok(listed), now);
        assert!(panel.import_request().is_none());
    }
}

#[test]
fn a_long_single_value_can_be_opened_in_full_before_the_yes() {
    let long = format!("{}end", "x".repeat(400));
    let window = listing(json!({"changes": [
        {"key": "logging.level", "weakens": false, "old": long, "new": "info"},
    ], "unshown": [], "digest": "d"}));
    assert!(!window.shows(&long), "cut at first");
    window.click("Show in full", 0);
    // The box opens over some frames.
    for _ in 0..30 {
        window.frame(Vec::new());
    }
    assert!(window.shows(&long), "{:#?}", window.texts());
    assert!(window
        .state
        .lock()
        .unwrap()
        .reset
        .confirm_request()
        .is_some());
}

#[test]
fn a_long_list_entry_listed_at_once_is_cut_and_can_be_opened_in_full() {
    let long = format!("{}end", "x".repeat(400));
    let window = listing(json!({"changes": [
        {"key": "privacy.denylist", "weakens": false, "hidden": 0,
         "added": [{"value": long}], "removed": []},
    ], "unshown": [], "digest": "d"}));
    let full = format!("Added: {long}");
    assert!(!window.shows(&long), "cut: {:#?}", window.texts());
    window.click("Show in full", 0);
    // The box opens over some frames.
    for _ in 0..30 {
        window.frame(Vec::new());
    }
    assert!(window.shows(&full), "{:#?}", window.texts());
}

/// Frames of a window too low for the Databases tab; where `text` ends up.
fn height_of(window: &Window, text: &str) -> Option<f32> {
    let mut texts = Vec::new();
    for _ in 0..40 {
        texts = window.frame_in(LOW, Vec::new());
    }
    texts
        .iter()
        .find(|(shown, _)| shown == text)
        .map(|(_, at)| at.y)
}

const LOW: f32 = 400.0;

/// Start `request` in the window's panel and answer it with `reply`.
fn answer(window: &Window, request: crate::transfer_panel::Request, reply: Value) {
    let mut state = window.state.lock().unwrap();
    let now = std::time::Instant::now();
    let sent = state.transfer.start(request, now).unwrap();
    state.transfer.reply(&sent, Ok(reply), now);
}

#[test]
fn the_summary_and_the_result_of_an_import_are_scrolled_into_view_once() {
    let refused: serde_json::Map<String, Value> =
        (0..30).map(|n| (format!("why {n}"), json!(1))).collect();
    let summary = json!({"digest": "d",
        "history": {"new": 1, "duplicate": 0, "deleted": 0, "refused": refused}});
    let window = window("databases");
    let request = {
        let mut state = window.state.lock().unwrap();
        state.transfer.import_path = "/a.zip".into();
        state.transfer.check_request().unwrap()
    };
    let heading = "Importing /a.zip would do this:";
    assert_eq!(height_of(&window, heading), None, "nothing yet");
    answer(&window, request, summary.clone());
    let top = height_of(&window, heading).expect("the summary's heading");
    assert!((0.0..LOW / 2.0).contains(&top), "{top}");
    // Scrolling on is not undone.
    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -150.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    };
    window.frame_in(
        LOW,
        vec![egui::Event::PointerMoved(egui::pos2(600.0, 200.0)), wheel],
    );
    let after = height_of(&window, heading);
    assert!(after.is_none_or(|y| y < top - 50.0), "{after:?} {top}");

    let apply = window
        .state
        .lock()
        .unwrap()
        .transfer
        .import_request()
        .unwrap();
    answer(&window, apply, summary);
    let done = height_of(&window, strings::text("transfer.imported")).expect("the result");
    assert!((0.0..LOW).contains(&done), "{done}");
}

#[test]
fn clips_over_the_history_limit_come_with_what_to_do() {
    let hint = "Imported clips never push out yours. Raise History maximum items (or the \
                other history limits) first to import them.";
    for (count, shown) in [(3, true), (0, false)] {
        let window = window("databases");
        let request = {
            let mut state = window.state.lock().unwrap();
            state.transfer.import_path = "/a.zip".into();
            state.transfer.check_request().unwrap()
        };
        answer(
            &window,
            request,
            json!({"digest": "d", "history": {"new": 1, "duplicate": 0, "deleted": 0,
                "refused": {"history_limit": count}}}),
        );
        window.frame(Vec::new());
        assert_eq!(window.shows(hint), shown, "{:#?}", window.texts());
    }
}
