use clipmonger_backend_windows::{
    paste::{chord_plan, ChordPlan, DeliveryRoute},
    WinPaste,
};
use clipmonger_platform::paste_policy::PasteMethod;

#[test]
fn each_method_selects_its_injector_and_delivery_route() {
    for (method, plan, short, long) in [
        (
            PasteMethod::CtrlV,
            ChordPlan::Enigo { shift: false },
            DeliveryRoute::Clipboard,
            DeliveryRoute::Clipboard,
        ),
        (
            PasteMethod::CtrlShiftV,
            ChordPlan::Enigo { shift: true },
            DeliveryRoute::Clipboard,
            DeliveryRoute::Clipboard,
        ),
        (
            PasteMethod::ShiftInsert,
            ChordPlan::SendInput(vec![(0x10, 0), (0x2d, 1), (0x2d, 3), (0x10, 2)]),
            DeliveryRoute::Clipboard,
            DeliveryRoute::Clipboard,
        ),
        (
            PasteMethod::Type,
            ChordPlan::Enigo { shift: false },
            DeliveryRoute::Inject,
            DeliveryRoute::Clipboard,
        ),
        (
            PasteMethod::None,
            ChordPlan::None,
            DeliveryRoute::Copy,
            DeliveryRoute::Copy,
        ),
    ] {
        let paste = WinPaste::new(10).with_method(method);
        assert_eq!(chord_plan(method), plan);
        assert_eq!(paste.route_for(Some(10)), short);
        assert_eq!(paste.route_for(Some(11)), long);
        assert_eq!(
            paste.route_for(None),
            if method == PasteMethod::None {
                DeliveryRoute::Copy
            } else {
                DeliveryRoute::Clipboard
            }
        );
    }
}
