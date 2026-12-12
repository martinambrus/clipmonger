use clipmonger_backend_windows::{
    paste::{delivery_route, method_events, DeliveryRoute},
    WinPaste,
};
use clipmonger_core::config::PasteChord;
use clipmonger_platform::paste_policy::{resolve_paste_method, PasteMethod};
use clipmonger_platform::traits::PasteEngine;
use clipmonger_platform::types::PasteStrategy;

#[test]
fn configured_program_controls_native_input_and_typing_preference() {
    for (chord, expected) in [
        (
            "shift+insert",
            vec![(0x10, 0), (0x2d, 1), (0x2d, 3), (0x10, 2)],
        ),
        ("none", vec![]),
    ] {
        let rules = [PasteChord {
            app: "Viewer".into(),
            chord: chord.into(),
        }];
        let method = resolve_paste_method(&rules, &["viewer.exe"]);
        assert_eq!(method_events(method), expected);
    }
    let rules = [PasteChord {
        app: "console".into(),
        chord: "type".into(),
    }];
    let method = resolve_paste_method(&rules, &["CONSOLE.EXE"]);
    assert_eq!(method, PasteMethod::Type);
    assert_eq!(
        WinPaste::new(10).with_method(method).strategy(),
        PasteStrategy::UnicodeInject
    );
    assert_eq!(delivery_route(false, Some(10), 10), DeliveryRoute::Inject);
    assert_eq!(
        delivery_route(false, Some(11), 10),
        DeliveryRoute::Clipboard
    );
    assert_eq!(
        WinPaste::new(10).with_method(PasteMethod::CtrlV).strategy(),
        PasteStrategy::ClipboardRestore
    );
}
