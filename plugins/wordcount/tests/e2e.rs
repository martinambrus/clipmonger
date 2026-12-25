//! The built program in a profile, run by the daemon's plugin host.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipmonger_core::Store;
use clipmonger_daemon::{approve_plugin_folder, DaemonState, PluginHost};
use serde_json::{json, Value};

const WAIT: Duration = Duration::from_secs(15);
/// "alpha beta gamma delta\nepsilon" in base64.
const TEXT: &str = "YWxwaGEgYmV0YSBnYW1tYSBkZWx0YQplcHNpbG9u";
/// A picture of one pixel, in base64.
const PICTURE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn install(profile: &Path) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    let folder = profile.join("plugins").join("wordcount");
    std::fs::create_dir_all(folder.join("locales")).expect("plugin folder");
    for name in ["plugin.toml", "locales/en.toml", "locales/sk.toml"] {
        std::fs::copy(source.join(name), folder.join(name)).expect(name);
    }
    let program = format!("wordcount{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(env!("CARGO_BIN_EXE_wordcount"), folder.join(program)).expect("program");
}

fn ok(state: &DaemonState, method: &str, params: &Value) -> Value {
    match state.handle(method, params) {
        Ok(value) => value,
        Err(error) => panic!("{method}: {error}"),
    }
}

fn wait_for<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn clips(state: &DaemonState) -> Vec<Value> {
    let list = ok(state, "history.list", &json!({"limit": 50}));
    list["clips"].as_array().expect("clips").clone()
}

/// Store a copy and return its id.
fn capture(state: &DaemonState, mime: &str, payload: &str) -> String {
    let before: Vec<Value> = clips(state).iter().map(|c| c["id"].clone()).collect();
    let got = ok(
        state,
        "capture.report",
        &json!({"event": {"sensitive": false, "origin": "Clipboard"},
               "payloads": {mime: payload}}),
    );
    assert_eq!(got["accepted"], true, "{got}");
    let new = clips(state)
        .into_iter()
        .find(|c| !before.contains(&c["id"]));
    new.expect("new clip")["id"]
        .as_str()
        .expect("id")
        .to_string()
}

/// The plugin's entry in the list once its menu item is there.
fn contributed(state: &DaemonState, locale: &str) -> Value {
    wait_for("the menu item", || {
        let list = ok(state, "plugin.list", &json!({"locale": locale}));
        let plugin = list["plugins"][0].clone();
        let there = plugin["items"].as_array().is_some_and(|i| !i.is_empty());
        there.then_some(plugin)
    })
}

#[test]
fn counts_the_words_of_the_chosen_clip_and_leaves_a_picture_alone() {
    let dir = TestDir(std::env::temp_dir().join(format!("cmwc-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    install(&dir.0);
    let state = Arc::new(DaemonState::new(Store::open(&dir.0).expect("store")));
    state.set_profile_dir(&dir.0);
    state.set_config(clipmonger_core::Config::default());
    approve_plugin_folder(&dir.0, "wordcount").expect("approve");
    let _host = PluginHost::start(&state);

    for (locale, name, label) in [
        ("sk", "Počet slov", "Spočítať slová"),
        ("en", "Word count", "Count words"),
    ] {
        let plugin = contributed(&state, locale);
        assert_eq!(plugin["name"], name, "{plugin}");
        assert_eq!(
            plugin["items"],
            json!([{"id": "count", "place": "clip", "label": label}])
        );
    }

    let text = capture(&state, "text/plain", TEXT);
    let picture = capture(&state, "image/png", PICTURE);
    let invoke = |clip: &str| {
        let params = json!({"plugin": "wordcount", "item": "count", "clip": clip});
        ok(&state, "plugin.invoke", &params);
    };
    // The program answers one after the other, so once the text is counted
    // it has finished with the picture.
    invoke(&picture);
    invoke(&text);
    let all = wait_for("the count", || {
        let all = clips(&state);
        all.iter().any(|c| c["search_text"] == "5").then_some(all)
    });
    assert_eq!(all.len(), 3, "{all:?}");
    let plugin = contributed(&state, "en");
    assert_eq!(plugin["state"], "running", "{plugin}");
    let audit = std::fs::read_to_string(dir.0.join("audit.log")).unwrap_or_default();
    assert!(!audit.contains("\"denied\""), "{audit}");
}
