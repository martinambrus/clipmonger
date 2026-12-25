//! Longer translated texts stay inside the popup and Settings: every state is
//! painted in the pseudo-language at 100% and 200% and checked for text or
//! controls that run past their visible area to the left or right. One test in
//! its own binary, because the language is shared by the whole process.
//!
//! Left out on purpose: clip previews, which the popup cuts by design, and
//! the values of one-line fields, which scroll inside the field.

#![cfg(debug_assertions)] // The pseudo-language is only in debug builds.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use clipmonger_app_ui::app::{AppParts, ConfigWindowState, PopupApp};
use clipmonger_app_ui::ipc_bridge::{CompactRequest, UiCmd, UiEvent};
use clipmonger_app_ui::plugin_panel::Request as PluginRequest;
use clipmonger_app_ui::reset_panel::{Request as ResetRequest, Scope};
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_app_ui::strings;
use clipmonger_app_ui::transfer_panel::{Checked, Outcome, Permanents, Request};
use clipmonger_ipc::proto::methods::ShowPopupEvent;
use serde_json::{json, Value};
use uuid::Uuid;

/// The window sizes of `placement`, in points.
const POPUP_WIDTH: f32 = 480.0;
const SETTINGS_WIDTH: f32 = 960.0;
/// Tall enough that egui paints everything a scroll area holds.
const HEIGHT: f32 = 8000.0;
/// Starts every clip preview of this test.
const PREVIEW: &str = "preview";
/// A field value of this test, longer than its field.
const LONG_VALUE: &str = "/a/very/long/folder/name/that/a/field/scrolls";

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

struct Painted {
    text: String,
    rect: egui::Rect,
    clip: egui::Rect,
}

fn collect(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<Painted>) {
    match shape {
        egui::Shape::Text(text) => out.push(Painted {
            text: text.galley.text().to_string(),
            rect: text.galley.rect.translate(text.pos.to_vec2()),
            clip,
        }),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, clip, out)),
        _ => {}
    }
}

struct Rig {
    app: PopupApp,
    kind: WindowKind,
    ctx: egui::Context,
    /// Service replies are taken in on a popup pass, also for Settings.
    other: egui::Context,
    scale: f32,
    input: Vec<egui::Event>,
    time: f64,
    cmds: mpsc::Receiver<UiCmd>,
    events: mpsc::Sender<UiEvent>,
    history: Option<CompactRequest>,
    /// Everything found, one line each.
    found: BTreeSet<String>,
}

