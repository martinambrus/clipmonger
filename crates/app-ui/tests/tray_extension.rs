//! The tray points out an old GNOME extension and opens Settings from there.
use clipmonger_app_ui::config_model::ExtensionUpdate;
use clipmonger_app_ui::linux_tray::{linux_menu, LinuxMenuRow};
use clipmonger_app_ui::tray_logic::{
    menu_id_action, menu_model, status_tip, TrayAction, TrayInputs, TrayLogic,
};
use clipmonger_platform::traits::TrayController;
use clipmonger_platform::types::{Affinity, TrayEvent, TrayState};
use serde_json::json;

struct Clicks(Vec<TrayEvent>);

impl TrayController for Clicks {
    const AFFINITY: Affinity = Affinity::Worker;
    fn set_state(&mut self, _: TrayState) {}
    fn set_tooltip(&mut self, _: &str) {}
    fn set_menu(&mut self, _: &[String]) {}
    fn poll_events(&mut self) -> Vec<TrayEvent> {
        std::mem::take(&mut self.0)
    }
}

#[test]
fn an_old_extension_has_a_tooltip_line_and_an_entry_that_opens_settings() {
    for (action, id, line) in [
        (
            "login",
            "extension.update_login",
            "Log out and in again to finish the update of Clipmonger's GNOME extension.",
        ),
        (
            "install",
            "extension.update_install",
            "Clipmonger's GNOME extension is out of date. Update it, then log out and in again.",
        ),
    ] {
        let reply = json!({"extension_update": {"action": action}});
        let inputs = TrayInputs {
            extension_update: ExtensionUpdate::from_status(&reply),
            macro_running: false,
            ..TrayInputs::default()
        };
        assert_eq!(status_tip(&inputs), line);
        assert!(menu_model(&inputs).iter().any(|label| label == line));
        assert_eq!(menu_id_action(id), Some(TrayAction::OpenConfig));
        assert!(
            linux_menu(&inputs).iter().any(|row| matches!(
                row,
                LinuxMenuRow::Item(item)
                    if item.id == id && item.label == line && item.action == TrayAction::OpenConfig
            )),
            "{action}"
        );
        // A tray that reports clicks by label must not read this one as Quit.
        let mut tray = Clicks(vec![TrayEvent::MenuItem(line.to_string())]);
        assert_eq!(
            TrayLogic::new().on_events(&mut tray),
            vec![TrayAction::OpenConfig]
        );
    }
    let quiet = TrayInputs::default();
    assert_eq!(status_tip(&quiet), "");
    assert!(!menu_model(&quiet).iter().any(|line| line.contains("GNOME")));
}
