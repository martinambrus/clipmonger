//! The clip and group menus by keyboard, in both layouts.

use super::clip_menu_cases::*;
use super::*;
use clipmonger_app_ui::plugin_panel::Request as PluginRequest;
use clipmonger_core::text_transform::TextTransform;
use egui::Key;

const NONE: egui::Modifiers = egui::Modifiers::NONE;
const SHIFT: egui::Modifiers = egui::Modifiers::SHIFT;
const CTRL: egui::Modifiers = egui::Modifiers {
    ctrl: true,
    command: true,
    ..egui::Modifiers::NONE
};

/// Press and release `key`, each in a pass of its own.
fn press_with(rig: &mut Rig, key: Key, modifiers: egui::Modifiers) {
    for pressed in [true, false] {
        rig.input(key_event(key, pressed, modifiers));
        rig.show();
    }
}

fn press(rig: &mut Rig, key: Key) {
    press_with(rig, key, NONE);
}

/// What a menu key leads to once it has its row in view and the text of the
/// clip is known.
fn settle(rig: &mut Rig) {
    rig.show();
    rig.show();
    let commands = rig.cmds();
    answer_text(rig, &commands);
    rig.show();
}

fn open_by_key(rig: &mut Rig) {
    press_with(rig, Key::F10, SHIFT);
    settle(rig);
}

/// The text of the widget that has the focus.
fn focused(rig: &mut Rig) -> Option<String> {
    let pass = rig.show();
    let id = rig.popup.ctx.memory(egui::Memory::focused)?;
    let rect = rig.popup.ctx.read_response(id)?.rect;
    pass.bounds
        .iter()
        .rev()
        .find(|(text, at, _)| text.chars().count() > 1 && rect.contains(at.center()))
        .map(|(text, ..)| text.clone())
}

fn on(rig: &mut Rig, label: &str, context: &str) {
    assert_eq!(focused(rig).as_deref(), Some(label), "{context}");
}

fn t(id: &'static str) -> &'static str {
    strings::text(id)
}

/// The search field's hint, which is what the focused field shows.
fn search() -> &'static str {
    t("popup.search_hint")
}

fn menu_is_open(rig: &mut Rig) -> bool {
    let pass = rig.show();
    pass.painted(t("popup.delete"))
        || pass.painted(t("popup.paste_together"))
        || pass.painted(t("popup.export_group"))
}

/// Move down until the focus is on `label`.
fn down_to(rig: &mut Rig, label: &str) {
    for _ in 0..30 {
        if focused(rig).as_deref() == Some(label) {
            return;
        }
        press(rig, Key::ArrowDown);
    }
    panic!("never reached {label:?}");
}

/// A menu opened by Shift+F10 at the second history row.
fn at_second_row(show: Show) -> Rig {
    let mut rig = menu_rig(show);
    on(
        &mut rig,
        search(),
        "the search field has the focus at the start",
    );
    press(&mut rig, Key::ArrowDown);
    open_by_key(&mut rig);
    rig
}

#[test]
fn shift_f10_opens_the_menu_of_the_selected_row_on_its_first_entry() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = at_second_row(show);
        assert!(menu_is_open(&mut rig), "{context}");
        on(&mut rig, t("popup.pin"), &context);
        press(&mut rig, Key::Enter);
        assert_eq!(
            requests_after(&mut rig),
            [UiCmd::PinClip(id(2), true)],
            "{context}"
        );
        assert!(!menu_is_open(&mut rig), "{context}");
        assert!(rig.is_open(), "{context}");
        assert_eq!(rig.app.vm().query, "", "{context}");
        on(&mut rig, search(), &context);
    }
}

#[test]
fn the_menu_key_opens_the_menu_too() {
    for show in both(1) {
        let mut rig = menu_rig(show);
        press(&mut rig, Key::Menu);
        settle(&mut rig);
        on(&mut rig, t("popup.pin"), &format!("sets {}", show.sets));
    }
}