impl Rig {
    fn new(kind: WindowKind, scale: f32, sets: bool) -> Self {
        let (cmd_tx, cmds) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let mut app = PopupApp::new(AppParts {
            profile: PathBuf::from("layout-rig"),
            cmds: cmd_tx,
            events: event_rx,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: false,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        // Nothing listens there, so no check ever succeeds.
        app.enable_update_check("http://127.0.0.1:9/".to_string());
        let app = if sets {
            app.with_sets_layout()
        } else {
            app.with_tabs_layout()
        };
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut rig = Self {
            app,
            kind,
            ctx,
            other: egui::Context::default(),
            scale,
            input: Vec::new(),
            time: 0.0,
            cmds,
            events,
            history: None,
            found: BTreeSet::new(),
        };
        rig.push(UiEvent::ShowPopup(ShowPopupEvent {
            source: "hotkey".to_string(),
            target: Some(7),
            gesture: Some(9),
            ..ShowPopupEvent::default()
        }));
        rig.frame();
        rig.push(UiEvent::Config(json!({ "config": {
            "ui": { "locale": "en-XA" },
            "popup": { "layout": if sets { "sets" } else { "tabs" } },
        }})));
        rig.frame();
        rig.note_request();
        rig
    }

    /// The newest request for the history list, if the popup sent one.
    fn note_request(&mut self) {
        let sent = self.cmds.try_iter().filter_map(|cmd| match cmd {
            UiCmd::CompactHistory(tag) => Some(tag),
            _ => None,
        });
        if let Some(tag) = sent.last() {
            self.history = Some(tag);
        }
    }

    fn push(&self, event: UiEvent) {
        self.events.send(event).expect("receiver");
    }

    fn config<T>(&self, change: impl FnOnce(&mut ConfigWindowState) -> T) -> T {
        change(&mut self.app.config().lock().expect("config"))
    }

    fn width(&self) -> f32 {
        match self.kind {
            WindowKind::Popup => POPUP_WIDTH,
            WindowKind::Settings => SETTINGS_WIDTH,
            WindowKind::Bar => unreachable!("this rig has no bar"),
        }
    }

    fn frame(&mut self) -> (Vec<Painted>, Vec<(String, egui::Rect)>) {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(self.width(), HEIGHT));
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            events: std::mem::take(&mut self.input),
            time: Some(self.time),
            ..egui::RawInput::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(self.scale);
        self.time += 0.5;
        if self.kind == WindowKind::Settings {
            let app = &mut self.app;
            let mut output = self.other.run_ui(egui::RawInput::default(), |ui| {
                app.logic(ui.ctx(), WindowKind::Popup);
            });
            output.textures_delta.clear();
        }
        let (app, kind) = (&mut self.app, self.kind);
        let mut output = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx(), kind);
            app.ui(ui, kind);
        });
        output.textures_delta.clear();
        let mut painted = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, clipped.clip_rect, &mut painted);
        }
        // Controls wholly outside the window are not painted, but are still
        // listed for screen readers.
        let widgets = output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| {
                        let name = node.label().or_else(|| node.value())?;
                        let bounds = node.bounds()?;
                        #[allow(clippy::cast_possible_truncation)]
                        let rect = egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        );
                        Some((name.to_string(), rect))
                    })
                    .collect()
            })
            .unwrap_or_default();
        (painted, widgets)
    }

    /// Paint until the layout has settled and note what sticks out.
    fn check(&mut self, state: &str) {
        for _ in 0..3 {
            self.frame();
        }
        let (painted, widgets) = self.frame();
        assert!(!painted.is_empty(), "{state}: nothing painted");
        let width = self.width();
        let at = |rect: egui::Rect| format!("{:.0}..{:.0}", rect.min.x, rect.max.x);
        let exempt = |text: &str| text.starts_with(PREVIEW) || text.contains(LONG_VALUE);
        for p in painted.iter().filter(|p| !exempt(&p.text)) {
            let left = p.clip.min.x.max(0.0);
            let right = p.clip.max.x.min(width);
            if p.rect.max.x > right + 0.5 || p.rect.min.x < left - 0.5 {
                self.found.insert(format!(
                    "{state} @{}x: text {:?} at {} in {left:.0}..{right:.0}",
                    self.scale,
                    p.text,
                    at(p.rect),
                ));
            }
        }
        for (name, rect) in widgets.iter().filter(|(name, _)| !exempt(name)) {
            if rect.max.x > width + 0.5 || rect.min.x < -0.5 {
                self.found.insert(format!(
                    "{state} @{}x: control {name:?} at {} in 0..{width:.0}",
                    self.scale,
                    at(*rect),
                ));
            }
        }
    }

    fn click(&mut self, label: &str, button: egui::PointerButton) {
        let (painted, _) = self.frame();
        let pos = painted
            .iter()
            .find(|p| p.text == label)
            .unwrap_or_else(|| panic!("{label:?} is painted"))
            .rect
            .center();
        self.input.push(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.frame();
        }
        self.frame();
    }

    fn row(n: u128) -> Value {
        json!({
            "id": id(n).to_string(), "pinned": false, "last_used_ms": 1,
            "preview": format!("{PREVIEW} {n} {}", "word ".repeat(30)),
            "preview_truncated": true, "kind": "text", "thumbnail_hash": null,
            "source_app": "a-program-with-a-long-name"
        })
    }

    fn fill(&mut self) {
        self.note_request();
        if self.kind == WindowKind::Popup {
            let tag = self.history.clone().expect("a history.compact request");
            let rows: Vec<Value> = (1..=20).map(Self::row).collect();
            self.push(UiEvent::CompactHistory(
                tag.clone(),
                Ok(json!({
                    "owner": tag.params.owner, "generation": tag.params.generation,
                    "rows": rows, "cursor": null, "done": true, "bytes_read": 0,
                    "candidates": 20, "unpinned_total": 20
                })),
            ));
        }
        let clips: Vec<Value> = (1..=3)
            .map(|n| {
                json!({
                    "id": id(1000 + n).to_string(), "group": "Work",
                    "name": format!("Permanent {n}"), "hotkey": "ctrl+alt+9",
                    "kind": if n == 2 { "Macro" } else { "Paste" }, "body": "Regards",
                    "js": null,
                    "rev": {"wall_ms": 1, "dev": "test-dev", "ctr": 0}
                })
            })
            .collect();
        self.push(UiEvent::Permanents(
            json!({ "permanents": clips, "oversized": 2 }),
        ));
        self.push(UiEvent::PermGroups(json!({"groups": [
            {"name": "Work", "system": false, "count": 3},
            {"name": "Empty", "system": false, "count": 0},
            {"name": "A group of clips that run by hotkey", "system": true, "count": 0},
        ]})));
        self.frame();
    }

    fn key(&mut self, key: egui::Key) {
        for pressed in [true, false] {
            self.input.push(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            self.frame();
        }
    }
}

