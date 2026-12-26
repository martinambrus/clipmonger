//! Group and permanent names can come from an imported file: wherever one is
//! painted, its direction and invisible marks are written out.
use std::sync::{mpsc, Arc, Mutex};

use serde_json::{json, Value};
use uuid::Uuid;

use super::rules_test_rig::Window;
use super::transfer_tests::{click, frame, popup};
use super::{ConfigWindowState, PopupApp, UiCmd, UiEvent};
use crate::config_model::ConfigDoc;
use crate::transfer_panel::{Permanents, Request};

const GROUP: &str = "Wo\u{202E}rk";
const GROUP_SHOWN: &str = "Wo<U+202E>rk";
const NAME: &str = "Si\u{200B}g";
const NAME_SHOWN: &str = "Si<U+200B>g";

fn group_list() -> Value {
    json!({"groups": [
        {"name": GROUP, "system": false, "count": 1},
        {"name": "Ho\u{202E}me", "system": false, "count": 0},
        {"name": "Ke\u{202E}ys", "system": true, "count": 0}
    ]})
}

fn permanents() -> Value {
    json!({"permanents": [{
        "id": Uuid::from_u128(1).to_string(), "group": GROUP, "name": NAME,
        "hotkey": "ctrl+\u{202E}k", "kind": "Paste", "body": "x", "js": null,
        "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
    }]})
}

/// A popup in one layout, with an empty history and the groups above.
fn filled(tabs: bool) -> (PopupApp, mpsc::Receiver<UiCmd>, egui::Context) {
    let (app, sent) = popup();
    let mut app = if tabs {
        app.with_tabs_layout()
    } else {
        app.with_sets_layout()
    };
    answer_history(&mut app, &sent);
    app.on_bridge(UiEvent::PermGroups(group_list()));
    app.on_bridge(UiEvent::Permanents(permanents()));
    app.sync_sets();
    (app, sent, egui::Context::default())
}

/// Answer the latest history request: an empty history, read to its end.
fn answer_history(app: &mut PopupApp, sent: &mpsc::Receiver<UiCmd>) {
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
}