#[test]
fn up_and_down_go_round_the_entries_that_can_be_chosen() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = at_second_row(show);
        let rules = t("popup.program_rules").replace("{program}", "Firefox");
        for label in [
            t("popup.edit"),
            t("popup.make_permanent"),
            t("popup.run_macro"),
            t("popup.show_qr"),
            t("popup.paste_as"),
            &rules,
            t("popup.delete"),
            PLUGIN_ENTRY,
            t("popup.pin"),
        ] {
            press(&mut rig, Key::ArrowDown);
            on(&mut rig, label, &context);
        }
        press(&mut rig, Key::ArrowUp);
        on(&mut rig, PLUGIN_ENTRY, &context);

        // The text is not known yet: the two entries that need it are passed.
        let mut rig = menu_rig(show);
        press_with(&mut rig, Key::F10, SHIFT);
        rig.show();
        rig.show();
        down_to(&mut rig, t("popup.run_macro"));
        press(&mut rig, Key::ArrowDown);
        on(&mut rig, &rules, &context);
    }
}

#[test]
fn enter_chooses_the_entry_the_keys_are_on() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let chosen = |label: &str, inside: &[Key]| {
            let mut rig = at_second_row(show);
            down_to(&mut rig, label);
            for key in inside {
                press(&mut rig, *key);
            }
            press(&mut rig, Key::Enter);
            let requests = requests_after(&mut rig);
            assert_eq!(rig.app.vm().query, "", "{context} {label}");
            assert!(!menu_is_open(&mut rig), "{context} {label}");
            (rig, requests)
        };

        let (_, edit) = chosen(t("popup.edit"), &[]);
        assert!(
            matches!(edit[..], [UiCmd::EditLoad(clip, ..)] if clip == id(2)),
            "{context}: {edit:?}"
        );
        let (mut form, sent) = chosen(t("popup.make_permanent"), &[]);
        assert_eq!(sent, [], "{context}");
        // The form's own name field has the focus, with the clip's preview.
        on(&mut form, "History row 2", &context);
        let (_, run) = chosen(t("popup.run_macro"), &[Key::ArrowRight]);
        assert!(
            matches!(run[..], [UiCmd::ExecOnClip(m, c, ..)] if m == id(1002) && c == id(2)),
            "{context}: {run:?}"
        );
        let (mut qr, sent) = chosen(t("popup.show_qr"), &[]);
        assert_eq!(sent, [], "{context}");
        assert!(!qr.show().painted("History row 1"), "{context}");
        let (_, upper) = chosen(
            t("popup.paste_as"),
            &[Key::ArrowRight, Key::ArrowDown, Key::ArrowDown],
        );
        assert!(
            matches!(upper[..], [UiCmd::PasteClipAs(c, .., TextTransform::Upper)] if c == id(2)),
            "{context}: {upper:?}"
        );
        let rules = t("popup.program_rules").replace("{program}", "Firefox");
        let (rules, sent) = chosen(&rules, &[]);
        assert_eq!(sent, [], "{context}");
        assert!(rules.desired().settings_open, "{context}");
        let (mut delete, sent) = chosen(t("popup.delete"), &[]);
        assert_eq!(sent, [UiCmd::DeleteClip(id(2))], "{context}");
        on(&mut delete, search(), &context);
        let (_, plugin) = chosen(PLUGIN_ENTRY, &[]);
        assert!(
            matches!(&plugin[..], [UiCmd::Plugin(PluginRequest::Invoke { clip, .. })] if *clip == Some(id(2))),
            "{context}: {plugin:?}"
        );
    }
}

#[test]
fn a_submenu_opens_to_the_right_and_each_escape_closes_one_level() {
    for show in both(1) {
        for (submenu, first) in [
            ("popup.run_macro", MACRO),
            ("popup.paste_as", t("popup.transform_plain")),
        ] {
            let context = format!("sets {} {submenu}", show.sets);
            let mut rig = menu_rig(show);
            open_by_key(&mut rig);
            down_to(&mut rig, t(submenu));
            press(&mut rig, Key::ArrowRight);
            on(&mut rig, first, &context);
            press(&mut rig, Key::ArrowLeft);
            on(&mut rig, t(submenu), &context);
            assert!(!rig.show().painted(first), "{context}");

            // Enter opens a submenu as Right does.
            press(&mut rig, Key::Enter);
            on(&mut rig, first, &context);
            press(&mut rig, Key::Escape);
            on(&mut rig, t(submenu), &context);
            assert!(menu_is_open(&mut rig), "{context}");

            press(&mut rig, Key::Escape);
            assert!(!menu_is_open(&mut rig), "{context}");
            assert!(rig.is_open(), "{context}");
            on(&mut rig, search(), &context);
            assert_eq!(requests_after(&mut rig), [], "{context}");
            press(&mut rig, Key::Escape);
            assert!(!rig.is_open(), "{context}");
        }
    }
}

