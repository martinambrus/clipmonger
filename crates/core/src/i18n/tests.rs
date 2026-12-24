//! Everything here works on values, not on the process-wide state, which other
//! tests in this binary read.

use std::sync::Arc;

use super::*;

struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("clipmonger-i18n-{name}-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(path.join("locales")).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn catalog(tag: &str, draft: bool, messages: &str) -> Arc<Catalog> {
    let text = format!("[catalog]\ndraft = {draft}\n[messages]\n{messages}");
    Arc::new(read_catalog("test", tag, &text).unwrap())
}

#[test]
fn language_tags() {
    for tag in ["sk", "pt-BR", "sr-Latn-RS", "en-XA", "es-419", "fil"] {
        assert!(valid_tag(tag), "{tag}");
    }
    for tag in ["", "s", "slovak", "sk_SK", "sk-", "../sk", "sk.UTF-8"] {
        assert!(!valid_tag(tag), "{tag}");
    }
}

#[test]
fn unix_locale_variables() {
    let read = |variables: &[(&str, &str)]| {
        posix_locales(|name| {
            let found = variables.iter().find(|(known, _)| *known == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    };
    assert_eq!(read(&[("LANG", "sk_SK.UTF-8@euro")]), ["sk-SK"]);
    assert_eq!(
        read(&[
            ("LC_ALL", ""),
            ("LC_MESSAGES", "de_AT"),
            ("LANG", "sk_SK"),
            ("LANGUAGE", "pt_BR::fr"),
        ]),
        ["pt-BR", "fr", "de-AT"]
    );
    assert_eq!(
        read(&[("LC_ALL", "sk_SK"), ("LC_MESSAGES", "C")]),
        ["sk-SK"]
    );
    for variables in [
        &[][..],
        &[("LANGUAGE", "sk")],
        &[("LC_ALL", "C"), ("LANG", "sk_SK"), ("LANGUAGE", "sk")],
        &[("LC_MESSAGES", "C.UTF-8"), ("LANG", "sk_SK")],
        &[("LANG", "POSIX")],
    ] {
        assert_eq!(read(variables), ["en"], "{variables:?}");
    }
}

#[test]
fn resolution() {
    let catalogs = [
        ("sk", false),
        ("pt-BR", false),
        ("de", true),
        ("fr", true),
        ("fr", false),
    ];
    let system = |list: &[&str]| -> Vec<String> { list.iter().map(ToString::to_string).collect() };
    let follow = |list: &[&str]| resolve("system", &system(list), &catalogs);
    let named = |tag: &str| resolve(tag, &[], &catalogs);

    assert_eq!(named("sk-SK"), Resolved::Catalog("sk"));
    assert_eq!(named("PT-br"), Resolved::Catalog("pt-BR"));
    assert_eq!(named("pt"), Resolved::Missing);
    assert_eq!(named("de"), Resolved::Catalog("de"));
    assert_eq!(named("en-GB"), Resolved::English);

    assert_eq!(
        follow(&["", "C", "POSIX", "sk-SK"]),
        Resolved::Catalog("sk")
    );
    assert_eq!(follow(&["de-DE", "sk"]), Resolved::Catalog("sk"));
    assert_eq!(follow(&["fr-CA"]), Resolved::Catalog("fr"));
    assert_eq!(follow(&["cs", "en-US", "sk"]), Resolved::English);
    assert_eq!(follow(&["cs"]), Resolved::Missing);
    assert_eq!(follow(&[]), Resolved::Missing);
}

#[test]
fn chains_put_the_locale_before_the_fallback() {
    let catalogs = [catalog("sk", false, ""), catalog("de", false, "")];
    let tags = |locale: &str, fallback: &str, system: &[String]| -> Vec<String> {
        chain(locale, fallback, system, &catalogs)
            .iter()
            .map(|c| c.tag.clone())
            .collect()
    };
    assert_eq!(tags("sk", "de", &[]), ["sk", "de"]);
    assert_eq!(tags("sk", "sk", &[]), ["sk"]);
    assert_eq!(tags("cs", "de", &[]), ["de"]);
    assert_eq!(tags("en", "de", &[]), Vec::<String>::new());
    assert_eq!(
        tags("system", "de", &["en-US".to_owned()]),
        Vec::<String>::new()
    );
    assert_eq!(tags("system", "de", &["cs".to_owned()]), ["de"]);
}

#[test]
fn placeholders_must_match_english() {
    let catalogs = [
        catalog(
            "sk",
            false,
            r#"a = "bez"
               b = "{name} {extra}"
               c = { one = "jeden", other = "{count} kusov" }
               d = "{size} a {name}"
               e = "bez čísla""#,
        ),
        catalog("de", false, r#"a = "{name}!""#),
    ];
    let found = |id, count, english| translated(&catalogs, id, count, english);
    assert_eq!(found("a", None, "{name}"), Some("{name}!"));
    assert_eq!(found("b", None, "{name}"), None);
    assert_eq!(found("c", Some("1"), "{count} item"), Some("jeden"));
    assert_eq!(
        found("c", Some("7"), "{count} items"),
        Some("{count} kusov")
    );
    assert_eq!(found("c", None, "{count} items"), Some("{count} kusov"));
    assert_eq!(found("d", None, "{name} {size}"), Some("{size} a {name}"));
    // Only a plural form may leave the number out.
    assert_eq!(found("e", Some("2"), "{count} items"), None);

    assert!(catalog::same_placeholders(
        "{Not} {a b} {}",
        "plain",
        false,
        false
    ));
}

#[test]
fn a_bad_message_skips_only_itself() {
    let long = "x".repeat(MAX_MESSAGE_BYTES + 1);
    let catalog = catalog(
        "sk",
        false,
        &format!(
            "good = \"dobre\"\nempty = \"  \"\nlong = \"{long}\"\nnumber = 3\n\
             form = {{ single = \"x\" }}\n"
        ),
    );
    assert_eq!(catalog.messages.keys().collect::<Vec<_>>(), ["good"]);
}

#[test]
fn limits_and_broken_files() {
    let dir = TestDir::new("limits");
    let locales = dir.0.join("locales");
    let good = "[messages]\na = \"b\"\n";
    fs::write(locales.join("aa.toml"), "x".repeat(MAX_FILE_BYTES + 1)).unwrap();
    fs::create_dir(locales.join("ab.toml")).unwrap();
    fs::write(locales.join("ac.toml"), "[messages").unwrap();
    fs::write(locales.join("not a tag.toml"), good).unwrap();
    fs::write(locales.join("en.toml"), good).unwrap();
    fs::write(locales.join("sk.toml"), good).unwrap();
    fs::write(locales.join("readme.txt"), "x").unwrap();
    let tags: Vec<String> = profile_catalogs(&dir.0)
        .into_iter()
        .map(|c| c.tag)
        .collect();
    assert_eq!(tags, ["sk"]);

    for index in 0..MAX_FILES {
        fs::write(locales.join(format!("zz-{index:03}.toml")), good).unwrap();
    }
    // Unusable files count too: aa, ab, ac and "not a tag" sort first.
    assert_eq!(profile_catalogs(&dir.0).len(), MAX_FILES - 4);
}

#[test]
fn shipped_drafts_are_for_debug_builds_only() {
    assert!(shipped_usable(false, false));
    assert!(shipped_usable(false, true));
    assert!(shipped_usable(true, true));
    assert!(!shipped_usable(true, false));
}

#[test]
fn pseudo_language_keeps_placeholders() {
    let made = pseudo::transform("Copied {age} ago");
    assert!(made.starts_with("[Çöpíéď {age} áĝö ~~~"), "{made}");
    assert!(made.ends_with("~~~]"), "{made}");
}
