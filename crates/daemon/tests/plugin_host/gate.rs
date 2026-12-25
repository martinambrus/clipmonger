//! What a running plugin is let do: permissions, privacy, events, paste and
//! menu items.

use std::time::Duration;

use clipmonger_daemon::PluginLimits;
use serde_json::{json, Value};

use crate::support::{call, launches, limits, script, wait_until, Fixture};

const ALL: [&str; 6] = [
    "clips.read",
    "clips.write",
    "paste.execute",
    "events.capture",
    "ui.contribute",
    "config.read",
];

fn code(reply: &Value) -> &str {
    reply["error"]["code"].as_str().unwrap_or("ok")
}

fn settle() {
    std::thread::sleep(Duration::from_millis(600));
}

/// Start the approved plugin `id` and wait until its script has run.
fn run(fixture: &mut Fixture, id: &str, caps: &[&str], steps: Vec<Value>) {
    fixture.approved(id, caps, script(steps));
    fixture.start();
    fixture.wait_done(id);
}

fn subscribe() -> Value {
    call("events.subscribe", json!({"topics": ["clip.captured"]}))
}

fn add(text: &str) -> Value {
    call("history.add", json!({"text": text}))
}

fn texts(fixture: &Fixture) -> String {
    fixture
        .ok("history.list", json!({"limit": 500}))
        .to_string()
}

/// Every method of the plugin protocol that needs a capability.
fn gated(clip: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("history.list", json!({})),
        ("history.get", json!({"id": clip})),
        ("history.add", json!({"text": "MARKER-in-params"})),
        ("paste.execute", json!({"id": clip})),
        ("events.subscribe", json!({"topics": ["clip.captured"]})),
        (
            "ui.contribute",
            json!({"items": [{"id": "a", "place": "tray", "label": "MARKER-label"}]}),
        ),
        ("config.get", json!({})),
    ]
}

#[test]
fn gate_without_capabilities_every_method_is_denied_with_one_audit_line_each() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("secret");
    let mut steps = vec![call("status", json!({})), call("caps.get", json!({}))];
    let methods = gated(&clip);
    steps.extend(methods.iter().map(|(m, p)| call(m, p.clone())));
    steps.push(call("zz.MARKER-method", json!({"x": "MARKER-value"})));
    run(&mut fixture, "bare", &[], steps);

    let status = &fixture.replies("bare", "status")[0];
    assert!(status["result"]["version"].is_string(), "{status}");
    assert_eq!(status["result"]["monitoring_paused"], false);
    let caps = &fixture.replies("bare", "caps.get")[0];
    assert!(
        ["full", "degraded", "unavailable"]
            .iter()
            .any(|known| caps["result"]["paste"] == *known),
        "{caps}"
    );
    let mut expected: Vec<&str> = Vec::new();
    for (method, _) in &methods {
        assert_eq!(
            code(&fixture.replies("bare", method)[0]),
            "denied",
            "{method}"
        );
        expected.push(method);
    }
    assert_eq!(
        code(&fixture.replies("bare", "zz.MARKER-method")[0]),
        "denied"
    );
    expected.push("other");

    let lines = fixture.denials();
    let named: Vec<&str> = lines.iter().filter_map(|l| l["method"].as_str()).collect();
    assert_eq!(named, expected);
    for line in &lines {
        assert_eq!(line["plugin"], "bare", "{line}");
    }
    let audit = std::fs::read_to_string(fixture.dir.profile().join("audit.log")).expect("audit");
    assert!(!audit.contains("MARKER"), "{audit}");
    assert!(!texts(&fixture).contains("MARKER"));
}

/// Runs every gated method with one capability; `allowed` alone may work.
fn only(capability: &str, allowed: &[&str]) {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("present");
    let methods = gated(&clip);
    let steps = methods.iter().map(|(m, p)| call(m, p.clone())).collect();
    run(&mut fixture, "one", &[capability], steps);
    for (method, _) in &methods {
        let reply = &fixture.replies("one", method)[0];
        let expected = if allowed.contains(method) {
            "ok"
        } else {
            "denied"
        };
        assert_eq!(code(reply), expected, "{method}: {reply}");
    }
}

#[test]
fn gate_with_clips_read_only_reading_works() {
    only("clips.read", &["history.list", "history.get"]);
}

#[test]
fn gate_with_clips_write_only_adding_works() {
    only("clips.write", &["history.add"]);
}