fn texts(app: &mut PopupApp, ctx: &egui::Context) -> Vec<String> {
    frame(app, ctx, Vec::new());
    frame(app, ctx, Vec::new())
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

#[track_caller]
fn assert_painted(texts: &[String], wanted: &str) {
    assert!(texts.iter().any(|t| t == wanted), "{wanted}: {texts:#?}");
}

#[track_caller]
fn assert_no_marks(texts: &[String]) {
    assert!(
        !texts.iter().any(|t| t.contains(['\u{202E}', '\u{200B}'])),
        "{texts:#?}"
    );
}

/// Choose "Export this group…" at `label` and give the groups it would export.
fn exported_from(
    app: &mut PopupApp,
    ctx: &egui::Context,
    label: &str,
) -> std::collections::BTreeSet<String> {
    click(app, ctx, label, egui::PointerButton::Secondary);
    click(app, ctx, "Export this group…", egui::PointerButton::Primary);
    let config = app.config.lock().unwrap();
    config.transfer.groups.clone()
}

#[test]
fn a_sets_header_and_its_clips_write_out_marks_and_keep_the_stored_group() {
    let (mut app, _sent, ctx) = filled(false);
    let header = format!("{GROUP_SHOWN} (1)");
    assert_painted(&texts(&mut app, &ctx), &header);
    click(&mut app, &ctx, &header, egui::PointerButton::Primary);
    let shown = texts(&mut app, &ctx);
    assert_painted(&shown, NAME_SHOWN);
    assert_no_marks(&shown);
    assert_eq!(
        exported_from(&mut app, &ctx, &header),
        [GROUP.to_string()].into()
    );
}

#[test]
fn a_tab_and_its_clips_write_out_marks_and_keep_the_stored_group() {
    let (mut app, _sent, ctx) = filled(true);
    assert_painted(&texts(&mut app, &ctx), GROUP_SHOWN);
    click(&mut app, &ctx, GROUP_SHOWN, egui::PointerButton::Primary);
    let shown = texts(&mut app, &ctx);
    assert_painted(&shown, NAME_SHOWN);
    assert_no_marks(&shown);
    assert_eq!(
        exported_from(&mut app, &ctx, GROUP_SHOWN),
        [GROUP.to_string()].into()
    );
}

#[test]
fn a_search_result_writes_out_marks_in_the_group_and_the_name() {
    for tabs in [false, true] {
        let (mut app, sent, ctx) = filled(tabs);
        texts(&mut app, &ctx);
        sent.try_iter().for_each(drop);
        frame(&mut app, &ctx, vec![egui::Event::Text("Si".into())]);
        // Matches are listed once the history has been searched too.
        answer_history(&mut app, &sent);
        let shown = texts(&mut app, &ctx);
        assert_painted(&shown, &format!("[{GROUP_SHOWN}] {NAME_SHOWN}"));
        assert_no_marks(&shown);
    }
}

#[test]
fn a_make_permanent_chip_writes_out_marks_and_puts_the_stored_name_in_the_field() {
    let (mut app, _sent, ctx) = filled(false);
    app.open_make_permanent(Uuid::from_u128(9));
    let shown = texts(&mut app, &ctx);
    assert_painted(&shown, GROUP_SHOWN);
    click(&mut app, &ctx, "Ho<U+202E>me", egui::PointerButton::Primary);
    // The text field edits what is stored, so it alone shows the raw name.
    let shown = texts(&mut app, &ctx);
    assert_eq!(
        shown.iter().filter(|t| *t == "Ho\u{202E}me").count(),
        1,
        "{shown:#?}"
    );
}

fn window(tab: &str) -> Window {
    let mut state = ConfigWindowState::new("name-rig".into());
    state.tab = tab.into();
    state.doc = Some(ConfigDoc::from_snapshot(&json!({"config": {}})));
    state.perm_vm.apply_groups(&group_list());
    state.perm_vm.apply_list(&permanents());
    Window::over(Arc::new(Mutex::new(state)))
}

#[test]
fn the_permanent_editor_lists_groups_and_clips_with_marks_written_out() {
    let window = window("PermanentClips");
    let shown = window.texts();
    assert_painted(&shown, GROUP_SHOWN);
    assert_painted(&shown, "Ke<U+202E>ys (hotkey only)");
    assert_painted(&shown, &format!("{NAME_SHOWN} ctrl+<U+202E>k"));
    assert_no_marks(&shown);
}

#[test]
fn the_export_group_boxes_write_out_marks_and_tick_the_stored_name() {
    let window = window("databases");
    window.state.lock().unwrap().transfer.all_groups = false;
    let shown = window.texts();
    assert_painted(&shown, GROUP_SHOWN);
    assert_painted(&shown, "Ke<U+202E>ys (hotkey only)");
    assert_no_marks(&shown);
    window.click(GROUP_SHOWN, 0);
    let state = window.state.lock().unwrap();
    assert_eq!(state.transfer.groups, [GROUP.to_string()].into());
    let request = state.transfer.export_request(&[GROUP.to_string()]);
    assert!(
        matches!(&request, Some(Request::Export { permanents: Permanents::Groups(names), .. })
            if names == &[GROUP.to_string()]),
        "{request:?}"
    );
}

#[test]
fn an_import_summary_writes_out_marks_in_everything_the_file_named() {
    let window = window("databases");
    let item = |key: &str, value: Value| {
        let mut item = json!({"group": GROUP, "name": NAME});
        item[key] = value;
        item
    };
    let reply = json!({
        "history": {"new": 0}, "permanents": {"new": 1}, "digest": "d",
        "renamed": {"items": [{"group": GROUP, "from": NAME, "to": "To\u{202E}p"}], "count": 1},
        "hotkeys_added": {"items": [item("hotkey", json!("alt+\u{202E}a"))], "count": 1},
        "hotkeys_dropped": {"items": [item("hotkey", json!("alt+\u{202E}b"))], "count": 1},
        "new_groups": {"items": ["Ne\u{202E}w"], "count": 1},
        "unknown_fields": ["fi\u{202E}eld"],
        "messages": ["mes\u{202E}sage"],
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
    let shown = window.texts();
    for part in [
        format!("{GROUP_SHOWN} / {NAME_SHOWN} → To<U+202E>p"),
        format!("{GROUP_SHOWN} / {NAME_SHOWN}: alt+<U+202E>a"),
        format!("{GROUP_SHOWN} / {NAME_SHOWN}: alt+<U+202E>b"),
        "Ne<U+202E>w".to_string(),
        "fi<U+202E>eld".to_string(),
        "mes<U+202E>sage".to_string(),
    ] {
        assert!(
            shown.iter().any(|t| t.contains(&part)),
            "{part}: {shown:#?}"
        );
    }
    assert_no_marks(&shown);
}

#[test]
fn import_details_write_out_marks_in_paths_and_errors() {
    let window = window("databases");
    window.state.lock().unwrap().transfer.checked = Some(crate::transfer_panel::Checked {
        request: Request::Plan {
            path: "/✔\u{fe0f}\u{202e}.zip".into(),
            settings: true,
        },
        reply: json!({"settings_error": {"message": "bad ✔\u{fe0f}\u{200b}"}}),
    });
    let shown = window.texts();
    assert!(
        shown
            .iter()
            .any(|text| text.contains("/✔<U+FE0F><U+202E>.zip")),
        "{shown:#?}"
    );
    assert!(
        shown
            .iter()
            .any(|text| text.contains("bad ✔<U+FE0F><U+200B>")),
        "{shown:#?}"
    );
}

#[test]
fn import_details_write_out_marks_in_scalar_and_list_values() {
    let window = window("databases");
    window.state.lock().unwrap().transfer.checked = Some(crate::transfer_panel::Checked {
        request: Request::CheckSettings {
            path: "/settings.toml".into(),
        },
        reply: json!({"changes": [
            {"key": "backup.path", "old": "old\u{202e}", "new": "✔\u{fe0f}"},
            {"key": "privacy.only_programs", "removed": [{"value": "a\u{200b}"}],
             "added": [{"value": "✔\u{fe0f}"}]}
        ]}),
    });
    let shown = window.texts();
    for part in ["old<U+202E>", "✔<U+FE0F>", "a<U+200B>"] {
        assert!(
            shown.iter().any(|text| text.contains(part)),
            "{part}: {shown:#?}"
        );
    }
    assert_no_marks(&shown);
}

const EXTERNAL: &str = "file✔\u{fe0f}\u{202e}";
const EXTERNAL_SHOWN: &str = "file✔<U+FE0F><U+202E>";

fn assert_external(shown: &[String]) {
    assert!(
        shown.iter().any(|text| text.contains(EXTERNAL_SHOWN)),
        "{shown:#?}"
    );
    assert!(
        !shown.iter().any(|text| text.contains(EXTERNAL)),
        "{shown:#?}"
    );
}

#[test]
fn sibling_display_writes_out_marks_in_export_paths_and_outcomes() {
    use crate::transfer_panel::Outcome;
    let requests = [
        Request::ExportSettings {
            path: EXTERNAL.into(),
            overwrite: false,
        },
        Request::Export {
            path: EXTERNAL.into(),
            history: true,
            permanents: Permanents::All,
            settings: true,
            sources: false,
            overwrite: false,
        },
    ];
    for request in requests {
        let window = window("databases");
        window.state.lock().unwrap().transfer.overwrite = Some(request.clone());
        assert_external(&window.texts());
        let settings = matches!(request, Request::ExportSettings { .. });
        for outcome in [
            Outcome::Done(request, json!({})),
            Outcome::Failed(EXTERNAL.into()),
            Outcome::Cancelled(EXTERNAL.into()),
        ] {
            let mut state = window.state.lock().unwrap();
            state.transfer.overwrite = None;
            state.transfer.export_outcome = Some((settings, outcome));
            drop(state);
            assert_external(&window.texts());
        }
    }
}

#[test]
fn sibling_display_writes_out_marks_in_settings_notices_errors_and_profile_paths() {
    for field in ["notice", "error", "profile", "health"] {
        let window = window("databases");
        let mut state = window.state.lock().unwrap();
        match field {
            "notice" => state.load_notice = Some(EXTERNAL.into()),
            "error" => state.error = EXTERNAL.into(),
            "profile" => state.profile = EXTERNAL.into(),
            _ => state.db_info = Some(json!({"health": "corrupt", "health_detail": EXTERNAL})),
        }
        drop(state);
        assert_external(&window.texts());
    }
}

#[test]
fn sibling_display_writes_out_marks_in_reset_and_field_errors() {
    let window = window("Advanced");
    window.state.lock().unwrap().reset.outcome = Some(Err(EXTERNAL.into()));
    assert_external(&window.texts());
    let window = self::window("Popup");
    window
        .state
        .lock()
        .unwrap()
        .field_errors
        .insert("popup.hotkey".into(), EXTERNAL.into());
    assert_external(&window.texts());
}

#[test]
fn sibling_display_writes_out_marks_in_log_errors() {
    let window = window("about");
    window.state.lock().unwrap().log_error = EXTERNAL.into();
    assert_external(&window.texts());
}

#[test]
fn sibling_display_writes_out_marks_in_popup_errors_and_settings_paths() {
    use clipmonger_ipc::proto::IpcError;
    for event in [
        UiEvent::Error(EXTERNAL.into()),
        UiEvent::PasteFailed(EXTERNAL.into()),
        UiEvent::PasteNotice(EXTERNAL.into()),
        UiEvent::ExecFailed(Uuid::from_u128(9), IpcError::new("failed", EXTERNAL.into())),
        UiEvent::Status(json!({"settings_file": {"path": EXTERNAL, "using": "nothing"}})),
    ] {
        let (mut app, _sent, ctx) = filled(true);
        app.on_bridge(event);
        assert_external(&texts(&mut app, &ctx));
    }
}

#[test]
fn sibling_display_writes_out_marks_in_editor_load_and_save_errors() {
    use clipmonger_ipc::proto::IpcError;
    let (mut app, sent, ctx) = filled(true);
    app.open_editor(Uuid::from_u128(9));
    let tag = sent
        .try_iter()
        .find_map(|cmd| match cmd {
            UiCmd::EditLoad(_, tag) => Some(tag),
            _ => None,
        })
        .unwrap();
    app.editor_loaded(tag, Err(IpcError::new("failed", EXTERNAL.into())));
    assert_external(&texts(&mut app, &ctx));
    app.editor_loaded(
        tag,
        Ok(json!({
            "clip": {"id": Uuid::from_u128(9), "created_ms": 1, "source_os": "test",
                "preview": "text", "content_hash": "hash", "formats": ["text/plain"],
                "rev": {"wall_ms": 1, "dev": "test"}},
            "title": "title", "plain_text": "text"
        })),
    );
    app.editor_saved(tag, Err(IpcError::new("failed", EXTERNAL.into())));
    assert_external(&texts(&mut app, &ctx));
}

#[test]
fn sibling_display_writes_out_marks_in_capability_reasons_and_notes() {
    for caps in [
        json!({"monitor": {"level": "unavailable", "reason": EXTERNAL}}),
        json!({"monitor": {"level": EXTERNAL}}),
        json!({"notes": [EXTERNAL]}),
    ] {
        let window = window("about");
        window.state.lock().unwrap().caps = Some(caps);
        assert_external(&window.texts());
    }
}

#[test]
fn sibling_display_writes_out_marks_in_unknown_shortcut_errors() {
    let window = window("Popup");
    window.state.lock().unwrap().doc = Some(ConfigDoc::from_snapshot(&json!({
        "config": {"popup": {"keys": {(EXTERNAL): "ctrl+k"}}}
    })));
    assert_external(&window.texts());
}

#[test]
fn sibling_display_writes_out_marks_in_import_refusal_reasons() {
    let window = window("databases");
    window.state.lock().unwrap().transfer.checked = Some(crate::transfer_panel::Checked {
        request: Request::Plan {
            path: "/f.zip".into(),
            settings: false,
        },
        reply: json!({"history": {"new": 0, "refused": {(EXTERNAL): 1}}}),
    });
    assert_external(&window.texts());
}

#[test]
fn source_program_hidden_marks_are_written_out_in_the_rules_menu() {
    let program = "Ed\u{202e}itor\n✔\u{fe0f}";
    for tabs in [false, true] {
        let (app, sent) = popup();
        let mut app = if tabs {
            app.with_tabs_layout()
        } else {
            app.with_sets_layout()
        };
        let tag = sent
            .try_iter()
            .filter_map(|cmd| match cmd {
                UiCmd::CompactHistory(tag) => Some(tag),
                _ => None,
            })
            .last()
            .expect("history request");
        app.on_bridge(UiEvent::CompactHistory(
            tag.clone(),
            Ok(json!({
                "owner": tag.params.owner, "generation": tag.params.generation,
                "rows": [{"id": Uuid::from_u128(1).to_string(), "pinned": false,
                    "last_used_ms": 1, "kind": "text", "preview": "source clip",
                    "preview_truncated": false, "thumbnail_hash": null,
                    "facts": {"source_app": program}}],
                "cursor": null, "done": true, "bytes_read": 0,
                "candidates": 1, "unpinned_total": 1
            })),
        ));
        let ctx = egui::Context::default();
        texts(&mut app, &ctx);
        click(
            &mut app,
            &ctx,
            "source clip",
            egui::PointerButton::Secondary,
        );
        let label = crate::strings::text("popup.program_rules")
            .replace("{program}", "Ed<U+202E>itor<U+000A>✔<U+FE0F>");
        let shown = texts(&mut app, &ctx);
        assert_painted(&shown, &label);
        assert!(
            !shown
                .iter()
                .any(|text| text.contains(['\u{202e}', '\u{fe0f}'])),
            "{shown:?}"
        );
        click(&mut app, &ctx, &label, egui::PointerButton::Primary);
        assert_eq!(
            app.config.lock().unwrap().rule_focus.as_deref(),
            Some(program)
        );
    }
}