/// The popup with its footer as full as it gets, then what replaces the list.
fn popup(scale: f32, sets: bool) -> BTreeSet<String> {
    let layout = if sets { "sets" } else { "tabs" };
    let mut rig = Rig::new(WindowKind::Popup, scale, sets);
    rig.check(&format!("popup {layout} loading"));
    rig.fill();
    rig.check(&format!("popup {layout} list"));
    rig.push(UiEvent::Status(json!({
        "paste_queue": 12, "skip_next": true, "clear_refused": true,
        "recent_skips": [{"reason": "format_limit", "age_ms": 1000}],
    })));
    rig.check(&format!("popup {layout} footer"));
    rig.push(UiEvent::MonitorPaused(true));
    rig.push(UiEvent::Error("a long error from the service".repeat(4)));
    rig.check(&format!("popup {layout} paused with an error"));

    for (item, state) in [
        ("popup.make_permanent", "make permanent"),
        ("popup.edit", "editor"),
        ("popup.show_qr", "qr"),
    ] {
        let mut rig = Rig::new(WindowKind::Popup, scale, sets);
        rig.fill();
        let preview = rig
            .frame()
            .0
            .into_iter()
            .find(|p| p.text.starts_with(PREVIEW))
            .expect("a row")
            .text;
        rig.click(&preview, egui::PointerButton::Secondary);
        rig.check(&format!("popup {layout} row menu"));
        rig.click(strings::text(item), egui::PointerButton::Primary);
        rig.check(&format!("popup {layout} {state}"));
        if item == "popup.make_permanent" {
            rig.push(UiEvent::MakePermanentFailed(
                "a long error from the service".repeat(4),
            ));
            rig.check(&format!("popup {layout} {state} failed"));
        }
    }

    let mut rig = Rig::new(WindowKind::Popup, scale, sets);
    rig.fill();
    let name = "a macro with a very long name ".repeat(4);
    rig.push(UiEvent::MacroState(
        json!({"state": "running", "name": name}),
    ));
    rig.check(&format!("popup {layout} macro running"));
    rig.push(UiEvent::MacroState(
        json!({"state": "stopped", "code": "extension_outdated", "name": name}),
    ));
    rig.check(&format!("popup {layout} macro stopped"));
    rig.push(UiEvent::MacroConfirm(json!({
        "id": "q", "name": name, "shell": true, "input": true, "output": "clipboard",
        "command": format!("a-program {}", "--a-long-option=/a/long/path ".repeat(40)),
    })));
    rig.check(&format!("popup {layout} macro question"));
    rig.push(UiEvent::MacroConfirm(json!({
        "id": "a", "name": name, "alert": "a long message of a script ".repeat(70),
    })));
    rig.check(&format!("popup {layout} macro alert"));

    let mut rig = Rig::new(WindowKind::Popup, scale, sets);
    rig.fill();
    rig.input.push(egui::Event::Text("word".to_string()));
    rig.frame();
    rig.check(&format!("popup {layout} searching"));
    rig.key(egui::Key::Escape);
    rig.found
}

/// Every Settings page, with every note a desktop can add to it.
fn settings_pages(rig: &mut Rig) {
    for tab in [
        "History",
        "Popup",
        "Tray",
        "Startup",
        "Privacy",
        "Advanced",
        "PermanentClips",
        "General",
        "databases",
        "plugins",
        "about",
    ] {
        rig.config(|c| c.tab = tab.to_string());
        rig.check(&format!("settings {tab}"));
    }
}