#[test]
fn gate_config_get_returns_only_the_plugins_own_table() {
    let mut fixture = Fixture::new();
    let path = fixture.dir.profile().join("config.toml");
    std::fs::write(
        &path,
        "[plugins.reader]\ngreeting = \"hi\"\n[plugins.other]\nsecret = \"no\"\n",
    )
    .expect("config");
    fixture
        .state
        .set_config(clipmonger_core::Config::load(&path).expect("config"));
    run(
        &mut fixture,
        "reader",
        &["config.read"],
        vec![call("config.get", json!({}))],
    );
    let reply = &fixture.replies("reader", "config.get")[0];
    assert_eq!(reply["result"], json!({"config": {"greeting": "hi"}}));
}

#[test]
fn gate_methods_outside_the_table_are_denied_and_change_nothing() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("keep me");
    let backup = fixture.dir.outside("stolen.zip");
    let methods = [
        ("history.delete", json!({"clip": clip})),
        (
            "config.set",
            json!({"key": "plugins.enabled", "value": false}),
        ),
        ("daemon.stop", json!({})),
        ("plugin.enable", json!({"id": "greedy"})),
        ("backup.create", json!({"dest": backup})),
        ("logs.tail", json!({})),
        ("macro.run", json!({})),
    ];
    let steps = methods.iter().map(|(m, p)| call(m, p.clone())).collect();
    run(&mut fixture, "greedy", &ALL, steps);
    for (method, _) in &methods {
        let reply = &fixture.replies("greedy", method)[0];
        assert_eq!(code(reply), "denied", "{method}: {reply}");
    }
    assert!(texts(&fixture).contains("keep me"));
    assert!(!backup.exists());
    assert_eq!(fixture.ok("plugin.list", json!({}))["enabled"], true);
    assert_eq!(fixture.plugin("greedy")["state"], "running");
}

#[test]
fn gate_history_never_returns_removed_clips_or_source_fields() {
    let mut fixture = Fixture::new();
    fixture.report(
        json!({"sensitive": false, "origin": "Clipboard", "source_app": "MARKERAPP"}),
        "live one",
    );
    let live = fixture.clip_id("live one");
    let gone = fixture.capture("removed one");
    fixture.ok("history.delete", json!({"clip": gone}));
    run(
        &mut fixture,
        "reader",
        &["clips.read"],
        vec![
            call(
                "history.list",
                json!({"include_removed": true, "limit": 50}),
            ),
            call("history.get", json!({"id": gone})),
            call("history.get", json!({"id": live})),
        ],
    );
    let list = &fixture.replies("reader", "history.list")[0]["result"];
    let clips = list["clips"].as_array().expect("clips");
    assert_eq!(clips.len(), 1, "{list}");
    assert_eq!(clips[0]["id"], live.as_str());
    let keys = |value: &Value, allowed: &[&str]| {
        for key in value.as_object().expect("object").keys() {
            assert!(allowed.contains(&key.as_str()), "{key} in {value}");
        }
    };
    keys(
        &clips[0],
        &["id", "created_ms", "pinned", "mimes", "preview"],
    );
    let got = fixture.replies("reader", "history.get");
    assert_eq!(code(&got[0]), "not_found", "{}", got[0]);
    keys(
        &got[1]["result"]["clip"],
        &["id", "created_ms", "pinned", "mimes", "text", "text_cut"],
    );
    assert_eq!(got[1]["result"]["clip"]["text"], "live one");
    let seen = Value::from(fixture.log("reader")).to_string();
    assert!(!seen.contains("MARKERAPP"), "{seen}");
    assert!(!seen.contains("removed one"), "{seen}");
}

#[test]
fn gate_a_stored_capture_gives_one_event_and_its_types_only_to_a_reader() {
    let mut fixture = Fixture::new();
    for (id, caps) in [
        ("watcher", &["events.capture"][..]),
        ("reader", &["events.capture", "clips.read"][..]),
    ] {
        fixture.approved(id, caps, script(vec![subscribe()]));
    }
    fixture.start();
    fixture.wait_done("watcher");
    fixture.wait_done("reader");
    let clip = fixture.capture("watched text");
    for (plugin, expected) in [
        ("watcher", &["created_ms", "id"][..]),
        ("reader", &["created_ms", "id", "mimes"][..]),
    ] {
        wait_until("the event", || {
            !fixture.received(plugin, "clip.captured").is_empty()
        });
        settle();
        let events = fixture.received(plugin, "clip.captured");
        assert_eq!(events.len(), 1, "{plugin}: {events:?}");
        assert_eq!(events[0]["kind"], "event");
        let params = events[0]["params"].as_object().expect("params");
        let mut keys: Vec<&str> = params.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, expected, "{plugin}");
        assert_eq!(params["id"], clip.as_str());
    }
}

