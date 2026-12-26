//! The clip menu through the whole app, in both layouts.

use super::*;
use clipmonger_app_ui::plugin_panel::{line, Request as PluginRequest, LABEL_CHARS};
use clipmonger_core::text_transform::TextTransform;

pub(super) const PLUGIN_ENTRY: &str = "Word count: Count words";
pub(super) const MACRO: &str = "Upper it";

/// What the popup of a menu test holds.
#[derive(Clone, Copy)]
pub(super) struct Show {
    pub(super) sets: bool,
    pub(super) clips: u128,
    /// Extra permanent macros beside [`MACRO`].
    pub(super) macros: u128,
    pub(super) plugin: bool,
}

pub(super) fn both(clips: u128) -> [Show; 2] {
    [false, true].map(|sets| Show {
        sets,
        clips,
        macros: 0,
        plugin: true,
    })
}

fn compact_rows(commands: &[UiCmd], rig: &Rig, clips: u128) {
    answer_rows(commands, rig, &(1..=clips).collect::<Vec<_>>());
}

/// Answer the history request with these clips, newest first.
pub(super) fn answer_rows(commands: &[UiCmd], rig: &Rig, clips: &[u128]) {
    let tag = commands
        .iter()
        .find_map(|cmd| match cmd {
            UiCmd::CompactHistory(tag) => Some(tag),
            _ => None,
        })
        .expect("compact request");
    let rows: Vec<Value> = clips
        .iter()
        .map(|&n| {
            json!({"id": id(n), "pinned": false, "last_used_ms": 1,
                "preview": format!("History row {n}"), "preview_truncated": false,
                "kind": "text", "thumbnail_hash": null,
                "facts": {"source_app": "Firefox"}})
        })
        .collect();
    rig.push(UiEvent::CompactHistory(
        tag.clone(),
        Ok(
            json!({"owner": tag.params.owner, "generation": tag.params.generation,
            "rows": rows, "cursor": null, "done": true, "bytes_read": 0,
            "candidates": clips.len(), "unpinned_total": clips.len()}),
        ),
    ));
}

/// An open popup with `show.clips` history clips, a permanent group of one
/// paste clip and the macros, and perhaps a plugin with a clip entry.
pub(super) fn menu_rig(show: Show) -> Rig {
    let mut rig = Rig::with(Setup {
        sets: show.sets,
        ..Setup::new(true)
    });
    // A submenu's first frame asks egui to run it twice; the rig counts runs.
    rig.popup
        .ctx
        .options_mut(|options| options.max_passes = std::num::NonZeroUsize::MIN);
    let mut macro_clip = permanent_json(1002, "Work", MACRO);
    macro_clip["kind"] = json!("Macro");
    macro_clip["body"] = json!("[INDEX=i][TOCLIPBOARD=i][UPPERCASE]");
    let mut permanents = vec![permanent_json(1001, "Work", "Permanent row"), macro_clip];
    for n in 0..show.macros {
        let mut extra = permanent_json(1100 + n, "Work", &format!("Macro number {n}"));
        extra["kind"] = json!("Macro");
        extra["body"] = json!("[INDEX=i][TOCLIPBOARD=i][UPPERCASE]");
        permanents.push(extra);
    }
    rig.push(UiEvent::Permanents(json!({ "permanents": permanents })));
    rig.push(UiEvent::PermGroups(
        json!({"groups": [{"name": "Work", "system": false, "count": permanents.len()}]}),
    ));
    if show.plugin {
        rig.push(UiEvent::Plugin(
            PluginRequest::List { locale: None },
            Ok(json!({"enabled": true, "plugins": [{
                "id": "wc", "name": "Word count", "version": "1", "state": "running",
                "permissions": [],
                "items": [{"id": "count", "place": "clip", "label": "Count words"}]
            }]})),
        ));
    }
    rig.tick();
    rig.key(egui::Key::F5);
    rig.show();
    rig.input(key_event(egui::Key::F5, false, egui::Modifiers::NONE));
    let commands = rig.cmds();
    compact_rows(&commands, &rig, show.clips);
    rig.show();
    rig.show();
    let _ = rig.cmds();
    rig
}