/// One held key: the first pass presses it, the later ones repeat it, as
/// egui tells by the missing release.
fn hold(rig: &mut Rig, key: Key) {
    for _ in 0..4 {
        rig.input(key_event(key, true, NONE));
        rig.show();
    }
}

#[test]
fn a_held_escape_closes_the_menu_and_not_the_popup() {
    for show in both(1) {
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        hold(&mut rig, Key::Escape);
        assert!(!menu_is_open(&mut rig), "sets {}", show.sets);
        assert!(rig.is_open(), "sets {}", show.sets);
    }
}

#[test]
fn the_enter_that_chooses_pastes_nothing_even_when_it_is_held() {
    for show in both(1) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        hold(&mut rig, Key::Enter);
        assert_eq!(
            requests_after(&mut rig),
            [UiCmd::PinClip(id(1), true)],
            "{context}"
        );
        assert!(rig.is_open(), "{context}");

        // A fresh press is the list's again.
        rig.input(key_event(Key::Enter, false, NONE));
        rig.show();
        press(&mut rig, Key::Enter);
        assert!(!rig.is_open(), "{context}");
    }
}

/// Keys that would type, delete, paste, pin, mark or leave.
fn list_keys(rig: &mut Rig) {
    rig.input(egui::Event::Text("x".into()));
    press(rig, Key::X);
    rig.input(egui::Event::Paste("pasted".into()));
    rig.show();
    press(rig, Key::Delete);
    press(rig, Key::Backspace);
    press_with(rig, Key::P, CTRL);
    press_with(rig, Key::Num1, CTRL);
    press_with(rig, Key::E, CTRL);
    press_with(rig, Key::Enter, CTRL);
    press_with(rig, Key::Enter, SHIFT);
    press(rig, Key::F5);
}

#[test]
fn no_key_reaches_the_search_field_or_the_list_while_a_menu_is_open() {
    for mut show in both(2) {
        show.plugin = false;
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        list_keys(&mut rig);
        press(&mut rig, Key::Tab);
        press_with(&mut rig, Key::Tab, SHIFT);
        press(&mut rig, Key::Space);
        assert_eq!(rig.app.vm().query, "", "{context}");
        assert_eq!(rig.cmds(), [], "{context}");
        assert!(rig.is_open(), "{context}");
        on(&mut rig, t("popup.pin"), &context);

        // The same keys do reach the list without a menu.
        press(&mut rig, Key::Escape);
        let mut rig = menu_rig(show);
        press(&mut rig, Key::Delete);
        press_with(&mut rig, Key::P, CTRL);
        let sent = requests_after(&mut rig);
        assert!(
            sent.contains(&UiCmd::DeleteClip(id(1))) && sent.contains(&UiCmd::PinClip(id(1), true)),
            "{context}: {sent:?}"
        );
        rig.input(egui::Event::Text("x".into()));
        rig.show();
        assert_eq!(rig.app.vm().query, "x", "{context}");
    }
}

