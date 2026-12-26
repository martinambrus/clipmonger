//! The popup's "Edit clip" editor, driven through egui passes against a fake
//! service behind the real bridge.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use clipmonger_app_ui::app::{AppParts, PopupApp};
use clipmonger_app_ui::ipc_bridge::{Bridge, Transport, UiEvent};
use clipmonger_app_ui::runner::{App, WindowKind};
use clipmonger_app_ui::strings;
use clipmonger_core::store::MAX_EDIT_TEXT_BYTES;
use clipmonger_ipc::proto::methods::ShowPopupEvent;
use clipmonger_ipc::proto::IpcError;
use serde_json::{json, Value};
use uuid::Uuid;

const CTRL: egui::Modifiers = egui::Modifiers {
    alt: false,
    ctrl: true,
    shift: false,
    mac_cmd: false,
    command: true,
};
const NONE: egui::Modifiers = egui::Modifiers::NONE;
const PRIMARY: egui::PointerButton = egui::PointerButton::Primary;
const SECONDARY: egui::PointerButton = egui::PointerButton::Secondary;
const MIDDLE: egui::PointerButton = egui::PointerButton::Middle;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

/// What the fake service holds and was asked.
struct Service {
    rows: Vec<Value>,
    /// The `history.get` reply.
    get: Value,
    update_error: Option<IpcError>,
    calls: Vec<(String, Value)>,
}

struct Fake(Arc<Mutex<Service>>);

impl Transport for Fake {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
        let mut service = self.0.lock().expect("service");
        service.calls.push((method.to_string(), params.clone()));
        match method {
            "history.compact" => Ok(json!({
                "owner": params["owner"], "generation": params["generation"],
                "rows": service.rows, "cursor": null, "done": true, "bytes_read": 0,
                "candidates": service.rows.len(), "unpinned_total": service.rows.len()
            })),
            "history.get" => Ok(service.get.clone()),
            "history.update" => match &service.update_error {
                Some(error) => Err(error.clone()),
                None => Ok(json!({"updated": true, "merged_into": null})),
            },
            "history.list" => Ok(json!({"clips": []})),
            "permanent.list" => Ok(json!({"permanents": []})),
            "permanent.groups" => Ok(json!({"groups": []})),
            _ => Ok(json!({})),
        }
    }
}

fn row(n: u128) -> Value {
    json!({
        "id": id(n).to_string(), "pinned": false, "last_used_ms": 1,
        "preview": format!("clip {n}"), "preview_truncated": false,
        "kind": "text", "thumbnail_hash": null
    })
}

fn loaded(title: &str, formats: &[&str], text: Option<&str>) -> Value {
    json!({
        "clip": {
            "id": id(1).to_string(), "created_ms": 1, "source_os": "test", "preview": "clip 1",
            "formats": formats, "content_hash": "hash-1", "rev": {"wall_ms": 1, "dev": "test"}
        },
        "title": title,
        "plain_text": text,
    })
}

struct Painted {
    text: String,
    rect: egui::Rect,
}

