//! The tray's "Permanent clips" submenu: the model, its Linux rows, the menu
//! ids and the copy request.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use std::collections::HashSet;

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::ipc_bridge::{Bridge, Transport, UiCmd, UiEvent};
use clipmonger_app_ui::linux_tray::{action_for_id, linux_menu, linux_menu_with, LinuxMenuRow};
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_app_ui::strings;
use clipmonger_app_ui::tray_logic::{
    escape_mnemonic, menu_id_action, permanents_menu, PermanentsMenu, TrayAction, TrayInputs,
    CLIP_MENU_PREFIX,
};
use clipmonger_core::model::PermanentClip;
use clipmonger_ipc::proto::methods::PermanentGroupInfo;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};
use uuid::Uuid;

fn group(name: &str, system: bool) -> PermanentGroupInfo {
    PermanentGroupInfo {
        name: name.to_string(),
        system,
        count: 0,
    }
}

fn clip(n: u128, group: &str, name: &str) -> PermanentClip {
    serde_json::from_value(json!({
        "id": Uuid::from_u128(n).to_string(), "group": group, "name": name,
        "kind": "Paste", "body": "text", "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
    }))
    .expect("clip")
}

#[test]
fn clips_are_grouped_in_group_order_without_empty_or_system_groups() {
    let menu = permanents_menu(
        &[
            group("B", false),
            group("Empty", false),
            group("Hidden", true),
            group("A", false),
        ],
        &[
            clip(1, "A", "one"),
            clip(2, "B", "two"),
            clip(3, "Hidden", "no"),
            clip(4, "A", "four"),
        ],
        &HashSet::<Uuid>::new(),
    );
    let listed: Vec<_> = menu
        .groups
        .iter()
        .map(|g| {
            let names: Vec<_> = g.clips.iter().map(|(_, name)| name.as_str()).collect();
            (g.label.as_str(), names, g.more)
        })
        .collect();
    assert_eq!(
        listed,
        [("B", vec!["two"], 0), ("A", vec!["one", "four"], 0)]
    );
    assert_eq!(menu.more, 0);
}

#[test]
fn long_lists_and_labels_are_cut() {
    let groups: Vec<_> = (0..23).map(|n| group(&format!("g{n}"), false)).collect();
    let mut clips: Vec<_> = (1..23)
        .map(|n| clip(100 + n, &format!("g{n}"), "x"))
        .collect();
    let long = "é".repeat(60);
    let exact = "a".repeat(48);
    clips.push(clip(1, "g0", &long));
    clips.push(clip(2, "g0", &exact));
    clips.push(clip(3, "g0", "two\r\nlines\nand\ttab"));
    clips.extend((4..24).map(|n| clip(n, "g0", "more")));
    let menu = permanents_menu(&groups, &clips, &HashSet::<Uuid>::new());
    assert_eq!((menu.groups.len(), menu.more), (20, 3));
    let first = &menu.groups[0];
    assert_eq!((first.clips.len(), first.more), (20, 3));
    assert_eq!(first.clips[0].1, format!("{}…", "é".repeat(47)));
    assert_eq!(first.clips[1].1, exact);
    assert_eq!(first.clips[2].1, "two lines and tab");
}

fn labels(rows: &[LinuxMenuRow]) -> Vec<String> {
    rows.iter()
        .map(|row| match row {
            LinuxMenuRow::Item(item) => item.label.clone(),
            LinuxMenuRow::Separator => "-".to_string(),
            LinuxMenuRow::Submenu { label, rows } => format!("{label}{:?}", labels(rows)),
            LinuxMenuRow::Clip { label, .. } => label.clone(),
            LinuxMenuRow::Note(label) => format!("({label})"),
        })
        .collect()
}