/// Wait for the event of `clip`, and demand that no other came before it.
fn only_event(fixture: &Fixture, clip: &str) {
    wait_until("the event", || {
        !fixture.received("watcher", "clip.captured").is_empty()
    });
    settle();
    let events = fixture.received("watcher", "clip.captured");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["params"]["id"], clip);
}

#[test]
fn gate_password_ignored_and_paused_captures_give_no_event() {
    let mut fixture = Fixture::new();
    fixture.ok(
        "config.set",
        json!({"key": "privacy.ignore_patterns", "value": ["hidden"]}),
    );
    run(
        &mut fixture,
        "watcher",
        &["events.capture"],
        vec![subscribe()],
    );
    let plain = json!({"sensitive": false, "origin": "Clipboard"});
    fixture.report(
        json!({"sensitive": true, "origin": "Clipboard"}),
        "password",
    );
    fixture.report(plain.clone(), "hidden by pattern");
    fixture.ok("monitor.set", json!({"state": "Off"}));
    fixture.report(plain, "while paused");
    fixture.ok("monitor.set", json!({"state": "On"}));
    let clip = fixture.capture("sentinel");
    only_event(&fixture, &clip);
}

#[test]
fn gate_adding_and_deleting_clips_give_no_event() {
    let mut fixture = Fixture::new();
    run(
        &mut fixture,
        "watcher",
        &["events.capture", "clips.read", "clips.write"],
        vec![subscribe(), add("added by the plugin")],
    );
    let added = &fixture.replies("watcher", "history.add")[0];
    let id = added["result"]["id"].as_str().expect("id").to_string();
    let upload = "cli-upload";
    let bytes = b"added by the command line";
    fixture.ok(
        "blob.put",
        json!({"clip": upload, "mime": "text/plain", "seq": 0, "eof": true,
               "data_b64": crate::support::base64(bytes)}),
    );
    fixture.ok(
        "history.add",
        json!({"upload": upload, "mime": "text/plain", "bytes": bytes.len()}),
    );
    fixture.ok("history.delete", json!({"clip": id}));
    let clip = fixture.capture("sentinel");
    only_event(&fixture, &clip);
}

#[test]
fn gate_adding_without_clips_read_stores_and_returns_nothing() {
    let mut fixture = Fixture::new();
    run(
        &mut fixture,
        "writer",
        &["clips.write"],
        vec![add("written blind")],
    );
    let reply = &fixture.replies("writer", "history.add")[0];
    assert_eq!(reply["result"], json!({}), "{reply}");
    assert!(texts(&fixture).contains("written blind"));
}

#[test]
fn gate_a_refused_add_says_only_refused() {
    let mut fixture = Fixture::new();
    fixture.ok("monitor.set", json!({"state": "Off"}));
    run(&mut fixture, "writer", &["clips.write"], vec![add("no")]);
    let reply = &fixture.replies("writer", "history.add")[0];
    assert_eq!(code(reply), "refused", "{reply}");
    assert!(!reply.to_string().contains("paused"), "{reply}");
}

#[test]
fn gate_too_many_adds_are_busy() {
    let mut fixture = Fixture::new();
    fixture.approved(
        "eager",
        &["clips.write"],
        script(vec![add("one"), add("two"), add("three")]),
    );
    fixture.start_with(PluginLimits {
        adds_per_minute: 2,
        ..limits()
    });
    fixture.wait_done("eager");
    let codes: Vec<String> = fixture
        .replies("eager", "history.add")
        .iter()
        .map(|reply| code(reply).to_string())
        .collect();
    assert_eq!(codes, ["ok", "ok", "busy"]);
}

fn item(id: &str, place: &str, label: &str) -> Value {
    json!({"id": id, "place": place, "label": label})
}

fn contribute(items: Vec<Value>) -> Value {
    call("ui.contribute", json!({"items": items}))
}

fn standard_items() -> Value {
    contribute(vec![
        item("chosen", "clip", "Paste it"),
        item("other", "clip", "Paste another"),
        item("tray", "tray", "From the tray"),
    ])
}