fn collect(shape: &egui::Shape, out: &mut Vec<Painted>) {
    match shape {
        egui::Shape::Text(text) => out.push(Painted {
            text: text.galley.text().to_string(),
            rect: text.galley.rect.translate(text.pos.to_vec2()),
        }),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}

struct Rig {
    app: PopupApp,
    ctx: egui::Context,
    input: Vec<egui::Event>,
    events: std::sync::mpsc::Sender<UiEvent>,
    service: Arc<Mutex<Service>>,
    focused: bool,
    time: f64,
}

impl Rig {
    fn new(sets: bool, rows: Vec<Value>, get: Value) -> Self {
        Self::configured(sets, rows, get, &json!({}))
    }

    /// A popup opened with its rows listed and `popup` settings saved.
    fn configured(sets: bool, rows: Vec<Value>, get: Value, popup: &Value) -> Self {
        let service = Arc::new(Mutex::new(Service {
            rows,
            get,
            update_error: None,
            calls: Vec::new(),
        }));
        let (cmds, events, replies) = Bridge::spawn_shared(Box::new(Fake(service.clone())));
        let app = PopupApp::new(AppParts {
            profile: PathBuf::from("popup-edit-rig"),
            cmds,
            events: replies,
            tray: Box::new(|_, _| Vec::new()),
            hold: None,
            open: false,
            status_period: Duration::from_secs(3600),
            trace: None,
            allow_foreground: Box::new(|| {}),
        });
        let app = if sets {
            app.with_sets_layout()
        } else {
            app.with_tabs_layout()
        };
        let mut rig = Self {
            app,
            ctx: egui::Context::default(),
            input: Vec::new(),
            events,
            service,
            focused: true,
            time: 0.0,
        };
        rig.open();
        rig.events
            .send(UiEvent::Config(json!({"config": {"popup": popup}})))
            .expect("app");
        rig.settle();
        rig
    }

    fn open(&mut self) {
        self.events
            .send(UiEvent::ShowPopup(ShowPopupEvent {
                source: "request".to_string(),
                target: Some(7),
                gesture: Some(9),
                ..ShowPopupEvent::default()
            }))
            .expect("app");
        self.settle();
    }

    fn show(&mut self) -> Vec<Painted> {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, 600.0),
            )),
            events: std::mem::take(&mut self.input),
            time: Some(self.time),
            ..egui::RawInput::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .expect("root")
            .focused = Some(self.focused);
        self.time += 1.0 / 60.0;
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx(), WindowKind::Popup);
            app.ui(ui, WindowKind::Popup);
        });
        output.textures_delta.clear();
        let mut painted = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut painted);
        }
        painted
    }

    /// Pass until the service's replies have arrived and been painted.
    fn settle(&mut self) -> Vec<Painted> {
        for _ in 0..8 {
            self.show();
            thread::sleep(Duration::from_millis(5));
        }
        self.show()
    }

    fn texts(&mut self) -> Vec<String> {
        self.settle().into_iter().map(|p| p.text).collect()
    }

    fn shows(&mut self, text: &str) -> bool {
        self.texts().iter().any(|t| t == text)
    }

    fn editing(&mut self) -> bool {
        self.shows(strings::text("popup.edit_heading"))
    }

    fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        self.input.push(egui::Event::ModifiersChanged(modifiers));
        for pressed in [true, false] {
            self.input.push(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers,
            });
            self.show();
        }
        self.input.push(egui::Event::ModifiersChanged(NONE));
        self.settle();
    }

    fn type_text(&mut self, text: &str) {
        self.input.push(egui::Event::Text(text.to_string()));
        self.settle();
    }

    fn click_at(&mut self, pos: egui::Pos2, button: egui::PointerButton) {
        self.input.push(egui::Event::PointerMoved(pos));
        self.show();
        for pressed in [true, false] {
            self.input.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: NONE,
            });
            self.show();
        }
        self.settle();
    }

    fn click(&mut self, label: &str, button: egui::PointerButton) {
        let painted = self.settle();
        let pos = painted
            .iter()
            .find(|p| p.text == label)
            .unwrap_or_else(|| {
                let all: Vec<&str> = painted.iter().map(|p| p.text.as_str()).collect();
                panic!("{label} is painted: {all:?}")
            })
            .rect
            .center();
        self.click_at(pos, button);
    }

    /// Ctrl+E on the newest clip.
    fn edit(&mut self) {
        self.key(egui::Key::E, CTRL);
    }

    /// Put the cursor at the end of the field showing `text` and type.
    fn append(&mut self, text: &str, more: &str) {
        self.click(text, PRIMARY);
        // Ctrl+End does nothing on macOS; this goes to the end everywhere.
        self.key(egui::Key::ArrowDown, egui::Modifiers::COMMAND);
        self.type_text(more);
    }

    fn save(&mut self) {
        self.click(strings::text("popup.edit_save"), PRIMARY);
    }

    fn calls(&self, method: &str) -> Vec<Value> {
        self.service
            .lock()
            .expect("service")
            .calls
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    fn open_popup(&self) -> bool {
        self.app.shell().desired().popup_open
    }
}

fn text_clip(title: &str, text: &str) -> Value {
    loaded(title, &["text/plain;charset=utf-8"], Some(text))
}

fn rig(sets: bool) -> Rig {
    Rig::new(
        sets,
        vec![row(1), row(2)],
        text_clip("My title", "old text"),
    )
}

