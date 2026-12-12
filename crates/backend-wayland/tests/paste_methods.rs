#![cfg(unix)]

use clipmonger_backend_wayland::{
    fake_input::method_events,
    virtual_keyboard::{method_steps, Step},
};
use clipmonger_core::config::PasteChord;
use clipmonger_platform::paste_policy::resolve_paste_method;

#[test]
fn configured_app_selects_both_kwin_and_wlr_input_plans() {
    let rules = [PasteChord {
        app: "xterm".into(),
        chord: "shift+insert".into(),
    }];
    let method = resolve_paste_method(&rules, &["unknown", "XTerm.desktop"]);
    assert_eq!(
        method_events(method),
        [(42, 1), (110, 1), (110, 0), (42, 0)]
    );
    assert_eq!(
        method_steps(method),
        [
            Step::Key(42, 1),
            Step::Modifiers(1),
            Step::Key(110, 1),
            Step::Key(110, 0),
            Step::Key(42, 0),
            Step::Modifiers(0)
        ]
    );
    let rules = [PasteChord {
        app: "xterm".into(),
        chord: "none".into(),
    }];
    let method = resolve_paste_method(&rules, &["XTERM"]);
    assert_eq!(method_events(method), Vec::<(u32, u32)>::new());
    assert_eq!(method_steps(method), Vec::<Step>::new());
}