#[test]
fn a_menu_opened_by_the_mouse_has_no_entry_until_an_arrow() {
    for show in both(1) {
        for (key, label) in [
            (Key::ArrowDown, t("popup.pin")),
            (Key::ArrowUp, PLUGIN_ENTRY),
        ] {
            let context = format!("sets {} {key:?}", show.sets);
            let mut rig = menu_rig(show);
            right_click(&mut rig, "History row 1");
            assert_eq!(focused(&mut rig), None, "{context}");
            list_keys(&mut rig);
            press(&mut rig, Key::Tab);
            assert_eq!(focused(&mut rig), None, "{context}");
            press(&mut rig, Key::Enter);
            assert_eq!(rig.cmds(), [], "{context}: Enter has nothing to choose");
            assert_eq!(rig.app.vm().query, "", "{context}");
            press(&mut rig, key);
            on(&mut rig, label, &context);
            press(&mut rig, Key::Escape);
            assert!(!menu_is_open(&mut rig), "{context}");
            assert!(rig.is_open(), "{context}");
        }
    }
}

#[test]
fn with_several_clips_marked_the_menu_key_opens_their_menu() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        press_with(&mut rig, Key::Space, CTRL);
        press(&mut rig, Key::ArrowDown);
        press_with(&mut rig, Key::Space, CTRL);
        open_by_key(&mut rig);
        on(&mut rig, t("popup.paste_together"), &context);
        press(&mut rig, Key::Enter);
        let sent = requests_after(&mut rig);
        assert!(
            matches!(&sent[..], [UiCmd::PasteClipsTo(ids, ..)] if *ids == [id(1), id(2)]),
            "{context}: {sent:?}"
        );
    }
}

/// An open `sets` popup with the group header "Work" selected.
fn on_group_header() -> Rig {
    let mut rig = menu_rig(both(1)[1]);
    press(&mut rig, Key::End);
    rig
}

#[test]
fn the_menu_key_on_a_group_header_opens_the_group_menu() {
    let mut rig = on_group_header();
    open_by_key(&mut rig);
    on(&mut rig, t("popup.export_group"), "group menu");
    press(&mut rig, Key::Enter);
    assert!(rig.desired().settings_open, "the export opens in Settings");
    assert_eq!(rig.app.vm().query, "");
}

#[test]
fn a_line_without_a_menu_ignores_the_menu_key() {
    let nothing = |rig: &mut Rig, context: &str| {
        open_by_key(rig);
        assert!(!menu_is_open(rig), "{context}");
        assert_eq!(requests_after(rig), [], "{context}");
    };
    // A set header.
    let mut rig = menu_rig(both(1)[1]);
    press(&mut rig, Key::Home);
    nothing(&mut rig, "set header");
    // A permanent clip in its open group.
    let mut rig = on_group_header();
    press(&mut rig, Key::Enter);
    press(&mut rig, Key::End);
    nothing(&mut rig, "permanent clip");
    // The permanent tab of the tabs layout.
    let mut rig = menu_rig(both(1)[0]);
    press_with(&mut rig, Key::Num1, egui::Modifiers::ALT);
    rig.show();
    assert!(rig.show().painted("Permanent row"));
    nothing(&mut rig, "permanent tab");
}

fn keys(map: &Value) -> UiEvent {
    config_reply(&json!({"popup": {"keys": map}}))
}

#[test]
fn an_older_key_map_keeps_shift_f10_and_a_new_key_replaces_both() {
    for show in both(1) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        rig.push(keys(&json!({"pin": "shift+f10"})));
        rig.tick();
        rig.show();
        let _ = rig.cmds();
        press_with(&mut rig, Key::F10, SHIFT);
        rig.show();
        assert!(!menu_is_open(&mut rig), "{context}");
        assert_eq!(
            requests_after(&mut rig),
            [UiCmd::PinClip(id(1), true)],
            "{context}"
        );
        press(&mut rig, Key::Menu);
        settle(&mut rig);
        assert!(menu_is_open(&mut rig), "{context}");

        let mut rig = menu_rig(show);
        rig.push(keys(&json!({"menu": "ctrl+m"})));
        rig.tick();
        rig.show();
        press_with(&mut rig, Key::F10, SHIFT);
        press(&mut rig, Key::Menu);
        rig.show();
        assert!(!menu_is_open(&mut rig), "{context}");
        press_with(&mut rig, Key::M, CTRL);
        settle(&mut rig);
        on(&mut rig, t("popup.pin"), &context);
    }
}

