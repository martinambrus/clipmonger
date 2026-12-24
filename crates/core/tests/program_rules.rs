//! `[[privacy.rules]]` from a hand-edited file: nothing is lost, and nothing
//! broken makes more get stored.

use clipmonger_core::config::ProgramRule;
use clipmonger_core::Config;
use std::path::PathBuf;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn load(name: &str, text: &str) -> (Dir, Config) {
    let dir = Dir(std::env::temp_dir().join(format!("cm-rules-{name}-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.join("config.toml");
    std::fs::write(&path, text).unwrap();
    let config = Config::load(&path).unwrap();
    (dir, config)
}

fn rule(app: &str, store: bool, skip: &[&'static str], patterns: &[&str]) -> ProgramRule {
    ProgramRule {
        app: app.into(),
        store,
        skip: skip.to_vec(),
        ignore_patterns: patterns.iter().map(|p| (*p).to_string()).collect(),
    }
}

fn problem_keys(config: &Config) -> Vec<&str> {
    config
        .load_problems
        .iter()
        .map(|p| p.key.as_str())
        .collect()
}

const BROKEN: &str = r#"
[privacy]
denylist = ["vault"]

[[privacy.rules]]
app = "a"
store = false

[[privacy.rules]]
app = "b"
store = "no"

[[privacy.rules]]
app = "c"
store = false
skip = 3
ignore_patterns = ["(", 4]
colour = "red"

[[privacy.rules]]
app = "d"
skip = ["image", "video"]
ignore_patterns = ["(", "secret"]

[[privacy.rules]]
store = false

[[privacy.rules]]
app = "   "
store = false

[[privacy.rules]]
app = 7
"#;

#[test]
fn broken_parts_fail_towards_not_storing() {
    let (_dir, config) = load("broken", BROKEN);
    assert_eq!(
        config.privacy.program_rules(),
        [
            rule("a", false, &[], &[]),
            rule("b", false, &[], &[]),
            rule("c", false, &[], &[]),
            rule("d", true, &["image"], &["secret"]),
        ]
    );
    let keys = problem_keys(&config);
    for key in [
        "privacy.rules[1].store",
        "privacy.rules[2].skip",
        "privacy.rules[2].ignore_patterns[0]",
        "privacy.rules[3].skip[1]",
        "privacy.rules[3].ignore_patterns[0]",
        "privacy.rules[4].app",
        "privacy.rules[5].app",
        "privacy.rules[6].app",
    ] {
        assert!(keys.contains(&key), "{key} missing from {keys:?}");
    }
    assert!(!keys.contains(&"privacy.rules[0].store"), "{keys:?}");
    assert_eq!(config.privacy.denylist, ["vault"]);
}

#[test]
fn every_entry_survives_a_save_as_written() {
    let (dir, config) = load("verbatim", BROKEN);
    let path = dir.0.join("saved.toml");
    config.save(&path).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    let written: toml::Table = written.parse().unwrap();
    let original: toml::Table = BROKEN.parse().unwrap();
    assert_eq!(written["privacy"]["rules"], original["privacy"]["rules"]);
    assert_eq!(
        written["privacy"]["denylist"],
        original["privacy"]["denylist"]
    );
}

#[test]
fn a_value_that_is_no_list_is_kept_as_one_entry() {
    for (name, text, rules) in [
        ("table", "[privacy.rules]\napp = \"a\"\nstore = false\n", 1),
        ("string", "[privacy]\nrules = \"keepass\"\n", 0),
        (
            "mixed",
            "[privacy]\nstrict = true\nrules = [1, { app = \"a\" }, \"x\"]\n",
            1,
        ),
    ] {
        let (dir, config) = load(name, text);
        assert_eq!(config.privacy.program_rules().len(), rules, "{name}");
        let path = dir.0.join("saved.toml");
        config.save(&path).unwrap();
        let again = Config::load(&path).unwrap();
        assert_eq!(again.privacy.rules, config.privacy.rules, "{name}");
        assert_eq!(again.privacy.strict, config.privacy.strict, "{name}");
        assert!(!config.privacy.rules.is_empty(), "{name}");
    }
}

#[test]
fn a_broken_only_listed_switch_is_on() {
    let (_dir, config) = load("only-listed", "[privacy]\nonly_listed_programs = \"no\"\n");
    assert!(config.privacy.only_listed_programs);
    assert_eq!(problem_keys(&config), ["privacy.only_listed_programs"]);
    let (_dir, config) = load("only-listed-absent", "[privacy]\nstrict = false\n");
    assert!(!config.privacy.only_listed_programs);
}

#[test]
fn an_empty_list_is_not_written() {
    let text = Config::default().to_toml().unwrap();
    assert!(!text.contains("rules"), "{text}");
    // So a rule added by hand at the end of the file is valid TOML.
    let text = format!("{text}\n[[privacy.rules]]\napp = \"a\"\nstore = false\n");
    let (_dir, config) = load("appended", &text);
    assert_eq!(config.privacy.program_rules(), [rule("a", false, &[], &[])]);
    assert_eq!(config.load_problems.len(), 0);
}

#[test]
fn unlisted_copies_are_stored_unless_the_setting_says_otherwise_or_is_broken() {
    for (name, text, expected) in [
        ("unlisted-default", "[privacy]\n", false),
        (
            "unlisted-off",
            "[privacy]\nskip_unlisted_types = false\n",
            false,
        ),
        (
            "unlisted-on",
            "[privacy]\nskip_unlisted_types = true\n",
            true,
        ),
        (
            "unlisted-broken",
            "[privacy]\nskip_unlisted_types = \"no\"\n",
            true,
        ),
    ] {
        let (_dir, config) = load(name, text);
        let privacy = serde_json::to_value(&config.privacy).unwrap();
        assert_eq!(privacy["skip_unlisted_types"], expected, "{name}");
        let broken = name == "unlisted-broken";
        assert_eq!(!problem_keys(&config).is_empty(), broken, "{name}");
    }
}

#[test]
fn macros_may_start_programs_unless_the_setting_says_otherwise_or_is_broken() {
    for (name, text, expected) in [
        ("programs-default", "[privacy]\n", false),
        ("programs-off", "[privacy]\nblock_programs = true\n", true),
        (
            "programs-broken",
            "[privacy]\nblock_programs = \"no\"\n",
            true,
        ),
        ("programs-section", "privacy = 1\n", true),
    ] {
        let (_dir, config) = load(name, text);
        assert_eq!(config.privacy.block_programs, expected, "{name}");
    }
}
