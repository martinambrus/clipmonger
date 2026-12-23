use clipmonger_platform::traits::ClipboardTransfer;
use clipmonger_platform::types::{Affinity, CaptureEvent, CaptureOrigin, PayloadMap, Result};

struct Defaults;
impl ClipboardTransfer for Defaults {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
    fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
        Ok(vec![])
    }
    fn write(&self, _: &PayloadMap) -> Result<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        Some("restore-only".into())
    }
}
struct Known;
impl ClipboardTransfer for Known {
    const AFFINITY: Affinity = Affinity::Worker;
    fn formats(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
    fn read(&self, _: &str, _: u64) -> Result<Vec<u8>> {
        Ok(vec![])
    }
    fn write(&self, _: &PayloadMap) -> Result<()> {
        Ok(())
    }
    fn unchanged_indicator(&self) -> Option<String> {
        Some("restore-only".into())
    }
    fn capture_indicator(&self, _: CaptureOrigin) -> Option<String> {
        Some("selection".into())
    }
}
fn event(indicator: Option<&str>) -> CaptureEvent {
    CaptureEvent {
        ignored_app: false,
        origin: CaptureOrigin::Clipboard,
        offers: vec![],
        sensitive: false,
        source_apps: vec![],
        native_sequence: None,
        initial: false,
        selection_indicator: indicator.map(str::to_string),
    }
}
#[test]
fn office_split_default_capture_indicator_is_unknown() {
    assert_eq!(Defaults.capture_indicator(CaptureOrigin::Clipboard), None);
    assert_eq!(
        Defaults.capture_event_indicator(&event(Some("restore-only"))),
        None
    );
}
#[test]
fn office_split_missing_monitor_indicator_cannot_authorize_picture() {
    assert_eq!(Known.capture_event_indicator(&event(None)), None);
    assert_eq!(Known.capture_event_indicator(&event(Some("stale"))), None);
    assert_eq!(
        Known.capture_event_indicator(&event(Some("selection"))),
        Some("selection".into())
    );
}