#[test]
fn ctrl_e_opens_the_editor_with_the_loaded_title_and_text() {
    for sets in [true, false] {
        let mut rig = rig(sets);
        rig.edit();
        let gets = rig.calls("history.get");
        assert_eq!(gets.len(), 1, "sets={sets}");
        assert_eq!(
            gets[0],
            json!({"clip": id(1).to_string(), "plain_text": true,
                   "plain_text_max_bytes": MAX_EDIT_TEXT_BYTES}),
        );
        let texts = rig.texts();
        for expected in ["My title", "old text"] {
            assert!(
                texts.iter().any(|t| t == expected),
                "sets={sets}: {texts:?}"
            );
        }
        assert!(!texts.iter().any(|t| t == "clip 2"), "the list is replaced");
    }
}

#[test]
fn the_context_menu_and_the_mouse_action_open_the_editor() {
    for sets in [true, false] {
        let mut menu = rig(sets);
        menu.click("clip 2", SECONDARY);
        menu.click(strings::text("popup.edit"), PRIMARY);
        assert!(menu.editing(), "sets={sets}");
        assert_eq!(menu.calls("history.get")[0]["clip"], id(2).to_string());

        let mut mouse = Rig::configured(
            sets,
            vec![row(1), row(2)],
            text_clip("", "old text"),
            &json!({"middle_click": "edit"}),
        );
        mouse.click("clip 2", MIDDLE);
        assert!(mouse.editing(), "sets={sets}");
    }
}

#[test]
fn a_permanent_search_result_has_no_editor() {
    for sets in [true, false] {
        let mut rig = rig(sets);
        rig.events
            .send(UiEvent::PermGroups(json!({"groups": [
                {"name": "Work", "system": false, "count": 1}
            ]})))
            .expect("app");
        rig.events
            .send(UiEvent::Permanents(json!({"permanents": [{
                "id": id(1001).to_string(), "group": "Work", "name": "Signature",
                "hotkey": null, "kind": "Paste", "body": "x", "js": null,
                "rev": {"wall_ms": 1, "dev": "d", "ctr": 0}
            }]})))
            .expect("app");
        rig.service.lock().expect("service").rows = Vec::new();
        rig.settle();
        rig.type_text("Signat");
        assert!(rig.shows("[Work] Signature"), "sets={sets}");
        rig.edit();
        assert!(!rig.editing(), "sets={sets}");
        assert_eq!(rig.calls("history.get"), Vec::<Value>::new());
    }
}

#[test]
fn saving_sends_only_the_changed_title_with_the_loaded_hash() {
    let mut rig = rig(true);
    rig.edit();
    // The title field has the focus.
    rig.key(egui::Key::End, NONE);
    rig.type_text(" two");
    let listed = rig.calls("history.compact").len();
    rig.save();
    assert_eq!(
        rig.calls("history.update"),
        [json!({"clip": id(1).to_string(), "title": "My title two", "expected_hash": "hash-1"})]
    );
    assert!(!rig.editing(), "success closes the editor");
    assert!(
        rig.calls("history.compact").len() > listed,
        "the list is refreshed"
    );
    assert!(rig.open_popup());
}

#[test]
fn ctrl_enter_saves_the_changed_text_and_enter_adds_a_line() {
    let mut rig = rig(false);
    rig.edit();
    rig.append("old text", "!");
    rig.key(egui::Key::Enter, NONE);
    rig.type_text("next");
    assert_eq!(rig.calls("history.update"), Vec::<Value>::new());
    rig.key(egui::Key::Enter, CTRL);
    assert_eq!(
        rig.calls("history.update"),
        [json!({"clip": id(1).to_string(), "text": "old text!\nnext", "expected_hash": "hash-1"})]
    );
    assert_eq!(rig.calls("paste.execute"), Vec::<Value>::new());
}

#[test]
fn crlf_line_ends_stay_crlf() {
    let mut rig = Rig::new(true, vec![row(1)], text_clip("", "a\r\nb"));
    rig.edit();
    rig.append("a\nb", "c");
    rig.save();
    assert_eq!(rig.calls("history.update")[0]["text"], "a\r\nbc");
}

#[test]
fn an_unchanged_editor_closes_without_a_request() {
    let mut rig = Rig::new(true, vec![row(1)], text_clip("My title", "a\r\nb"));
    rig.edit();
    rig.save();
    assert!(!rig.editing());
    assert!(rig.open_popup());
    assert_eq!(rig.calls("history.update"), Vec::<Value>::new());
}