#[test]
fn the_submenu_follows_show_popup_and_is_absent_without_clips() {
    let inputs = TrayInputs::default();
    let empty = permanents_menu(&[group("Work", false)], &[], &HashSet::<Uuid>::new());
    assert_eq!(empty, PermanentsMenu::default());
    assert_eq!(linux_menu_with(&inputs, &empty), linux_menu(&inputs));

    let mut menu = permanents_menu(
        &[group("R_D", false)],
        &[clip(1, "R_D", "a_b & c")],
        &HashSet::<Uuid>::new(),
    );
    menu.groups[0].more = 2;
    menu.more = 5;
    let rows = linux_menu_with(&inputs, &menu);
    assert_eq!(rows.len(), linux_menu(&inputs).len() + 1);
    assert_eq!(
        labels(&rows[1..2]),
        [format!(
            "{}{:?}",
            strings::text("tray.permanents"),
            [
                format!(
                    "R__D{:?}",
                    ["a__b & c".to_string(), "(… 2 more in Settings)".to_string()]
                ),
                "(… 5 more in Settings)".to_string(),
            ]
        )]
    );
    assert_eq!(escape_mnemonic("a_b & c", '&'), "a_b && c");
}

#[test]
fn no_menu_id_falls_through_to_quit() {
    let id = Uuid::from_u128(9);
    assert_eq!(
        menu_id_action(&format!("{CLIP_MENU_PREFIX}{id}")),
        Some(TrayAction::CopyPermanent(id))
    );
    for unknown in ["", "tray.permanents", "tray.more", "permanent:x", "17"] {
        assert_eq!(menu_id_action(unknown), None, "{unknown:?}");
    }
    assert_eq!(menu_id_action("tray.quit"), Some(TrayAction::Quit));
}

/// Records each call; `status` advertises `paste_params`.
struct Daemon {
    params: Value,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Transport for Daemon {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
        self.calls
            .lock()
            .expect("calls")
            .push((method.to_string(), params.clone()));
        Ok(match method {
            "status" => json!({"paste_params": self.params}),
            _ => json!({"copied": true, "format": "text/plain"}),
        })
    }
}

fn copy_with(params: Value) -> (UiEvent, Vec<String>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (cmds, events) = Bridge::spawn(Box::new(Daemon {
        params,
        calls: Arc::clone(&calls),
    }));
    cmds.send(UiCmd::CopyPermanent(Uuid::from_u128(1)))
        .expect("send");
    let event = events.recv_timeout(Duration::from_secs(5)).expect("reply");
    let methods = calls
        .lock()
        .expect("calls")
        .iter()
        .map(|(method, _)| method.clone())
        .collect();
    (event, methods)
}

#[test]
fn a_service_that_would_paste_instead_is_never_asked() {
    let (event, methods) = copy_with(json!(["transform", "deliver"]));
    assert_eq!(event, UiEvent::PermanentCopied);
    assert_eq!(methods, ["status", "permanent.exec"]);

    let (event, methods) = copy_with(Value::Null);
    let UiEvent::PermanentCopyFailed(error) = event else {
        panic!("refused: {event:?}");
    };
    assert_eq!(error.message, strings::text("tray.copy_daemon_old"));
    assert_eq!(methods, ["status"], "no request that could paste");
}

#[test]
fn a_waiting_paste_queue_adds_a_cancel_entry_with_the_count() {
    let idle = TrayInputs::default();
    let queued = TrayInputs { queued: 3, ..idle };
    let labelled = |inputs: &TrayInputs| {
        linux_menu(inputs).into_iter().find_map(|row| match row {
            LinuxMenuRow::Item(item) if item.id == "tray.cancel_queue" => Some(item),
            _ => None,
        })
    };
    assert!(labelled(&idle).is_none());
    let entry = labelled(&queued).expect("a cancel entry");
    assert_eq!(entry.label, "Cancel paste queue (3 left)");
    assert_eq!(entry.action, TrayAction::CancelQueue);
    assert_eq!(action_for_id("tray.cancel_queue"), TrayAction::CancelQueue);
    assert_eq!(
        menu_id_action("tray.cancel_queue"),
        Some(TrayAction::CancelQueue)
    );
}