#[test]
fn the_menu_stays_with_its_clip_and_goes_when_the_clip_does() {
    for show in both(3) {
        let context = format!("sets {}", show.sets);
        let mut rig = at_second_row(show);
        down_to(&mut rig, t("popup.delete"));
        // The row above goes: the menu's clip moves up.
        rig.push(UiEvent::Deleted(id(1)));
        rig.show();
        rig.show();
        on(&mut rig, t("popup.delete"), &context);
        press(&mut rig, Key::Enter);
        assert_eq!(
            requests_after(&mut rig),
            [UiCmd::DeleteClip(id(2))],
            "{context}"
        );

        let mut rig = at_second_row(show);
        rig.push(UiEvent::Deleted(id(2)));
        rig.show();
        rig.show();
        assert!(!menu_is_open(&mut rig), "{context}");
        on(&mut rig, search(), &context);
        press(&mut rig, Key::Enter);
        assert!(!rig.is_open(), "{context}: the keys are the list's again");
    }
}

#[test]
fn closing_the_popup_closes_the_menu_for_good() {
    for show in both(1) {
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        rig.push(toggle());
        rig.tick();
        assert!(!rig.is_open(), "sets {}", show.sets);
        rig.push(request());
        rig.tick();
        rig.show();
        assert!(!menu_is_open(&mut rig), "sets {}", show.sets);
    }
}

#[test]
fn an_open_menu_disarms_the_release_of_the_hotkey() {
    for show in both(2) {
        for menu in [false, true] {
            let context = format!("sets {} menu {menu}", show.sets);
            let mut rig = menu_rig(show);
            rig.push(config_reply(&json!({"popup": {"hotkey": "ctrl+alt+h"}})));
            rig.tick();
            rig.popup.info.focused = Some(true);
            rig.show();
            rig.push(hotkey(5, 6));
            rig.show();
            rig.input(egui::Event::ModifiersChanged(CTRL));
            rig.show();
            let _ = rig.cmds();
            if menu {
                right_click(&mut rig, "History row 1");
            }
            rig.input(egui::Event::ModifiersChanged(NONE));
            rig.show();
            assert_eq!(rig.is_open(), menu, "{context}");
        }
    }
}

#[test]
fn an_open_menu_drops_a_click_that_still_waits() {
    for show in both(1) {
        for menu in [false, true] {
            let context = format!("sets {} menu {menu}", show.sets);
            let mut rig = menu_rig(show);
            rig.push(config_reply(&json!({"popup": {"double_click": "pin"}})));
            rig.tick();
            rig.show();
            click_popup_widget(&mut rig, "History row 1");
            if menu {
                press_with(&mut rig, Key::F10, SHIFT);
            }
            for _ in 0..40 {
                rig.show();
            }
            assert_eq!(rig.is_open(), menu, "{context}");
        }
    }
}

#[test]
fn a_newer_copy_leaves_the_menu_with_its_clip() {
    for show in both(3) {
        let context = format!("sets {}", show.sets);
        let mut rig = at_second_row(show);
        down_to(&mut rig, t("popup.delete"));
        rig.push(UiEvent::HistoryChanged);
        rig.show();
        let commands = rig.cmds();
        answer_rows(&commands, &rig, &[9, 1, 2, 3]);
        for _ in 0..4 {
            rig.show();
        }
        let _ = rig.cmds();
        assert!(rig.show().painted("History row 9"), "{context}");
        on(&mut rig, t("popup.delete"), &context);
        press(&mut rig, Key::Enter);
        assert_eq!(
            requests_after(&mut rig),
            [UiCmd::DeleteClip(id(2))],
            "{context}"
        );
    }
}

#[test]
fn a_held_enter_does_not_answer_the_question_it_opened() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        press_with(&mut rig, Key::Space, CTRL);
        press(&mut rig, Key::ArrowDown);
        press_with(&mut rig, Key::Space, CTRL);
        open_by_key(&mut rig);
        down_to(&mut rig, t("popup.delete_selected"));
        hold(&mut rig, Key::Enter);
        on(&mut rig, t("popup.delete_selected_cancel"), &context);
        assert_eq!(requests_after(&mut rig), [], "{context}");
    }
}

