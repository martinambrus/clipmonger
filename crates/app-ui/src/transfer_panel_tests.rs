use super::*;

fn panel() -> Panel {
    Panel::new(PathBuf::from("/home/u"))
}

/// A file the panel proposes in the home folder, with this system's separator.
fn home_file(name: &str) -> String {
    PathBuf::from("/home/u").join(name).display().to_string()
}

fn fail(code: &str, message: &str) -> Result<Value, IpcError> {
    Err(IpcError::new(code, message.to_string()))
}

/// Start `request`, give it job 7 and answer its first status question.
fn run_job(panel: &mut Panel, request: Request, status: Value) -> Followup {
    let now = Instant::now();
    let sent = panel.start(request, now).expect("idle");
    panel.reply(&sent, Ok(json!({"job": 7})), now);
    let ask = panel.poll(now).expect("a question is due");
    assert_eq!(ask, Request::Status(7));
    panel.reply(&ask, Ok(status), now)
}

#[allow(clippy::needless_pass_by_value)] // Built in the call.
fn done(result: Value) -> Value {
    json!({"state": "done", "done": 2, "total": 2, "result": result})
}

fn plan_reply(new: u64, settings: bool) -> Value {
    let mut reply = json!({"history": {"new": new}, "permanents": {"new": 0},
        "new_groups": {"count": 0}, "digest": "abc"});
    if settings {
        reply["settings"] = json!({"changes": [{"key": "history.max_items"}]});
    }
    reply
}

fn checked(panel: &mut Panel, path: &str, reply: Value) {
    panel.import_path = path.to_string();
    let request = panel.check_request().unwrap();
    run_job(panel, request, done(reply));
}

#[test]
fn export_sends_exactly_the_choices_and_never_replaces_unasked() {
    let mut panel = panel();
    let names = vec!["A".to_string(), "B".to_string()];
    let all = panel.export_request(&names).unwrap();
    assert_eq!(all.method(), "transfer.export");
    assert_eq!(
        all.params(),
        json!({"path": home_file("clipmonger-export.zip"), "history": true, "permanents": true,
            "settings": true, "sources": false, "overwrite": false})
    );
    panel.history = false;
    panel.settings = false;
    panel.all_groups = false;
    panel.sources = true;
    assert_eq!(panel.export_request(&names), None, "nothing is chosen");
    panel.groups = BTreeSet::from(["B".to_string(), "gone".to_string()]);
    let one = panel.export_request(&names).unwrap().params();
    assert_eq!(one["permanents"], json!(["B"]));
    assert_eq!(one["sources"], json!(false), "there is no history to mark");
    panel.path = "  ".to_string();
    assert_eq!(panel.export_request(&names), None);
}

#[test]
fn an_existing_file_is_replaced_only_after_a_yes() {
    let mut panel = panel();
    let request = panel.export_request(&[]).unwrap();
    let failed = json!({"state": "failed",
        "error": {"code": "target_exists", "message": "the file already exists"}});
    run_job(&mut panel, request.clone(), failed);
    assert_eq!(panel.export_outcome, None);
    let again = panel.overwrite.clone().expect("a question");
    assert_eq!(again.params()["overwrite"], json!(true));
    assert_eq!(request.params()["overwrite"], json!(false));

    let request = panel.export_settings_request().unwrap();
    let now = Instant::now();
    let sent = panel.start(request, now).unwrap();
    assert_eq!(panel.overwrite, None, "a new export drops the old question");
    panel.reply(&sent, fail("target_exists", "exists"), now);
    assert_eq!(
        panel.overwrite.as_ref().unwrap().params(),
        json!({"path": home_file("clipmonger-settings.toml"), "overwrite": true})
    );
}

#[test]
fn a_job_is_asked_about_on_a_timer_until_it_ends() {
    let mut panel = panel();
    let now = Instant::now();
    let request = panel.export_request(&[]).unwrap();
    let sent = panel.start(request.clone(), now).unwrap();
    assert_eq!(panel.start(request, now), None, "one at a time");
    assert_eq!(panel.poll(now), None, "no job yet");
    panel.reply(&sent, Ok(json!({"job": 3})), now);
    let ask = panel.poll(now).unwrap();
    assert_eq!(panel.poll(now), None, "one question at a time");
    let running = json!({"state": "running", "done": 1, "total": 4});
    panel.reply(&ask, Ok(running), now);
    assert_eq!(panel.busy.as_ref().unwrap().done, 1);
    assert_eq!(panel.poll(now), None, "not before the timer");
    let later = now + POLL_EVERY;
    let ask = panel.poll(later).unwrap();
    panel.reply(&ask, Ok(done(json!({"history": 4}))), later);
    assert!(panel.busy.is_none());
    assert_eq!(panel.poll(later + POLL_EVERY), None, "polling stops");
    assert!(
        matches!(&panel.export_outcome, Some((false, Outcome::Done(_, result))) if result["history"] == 4)
    );
}