#[test]
fn the_tray_hears_the_count_while_the_popup_is_hidden_and_can_cancel() {
    let (cmd_tx, cmds) = std::sync::mpsc::channel();
    let (events, event_rx) = std::sync::mpsc::channel();
    let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
    let cancel = Arc::new(Mutex::new(false));
    let (tray_seen, tray_cancel) = (seen.clone(), cancel.clone());
    let mut app = PopupApp::new(AppParts {
        profile: std::path::PathBuf::from("tray-queue-rig"),
        cmds: cmd_tx,
        events: event_rx,
        tray: Box::new(move |inputs, _| {
            tray_seen.lock().unwrap().push(inputs.queued);
            if std::mem::take(&mut *tray_cancel.lock().unwrap()) {
                vec![TrayAction::CancelQueue]
            } else {
                Vec::new()
            }
        }),
        hold: None,
        open: false,
        status_period: Duration::from_secs(3600),
        trace: None,
        allow_foreground: Box::new(|| {}),
    });
    let ctx = egui::Context::default();
    let mut frame = || {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.logic(ui.ctx(), WindowKind::Popup);
        });
        output.textures_delta.clear();
    };
    events
        .send(UiEvent::Status(json!({"paste_queue": 2})))
        .unwrap();
    frame();
    assert_eq!(seen.lock().unwrap().last(), Some(&2));
    *cancel.lock().unwrap() = true;
    frame();
    assert!(cmds.try_iter().any(|cmd| matches!(cmd, UiCmd::QueueCancel)));
    events.send(UiEvent::QueueCancelled).unwrap();
    frame();
    assert_eq!(seen.lock().unwrap().last(), Some(&0));
}

#[test]
fn menu_labels_write_out_direction_marks_and_keep_emoji_shapes() {
    let menu = permanents_menu(
        &[group("Wo\u{202E}rk", false)],
        &[
            clip(1, "Wo\u{202E}rk", "a\u{200B}b\nc"),
            clip(2, "Wo\u{202E}rk", "\u{2714}\u{FE0F} Done"),
            clip(3, "Wo\u{202E}rk", &format!("{}\u{202E}", "x".repeat(46))),
        ],
        &HashSet::<Uuid>::new(),
    );
    assert_eq!(menu.groups[0].label, "Wo<U+202E>rk");
    let names: Vec<_> = menu.groups[0]
        .clips
        .iter()
        .map(|(_, name)| name.as_str())
        .collect();
    // The cut is made on what is shown.
    let cut = format!("{}<\u{2026}", "x".repeat(46));
    assert_eq!(
        names,
        ["a<U+200B>b c", "\u{2714}\u{FE0F} Done", cut.as_str()]
    );
}

#[test]
fn kept_flags_are_never_split_in_tray_labels() {
    use clipmonger_app_ui::tray_logic::MENU_LABEL_CHARS;

    for flag in [
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
    ] {
        for offset in 0..=7 {
            let prefix = "x".repeat(MENU_LABEL_CHARS - 1 - offset);
            let name = format!("{prefix}{flag}{}", "z".repeat(16));
            let menu = permanents_menu(
                &[group(&name, false)],
                &[clip(1, &name, &name)],
                &HashSet::new(),
            );
            let expected = if offset < 7 {
                format!("{prefix}…")
            } else {
                format!("{prefix}{flag}…")
            };
            assert_eq!(menu.groups[0].label, expected, "offset={offset}");
            assert_eq!(menu.groups[0].clips[0].1, expected, "offset={offset}");
        }
        let short = permanents_menu(
            &[group("Work", false)],
            &[clip(1, "Work", flag)],
            &HashSet::new(),
        );
        assert_eq!(short.groups[0].clips[0].1, flag);
    }
}