#[test]
fn the_menu_key_brings_a_row_scrolled_away_back_into_view() {
    for show in both(14) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        let over = popup_widget(&mut rig, "History row 3").rect.center();
        rig.input(egui::Event::PointerMoved(over));
        rig.input(egui::Event::MouseWheel {
            source: egui::MouseWheelSource::Unknown,
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -200.0),
            phase: egui::TouchPhase::Move,
            modifiers: NONE,
        });
        for _ in 0..30 {
            rig.show();
        }
        rig.input(egui::Event::PointerGone);
        let shown = |pass: &Pass| {
            pass.bounds
                .iter()
                .any(|(text, at, clip)| text == "History row 1" && clip.contains_rect(*at))
        };
        assert!(!shown(&rig.show()), "{context}: scrolled away");
        press_with(&mut rig, Key::F10, SHIFT);
        for _ in 0..4 {
            rig.show();
        }
        assert!(shown(&rig.show()), "{context}");
        on(&mut rig, t("popup.pin"), &context);
    }
}

#[test]
fn the_keys_scroll_a_menu_the_window_cannot_hold() {
    for mut show in both(1) {
        show.macros = 30;
        show.plugin = false;
        let context = format!("sets {}", show.sets);
        let inside = |rig: &mut Rig, label: &str| {
            let pass = rig.show();
            assert!(
                pass.bounds
                    .iter()
                    .any(|(text, at, clip)| text == label && clip.contains_rect(*at)),
                "{context}: {label} is out of view"
            );
        };
        // The window stays at 480x360: nothing makes room for the menu.
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        press(&mut rig, Key::ArrowUp);
        rig.show();
        on(&mut rig, t("popup.delete"), &context);
        inside(&mut rig, t("popup.delete"));
        down_to(&mut rig, t("popup.run_macro"));
        press(&mut rig, Key::ArrowRight);
        on(&mut rig, MACRO, &context);
        press(&mut rig, Key::ArrowUp);
        rig.show();
        on(&mut rig, "Macro number 29", &context);
        inside(&mut rig, "Macro number 29");
    }
}

#[test]
fn a_group_tab_menu_opened_by_the_mouse_is_chosen_by_keys() {
    let mut rig = menu_rig(both(1)[0]);
    right_click(&mut rig, "Work");
    press(&mut rig, Key::ArrowDown);
    on(&mut rig, t("popup.export_group"), "tab menu");
    press(&mut rig, Key::Enter);
    assert!(rig.desired().settings_open);
    assert_eq!(rig.app.vm().query, "");
}

/// All of `keys`, pressed and released, in one pass.
fn in_one_pass(rig: &mut Rig, keys: &[Key]) {
    for &key in keys {
        for pressed in [true, false] {
            rig.input(key_event(key, pressed, NONE));
        }
    }
    rig.show();
}

/// The passes in which keys of one pass take their turns.
fn passes(rig: &mut Rig) {
    for _ in 0..8 {
        rig.show();
    }
}

#[test]
fn keys_of_one_pass_never_act_on_the_entry_before() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        down_to(&mut rig, t("popup.delete"));
        let _ = rig.cmds();
        in_one_pass(&mut rig, &[Key::ArrowUp, Key::ArrowUp, Key::ArrowRight]);
        passes(&mut rig);
        assert!(
            rig.show().painted(t("popup.transform_plain")),
            "{context}: Paste as is open"
        );
        assert_eq!(requests_after(&mut rig), [], "{context}");
        assert!(rig.is_open(), "{context}");
    }
}

#[test]
fn a_submenu_opens_when_its_key_shares_a_pass_with_the_arrow() {
    for show in both(2) {
        for (from, first) in [
            ("popup.show_qr", t("popup.transform_plain")),
            ("popup.make_permanent", MACRO),
        ] {
            for second in [Key::ArrowRight, Key::Enter] {
                let context = format!("sets {} {from} {second:?}", show.sets);
                let mut rig = menu_rig(show);
                open_by_key(&mut rig);
                down_to(&mut rig, t(from));
                let _ = rig.cmds();
                in_one_pass(&mut rig, &[Key::ArrowDown, second]);
                passes(&mut rig);
                on(&mut rig, first, &context);
                assert_eq!(requests_after(&mut rig), [], "{context}");
                assert!(rig.is_open(), "{context}");
            }
        }
    }
}