fn settings(scale: f32) -> BTreeSet<String> {
    let mut rig = Rig::new(WindowKind::Settings, scale, true);
    rig.frame();
    rig.fill();
    rig.push(UiEvent::Config(json!({ "config": {
        "ui": { "locale": "en-XA" },
        "privacy": { "rules": [
            { "app": "a-program", "store": true, "skip": [] },
            { "app": "*", "store": false },
        ], "only_listed_programs": true },
        "popup": { "paste_chords": { "a-program": "ctrl+shift+v" } },
    }})));
    rig.frame();
    settings_pages(&mut rig);

    rig.config(|c| {
        c.paste_select_unavailable = true;
        c.target_program_unknown = true;
        c.capture_program_unknown = true;
        c.autostart_portable = true;
        c.autostart_command = Some(format!("{LONG_VALUE}/clipmonger --minimized"));
        c.hotkey_command = Some(format!("{LONG_VALUE}/clipmonger-cli show-popup"));
        c.hotkey_apply = clipmonger_app_ui::config_model::HotkeyApply::DesktopConfirms;
        c.error = "a long error from the service ".repeat(8);
        c.load_notice = Some(strings::text("config.restore_warning_portable").to_string());
    });
    settings_pages(&mut rig);

    for filter in ["popup.keys", "privacy.rules", "popup.paste"] {
        rig.config(|c| c.filter = filter.to_string());
        rig.check(&format!("settings filtered {filter}"));
    }
    rig.config(|c| {
        c.filter.clear();
        c.tab = "PermanentClips".to_string();
        c.perm_vm.begin_new();
        c.perm_confirm_delete = c.perm_vm.activate_selected();
    });
    rig.check("settings permanent clip editor");
    macros(&mut rig);
    plugins(&mut rig);

    databases(&mut rig);
    reset(&mut rig);

    rig.config(|c| {
        c.tab = "about".to_string();
        c.log_lines = vec!["a log line ".repeat(30); 3];
    });
    rig.check("settings about with logs");
    rig.config(|c| c.log_error = "a long error from the service ".repeat(8));
    rig.check("settings about with a log error");
    rig.found
}

/// The Plugins tab with a list, a question, both confirmations and errors.
fn plugins(rig: &mut Rig) {
    let name = "a plugin with a very long name ".repeat(4);
    let permissions = json!([
        "clips.read",
        "clips.write",
        "paste.execute",
        "events.capture",
        "ui.contribute",
        "config.read"
    ]);
    rig.config(|c| c.tab = "plugins".to_string());
    rig.push(UiEvent::Plugin(
        PluginRequest::List { locale: None },
        Ok(json!({"enabled": true, "plugins": [
            {"id": "a", "name": name, "version": "1".repeat(32), "state": "stopped",
             "problem": "denied_often", "permissions": permissions},
            {"id": "b", "name": "x".repeat(200), "version": "", "state": "invalid",
             "problem": "unknown_capability"},
        ]})),
    ));
    rig.check("settings plugins listed");
    rig.config(|c| {
        c.plugins.ask("a");
    });
    rig.push(UiEvent::PluginConfirm(json!({
        "question": "q", "id": "a", "name": name, "version": "1.0",
        "permissions": permissions,
    })));
    rig.check("settings plugins question");
    rig.config(|c| {
        c.plugins.ask_remove("a");
        c.plugins.replacing = Some(LONG_VALUE.to_string());
        c.plugins.path = LONG_VALUE.to_string();
        c.plugins.install_error = Some("a long reason ".repeat(8));
        c.plugins
            .errors
            .insert("b".to_string(), "a long error from the service ".repeat(8));
    });
    rig.check("settings plugins confirmations");
}