fn listed_items(fixture: &Fixture, id: &str) -> Value {
    fixture.plugin(id)["items"].clone()
}

#[test]
fn gate_items_are_listed_only_while_the_plugin_runs() {
    let mut fixture = Fixture::new();
    run(
        &mut fixture,
        "menu",
        &["ui.contribute"],
        vec![contribute(vec![item("a", "clip", "Do A")])],
    );
    assert_eq!(
        listed_items(&fixture, "menu"),
        json!([{"id": "a", "place": "clip", "label": "Do A"}])
    );
    fixture.ok("plugin.disable", json!({"id": "menu"}));
    let items = listed_items(&fixture, "menu");
    assert!(items.as_array().is_some_and(Vec::is_empty), "{items}");
}

#[test]
fn gate_invalid_or_too_many_items_are_invalid_params() {
    let nine = (0..9)
        .map(|n| item(&format!("i{n}"), "tray", "x"))
        .collect();
    let bad = [
        contribute(nine),
        contribute(vec![item("Bad Id", "tray", "x")]),
        contribute(vec![item(&"a".repeat(33), "tray", "x")]),
        contribute(vec![item("a", "window", "x")]),
        contribute(vec![item("a", "tray", "")]),
        contribute(vec![item("a", "tray", &"x".repeat(61))]),
        contribute(vec![item("a", "tray", "line\nbreak")]),
        contribute(vec![item("a", "tray", "turned\u{202e}text")]),
    ];
    let count = bad.len();
    let mut steps = vec![contribute(vec![item("good", "tray", "Good")])];
    steps.extend(bad);
    let mut fixture = Fixture::new();
    run(&mut fixture, "menu", &["ui.contribute"], steps);
    let replies = fixture.replies("menu", "ui.contribute");
    assert_eq!(replies.len(), count + 1);
    assert_eq!(code(&replies[0]), "ok");
    for reply in &replies[1..] {
        assert_eq!(code(reply), "invalid_params", "{reply}");
    }
    assert_eq!(listed_items(&fixture, "menu")[0]["id"], "good");
}

/// A running plugin with the standard items and these steps for each.
fn pasting(fixture: &mut Fixture, id: &str, caps: &[&str], on_invoke: Value) {
    let mut plugin = script(vec![standard_items()]);
    plugin["invoke"] = on_invoke;
    fixture.approved(id, caps, plugin);
}

const PASTER: [&str; 3] = ["ui.contribute", "paste.execute", "clips.read"];

fn invoke(fixture: &Fixture, plugin: &str, item: &str, clip: Option<&str>) {
    let mut params = json!({"plugin": plugin, "item": item, "target_hwnd": 1});
    if let Some(clip) = clip {
        params["clip"] = json!(clip);
    }
    fixture.ok("plugin.invoke", params);
}

fn paste_codes(fixture: &Fixture, id: &str, count: usize) -> Vec<String> {
    fixture
        .wait_replies(id, "paste.execute", count)
        .iter()
        .map(|reply| code(reply).to_string())
        .collect()
}

fn paste(id: &str) -> Value {
    call("paste.execute", json!({"id": id}))
}

#[test]
fn gate_invoke_sends_the_item_and_the_clip_to_the_plugin() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("chosen clip");
    pasting(&mut fixture, "menu", &["ui.contribute"], json!({}));
    fixture.start();
    fixture.wait_done("menu");
    invoke(&fixture, "menu", "chosen", Some(&clip));
    wait_until("ui.invoke", || {
        !fixture.received("menu", "ui.invoke").is_empty()
    });
    let got = &fixture.received("menu", "ui.invoke")[0];
    assert_eq!(got["kind"], "req");
    assert_eq!(got["params"]["item"], "chosen");
    assert_eq!(got["params"]["clip"], clip.as_str());
    // Answered in time: it goes on running past the answer limit.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(fixture.plugin("menu")["state"], "running");
    assert_eq!(launches(&fixture.dir, "menu"), 1);
}

#[test]
fn gate_invoke_of_an_unknown_item_or_plugin_is_refused() {
    let mut fixture = Fixture::new();
    pasting(&mut fixture, "menu", &["ui.contribute"], json!({}));
    fixture.start();
    fixture.wait_done("menu");
    fixture.refused(
        "plugin.invoke",
        json!({"plugin": "menu", "item": "nothing"}),
    );
    fixture.refused("plugin.invoke", json!({"plugin": "nobody", "item": "tray"}));
    settle();
    assert_eq!(fixture.received("menu", "ui.invoke"), Vec::<Value>::new());
}