#[test]
fn picture_file_and_long_clips_edit_the_title_only() {
    let mut long = text_clip("T", "");
    long.as_object_mut().expect("object").remove("plain_text");
    long["plain_text_len"] = json!(MAX_EDIT_TEXT_BYTES + 1);
    for (get, sentence) in [
        (loaded("T", &["image/png"], None), "popup.edit_no_text"),
        (
            loaded("T", &["text/uri-list", "text/plain"], Some("/tmp/file")),
            "popup.edit_files",
        ),
        (long, "popup.edit_too_long"),
    ] {
        let mut rig = Rig::new(true, vec![row(1)], get);
        rig.edit();
        let texts = rig.texts();
        assert!(
            texts.iter().any(|t| t == strings::text(sentence)),
            "{sentence}: {texts:?}"
        );
        assert!(!texts.iter().any(|t| t == strings::text("popup.edit_text")));
        assert!(!texts.iter().any(|t| t == "/tmp/file"));
        rig.type_text("x");
        rig.save();
        let sent = rig.calls("history.update");
        assert!(sent[0].get("text").is_none(), "{sentence}: {sent:?}");
        assert_eq!(sent[0]["expected_hash"], "hash-1");
    }
}

#[test]
fn other_formats_are_named_before_new_text_removes_them() {
    let get = loaded("", &["text/html", "text/plain", "image/png"], Some("body"));
    let mut rig = Rig::new(true, vec![row(1)], get);
    rig.edit();
    let expected = strings::text("popup.edit_formats").replace("{formats}", "text/html, image/png");
    assert!(rig.shows(&expected), "{:?}", rig.texts());
}

#[test]
fn other_format_hidden_marks_are_written_out_before_new_text_removes_them() {
    for sets in [true, false] {
        let get = loaded(
            "",
            &[
                "text/plain",
                "text/html",
                "application/x-\u{202e}hidden\u{200b}\u{2066}\u{feff}\u{fe0f}\u{e007f}",
            ],
            Some("body"),
        );
        let mut rig = Rig::new(sets, vec![row(1)], get);
        rig.edit();
        let expected = strings::text("popup.edit_formats").replace(
            "{formats}",
            "text/html, application/x-<U+202E>hidden<U+200B><U+2066><U+FEFF><U+FE0F><U+E007F>",
        );
        assert!(rig.shows(&expected), "sets={sets}: {:?}", rig.texts());
    }
}

#[test]
fn a_refused_save_stays_in_the_editor_with_the_draft() {
    for (code, message, sentence) in [
        (
            "conflict",
            "history.update: changed",
            strings::text("popup.edit_conflict"),
        ),
        (
            "not_found",
            "history.update: gone",
            strings::text("popup.edit_save_gone"),
        ),
        (
            "unknown_method",
            "unknown method",
            strings::text("popup.qr_daemon_old"),
        ),
        (
            "bad_params",
            "history.update: empty text",
            "history.update: empty text",
        ),
    ] {
        let mut rig = rig(true);
        rig.service.lock().expect("service").update_error =
            Some(IpcError::new(code, message.to_string()));
        rig.edit();
        rig.key(egui::Key::End, NONE);
        rig.type_text(" kept");
        rig.save();
        let texts = rig.texts();
        for expected in [sentence, "My title kept", "old text"] {
            assert!(texts.iter().any(|t| t == expected), "{code}: {texts:?}");
        }
        // The draft can be sent again.
        rig.save();
        assert_eq!(rig.calls("history.update").len(), 2, "{code}");
    }
}

#[test]
fn a_clip_that_is_gone_says_so() {
    let mut rig = Rig::new(true, vec![row(1)], json!({"clip": null}));
    rig.edit();
    assert!(rig.shows(strings::text("popup.edit_gone")));
    rig.click(strings::text("popup.edit_cancel"), PRIMARY);
    assert!(!rig.editing());
    assert!(rig.open_popup());
}

#[test]
fn escape_cancels_the_editor_and_keeps_the_popup() {
    for sets in [true, false] {
        let mut rig = rig(sets);
        rig.edit();
        rig.type_text("discarded");
        for repeat in [false, true, true] {
            rig.input.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat,
                modifiers: NONE,
            });
            rig.show();
        }
        assert!(!rig.editing(), "sets={sets}");
        assert!(rig.open_popup(), "a held Escape closes the editor only");
        assert_eq!(rig.calls("history.update"), Vec::<Value>::new());
        // The list takes the keys again.
        rig.key(egui::Key::Enter, NONE);
        thread::sleep(Duration::from_millis(170));
        rig.settle();
        assert_eq!(rig.calls("paste.execute").len(), 1, "sets={sets}");
    }
}