#[test]
fn polling_stops_when_the_service_no_longer_knows_the_job() {
    let mut panel = panel();
    let now = Instant::now();
    let request = panel.export_request(&[]).unwrap();
    let sent = panel.start(request, now).unwrap();
    panel.reply(&sent, Ok(json!({"job": 3})), now);
    let ask = panel.poll(now).unwrap();
    panel.reply(&ask, fail("not_found", "no such job"), now);
    assert!(panel.busy.is_none());
    assert_eq!(
        panel.export_outcome,
        Some((false, Outcome::Failed("no such job".to_string())))
    );
}

#[test]
fn cancel_waits_for_the_job_number_and_is_sent_once() {
    let mut panel = panel();
    let now = Instant::now();
    let request = panel.export_request(&[]).unwrap();
    let sent = panel.start(request, now).unwrap();
    assert_eq!(panel.cancel(), None, "the job has no number yet");
    let followup = panel.reply(&sent, Ok(json!({"job": 9})), now);
    assert_eq!(followup.send, Some(Request::Cancel(9)));
    assert_eq!(panel.cancel(), None);
    let ask = panel.poll(now).unwrap();
    let cancelled = json!({"state": "cancelled",
        "error": {"code": "cancelled", "message": "cancelled"}});
    panel.reply(&ask, Ok(cancelled), now);
    assert_eq!(
        panel.export_outcome,
        Some((false, Outcome::Cancelled("cancelled".to_string())))
    );
}

#[test]
fn import_is_offered_only_for_the_summary_on_screen() {
    let mut panel = panel();
    assert_eq!(panel.import_request(), None);
    checked(&mut panel, "/f.zip", plan_reply(2, true));
    let import = panel.import_request().unwrap();
    assert_eq!(import.method(), "transfer.apply");
    assert_eq!(
        import.params(),
        json!({"path": "/f.zip", "digest": "abc", "settings": false, "settings_digest": null})
    );
    // Another path, or the box ticked and not yet checked again.
    panel.import_path = "/g.zip".to_string();
    assert_eq!(panel.import_request(), None);
    panel.import_path = "/f.zip".to_string();
    panel.apply_settings = true;
    assert_eq!(panel.import_request(), None);
    let again = panel.recheck_request().unwrap();
    assert_eq!(again.params(), json!({"path": "/f.zip", "settings": true}));
    let now = Instant::now();
    panel.start(again.clone(), now).unwrap();
    assert!(panel.checked.is_some(), "the old summary stays meanwhile");
    assert_eq!(panel.import_request(), None);
    panel.reply(&again, Ok(json!({"job": 8})), now);
    let ask = panel.poll(now).unwrap();
    panel.reply(&ask, Ok(done(plan_reply(1, true))), now);
    assert_eq!(
        panel.import_request().unwrap().params()["settings"],
        json!(true)
    );
}

#[test]
fn a_summary_with_nothing_to_add_cannot_be_imported() {
    let mut panel = panel();
    checked(&mut panel, "/f.zip", plan_reply(0, true));
    assert_eq!(panel.import_request(), None, "settings are not ticked");
}

#[test]
fn a_finished_or_failed_import_reads_the_settings_again_only_if_they_were_in_it() {
    for (settings, end, refresh) in [
        (false, done(json!({})), None),
        (true, done(json!({})), Some(vec!["history.max_items"])),
        (
            true,
            json!({"state": "failed", "error": {"code": "bad_file",
                "message": "the settings were applied, but no clips were imported: x"}}),
            Some(vec!["history.max_items"]),
        ),
    ] {
        let mut panel = panel();
        checked(&mut panel, "/f.zip", plan_reply(2, true));
        if settings {
            panel.apply_settings = true;
            let again = panel.recheck_request().unwrap();
            run_job(&mut panel, again, done(plan_reply(2, true)));
        }
        let import = panel.import_request().unwrap();
        let followup = run_job(&mut panel, import, end);
        let refresh: Option<Vec<String>> =
            refresh.map(|keys| keys.into_iter().map(str::to_string).collect());
        assert_eq!(followup.refresh, refresh);
        assert_eq!(panel.checked, None, "a summary is imported once");
        assert!(!panel.apply_settings);
        assert!(panel.import_outcome.is_some());
    }
}