#[test]
fn gate_a_plugin_that_never_answers_an_invoke_is_stopped_with_no_answer() {
    let mut fixture = Fixture::new();
    pasting(
        &mut fixture,
        "silent",
        &["ui.contribute"],
        json!({"tray": [{"op": "no_answer"}]}),
    );
    fixture.start();
    for launch in 1..=3 {
        wait_until("the items", || {
            launches(&fixture.dir, "silent") == launch
                && listed_items(&fixture, "silent")
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
        });
        invoke(&fixture, "silent", "tray", None);
        fixture.assert_healthy();
        wait_until("the end of that run", || {
            launches(&fixture.dir, "silent") > launch
                || fixture.plugin("silent")["state"] == "stopped"
        });
    }
    let plugin = fixture.wait_state("silent", "stopped");
    assert_eq!(plugin["problem"], "no_answer");
    crate::support::wait_dead(&fixture.heartbeat("silent"));
}

#[test]
fn gate_paste_without_a_choice_is_denied() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("text");
    run(&mut fixture, "paster", &PASTER, vec![paste(&clip)]);
    assert_eq!(paste_codes(&fixture, "paster", 1), ["denied"]);
}

#[test]
fn gate_a_choice_allows_one_paste() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("text");
    pasting(
        &mut fixture,
        "paster",
        &PASTER,
        json!({"chosen": [paste("$clip"), paste("$clip")]}),
    );
    fixture.start();
    fixture.wait_done("paster");
    invoke(&fixture, "paster", "chosen", Some(&clip));
    // There is nowhere to paste here, so a permitted paste fails.
    assert_eq!(paste_codes(&fixture, "paster", 2), ["failed", "denied"]);
}

#[test]
fn gate_a_paste_after_the_grant_time_is_denied() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("text");
    pasting(
        &mut fixture,
        "paster",
        &PASTER,
        json!({"chosen": [{"op": "sleep_ms", "ms": 1500}, paste("$clip")]}),
    );
    fixture.start();
    fixture.wait_done("paster");
    invoke(&fixture, "paster", "chosen", Some(&clip));
    assert_eq!(paste_codes(&fixture, "paster", 1), ["denied"]);
}

#[test]
fn gate_a_tray_item_gives_no_paste() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("text");
    pasting(
        &mut fixture,
        "paster",
        &PASTER,
        json!({"tray": [paste(&clip)]}),
    );
    fixture.start();
    fixture.wait_done("paster");
    invoke(&fixture, "paster", "tray", None);
    assert_eq!(paste_codes(&fixture, "paster", 1), ["denied"]);
}

#[test]
fn gate_the_choice_of_one_plugin_gives_another_no_paste() {
    let mut fixture = Fixture::new();
    let clip = fixture.capture("text");
    let go = fixture.dir.outside("go");
    let invoked = fixture.dir.outside("invoked");
    pasting(
        &mut fixture,
        "chosen",
        &PASTER,
        // Its own grant stays unused while the other one tries.
        json!({"chosen": [{"op": "wait_file", "path": invoked}]}),
    );
    fixture.approved(
        "thief",
        &PASTER,
        script(vec![json!({"op": "wait_file", "path": go}), paste(&clip)]),
    );
    fixture.start();
    fixture.wait_done("chosen");
    fixture.wait_state("thief", "running");
    invoke(&fixture, "chosen", "chosen", Some(&clip));
    std::fs::write(go, "").expect("signal");
    assert_eq!(paste_codes(&fixture, "thief", 1), ["denied"]);
    std::fs::write(invoked, "").expect("signal");
}

#[test]
fn gate_without_clips_read_only_the_chosen_clip_can_be_pasted() {
    let mut fixture = Fixture::new();
    let other = fixture.capture("another");
    let clip = fixture.capture("chosen");
    pasting(
        &mut fixture,
        "paster",
        &["ui.contribute", "paste.execute"],
        json!({"other": [paste(&other)], "chosen": [paste("$clip")]}),
    );
    fixture.start();
    fixture.wait_done("paster");
    invoke(&fixture, "paster", "other", Some(&clip));
    assert_eq!(paste_codes(&fixture, "paster", 1), ["denied"]);
    invoke(&fixture, "paster", "chosen", Some(&clip));
    assert_eq!(paste_codes(&fixture, "paster", 2), ["denied", "failed"]);
}