/// The permanent editor in Macro kind: its menus, checks and test result.
fn macros(rig: &mut Rig) {
    // Every kind of check line, and a program for the shell tick and notes.
    let body = "[NOPE] [TAB=x] [ [WAITFOR] [RUN][DATE][ENDRUN] [KEYS";
    rig.config(|c| {
        c.perm_confirm_delete = None;
        let draft = c.perm_vm.draft.as_mut().expect("a draft");
        draft.kind = clipmonger_core::model::PermanentKind::Macro;
        draft.body = body.to_string();
    });
    rig.check("settings macro editor");

    rig.config(|c| {
        let draft = c.perm_vm.draft.as_mut().expect("a draft");
        draft.js = "alert('a long line of script');".repeat(8);
        draft.js_on = false;
    });
    rig.check("settings macro editor with a script");
    rig.click(
        strings::text("macro.script_insert"),
        egui::PointerButton::Primary,
    );
    rig.check("settings script insert menu");
    rig.key(egui::Key::Escape);
    rig.click(
        strings::text("macro.script_examples"),
        egui::PointerButton::Primary,
    );
    rig.check("settings script examples menu");
    rig.key(egui::Key::Escape);
    rig.config(|c| c.perm_vm.draft.as_mut().expect("a draft").js.clear());

    for (section, commands) in clipmonger_app_ui::macro_editor::INSERTS {
        rig.click(strings::text("macro.insert"), egui::PointerButton::Primary);
        rig.check("settings insert menu");
        let entry = submenu(rig, strings::text(section));
        rig.click(&entry, egui::PointerButton::Primary);
        rig.check(&format!("settings insert menu {section}"));
        let command = commands[0].0;
        assert!(
            rig.frame().0.iter().any(|p| p.text.contains(command)),
            "{section}: the submenu did not open"
        );
        rig.key(egui::Key::Escape);
    }
    rig.click(
        strings::text("macro.examples"),
        egui::PointerButton::Primary,
    );
    rig.check("settings examples menu");
    rig.key(egui::Key::Escape);

    let tag = rig.config(|c| match c.perm_editor.test(body, "", false) {
        UiCmd::MacroTest { tag, .. } => tag,
        other => panic!("{other:?}"),
    });
    rig.check("settings macro test running");
    let text = "a long line of pasted text ".repeat(20);
    let run = json!({"action": "run", "command": text, "shell": true, "input": true,
        "output": "clipboard"});
    rig.push(UiEvent::MacroTested(
        tag,
        Ok(json!({
            "refused": {"code": "accessibility"}, "text": text,
            "actions": [
                {"action": "paste", "text": text},
                {"action": "key", "key": "Tab", "mods": ["ctrl", "alt", "shift", "super"],
                    "repeat": 12},
                {"action": "select_word_left", "repeat": 5},
                {"action": "copy_wait", "ms": 10000},
                {"action": "move_clip_top", "clip": 3},
                {"action": "window", "window": "pasteselected", "search": text},
                run,
                {"action": "run", "command": "a-program", "output": "paste"},
            ]
        })),
    ));
    rig.check("settings macro test result");
    rig.config(|c| c.perm_vm.draft = None);
}

/// The text of the menu entry that starts with `label`: a submenu button also
/// paints an arrow.
fn submenu(rig: &mut Rig, label: &str) -> String {
    let painted = rig.frame().0;
    painted
        .into_iter()
        .map(|p| p.text)
        .find(|text| text.starts_with(label))
        .unwrap_or_else(|| panic!("{label:?} is painted"))
}

