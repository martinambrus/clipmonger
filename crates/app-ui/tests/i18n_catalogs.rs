//! The catalogs in `locales/`: each passes the strict check, and `en.toml` is
//! the template of the English in the program.

use std::fs;
use std::path::PathBuf;

use clipmonger_app_ui::strings;
use clipmonger_core::i18n::{check, template};

fn locales() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../locales")
}

#[test]
fn english_template_matches_the_program() {
    let path = locales().join("en.toml");
    let expected = template(&strings::english_entries());
    if std::env::var("CLIPMONGER_UPDATE_LOCALES").as_deref() == Ok("1") {
        fs::write(&path, &expected).unwrap();
    }
    let actual = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
    assert!(
        actual == expected,
        "locales/en.toml is out of date; run this test with CLIPMONGER_UPDATE_LOCALES=1"
    );
    let report = check("en", &actual, &strings::english_entries());
    assert_eq!(report.problems, Vec::<String>::new());
    assert_eq!(report.translated, report.total);
}

#[test]
fn shipped_catalogs_pass_the_check() {
    let english = strings::english_entries();
    let mut problems = Vec::new();
    for entry in fs::read_dir(locales()).unwrap() {
        let path = entry.unwrap().path();
        let tag = path.file_stem().unwrap().to_string_lossy().into_owned();
        if path.extension().is_none_or(|ext| ext != "toml") || tag == "en" {
            continue;
        }
        let report = check(&tag, &fs::read_to_string(&path).unwrap(), &english);
        println!(
            "{tag}: {}/{} translated ({}%)",
            report.translated,
            report.total,
            report.translated * 100 / report.total
        );
        problems.extend(report.problems.iter().map(|p| format!("{tag}: {p}")));
    }
    assert_eq!(problems, Vec::<String>::new());
}

const HEADER: &str =
    "[catalog]\nname = \"Test\"\ntranslator = \"T\"\nids = 1\ncoverage = 1\n[messages]\n";

fn problems(messages: &str) -> Vec<String> {
    let text = format!("{HEADER}{messages}");
    check("sk", &text, &strings::english_entries()).problems
}

#[test]
fn broken_catalogs_are_reported() {
    for (messages, expected) in [
        (r#""popup.nothing" = "x""#, "unknown id"),
        (r#""popup.fact_size" = "{velkost}""#, "placeholders differ"),
        (
            r#""popup.results" = { one = "{count}", other = "{count}" }"#,
            "missing plural form few",
        ),
        (
            r#""popup.results" = { one = "a", few = "{count}", many = "{count}", other = "{count}" }"#,
            "many is not used",
        ),
        (r#""popup.results" = "{count}""#, "needs a plural table"),
        (
            r#""popup.results_one" = "x""#,
            "plural table of popup.results",
        ),
        (
            r#""popup.empty" = { one = "a", few = "b", other = "c" }"#,
            "needs {count}",
        ),
        (r#""popup.empty" = """#, "empty string"),
    ] {
        let found = problems(messages);
        assert_eq!(found.len(), 1, "{messages}: {found:?}");
        assert!(found[0].contains(expected), "{messages}: {found:?}");
    }
    let english = strings::english_entries();
    for (tag, text) in [
        (
            "sk",
            "[catalog]\nname = \"\"\ntranslator = \"T\"\nids = 1\ncoverage = 1\n",
        ),
        (
            "sk",
            "[catalog]\nname = \"N\"\ntranslator = \"T\"\nids = 2\ncoverage = 1\n",
        ),
        (
            "sk",
            "[catalog]\nname = \"N\"\ntranslator = \"T\"\nids = 1\ncoverage = 101\n",
        ),
        ("sk_SK", HEADER),
        ("sk", "[extra]\n"),
        ("sk", "[catalog"),
    ] {
        assert!(!check(tag, text, &english).problems.is_empty(), "{text}");
    }
}

#[test]
fn an_incomplete_catalog_is_not_a_problem() {
    let text = format!(
        "{HEADER}\"popup.empty\" = \"Nič\"\n\
         \"popup.results\" = {{ one = \"jeden\", few = \"{{count}}\", other = \"{{count}}\" }}\n\
         \"reset.kept_privacy\" = \"{{setting}}: ostáva\"\n"
    );
    let report = check("sk", &text, &strings::english_entries());
    assert_eq!(report.problems, Vec::<String>::new());
    assert_eq!(report.translated, 3);
    assert!(report.total > report.translated);
}