#[test]
fn a_settings_file_is_listed_first_and_applied_on_a_yes() {
    let mut panel = panel();
    panel.import_path = "/s.TOML".to_string();
    let check = panel.check_request().unwrap();
    assert_eq!(check.method(), "config.import");
    assert_eq!(check.params(), json!({"path": "/s.TOML", "dry_run": true}));
    let now = Instant::now();
    panel.start(check.clone(), now).unwrap();
    let listed = json!({"changes": [{"key": "privacy.strict"}], "digest": "d"});
    let followup = panel.reply(&check, Ok(listed), now);
    assert_eq!(followup.refresh, None);
    let apply = panel.import_request().unwrap();
    assert_eq!(
        apply.params(),
        json!({"path": "/s.TOML", "digest": "d", "dry_run": false})
    );
    panel.start(apply.clone(), now).unwrap();
    let applied = json!({"changes": [{"key": "privacy.strict"}]});
    let followup = panel.reply(&apply, Ok(applied), now);
    assert_eq!(followup.refresh, Some(vec!["privacy.strict".to_string()]));
}

#[test]
fn a_group_is_exported_alone_to_a_file_named_after_it() {
    let mut panel = panel();
    panel.sources = true;
    panel.export_group("Work: a/b");
    let names = vec!["Work: a/b".to_string()];
    let params = panel.export_request(&names).unwrap().params();
    assert_eq!(
        params,
        json!({"path": home_file("clipmonger-Work_ a_b.zip"), "history": false,
            "permanents": ["Work: a/b"], "settings": false, "sources": false, "overwrite": false})
    );
    assert!(panel.reveal);
    assert_eq!(
        panel.export_request(&[]),
        panel.export_request(&names),
        "groups not listed yet"
    );
}

#[test]
fn a_file_name_from_a_group_name_is_safe() {
    assert_eq!(file_stem("../.."), "_");
    assert_eq!(file_stem(" .. "), "group");
    assert_eq!(file_stem("a\\b\n\"c\"<>|?*"), "a_b__c______");
    assert_eq!(file_stem("Ünïcode 1.2"), "Ünïcode 1.2");
    assert!(file_stem(&"ä".repeat(200)).len() <= FILE_STEM_MAX);
}

#[test]
fn every_call_reaches_the_service_and_comes_back_as_its_own_event() {
    use crate::ipc_bridge::{Bridge, Transport, UiCmd, UiEvent};
    use std::sync::{Arc, Mutex};

    type Calls = Arc<Mutex<Vec<(String, Value)>>>;
    struct Record(Calls);
    impl Transport for Record {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, IpcError> {
            let mut calls = self.0.lock().unwrap();
            calls.push((method.to_string(), params.clone()));
            Err(IpcError::new("backend", "refused".to_string()))
        }
    }

    let path = || "/p".to_string();
    let digest = || "d".to_string();
    let calls: Calls = Arc::default();
    let (cmds, events) = Bridge::spawn(Box::new(Record(Arc::clone(&calls))));
    let cases = [
        (
            Request::Apply {
                path: path(),
                digest: digest(),
                settings: true,
                settings_digest: Some("s".to_string()),
            },
            "transfer.apply",
            json!({"path": "/p", "digest": "d", "settings": true, "settings_digest": "s"}),
        ),
        (
            Request::Plan {
                path: path(),
                settings: false,
            },
            "transfer.plan",
            json!({"path": "/p", "settings": false}),
        ),
        (
            Request::ApplySettings {
                path: path(),
                digest: digest(),
            },
            "config.import",
            json!({"path": "/p", "digest": "d", "dry_run": false}),
        ),
        (Request::Status(4), "transfer.status", json!({"job": 4})),
        (Request::Cancel(4), "transfer.cancel", json!({"job": 4})),
    ];
    for (request, method, params) in cases {
        cmds.send(UiCmd::Transfer(request.clone())).unwrap();
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(&event, UiEvent::Transfer(sent, Err(_)) if *sent == request),
            "{event:?}"
        );
        assert_eq!(
            calls.lock().unwrap().pop(),
            Some((method.to_string(), params))
        );
    }
    let reset = crate::reset_panel::Request {
        keys: Some(vec!["popup.layout".to_string()]),
        privacy_lists: false,
        dry_run: true,
        digest: None,
    };
    cmds.send(UiCmd::ConfigReset(reset.clone())).unwrap();
    let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(&event, UiEvent::ConfigReset(sent, Err(_)) if *sent == reset));
    assert_eq!(
        calls.lock().unwrap().pop(),
        Some((
            "config.reset".to_string(),
            json!({"keys": ["popup.layout"], "privacy_lists": false, "dry_run": true})
        ))
    );
}

#[test]
fn an_import_with_settings_names_the_list_it_confirms() {
    let mut panel = panel();
    checked(&mut panel, "/f.zip", plan_reply(1, false));
    panel.apply_settings = true;
    let again = panel.recheck_request().unwrap();
    let mut reply = plan_reply(1, true);
    reply["settings"]["digest"] = json!("file.plan");
    run_job(&mut panel, again, done(reply));
    assert_eq!(
        panel.import_request().unwrap().params()["settings_digest"],
        json!("file.plan")
    );
}
