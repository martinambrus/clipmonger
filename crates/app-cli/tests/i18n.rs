//! The command line's words follow the profile's `ui.locale`; JSON does not.

#![cfg(unix)]

#[path = "support/test_dir.rs"]
mod test_dir;

use std::io::{BufRead, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};
use test_dir::TestDir;

const CATALOG: &str = r#"[catalog]
name = "Skúška"
[messages]
"cli.daemon_down" = "služba nebeží"
"cli.plan_history" = "história: {new} nové, {duplicate} duplicitné, {deleted} zmazané, {refused} odmietnuté"
"cli.refused" = { one = "odmietnutá {count}, {why}", few = "odmietnuté, {why}: {count}", other = "odmietnutých, {why}: {count}" }
"cli.records_refused" = { one = "a", few = "záznamy odmietnuté, {why}: {count}", other = "b" }
"cli.warning" = "pozor: {message}"
"cli.why_not_allowed" = "nepovolené"
"cli.new_group" = "nová skupina: {group}"
"cli.more" = { one = "a ďalšia {count}", few = "a ďalšie {count}", other = "a ďalších {count}" }
"cli.nothing_imported" = "nič sa neimportovalo; spustite s --yes"
"#;

fn profile() -> TestDir {
    let path = std::env::temp_dir().join(format!(
        "cl-{:x}",
        clipmonger_core::entropy::random_u64().unwrap()
    ));
    std::fs::create_dir_all(path.join("locales")).unwrap();
    std::fs::write(path.join("locales/sk-XX.toml"), CATALOG).unwrap();
    std::fs::write(path.join("config.toml"), "[ui]\nlocale = \"sk-XX\"\n").unwrap();
    TestDir(path)
}

fn cli(profile: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
        .arg("--profile-dir")
        .arg(profile)
        .args(args)
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .output()
        .unwrap()
}

/// Answer the requests of one command with these results.
fn serve(profile: &Path, results: Vec<Value>) -> std::thread::JoinHandle<()> {
    let socket = profile.join("ipc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::fs::write(profile.join("token"), "test-token").unwrap();
    std::fs::write(
        profile.join("rendezvous.json"),
        json!({"socket": socket}).to_string(),
    )
    .unwrap();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        for result in std::iter::once(json!({})).chain(results) {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let reply = json!({"v":"ipc/v1","id":request["id"],"kind":"res","result":result});
            writeln!(reader.get_mut(), "{reply}").unwrap();
        }
    })
}

#[test]
fn daemon_not_running_is_said_in_the_profile_language() {
    let profile = profile();
    let output = cli(&profile, &["status"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "služba nebeží\n");
}

#[test]
fn an_import_listing_is_translated() {
    let profile = profile();
    let plan = json!({
        "digest": "abc",
        "history": {"new": 3, "duplicate": 1, "deleted": 0, "refused": {"not_allowed": 2, "odd_code": 1}},
        "lines_refused": {"not_allowed": 3},
        "new_groups": {"items": ["Work"], "count": 3},
    });
    let peer = serve(
        &profile,
        vec![json!({"job": 1}), json!({"state": "done", "result": plan})],
    );
    let output = cli(&profile, &["import", "/tmp/a.zip"]);
    peer.join().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in [
        "história: 3 nové, 1 duplicitné, 0 zmazané, 3 odmietnuté\n",
        "  odmietnuté, nepovolené: 2\n",
        // A code this program does not know is shown as it is.
        "  odmietnutá 1, odd code\n",
        "záznamy odmietnuté, nepovolené: 3\n",
        "nová skupina: Work\n",
        "  a ďalšie 2\n",
        // Not in the catalog.
        "permanent clips: null new",
    ] {
        assert!(stdout.contains(line), "{line:?} in {stdout}");
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("nič sa neimportovalo; spustite s --yes\n"),
        "{stderr}"
    );
}

#[test]
fn json_output_is_not_translated() {
    let profile = profile();
    let status = json!({"up": true, "note": "daemon not running"});
    let peer = serve(&profile, vec![status.clone()]);
    let output = cli(&profile, &["status"]);
    peer.join().unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        status
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

/// As gettext reads them: the C locale wins over `LANG` and `LANGUAGE`.
#[cfg(not(target_os = "macos"))]
#[test]
fn follow_the_system_keeps_the_c_locale_english() {
    let profile = profile();
    std::fs::remove_file(profile.join("config.toml")).unwrap();
    let said = |variables: &[(&str, &str)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"));
        for name in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
            command.env_remove(name);
        }
        let output = command
            .arg("--profile-dir")
            .arg(&*profile)
            .arg("status")
            .envs(variables.iter().copied())
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    for (variables, expected) in [
        (&[("LANG", "sk_XX.UTF-8")][..], "služba nebeží\n"),
        (
            &[("LANG", "en_US.UTF-8"), ("LANGUAGE", "sk_XX:en")],
            "služba nebeží\n",
        ),
        (
            &[("LANG", "sk_XX.UTF-8"), ("LC_ALL", "C")],
            "daemon not running\n",
        ),
        (
            &[("LANG", "sk_XX.UTF-8"), ("LC_MESSAGES", "C.UTF-8")],
            "daemon not running\n",
        ),
        (
            &[("LC_ALL", "POSIX"), ("LANGUAGE", "sk_XX")],
            "daemon not running\n",
        ),
        (&[("LANGUAGE", "sk_XX")], "daemon not running\n"),
    ] {
        assert_eq!(said(variables), expected, "{variables:?}");
    }
}

#[test]
fn a_broken_catalog_is_said_on_stderr() {
    let profile = profile();
    std::fs::write(profile.join("locales/xx.toml"), "[catalog").unwrap();
    let status = json!({"up": true});
    let peer = serve(&profile, vec![status.clone()]);
    let output = cli(&profile, &["status"]);
    peer.join().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("pozor: locales/xx.toml: not valid TOML"),
        "{stderr}"
    );
}
