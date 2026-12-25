//! The daemon's texts for people follow `ui.locale`. One test in its own
//! binary, because the selected language is shared by the whole process.

use std::fs;
use std::path::PathBuf;

use clipmonger_core::{i18n, Store};
use clipmonger_daemon::{texts, DaemonState, OversizeEntry};
use serde_json::json;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_profile_catalog_and_ui_locale_translate_the_daemon() {
    let dir = TestDir(
        std::env::temp_dir().join(format!("clipmonger-i18n-daemon-{}", uuid::Uuid::now_v7())),
    );
    fs::create_dir_all(dir.0.join("locales")).unwrap();
    fs::write(
        dir.0.join("locales/sk-XX.toml"),
        r#"[catalog]
name = "Skúška"
[messages]
"paste.manual" = "Prilepte sami"
"paste.press_ctrl_v" = "Stlačte Ctrl+V"
"daemon.shortcut_popup" = "Okno Clipmonger"
"daemon.shortcut_paste" = "Clipmonger: prilepiť {name}"
"daemon.shortcut_ignore_next" = "Clipmonger: vynechať"
"daemon.shortcut_paste_plain" = "Clipmonger: ako text"
"daemon.shortcut_paste_queued" = "Clipmonger: ďalší"
"daemon.admin_consent_install" = "Povoliť a nainštalovať?"
"daemon.admin_consent_portable" = "Povoliť dočasne?"
"daemon.stub_preview" = "Priveľké ({limit}): {details}"
"daemon.stub_sized" = "{mime} [{bytes} B]"
"daemon.stub_unknown" = "{mime} [veľkosť neznáma]"
"#,
    )
    .unwrap();

    i18n::init(Some(&dir.0), Vec::new());
    let state = DaemonState::new(Store::open(&dir.0).unwrap());
    state.set_profile_dir(&dir.0);
    assert_eq!(texts::manual_paste_body(), "Copied — paste it yourself");

    state
        .handle("config.set", &json!({"key":"ui.locale","value":"sk-XX"}))
        .unwrap();

    assert_eq!(texts::manual_paste_body(), "Prilepte sami");
    assert_eq!(texts::press_ctrl_v_body(), "Stlačte Ctrl+V");
    assert_eq!(texts::admin_consent(true), "Povoliť a nainštalovať?");
    assert_eq!(texts::admin_consent(false), "Povoliť dočasne?");
    for (mime, bytes_hint) in [("image/png", Some(5)), ("text/html", None)] {
        assert!(state.ingest_oversize(
            "windows",
            &[OversizeEntry {
                mime: mime.to_string(),
                bytes_hint,
            }],
        ));
    }
    let history = state.handle("history.list", &json!({})).unwrap();
    let previews: Vec<&str> = history["clips"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|clip| clip["preview"].as_str())
        .collect();
    for wanted in ["image/png [5 B]", "text/html [veľkosť neznáma]"] {
        assert!(
            previews
                .iter()
                .any(|preview| preview.starts_with("Priveľké (") && preview.ends_with(wanted)),
            "{wanted}: {previews:?}"
        );
    }
    #[cfg(linux_wayland)]
    {
        let clip = |id, chord: &str, name: &str| (id, chord.to_string(), name.to_string(), false);
        let labels = clipmonger_daemon::portal::shortcut_labels(
            "ctrl+alt+h",
            &[
                clip(uuid::Uuid::from_u128(1), "ctrl+alt+1", "Sig"),
                clip(clipmonger_daemon::IGNORE_NEXT_ID, "ctrl+alt+2", "x"),
                clip(clipmonger_daemon::PLAIN_PASTE_ID, "ctrl+alt+3", "x"),
                clip(clipmonger_daemon::PASTE_QUEUE_ID, "ctrl+alt+4", "x"),
            ],
        );
        assert_eq!(
            labels,
            [
                "Okno Clipmonger",
                "Clipmonger: prilepiť Sig",
                "Clipmonger: vynechať",
                "Clipmonger: ako text",
                "Clipmonger: ďalší",
            ]
        );
    }
}
