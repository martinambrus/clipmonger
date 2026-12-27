//! Translated strings through the app's lookup. One test in its own binary,
//! because the selected language is shared by the whole process.
//!
//! The tags carry a private region so that a shipped catalog of the same
//! language cannot supply the strings these leave out.

use std::fs;
use std::path::PathBuf;

use clipmonger_app_ui::strings;
use clipmonger_core::i18n;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn catalogs_in_the_profile_translate_the_app() {
    let dir = TestDir(
        std::env::temp_dir().join(format!("clipmonger-i18n-live-{}", uuid::Uuid::now_v7())),
    );
    let locales = dir.0.join("locales");
    fs::create_dir_all(&locales).unwrap();
    fs::write(
        locales.join("sk-XX.toml"),
        r#"[catalog]
name = "Skúška"
[messages]
"popup.empty" = "Zatiaľ nič"
"popup.results" = { one = "{count} výsledok", few = "{count} výsledky", other = "{count} výsledkov" }
"popup.fact_size" = "{zle}"
"paste.manual" = "Skopírované"
"paste.macos_accessibility_clipboard" = "Povoľte prístupnosť; vložte klip pomocou Cmd+V"
"paste.macos_accessibility" = "Povoľte prístupnosť"
"paste.macos_secure_input" = "Zabezpečený vstup"
"paste.macos_secure_clipboard" = "Vložte klip pomocou Cmd+V"
"#,
    )
    .unwrap();
    fs::write(
        locales.join("de-XX.toml"),
        r#"[messages]
"popup.empty" = "Leer"
"popup.loading" = "Lädt"
"popup.fact_size" = "Größe: {size}"
"#,
    )
    .unwrap();
    fs::write(locales.join("fr-XX.toml"), "[messages").unwrap();

    assert_eq!(strings::text("popup.empty"), "Nothing here yet");
    i18n::init(Some(&dir.0), vec!["sk-XX".to_owned()]);
    // The default follows the system.
    assert_eq!(strings::text("popup.empty"), "Zatiaľ nič");
    let warnings = i18n::take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("locales/fr-XX.toml:"),
        "{warnings:?}"
    );

    let generation = i18n::generation();
    i18n::apply(Some("sk-XX"), Some("de-XX"));
    assert_ne!(i18n::generation(), generation);
    assert_eq!(strings::text("popup.empty"), "Zatiaľ nič");
    assert_eq!(strings::text("popup.loading"), "Lädt");
    assert_eq!(strings::text("popup.searching"), "Searching…");
    assert_eq!(strings::text("paste.manual"), "Skopírované");
    for (id, translated) in [
        (
            "paste.macos_accessibility_clipboard",
            "Povoľte prístupnosť; vložte klip pomocou Cmd+V",
        ),
        ("paste.macos_accessibility", "Povoľte prístupnosť"),
        ("paste.macos_secure_input", "Zabezpečený vstup"),
        ("paste.macos_secure_clipboard", "Vložte klip pomocou Cmd+V"),
    ] {
        let backend_message = format!("paste.execute: denied: {}", strings::english(id));
        assert_eq!(
            strings::paste_refusal(&backend_message).as_deref(),
            Some(translated)
        );
    }
    assert_eq!(strings::text("no.such.id"), "no.such.id");
    assert_eq!(strings::counted("popup.results", 1), "1 výsledok");
    assert_eq!(strings::counted("popup.results", 2), "2 výsledky");
    assert_eq!(strings::counted("popup.results", 5), "5 výsledkov");
    // Not translated anywhere: English, with its singular.
    assert_eq!(strings::counted("popup.lines", 1), "1 line");
    assert_eq!(strings::counted("popup.lines", 2), "2 lines");

    // A wrong placeholder is skipped for the fallback's string, warning once.
    assert_eq!(strings::text("popup.fact_size"), "Größe: {size}");
    assert_eq!(strings::text("popup.fact_size"), "Größe: {size}");
    assert_eq!(i18n::take_warnings().len(), 1);

    let generation = i18n::generation();
    i18n::apply(Some("sk-XX"), Some("de-XX"));
    assert_eq!(i18n::generation(), generation);

    let listed: Vec<_> = i18n::languages()
        .into_iter()
        .filter(|language| language.tag.ends_with("-XX"))
        .map(|language| (language.tag, language.name))
        .collect();
    assert_eq!(
        listed,
        [
            ("de-XX".to_owned(), "de-XX".to_owned()),
            ("sk-XX".to_owned(), "Skúška".to_owned())
        ]
    );

    if cfg!(debug_assertions) {
        i18n::apply(Some(i18n::PSEUDO), None);
        let made = strings::text("popup.empty");
        assert!(made.starts_with("[Ñ") && made.ends_with("~~~]"), "{made}");
        assert!(strings::counted("popup.results", 7).contains('7'));
        assert!(i18n::languages().iter().all(|l| l.tag != i18n::PSEUDO));
    }

    i18n::apply(Some(i18n::ENGLISH), Some("de-XX"));
    assert_eq!(strings::text("popup.empty"), "Nothing here yet");
    assert_eq!(strings::text("popup.loading"), "Loading history…");
    assert_eq!(strings::counted("popup.results", 2), "2 results");

    // Reading the folder again repeats no warning.
    i18n::init(Some(&dir.0), Vec::new());
    assert_eq!(i18n::take_warnings(), Vec::<String>::new());
    assert_eq!(strings::text("popup.empty"), "Nothing here yet");
}
