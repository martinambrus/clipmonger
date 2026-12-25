//! Text paste actions share the menu's existing plain-text availability lookup.
use clipmonger_core::text_transform::TextTransform;
use uuid::Uuid;

use super::PopupApp;
use crate::{app::now_ms, shell::Event, strings};

const ACTIONS: &[(TextTransform, &str)] = &[
    (TextTransform::Plain, "popup.transform_plain"),
    (TextTransform::Trim, "popup.transform_trim"),
    (TextTransform::Upper, "popup.transform_upper"),
    (TextTransform::Lower, "popup.transform_lower"),
    (TextTransform::Title, "popup.transform_title"),
    (TextTransform::Sentence, "popup.transform_sentence"),
    (TextTransform::OneLine, "popup.transform_one_line"),
    (
        TextTransform::NoBlankLines,
        "popup.transform_no_blank_lines",
    ),
];

impl PopupApp {
    pub(super) fn paste_as_menu(
        &mut self,
        ui: &mut egui::Ui,
        id: Uuid,
    ) -> Option<(Uuid, TextTransform)> {
        let mut picked = None;
        let enabled = self.qr.text_available(id);
        let menu = ui.add_enabled_ui(enabled, |ui| {
            ui.menu_button(strings::text("popup.paste_as"), |ui| {
                let ((), size) = super::menu_ui::scrolled(ui, |ui| {
                    for &(transform, label) in ACTIONS {
                        if ui.button(strings::text(label)).clicked() {
                            picked = Some((id, transform));
                            ui.close();
                        }
                    }
                });
                self.submenu_size = size;
            })
        });
        if let Some(reason) = self.qr.paste_refusal(id) {
            menu.inner
                .response
                .on_disabled_hover_text(strings::text(reason));
        }
        picked
    }

    pub(super) fn pick_transformed(&mut self, id: Uuid, transform: TextTransform) {
        self.feed(Event::PickAs {
            id,
            picked_ms: now_ms(),
            transform,
        });
    }
}
