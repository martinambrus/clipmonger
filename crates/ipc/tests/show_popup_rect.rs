//! The window rectangle of `ui.show_popup`: optional in both directions.

use clipmonger_ipc::proto::methods::ShowPopupEvent;
use serde_json::{json, Value};

fn roundtrip(wire: Value) -> Value {
    let event: ShowPopupEvent = serde_json::from_value(wire).expect("deserialize");
    serde_json::to_value(event).expect("serialize")
}

#[test]
fn the_window_rectangle_travels_with_the_push() {
    let wire = json!({"source": "hotkey", "toggle": false,
        "target_rect": {"x": -1920, "y": 30, "w": 800, "h": 600}});
    assert_eq!(roundtrip(wire.clone()), wire);
}

#[test]
fn an_absent_rectangle_stays_off_the_wire() {
    let old = json!({"source": "hotkey", "toggle": false, "target": 7});
    assert_eq!(roundtrip(old.clone()), old);
}