#[test]
fn row_keys_do_nothing_while_editing() {
    let mut rig = rig(true);
    rig.edit();
    rig.key(egui::Key::Num2, CTRL);
    rig.key(egui::Key::Enter, NONE);
    rig.key(egui::Key::Delete, NONE);
    thread::sleep(Duration::from_millis(170));
    assert!(rig.editing());
    assert_eq!(rig.calls("paste.execute"), Vec::<Value>::new());
    assert_eq!(rig.calls("history.delete"), Vec::<Value>::new());
}

#[test]
fn focus_loss_does_not_close_the_popup_while_editing() {
    let lose_focus = |rig: &mut Rig| {
        rig.focused = false;
        for _ in 0..10 {
            rig.show();
            thread::sleep(Duration::from_millis(60));
        }
    };
    // Without the editor the same passes close it.
    let mut control = rig(true);
    lose_focus(&mut control);
    assert!(!control.open_popup());

    let mut rig = rig(true);
    rig.edit();
    lose_focus(&mut rig);
    assert!(rig.open_popup());
    assert!(rig.editing());
}

#[test]
fn closing_the_popup_discards_the_editor() {
    let mut rig = rig(true);
    rig.edit();
    rig.events
        .send(UiEvent::ShowPopup(ShowPopupEvent {
            source: "hotkey".to_string(),
            toggle: true,
            ..ShowPopupEvent::default()
        }))
        .expect("app");
    rig.settle();
    assert!(!rig.open_popup());
    rig.open();
    assert!(!rig.editing());
    assert!(rig.shows("clip 1"));
}

#[test]
fn rows_and_the_permanent_name_use_the_title() {
    for sets in [true, false] {
        let mut titled = row(1);
        titled["title"] = json!("Named clip");
        let mut rig = Rig::new(sets, vec![titled], text_clip("Named clip", "clip 1"));
        let texts = rig.texts();
        assert!(
            texts.iter().any(|t| t == "Named clip"),
            "sets={sets}: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t == "clip 1"),
            "sets={sets}: {texts:?}"
        );
        // The content preview is the row's tooltip.
        rig.ctx
            .all_styles_mut(|style| style.interaction.tooltip_delay = 0.0);
        let pos = rig
            .settle()
            .iter()
            .find(|p| p.text == "Named clip")
            .expect("row")
            .rect
            .center();
        rig.input.push(egui::Event::PointerMoved(pos));
        rig.show();
        rig.time += 1.0;
        assert!(rig.shows("clip 1"), "sets={sets}: tooltip");

        rig.click("Named clip", SECONDARY);
        rig.click(strings::text("popup.make_permanent"), PRIMARY);
        rig.click(strings::text("popup.make_permanent_save"), PRIMARY);
        assert_eq!(
            rig.calls("permanent.from_clip")[0]["name"],
            "Named clip",
            "sets={sets}"
        );
    }
}

#[test]
fn the_keyboard_reaches_the_text_field_and_the_buttons() {
    let mut rig = rig(true);
    rig.edit();
    rig.type_text("new ");
    rig.key(egui::Key::Tab, NONE);
    rig.key(egui::Key::Tab, NONE);
    rig.key(egui::Key::Enter, NONE);
    let sent = rig.calls("history.update");
    assert_eq!(sent.len(), 1, "{:?}", rig.texts());
    assert!(sent[0].get("text").is_none(), "Tab is not typed: {sent:?}");
    assert!(!rig.editing());
}

#[test]
fn a_long_text_scrolls_and_leaves_the_buttons_in_view() {
    let long = "a line of the copied text\n".repeat(400);
    let get = loaded("", &["text/html", "text/plain"], Some(&long));
    let mut rig = Rig::new(true, vec![row(1)], get);
    rig.edit();
    let painted = rig.settle();
    let rect = |id: &str| {
        painted
            .iter()
            .find(|p| p.text == strings::text(id))
            .unwrap_or_else(|| panic!("{id} is painted"))
            .rect
    };
    let footer = rect("config.open_config");
    for button in ["popup.edit_save", "popup.edit_cancel"] {
        let button = rect(button);
        assert!(button.bottom() < footer.top(), "{button:?} {footer:?}");
        // The text field takes the free height.
        assert!(
            footer.top() - button.bottom() < 60.0,
            "{button:?} {footer:?}"
        );
    }
}