#[test]
fn arrows_and_right_of_one_pass_paste_nothing_in_a_mouse_menu() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        right_click(&mut rig, "History row 1");
        let _ = rig.cmds();
        in_one_pass(
            &mut rig,
            &[
                Key::ArrowDown,
                Key::ArrowDown,
                Key::ArrowDown,
                Key::ArrowDown,
                Key::ArrowRight,
            ],
        );
        passes(&mut rig);
        on(&mut rig, MACRO, &context);
        assert_eq!(requests_after(&mut rig), [], "{context}");
        assert!(rig.is_open(), "{context}");
    }
}

#[test]
fn down_down_enter_of_one_pass_choose_the_third_entry() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        let _ = rig.cmds();
        in_one_pass(&mut rig, &[Key::ArrowDown, Key::ArrowDown, Key::Enter]);
        passes(&mut rig);
        // "Make permanent…": its form, with the clip's preview.
        assert!(!menu_is_open(&mut rig), "{context}");
        on(&mut rig, "History row 1", &context);
        assert_eq!(requests_after(&mut rig), [], "{context}");
    }
}

#[test]
fn keys_waiting_for_a_row_that_is_gone_do_not_keep_the_menu_open() {
    for show in both(3) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        down_to(&mut rig, t("popup.paste_as"));
        let _ = rig.cmds();
        // The reload is never answered, so the menu's row is not drawn.
        rig.push(UiEvent::HistoryChanged);
        rig.show();
        in_one_pass(&mut rig, &[Key::ArrowRight, Key::Enter, Key::Escape]);
        for _ in 0..90 {
            rig.show();
        }
        assert_eq!(requests_after(&mut rig), [], "{context}");
        assert!(rig.is_open(), "{context}");
        // The list has the keys again, so this Escape closes the popup.
        press(&mut rig, Key::Escape);
        assert!(!rig.is_open(), "{context}");
    }
}

#[test]
fn escape_closes_the_menu_with_the_pointer_resting_on_a_submenu_button() {
    for show in both(1) {
        for by_mouse in [true, false] {
            for submenu in ["popup.paste_as", "popup.run_macro"] {
                let context = format!("sets {} mouse {by_mouse} {submenu}", show.sets);
                let mut rig = menu_rig(show);
                if by_mouse {
                    right_click(&mut rig, "History row 1");
                } else {
                    open_by_key(&mut rig);
                }
                let at = popup_widget(&mut rig, t(submenu)).rect.center();
                rig.input(egui::Event::PointerMoved(at));
                passes(&mut rig);
                press(&mut rig, Key::Escape);
                assert!(!menu_is_open(&mut rig), "{context}");
                assert!(rig.is_open(), "{context}");
            }
        }
    }
}

#[test]
fn the_marked_menu_from_an_unmarked_row_knows_the_queue_key() {
    for show in both(3) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        rig.push(config_reply(&json!({
            "paste": {"queue_hotkey": "ctrl+alt+v"},
            "popup": {"queue_hotkey": "ctrl+alt+v"},
        })));
        rig.tick();
        rig.show();
        press_with(&mut rig, Key::Space, CTRL);
        press(&mut rig, Key::ArrowDown);
        press_with(&mut rig, Key::Space, CTRL);
        press(&mut rig, Key::ArrowDown);
        open_by_key(&mut rig);
        let pass = rig.show();
        assert!(pass.painted(t("popup.paste_queue")), "{context}");
        assert!(!pass.painted(t("popup.paste_queue_unset")), "{context}");
    }
}