fn click_button(rig: &mut Rig, position: egui::Pos2, button: egui::PointerButton) {
    rig.input(egui::Event::PointerMoved(position));
    rig.show();
    for pressed in [true, false] {
        rig.input(egui::Event::PointerButton {
            pos: position,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        rig.show();
    }
}

/// Answer the text lookup of an open menu, so that "Show QR code" and "Paste
/// as" are enabled.
pub(super) fn answer_text(rig: &mut Rig, commands: &[UiCmd]) {
    let Some((clip, tag)) = commands.iter().find_map(|cmd| match cmd {
        UiCmd::QrText(clip, tag) => Some((*clip, *tag)),
        _ => None,
    }) else {
        return;
    };
    rig.push(UiEvent::QrText(
        clip,
        tag,
        Ok(json!({"plain_text": "the whole text"})),
    ));
    rig.show();
}

pub(super) fn right_click(rig: &mut Rig, label: &str) -> Pass {
    let position = popup_widget(rig, label).rect.center();
    click_button(rig, position, egui::PointerButton::Secondary);
    rig.show();
    let commands = rig.cmds();
    answer_text(rig, &commands);
    rig.show()
}

/// Click the entry `label`, opening `submenu` first when there is one.
fn click_entry(rig: &mut Rig, submenu: Option<&str>, label: &str) {
    if let Some(submenu) = submenu {
        click_popup_widget(rig, submenu);
        rig.show();
        rig.show();
    }
    click_popup_widget(rig, label);
}

/// Every request a choice leads to, the hidden popup's included.
pub(super) fn requests_after(rig: &mut Rig) -> Vec<UiCmd> {
    rig.show();
    thread::sleep(Duration::from_millis(170));
    rig.tick();
    rig.tick();
    rig.cmds()
        .into_iter()
        .filter(|cmd| {
            matches!(
                cmd,
                UiCmd::PinClip(..)
                    | UiCmd::DeleteClip(..)
                    | UiCmd::EditLoad(..)
                    | UiCmd::ExecOnClip(..)
                    | UiCmd::ExecPermanent(..)
                    | UiCmd::PasteClipTo(..)
                    | UiCmd::PasteClipAs(..)
                    | UiCmd::PasteClipsTo(..)
                    | UiCmd::QueueStart(..)
                    | UiCmd::DeleteClips(..)
                    | UiCmd::Plugin(PluginRequest::Invoke { .. })
            )
        })
        .collect()
}

pub(super) fn entry_labels() -> Vec<String> {
    let text = |id| strings::text(id).to_string();
    vec![
        text("popup.pin"),
        text("popup.edit"),
        text("popup.make_permanent"),
        text("popup.run_macro"),
        text("popup.show_qr"),
        text("popup.paste_as"),
        text("popup.program_rules").replace("{program}", "Firefox"),
        text("popup.delete"),
        PLUGIN_ENTRY.to_string(),
    ]
}

pub(super) fn top_of(pass: &Pass, label: &str) -> f32 {
    pass.bounds
        .iter()
        .find(|(painted, ..)| painted == label)
        .unwrap_or_else(|| panic!("no {label:?} in {:?}", pass.texts))
        .1
        .top()
}

/// Pins today's menu: the order of its entries and what each one does.
#[test]
fn the_clip_menu_has_the_same_entries_and_effects_in_both_layouts() {
    for show in both(2) {
        let sets = show.sets;
        let mut rig = menu_rig(show);
        let menu = right_click(&mut rig, "History row 2");
        let tops: Vec<f32> = entry_labels()
            .iter()
            .map(|label| top_of(&menu, label))
            .collect();
        assert!(tops.windows(2).all(|pair| pair[0] < pair[1]), "{tops:?}");

        let chosen = |submenu: Option<&str>, label: &str| {
            let mut rig = menu_rig(show);
            right_click(&mut rig, "History row 2");
            let _ = rig.cmds();
            click_entry(&mut rig, submenu, label);
            let requests = requests_after(&mut rig);
            (rig, requests)
        };
        let (_, pin) = chosen(None, strings::text("popup.pin"));
        assert_eq!(pin, [UiCmd::PinClip(id(2), true)], "sets {sets}");
        let (_, edit) = chosen(None, strings::text("popup.edit"));
        assert!(
            matches!(edit[..], [UiCmd::EditLoad(clip, ..)] if clip == id(2)),
            "sets {sets}: {edit:?}"
        );
        let (mut form, sent) = chosen(None, strings::text("popup.make_permanent"));
        assert_eq!(sent, [], "sets {sets}");
        assert!(!form.show().painted("History row 1"), "sets {sets}");
        let (_, run) = chosen(Some(strings::text("popup.run_macro")), MACRO);
        assert!(
            matches!(run[..], [UiCmd::ExecOnClip(m, c, ..)] if m == id(1002) && c == id(2)),
            "sets {sets}: {run:?}"
        );
        let (mut qr, sent) = chosen(None, strings::text("popup.show_qr"));
        assert_eq!(sent, [], "sets {sets}");
        assert!(!qr.show().painted("History row 1"), "sets {sets}");
        let (_, upper) = chosen(
            Some(strings::text("popup.paste_as")),
            strings::text("popup.transform_upper"),
        );
        assert!(
            matches!(upper[..], [UiCmd::PasteClipAs(c, .., TextTransform::Upper)] if c == id(2)),
            "sets {sets}: {upper:?}"
        );
        let rules = strings::text("popup.program_rules").replace("{program}", "Firefox");
        let (rules, _) = chosen(None, &rules);
        assert!(rules.desired().settings_open, "sets {sets}");
        let (_, delete) = chosen(None, strings::text("popup.delete"));
        assert_eq!(delete, [UiCmd::DeleteClip(id(2))], "sets {sets}");
        let (_, plugin) = chosen(None, PLUGIN_ENTRY);
        assert!(
            matches!(&plugin[..], [UiCmd::Plugin(PluginRequest::Invoke { clip, .. })] if *clip == Some(id(2))),
            "sets {sets}: {plugin:?}"
        );
    }
}

/// Right-click `row` and open "Run macro".
fn macro_submenu(rig: &mut Rig, row: &str) -> Pass {
    right_click(rig, row);
    click_popup_widget(rig, strings::text("popup.run_macro"));
    rig.show();
    rig.show()
}

#[test]
fn a_macro_name_is_drawn_as_one_bounded_line_that_cannot_reorder_itself() {
    let reversed = "Tidy\u{202e}txt.exe\u{2069}\nand more";
    let endless = "W".repeat(200);
    for show in both(1) {
        let mut rig = menu_rig(show);
        let mut permanents = Vec::new();
        for (n, name) in [(1, reversed), (2, endless.as_str())] {
            let mut entry = permanent_json(1000 + n, "Work", name);
            entry["kind"] = json!("Macro");
            entry["body"] = json!("[INDEX=i][TOCLIPBOARD=i][UPPERCASE]");
            permanents.push(entry);
        }
        rig.push(UiEvent::Permanents(json!({ "permanents": permanents })));
        rig.tick();
        rig.show();
        let _ = rig.cmds();
        let menu = macro_submenu(&mut rig, "History row 1");
        let sets = show.sets;
        for name in [reversed, endless.as_str()] {
            let shown = line(name, LABEL_CHARS);
            let rect = menu
                .bounds
                .iter()
                .find(|(painted, ..)| *painted == shown)
                .unwrap_or_else(|| panic!("sets {sets}: no {shown:?} in {:?}", menu.texts))
                .1;
            assert!(rect.height() < 20.0, "sets {sets}: one line, not {rect:?}");
        }
        assert!(
            !menu.texts.iter().any(|text| text.contains('\u{202e}')),
            "sets {sets}: {:?}",
            menu.texts
        );
    }
}

/// A popup on a 1920x1080 monitor that is only as tall as its clips, with its
/// window following what the app asks for.
fn short_popup(show: Show, font_scale: f32) -> Rig {
    let mut rig = menu_rig(show);
    rig.push(config_reply(
        &json!({"ui": {"theme": {"mode": "light", "font_scale": font_scale}}}),
    ));
    // The text size must be in force before the window's scale is read.
    rig.tick();
    rig.show();
    rig.popup.follow = true;
    deliver(&mut rig, desktop(Some((-1700, 100))));
    for _ in 0..4 {
        rig.show();
    }
    rig
}

/// Fails unless every one of `labels` is drawn whole inside the window.
fn assert_inside(rig: &mut Rig, labels: &[String], context: &str) {
    let pass = rig.show();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, rig.popup.screen);
    for label in labels {
        let (_, rect, clip) = pass
            .bounds
            .iter()
            .find(|(painted, ..)| painted == label)
            .unwrap_or_else(|| panic!("{context}: no {label:?} in {:?}", pass.texts));
        assert!(
            screen.contains_rect(*rect) && clip.contains_rect(*rect),
            "{context}: {label:?} at {rect:?}, clip {clip:?}, window {screen:?}"
        );
    }
}

fn open_submenu(rig: &mut Rig, label: &str) {
    click_popup_widget(rig, strings::text(label));
    for _ in 0..3 {
        rig.show();
    }
}

fn transforms() -> Vec<String> {
    [
        "plain",
        "trim",
        "upper",
        "lower",
        "title",
        "sentence",
        "one_line",
        "no_blank_lines",
    ]
    .map(|name| strings::text(&format!("popup.transform_{name}")).to_string())
    .to_vec()
}

#[test]
fn a_short_popup_grows_until_every_clip_menu_and_submenu_is_inside_it() {
    for (clips, font_scale) in [(1, 1.0), (1, 1.5), (2, 1.5)] {
        for mut show in both(clips) {
            show.plugin = false;
            show.macros = 6;
            let context = format!("sets {} clips {clips} font {font_scale}", show.sets);
            let row = format!("History row {clips}");
            let mut labels = entry_labels();
            labels.pop();

            let mut rig = short_popup(show, font_scale);
            right_click(&mut rig, &row);
            rig.show();
            assert_inside(&mut rig, &labels, &context);
            open_submenu(&mut rig, "popup.paste_as");
            assert_inside(&mut rig, &transforms(), &context);

            let mut rig = short_popup(show, font_scale);
            right_click(&mut rig, &row);
            rig.show();
            open_submenu(&mut rig, "popup.run_macro");
            let mut macros = vec![MACRO.to_string()];
            macros.extend((0..6).map(|n| format!("Macro number {n}")));
            assert_inside(&mut rig, &macros, &context);
        }
    }
}

#[test]
fn a_menu_that_fits_does_not_resize_the_popup() {
    for mut show in both(2) {
        show.plugin = false;
        let mut rig = menu_rig(show);
        deliver(&mut rig, desktop(Some((-1700, 100))));
        rig.show();
        rig.show();
        let position = popup_widget(&mut rig, "History row 1").rect.center();
        click_button(&mut rig, position, egui::PointerButton::Secondary);
        assert_eq!(rig.show().sizes(), [], "sets {}", show.sets);
    }
}

#[test]
fn a_macro_list_taller_than_the_screen_scrolls() {
    for mut show in both(1) {
        show.plugin = false;
        show.macros = 70;
        let context = format!("sets {}", show.sets);
        let mut rig = short_popup(show, 1.0);
        right_click(&mut rig, "History row 1");
        rig.show();
        open_submenu(&mut rig, "popup.run_macro");
        // 90% of the monitor's height is the most the popup takes.
        assert!(
            rig.popup.screen.y <= 972.0,
            "{context}: {:?}",
            rig.popup.screen
        );
        assert_inside(&mut rig, &[MACRO.to_string()], &context);
        let over = popup_widget(&mut rig, MACRO).rect.center();
        rig.input(egui::Event::PointerMoved(over));
        rig.input(egui::Event::MouseWheel {
            source: egui::MouseWheelSource::Unknown,
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -5000.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        for _ in 0..30 {
            rig.show();
        }
        assert_inside(&mut rig, &["Macro number 69".to_string()], &context);
    }
}

#[test]
fn a_menu_opened_by_key_keeps_each_entry_on_one_line_at_large_text() {
    for mut show in both(1) {
        show.plugin = false;
        for scale in [1.1f32, 1.25, 1.3, 1.4, 1.5, 1.6, 1.75, 2.0] {
            let context = format!("sets {} scale {scale}", show.sets);
            let mut rig = short_popup(show, scale);
            for pressed in [true, false] {
                rig.input(key_event(egui::Key::F10, pressed, egui::Modifiers::SHIFT));
                rig.show();
            }
            // A width lost in each pass shows only after many of them.
            for _ in 0..40 {
                rig.show();
            }
            let pass = rig.show();
            let height = |label: &str| {
                pass.bounds
                    .iter()
                    .find(|(text, ..)| text == label)
                    .unwrap_or_else(|| panic!("{context}: no {label:?} in {:?}", pass.texts))
                    .1
                    .height()
            };
            let one_line = height(strings::text("popup.edit"));
            for label in entry_labels().iter().filter(|label| *label != PLUGIN_ENTRY) {
                assert!(height(label) < 1.5 * one_line, "{context}: {label:?} wraps");
            }
        }
    }
}