/// The diagnostics, the history question and every state of export and import.
fn databases(rig: &mut Rig) {
    rig.config(|c| {
        c.tab = "databases".to_string();
        c.clear_history_confirm = true;
        c.db_info = Some(json!({
            "db_bytes": 123_456_789, "wal_bytes": 123_456_789,
            "blob_bytes": 123_456_789, "free_bytes": 123_456_789,
            "schema": 12, "clips": 123_456, "removed": 123_456,
            "read_only": true, "health": "corrupt",
            "health_detail": "a long detail ".repeat(10),
        }));
    });
    rig.check("settings databases diagnostics");

    let export = Request::Export {
        path: "/tmp/export.zip".to_string(),
        history: true,
        permanents: Permanents::All,
        settings: true,
        sources: false,
        overwrite: false,
    };
    rig.config(|c| {
        c.transfer.overwrite = Some(export.clone());
        c.transfer.all_groups = false;
        c.transfer.export_outcome = Some((
            false,
            Outcome::Done(
                export.clone(),
                json!({
                    "history": 123_456, "permanents": 123_456, "groups": {"count": 12},
                    "settings": true,
                    "skipped": {"deleted": 2, "unreadable": 2, "without_content": 2,
                                "over_limit": 2, "not_paste": 2},
                }),
            ),
        ));
    });
    rig.check("settings export done");

    let counts = json!({"new": 123_456, "duplicate": 123_456, "deleted": 123_456,
        "refused": {"not_allowed": 2, "ignore_pattern": 2, "excluded_app": 2,
                    "program_rule": 2, "rule_pattern": 2, "history_limit": 2,
                    "invalid": 2, "over_cap_image": 2}});
    let change = json!({"key": "privacy.strict", "old": true, "new": false, "weakens": true});
    let changes = json!({
        "changes": [change], "removes_clips": 12,
        "kept": [{"key": "history.max_items", "reason": "history_limit", "removes": 12},
                 {"key": "privacy.denylist", "reason": "privacy", "removes": 12}],
        "env_skipped": ["history.max_items"],
        "refused": [{"key": "popup.hotkey", "reason": "unsafe"}],
        "ignored": [{"key": "popup.unknown", "reason": "unknown"}],
    });
    let entry = json!({"group": "Work", "name": "Signature", "hotkey": "ctrl+c",
        "why": "in_use", "from": "Old name", "to": "New name"});
    let list = json!({"count": 30, "items": [entry]});
    let reply = json!({
        "history": counts, "permanents": counts, "lines_refused": {"invalid": 3},
        "renamed": list, "hotkeys_added": list, "hotkeys_dropped": list,
        "new_groups": {"count": 30, "items": ["Work"]},
        "unknown_fields": ["one", "two"], "unknown_types": 3,
        "only_listed_programs_not_applied": true,
        "settings": changes, "settings_error": {"message": "a long reason ".repeat(10)},
    });
    let plan = Request::Plan {
        path: "/tmp/export.zip".to_string(),
        settings: true,
    };
    rig.config(|c| {
        c.transfer.overwrite = None;
        c.transfer.export_outcome = None;
        c.transfer.import_path = "/tmp/changed.zip".to_string();
        c.transfer.checked = Some(Checked {
            request: plan.clone(),
            reply: reply.clone(),
        });
    });
    rig.check("settings import checked");
    rig.config(|c| {
        c.transfer.checked = None;
        c.transfer.import_outcome = Some(Outcome::Done(plan.clone(), reply.clone()));
    });
    rig.check("settings import done");
    for outcome in [
        Outcome::Failed("a long reason ".repeat(10)),
        Outcome::Cancelled("a long reason ".repeat(10)),
    ] {
        rig.config(|c| c.transfer.import_outcome = Some(outcome));
        rig.check("settings import ended early");
    }
    rig.config(|c| {
        c.transfer.import_outcome = None;
        let _ = c.transfer.start(plan, Instant::now());
        if let Some(busy) = &mut c.transfer.busy {
            busy.done = 123_456;
            busy.total = 234_567;
        }
    });
    rig.check("settings import running");
    rig.config(|c| c.transfer.busy = None);
}

fn reset(rig: &mut Rig) {
    let reply = json!({
        "changes": [{"key": "privacy.strict", "old": true, "new": false, "weakens": true}],
        "removes_clips": 12,
    });
    for scope in [
        Scope::All,
        Scope::Page(clipmonger_app_ui::config_model::Tab::PermanentClips),
    ] {
        rig.config(|c| {
            c.tab = "Advanced".to_string();
            c.reset.scope = Some(scope);
            c.reset.outcome = Some(Ok(12));
            c.reset.preview = Some((
                ResetRequest {
                    keys: None,
                    privacy_lists: false,
                    dry_run: true,
                    digest: None,
                },
                reply.clone(),
            ));
        });
        rig.check("settings reset question");
    }
}

#[test]
fn longer_texts_stay_inside_the_windows() {
    let mut found = BTreeSet::new();
    for scale in [1.0, 2.0] {
        found.extend(popup(scale, true));
        found.extend(popup(scale, false));
        found.extend(settings(scale));
    }
    assert!(
        strings::text("config.apply").starts_with('['),
        "the pseudo-language was not on"
    );
    assert!(
        found.is_empty(),
        "{} places run past their visible area:\n{}",
        found.len(),
        found.into_iter().collect::<Vec<_>>().join("\n")
    );
}