#[test]
fn text_in_the_pass_of_the_menu_key_stays_out_of_the_search_field() {
    for show in both(2) {
        for typed in [
            egui::Event::Text("x".into()),
            egui::Event::Paste("x".into()),
        ] {
            let context = format!("sets {} {typed:?}", show.sets);
            let mut rig = menu_rig(show);
            rig.input(key_event(Key::F10, true, SHIFT));
            rig.input(typed);
            rig.show();
            settle(&mut rig);
            assert_eq!(rig.app.vm().query, "", "{context}");
            assert!(menu_is_open(&mut rig), "{context}");
        }
    }
    // A line without a menu takes the text as ever.
    let mut rig = menu_rig(both(1)[1]);
    press(&mut rig, Key::Home);
    rig.input(key_event(Key::F10, true, SHIFT));
    rig.input(egui::Event::Text("x".into()));
    rig.show();
    assert_eq!(rig.app.vm().query, "x");
}

/// The passes, of three after the menu has settled, that asked to be followed
/// by another at once.
fn immediate_repaints(rig: &mut Rig) -> usize {
    for _ in 0..30 {
        rig.show();
    }
    let _ = rig.requests();
    for _ in 0..3 {
        rig.show();
    }
    rig.requests()
        .iter()
        .filter(|request| request.delay.is_zero())
        .count()
}

#[test]
fn a_settled_open_menu_asks_for_no_repaint() {
    for show in both(1) {
        for by_mouse in [true, false] {
            let context = format!("sets {} mouse {by_mouse}", show.sets);
            let mut rig = menu_rig(show);
            if by_mouse {
                right_click(&mut rig, "History row 1");
            } else {
                open_by_key(&mut rig);
            }
            assert_eq!(immediate_repaints(&mut rig), 0, "{context}");
            assert!(menu_is_open(&mut rig), "{context}");

            // Nor after a key, with its submenu open.
            press(&mut rig, Key::ArrowUp);
            press(&mut rig, Key::ArrowUp);
            press(&mut rig, Key::ArrowUp);
            press(&mut rig, Key::ArrowRight);
            assert_eq!(immediate_repaints(&mut rig), 0, "{context} submenu");
        }
    }
}

/// Show the popup only while the last pass asked for another, as the event
/// loop does when nothing else wakes it.
fn run_while_asked(rig: &mut Rig) {
    for _ in 0..40 {
        rig.show();
        if !rig.requests().iter().any(|request| request.delay.is_zero()) {
            return;
        }
    }
    panic!("the popup never stops asking to be redrawn");
}

#[test]
fn keys_of_one_pass_get_their_turns_without_other_events() {
    for show in both(2) {
        let context = format!("sets {}", show.sets);
        let mut rig = menu_rig(show);
        open_by_key(&mut rig);
        down_to(&mut rig, t("popup.show_qr"));
        for _ in 0..30 {
            rig.show();
        }
        let _ = rig.requests();
        for key in [Key::ArrowDown, Key::ArrowRight, Key::ArrowDown] {
            for pressed in [true, false] {
                rig.input(key_event(key, pressed, NONE));
            }
        }
        run_while_asked(&mut rig);
        on(&mut rig, t("popup.transform_trim"), &context);
    }
}

#[test]
fn keys_after_the_menu_key_in_its_pass_do_nothing_to_the_list() {
    for show in both(2) {
        for after in [Key::Backspace, Key::Enter, Key::Delete] {
            let context = format!("sets {} {after:?}", show.sets);
            let mut rig = menu_rig(show);
            rig.input(egui::Event::Text("Hist".into()));
            rig.show();
            let commands = rig.cmds();
            if commands
                .iter()
                .any(|cmd| matches!(cmd, UiCmd::CompactHistory(_)))
            {
                answer_rows(&commands, &rig, &[1, 2]);
            }
            rig.show();
            rig.show();
            let _ = rig.cmds();
            assert_eq!(rig.app.vm().query, "Hist", "{context}");
            rig.input(key_event(Key::F10, true, SHIFT));
            rig.input(key_event(after, true, NONE));
            rig.input(key_event(after, false, NONE));
            rig.show();
            settle(&mut rig);
            assert_eq!(rig.app.vm().query, "Hist", "{context}");
            assert_eq!(requests_after(&mut rig), [], "{context}");
            assert!(rig.is_open(), "{context}");
            assert!(menu_is_open(&mut rig), "{context}");
        }
    }
}
