use super::*;
fn request(value: Value) -> Request {
    serde_json::from_value(value).unwrap()
}
struct TestHome {
    root: tempfile::TempDir,
    home: PathBuf,
}
impl TestHome {
    fn path(&self) -> &Path {
        &self.home
    }
}
fn active() -> (TestHome, Supervisor) {
    let root = tempfile::tempdir().unwrap();
    let home = TestHome {
        home: root.path().join("kitchens/test"),
        root,
    };
    fs::create_dir_all(home.path()).unwrap();
    fs::write(
        home.path().join("project.json"),
        json!({"name":"test","cwd":home.path()}).to_string(),
    )
    .unwrap();
    let mut s = Supervisor::new(
        home.path().into(),
        Box::new(crate::host::Multiplexer::new(home.path()).unwrap()),
    )
    .unwrap();
    s.state.agents.insert("eng".into(),serde_json::from_value(json!({"name":"eng","role":"eng","cwd":home.path(),"execution":"main-session","handle":{"Terminal":platform::Process::capture(std::process::id()).unwrap()},"socket":null,"ready":true,"busy":true,"prompt":"p1","ticket_prompt":"p1","active":"t1"})).unwrap());
    s.state.tickets.push(Ticket {
        id: "t1".into(),
        cook: "eng".into(),
        text: "work".into(),
        status: "delivered".into(),
        origin: None,
        reply_to: None,
        queued_at: None,
    });
    (home, s)
}
#[allow(dead_code)]
mod codex_mock {
    include!("../../tests/support/codex.rs");
}
#[test]
fn status_metadata_has_names_states_ids_and_times_but_no_text() {
    let (_home, mut s) = active();
    s.state.agents.insert("sous".into(), serde_json::from_value(json!({"name":"sous","role":"sous","cwd":"/w","execution":"sous-session","handle":{"Terminal":platform::Process::capture(std::process::id()).unwrap()},"socket":null,"ready":true,"busy":false})).unwrap());
    s.state.tickets[0].text = "SECRET TICKET TEXT".into();
    s.state.tickets[0].queued_at = Some(1_795_000_000);
    s.state.tickets.push(Ticket {
        id: "t2abcdefg".into(),
        cook: "sous".into(),
        text: "SECRET FROM AFAR".into(),
        status: "queued".into(),
        origin: Some("/k/kitchens/other-kitchen".into()),
        reply_to: None,
        queued_at: Some(1_795_000_100),
    });
    s.state
        .report("t1", "SECRET REPORT TEXT".into(), "completed");
    let v = s
        .command(&request(json!({"op":"status-metadata"})))
        .unwrap();
    let text = v.to_string();
    for secret in ["SECRET", "work", "prompt", "screen", "text"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        keys(&v),
        ["agents", "kitchen_id", "reports", "sous", "tickets"]
    );
    assert_eq!(
        keys(&v["agents"][0]),
        ["busy", "name", "role", "sous", "state"]
    );
    assert_eq!(
        keys(&v["tickets"][0]),
        ["first_seen", "from", "id", "state", "to"]
    );
    assert_eq!(
        keys(&v["reports"][0]),
        ["first_seen", "from", "id", "outcome", "ticket", "to"]
    );
    let eng = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "eng")
        .unwrap();
    assert_eq!(
        (eng["busy"].clone(), eng["sous"].clone()),
        (json!(true), json!("sous"))
    );
    let sous = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "sous")
        .unwrap();
    assert_eq!(sous["sous"], Value::Null);
    assert_eq!(
        v["tickets"][0],
        json!({"id":"t1","from":"sous","to":"eng","state":"completed","first_seen":1_795_000_000u64})
    );
    assert_eq!(
        v["tickets"][1],
        json!({"id":"t2abcdef","from":"kitchen:other-kitchen","to":"sous","state":"queued","first_seen":1_795_000_100u64})
    );
    assert_eq!(
        (
            v["reports"][0]["from"].clone(),
            v["reports"][0]["to"].clone(),
            v["reports"][0]["ticket"].clone()
        ),
        (json!("eng"), json!("sous"), json!("t1"))
    );
    assert!(v["reports"][0]["first_seen"].as_u64().is_some());
}

#[test]
fn close_is_not_stopped_when_codex_retirement_fails() {
    for archived in [true, false] {
        let (home, mut s) = active();
        let path = home.path().join("codex.sock");
        let mock = codex_mock::Server::start(&path);
        if !archived {
            mock.reject(&["thread/archive"]);
        }
        s.codex = codex::Runtime::for_test(&path);
        let a = s.state.agents.get_mut("eng").unwrap();
        a.backend = Backend::Codex;
        a.handle = Handle::Starting;
        a.session = Some("thread-1".into());
        a.prompt = None;
        let response = s.command(&request(json!({"op":"close"}))).unwrap();
        assert_eq!(response["stopped"], archived, "{response}");
        if !archived {
            assert!(
                response["warnings"]
                    .to_string()
                    .contains("thread/archive failed"),
                "{response}"
            );
        }
    }
}
#[test]
fn clock_out_stops_the_ui_created_by_buffered_bootstrap() {
    struct RecordingHost(std::rc::Rc<std::cell::RefCell<Vec<String>>>);
    impl Host for RecordingHost {
        fn start(&mut self, _: &crate::session::Launch) -> Result<String> {
            self.0.borrow_mut().push("start".into());
            Ok("ui".into())
        }
        fn stop(&mut self, handle: &str) -> Result<()> {
            self.0.borrow_mut().push(format!("stop:{handle}"));
            Ok(())
        }
        fn alive(&mut self, _: &str) -> bool {
            true
        }
        fn view(&self, _: &str) -> String {
            String::new()
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }
    let (home, mut s) = active();
    let path = home.path().join("codex.sock");
    let _mock = codex_mock::Server::start(&path);
    fs::write(
        s.home.join("project.json"),
        serde_json::to_vec(&json!({"name":"test","cwd":home.path()})).unwrap(),
    )
    .unwrap();
    s.codex = codex::Runtime::for_test(&path);
    let eng = s.state.agents["eng"].clone();
    let thread = s
        .codex
        .client()
        .unwrap()
        .start_thread(&eng, json!({}))
        .unwrap();
    let a = s.state.agents.get_mut("eng").unwrap();
    a.backend = Backend::Codex;
    a.handle = Handle::Starting;
    a.session = Some(thread);
    a.active = None;
    a.ticket_prompt = None;
    let turn = s
        .codex
        .client()
        .unwrap()
        .start_turn(a, "bootstrap", &[])
        .unwrap();
    a.prompt = Some(turn);
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    s.host = Box::new(RecordingHost(calls.clone()));
    s.command(&request(json!({"op":"clock-out","name":"eng"})))
        .unwrap();
    assert_eq!(*calls.borrow(), ["start", "stop:ui"]);
    assert!(!s.state.agents.contains_key("eng"));
}
#[test]
fn fixture_wiki_is_owned_and_removed() {
    let (home, s) = active();
    fs::write(
        s.home.join("project.json"),
        serde_json::to_vec(&json!({"name":"test","cwd":s.home})).unwrap(),
    )
    .unwrap();
    let wiki = crate::project::wiki(&s.home).unwrap().0;
    assert!(wiki.starts_with(home.root.path()));
    assert!(wiki.is_dir());
    drop(s);
    drop(home);
    assert!(!wiki.exists());
}
#[test]
fn dead_cook_before_checkin_interrupts_accepted_work() {
    let (_home, mut s) = active();
    let a = s.state.agents.get_mut("eng").unwrap();
    a.handle = Handle::Hosted("missing".into());
    a.ready = false;
    a.active = None;
    s.state.tickets[0].status = "queued".into();
    s.tick().unwrap();
    assert_eq!(s.state.tickets[0].status, "interrupted");
}
#[test]
fn dead_resumed_claude_preserves_queue_before_checkin() {
    let (_home, mut s) = active();
    let a = s.state.agents.get_mut("eng").unwrap();
    a.handle = Handle::Hosted("missing".into());
    a.ready = false;
    a.session = Some("saved-conversation".into());
    a.startup_deadline = Some(crate::pause::now() + 30);
    let mut queued = s.state.tickets[0].clone();
    queued.id = "queued".into();
    queued.status = "queued".into();
    s.state.tickets.push(queued);
    for _ in 0..2 {
        s.last_liveness = None;
        s.tick().unwrap();
        assert_eq!(s.state.tickets[0].status, "interrupted");
        assert_eq!(s.state.tickets[1].status, "queued");
        let a = &s.state.agents["eng"];
        assert!(!a.ready && !a.busy);
        assert!(a.active.is_none() && a.prompt.is_none() && a.ticket_prompt.is_none());
    }
    assert_eq!(s.state.reports.len(), 1);
}
#[test]
fn buffered_completion_survives_clock_out() {
    let (home, mut s) = active();
    s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted("missing".into());
    fs::write(home.path().join("events/1.json"), serde_json::to_vec(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"done"}})).unwrap()).unwrap();
    s.command(&request(json!({"op":"clock-out","name":"eng"})))
        .unwrap();
    assert_eq!(s.state.reports[0].outcome, "completed");
}
#[test]
#[ignore = "live host check: requires the installed session host"]
fn close_waits_after_host_pane_disappears() {
    let (home, mut s) = active();
    fs::create_dir_all(home.path().join("agents/native")).unwrap();
    let launch = crate::session::Launch {
        program: "/usr/bin/python3".into(),
        args: vec!["-c".into(), "import pathlib, signal, sys, time\np=pathlib.Path(sys.argv[1])\ndef stop(*args):\n time.sleep(0.3)\n (p/'finished').touch()\n sys.exit(0)\nsignal.signal(signal.SIGHUP, stop)\nsignal.signal(signal.SIGTERM, stop)\nprint('READY: delayed-exit agent', flush=True)\n(p/'ready').touch()\ntime.sleep(15)".into(), home.root.path().display().to_string()],
        env: std::collections::BTreeMap::from([("KITCHEN_EXECUTION".into(), "native".into()), ("KITCHEN_INSTANCE".into(), home.path().display().to_string())]),
        cwd: home.path().into(),
    };
    let handle = s.host.start(&launch).unwrap();
    s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted(handle.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !home.root.path().join("ready").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("{}", s.host.screen(&handle, false).unwrap());
    let process = s.host.process(&handle).unwrap();
    let response = s.command(&request(json!({"op":"close"}))).unwrap();
    println!(
        "close result: {response}; process alive: {}",
        process.alive()
    );
    assert!(home.root.path().join("finished").exists());
    assert!(!process.alive());
    assert_eq!(response["warnings"], json!([]));
}
#[test]
fn close_waits_for_agent_exit_and_reports_survivors() {
    for (operation, slow) in [
        ("close", false),
        ("close", true),
        ("suspend", false),
        ("suspend", true),
    ] {
        let (home, mut s) = active();
        let script = "import pathlib, signal, sys, time\np=pathlib.Path(sys.argv[1])\ndef stop(*args):\n time.sleep(float(sys.argv[2]))\n (p/'finished').touch()\n sys.exit(0)\nsignal.signal(signal.SIGTERM, stop)\n(p/'ready').touch()\ntime.sleep(15)";
        let mut child = std::process::Command::new("python3")
            .args(["-c", script])
            .arg(home.root.path())
            .arg(if slow { "10" } else { "0.3" })
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !home.root.path().join("ready").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        s.state.agents.get_mut("eng").unwrap().handle =
            Handle::Terminal(platform::Process::capture(child.id()).unwrap());
        let start = std::time::Instant::now();
        let response = s.command(&request(json!({"op":operation}))).unwrap();
        let finished = home.root.path().join("finished").exists();
        let exited = child.try_wait().unwrap().is_some();
        let _ = child.kill();
        child.wait().unwrap();
        if operation == "close" {
            assert_eq!(response["stopped"], !slow);
        }
        if slow {
            assert!(start.elapsed() < Duration::from_secs(5));
            assert!(
                response["warnings"].as_array().unwrap().iter().any(|w| w
                    .as_str()
                    .unwrap()
                    .contains("eng")
                    && w.as_str().unwrap().contains("still running"))
            );
        } else {
            assert!(
                finished && exited,
                "close returned while the agent could still write"
            );
            // Close interrupts the cook's ticket, and its report goes with the deleted kitchen.
            let unread = ["1 unread report was deleted with the kitchen"];
            let expected = if operation == "close" {
                &unread[..]
            } else {
                &[]
            };
            assert_eq!(response["warnings"], json!(expected));
        }
    }
}
#[test]
fn close_drains_completion_written_during_stop() {
    struct CompletingHost(PathBuf);
    impl Host for CompletingHost {
        fn start(&mut self, _: &crate::session::Launch) -> Result<String> {
            unreachable!()
        }
        fn alive(&mut self, _: &str) -> bool {
            true
        }
        fn view(&self, _: &str) -> String {
            String::new()
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
        fn stop(&mut self, _: &str) -> Result<()> {
            fs::write(
                self.0.join("events/stop.json"),
                serde_json::to_vec(
                    &json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"completed during stop"}}),
                )?,
            )?;
            Ok(())
        }
    }
    let (home, mut s) = active();
    s.host = Box::new(CompletingHost(home.path().into()));
    s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted("eng".into());
    s.command(&request(json!({"op":"close"}))).unwrap();
    assert_eq!(s.state.reports.len(), 1);
    assert_eq!(s.state.reports[0].outcome, "completed");
    assert_eq!(s.state.reports[0].text, "completed during stop");
    assert!(!home.path().join("events/stop.json").exists());
}
#[test]
fn spooled_completion_survives_retirement_and_replacement() {
    for operation in ["clock-out", "close", "hire"] {
        let (home, mut s) = active();
        s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted("missing".into());
        fs::write(home.path().join("events/stop.json"), serde_json::to_vec(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"completed before retirement"}})).unwrap()).unwrap();
        if operation == "hire" {
            let _ = s.add(
                "eng",
                "eng",
                home.path().join("missing-directory"),
                None,
                Profile {
                    backend: Backend::Claude,
                    model: None,
                    effort: None,
                    permissions: Permissions::Auto,
                },
            );
        } else {
            s.command(&request(json!({"op":operation,"name":"eng"})))
                .unwrap();
        }
        assert_eq!(s.state.reports.len(), 1, "{operation}");
        assert_eq!(s.state.reports[0].outcome, "completed", "{operation}");
        assert_eq!(s.state.reports[0].text, "completed before retirement");
        assert!(!home.path().join("events/stop.json").exists());
    }
}
#[test]
fn replay_uses_recorded_reset_time() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","recorded_at":1795017600u64,"payload":{"session_id":"main-session","hook_event_name":"StopFailure","prompt_id":"p1","error_details":"resets at 17:00 UTC"}}), "test-event");
    assert_eq!(s.state.agents["eng"].pause_until, Some(1795021200));
}
#[test]
fn report_prefixes_are_unambiguous_and_ids_remain_full() {
    let (_home, mut s) = active();
    s.state.report("t1", "first".into(), "completed");
    assert_eq!(s.state.reports[0].id.len(), 32);
    s.state.reports[0].id = "12345678a00000000000000000000000".into();
    let mut second = s.state.reports[0].clone();
    second.id = "12345678b00000000000000000000000".into();
    s.state.reports.push(second);
    assert_eq!(
        s.state.reports[0].public(&s.state.reports)["id"],
        "12345678a"
    );
    assert!(
        s.command(&request(json!({"op":"reports","ack":"12345678"})))
            .is_err()
    );
    s.command(&request(json!({"op":"reports","ack":"12345678b000"})))
        .unwrap();
    assert!(!s.state.reports[0].acknowledged);
    assert!(s.state.reports[1].acknowledged);
}
struct CountingHost(std::rc::Rc<std::cell::Cell<usize>>, bool);
impl Host for CountingHost {
    fn start(&mut self, _: &crate::session::Launch) -> Result<String> {
        unreachable!()
    }
    fn alive(&mut self, _: &str) -> bool {
        self.0.set(self.0.get() + 1);
        self.1
    }
    fn stop(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn view(&self, _: &str) -> String {
        String::new()
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
}
#[test]
fn liveness_checks_run_on_slow_beat() {
    let (_home, mut s) = active();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    s.host = Box::new(CountingHost(calls.clone(), true));
    s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted("live".into());
    for _ in 0..20 {
        s.tick().unwrap();
    }
    assert_eq!(calls.get(), 1);
    s.last_liveness = Some(std::time::Instant::now() - Duration::from_secs(4));
    s.tick().unwrap();
    assert_eq!(calls.get(), 2);
}
#[test]
fn manual_turn_reports_without_discarding_ticket() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"manual","prompt":"head chef request"}}), "test-event");
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"manual","last_assistant_message":"manual answer"}}), "test-event");
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    assert_eq!(s.state.reports[0].text, "manual answer");
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"ticket answer"}}), "test-event");
    assert_eq!(s.state.reports.len(), 2);
    assert_eq!(s.state.reports[1].text, "ticket answer");
}
#[test]
fn session_switch_preserves_queued_work() {
    let (_home, mut s) = active();
    s.state.agents.get_mut("eng").unwrap().socket = Some("/tmp/owner.sock".into());
    s.state.agents.get_mut("eng").unwrap().active = None;
    s.state.tickets[0].status = "queued".into();
    s.state
        .block("eng", "permission".into(), "waiting for approval".into());
    s.hook(&json!({"execution":"main-session","socket":"/tmp/owner.sock","payload":{"session_id":"main-session","hook_event_name":"SessionStart"}}), "same-session");
    assert!(s.state.agents["eng"].blocked.is_some());
    s.hook(&json!({"execution":"main-session","socket":"/tmp/owner.sock","payload":{"session_id":"main-session","hook_event_name":"SessionEnd","reason":"clear"}}), "test-event");
    s.hook(&json!({"execution":"main-session","socket":"/tmp/owner.sock","payload":{"session_id":"new-session","hook_event_name":"SessionStart"}}), "test-event");
    assert!(s.state.agents["eng"].ready);
    assert!(s.state.agents["eng"].prompt.is_none());
    assert!(s.state.agents["eng"].blocked.is_none());
    assert_eq!(s.state.tickets[0].status, "queued");
}
#[test]
fn failed_send_frees_cook_for_later_work() {
    let (_home, mut s) = active();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    s.host = Box::new(CountingHost(calls, true));
    let a = s.state.agents.get_mut("eng").unwrap();
    a.handle = Handle::Hosted("live".into());
    a.busy = false;
    a.active = None;
    a.socket = Some(s.home.join("missing.sock"));
    s.state.tickets[0].status = "queued".into();
    s.tick().unwrap();
    assert!(!s.state.agents["eng"].busy);
    assert_eq!(s.state.reports[0].outcome, "interrupted");
}
#[test]
fn expired_pause_releases_cook() {
    let (_home, mut s) = active();
    let mut value = serde_json::to_value(&s.state.agents["eng"]).unwrap();
    value["paused"] = json!("limit");
    value["pause_until"] = json!(1);
    s.state
        .agents
        .insert("eng".into(), serde_json::from_value(value).unwrap());
    s.tick().unwrap();
    assert!(s.state.agents["eng"].paused.is_none());
}
#[test]
fn failure_retires_ticket_after_an_unrelated_prompt() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"manual","prompt":"unrelated"}}), "test-event");
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"StopFailure","prompt_id":"p1","error":"failed"}}), "test-event");
    assert_eq!(s.state.tickets[0].status, "paused");
    assert!(s.state.agents["eng"].active.is_none());
    assert_eq!(s.state.agents["eng"].prompt.as_deref(), Some("manual"));
}
#[test]
fn context_backfill_requires_the_reports_originating_execution() {
    for mode in ["replacement", "matching", "legacy"] {
        let (_home, mut s) = active();
        s.state.report("t1", "tracked".into(), "completed");
        s.state
            .untracked("eng", "manual".into(), "untracked".into(), "completed");
        s.save().unwrap();
        let mut saved: Value =
            serde_json::from_slice(&fs::read(s.home.join("state.json")).unwrap()).unwrap();
        if mode == "legacy" {
            for report in saved["reports"].as_array_mut().unwrap() {
                report.as_object_mut().unwrap().remove("execution");
            }
        }
        s.state = serde_json::from_value(saved).unwrap();
        if mode == "replacement" {
            s.state.agents.get_mut("eng").unwrap().execution = "replacement".into();
        }
        let directory = s.home.join("agents").join(&s.state.agents["eng"].execution);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("context.json"), br#"{"percent":42.5}"#).unwrap();
        s.drain_events().unwrap();
        for report in &s.state.reports {
            assert_eq!(
                report.context.as_ref().and_then(|c| c.percent),
                (mode == "matching").then_some(42.5),
                "{mode}"
            );
            let saved = serde_json::to_value(report).unwrap();
            assert_eq!(
                saved["execution"],
                if mode == "legacy" {
                    Value::Null
                } else {
                    json!("main-session")
                }
            );
        }
    }
}
#[test]
fn notification_uses_current_context_without_rewriting_snapshot() {
    let (home, mut s) = active();
    s.state.agents.get_mut("eng").unwrap().context =
        Some(serde_json::from_value(json!({"percent":10.0})).unwrap());
    s.state.report("t1", "first report".into(), "completed");
    s.state.agents.get_mut("eng").unwrap().context =
        Some(serde_json::from_value(json!({"percent":77.0})).unwrap());
    let socket = home.path().join("inbox.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut sous = s.state.agents["eng"].clone();
    sous.name = "sous".into();
    sous.socket = Some(socket);
    sous.session = Some("sous-session".into());
    s.state.agents.insert("sous".into(), sous);
    s.tick().unwrap();
    let (stream, _) = listener.accept().unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let notification: Value = serde_json::from_str(&line).unwrap();
    assert!(
        notification["message"]["content"]
            .as_str()
            .unwrap()
            .contains("ctx=77%")
    );
    assert_eq!(
        s.state.reports[0].context.as_ref().unwrap().percent,
        Some(10.0)
    );
}
#[test]
fn stopped_agent_message_offers_hiring_only_for_cooks() {
    for (name, expected) in [
        (
            "eng",
            "Cook eng isn't running. Hire it again with kitchen hire eng.",
        ),
        (
            "sous",
            "The sous isn't running. Start it in the background with kitchen --kitchen-id test open --resume --detach.",
        ),
    ] {
        let (_home, mut s) = active();
        fs::write(
            s.home.join("project.json"),
            json!({"name":"demo app","cwd":"/tmp"}).to_string(),
        )
        .unwrap();
        let mut agent = s.state.agents.remove("eng").unwrap();
        agent.name = name.into();
        agent.handle = Handle::Hosted("missing".into());
        s.state.agents.insert(name.into(), agent);
        let error = s
            .command(&request(
                json!({"op":"ticket","name":name,"text":"request"}),
            ))
            .unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}
#[test]
fn promptless_failures_use_spool_identity_across_replay() {
    for tracked in [false, true] {
        let (home, mut s) = active();
        if !tracked {
            let a = s.state.agents.get_mut("eng").unwrap();
            a.active = None;
            a.ticket_prompt = None;
            a.prompt = None;
        }
        let event = json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"StopFailure","error":"failed"}});
        let path = home.path().join("events/failure-one.json");
        fs::write(&path, serde_json::to_vec(&event).unwrap()).unwrap();
        s.drain_events().unwrap();
        assert_eq!(s.state.reports.len(), 1, "tracked={tracked}");
        assert_eq!(
            s.state.reports[0].prompt.as_deref(),
            Some("failure-one.json")
        );
        s.state =
            serde_json::from_slice(&fs::read(home.path().join("state.json")).unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(&event).unwrap()).unwrap();
        s.drain_events().unwrap();
        assert_eq!(s.state.reports.len(), 1, "saved event replayed");
        fs::write(
            home.path().join("events/failure-two.json"),
            serde_json::to_vec(&event).unwrap(),
        )
        .unwrap();
        s.drain_events().unwrap();
        assert_eq!(s.state.reports.len(), 2, "new promptless failure lost");
    }
}
#[test]
fn accepted_promptless_failure_clears_the_prompt_and_block() {
    let (_home, mut s) = active();
    s.state
        .block("eng", "permission".into(), "waiting for approval".into());
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"StopFailure","prompt_id":"stale","error":"failed"}}), "stale-failure");
    assert!(s.state.agents["eng"].blocked.is_some());
    let failure = json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"StopFailure","error":"failed"}});
    s.hook(&failure, "promptless-failure");
    assert!(s.state.agents["eng"].prompt.is_none());
    assert!(s.state.agents["eng"].blocked.is_none());
    assert!(s.state.agents["eng"].paused.is_some());
    assert_eq!(s.state.reports[0].outcome, "paused");
    s.state
        .block("eng", "new-permission".into(), "another approval".into());
    s.hook(&failure, "promptless-failure");
    assert!(s.state.agents["eng"].blocked.is_some());
}
#[test]
fn failure_pauses_queue_and_preserves_reset_message() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"StopFailure","prompt_id":"p1","error":"rate_limit","error_details":"Limit reached; resets at 17:00 UTC"}}), "test-event");
    assert_eq!(s.state.reports.len(), 1);
    assert!(s.state.reports[0].text.contains("resets at 17:00 UTC"));
    assert!(serde_json::to_value(&s.state.agents["eng"]).unwrap()["paused"].is_string());
}
#[test]
fn background_work_does_not_hold_the_queue() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","background_tasks":[{"id":"bg","type":"shell","status":"running"}],"last_assistant_message":"server started"}}), "test-event");
    assert_eq!(s.state.reports.len(), 1);
    assert!(s.state.reports[0].text.contains("server started"));
    assert!(s.state.reports[0].text.contains("Background work"));
    assert!(!s.state.agents["eng"].busy);
    assert!(s.state.agents["eng"].active.is_none());
}
#[test]
fn unrelated_prompt_before_ticket_marker_does_not_bind_or_cancel() {
    let (_home, mut s) = active();
    s.state.agents.get_mut("eng").unwrap().prompt = None;
    s.state.agents.get_mut("eng").unwrap().ticket_prompt = None;
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"other","prompt":"unrelated"}}), "test-event");
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"other","last_assistant_message":"not the ticket"}}), "test-event");
    assert_eq!(s.state.reports.len(), 1);
    assert!(s.state.reports[0].ticket.is_none());
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"ticket","prompt":"Kitchen ticket t1\nwork"}}), "test-event");
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"ticket","last_assistant_message":"real report"}}), "test-event");
    assert_eq!(s.state.reports[1].text, "real report");
}
#[test]
fn nested_and_replaced_sessions_cannot_complete_ticket() {
    let (_home, mut s) = active();
    for (execution, session) in [("main-session", "nested"), ("old-session", "old-session")] {
        s.hook(&json!({"execution":execution,"payload":{"session_id":session,"hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"wrong"}}), "test-event");
    }
    assert!(s.state.reports.is_empty());
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
}
struct ScreenHost {
    screen: std::rc::Rc<std::cell::RefCell<String>>,
    reads: std::rc::Rc<std::cell::Cell<usize>>,
    presses: std::rc::Rc<std::cell::Cell<usize>>,
}
impl Host for ScreenHost {
    fn start(&mut self, _: &crate::session::Launch) -> Result<String> {
        unreachable!()
    }
    fn alive(&mut self, _: &str) -> bool {
        true
    }
    fn stop(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn view(&self, _: &str) -> String {
        "test screen".into()
    }
    fn screen(&self, _: &str, _: bool) -> Result<String> {
        self.reads.set(self.reads.get() + 1);
        Ok(self.screen.borrow().clone())
    }
    fn press(&self, _: &str, _: &str) -> Result<()> {
        self.presses.set(self.presses.get() + 1);
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
}
#[test]
fn startup_attention_captures_once_and_stale_press_never_sends_a_key() {
    let (_home, mut s) = active();
    let screen = std::rc::Rc::new(std::cell::RefCell::new("Trust this folder?".into()));
    let reads = std::rc::Rc::new(std::cell::Cell::new(0));
    let presses = std::rc::Rc::new(std::cell::Cell::new(0));
    s.host = Box::new(ScreenHost {
        screen: screen.clone(),
        reads: reads.clone(),
        presses: presses.clone(),
    });
    let a = s.state.agents.get_mut("eng").unwrap();
    a.ready = false;
    a.handle = Handle::Hosted("popup".into());
    a.startup_deadline = Some(crate::pause::now() - 31);
    s.tick().unwrap();
    s.state
        .agents
        .get_mut("eng")
        .unwrap()
        .blocked
        .as_mut()
        .unwrap()
        .since -= 2;
    s.tick().unwrap();
    s.tick().unwrap();
    assert_eq!(s.state.reports.len(), 1);
    assert_eq!(reads.get(), 1);
    assert_eq!(
        s.state.reports[0].screen.as_deref(),
        Some("Trust this folder?")
    );
    assert!(s.state.agents["eng"].busy);
    assert!(s.state.agents["eng"].active.is_some());
    s.command(&request(
        json!({"op":"press","name":"eng","key":"Enter","expect":"Trust this folder?"}),
    ))
    .unwrap();
    *screen.borrow_mut() = "Ready".into();
    let error = s
        .command(&request(
            json!({"op":"press","name":"eng","key":"Enter","expect":"Trust this folder?"}),
        ))
        .unwrap_err();
    assert!(error.to_string().contains("STALE_SCREEN"));
    assert_eq!(presses.get(), 1);
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"SessionStart"}}), "test-event");
    assert!(s.state.agents["eng"].ready);
    assert!(s.state.agents["eng"].blocked.is_none());
    assert!(s.state.agents["eng"].startup_deadline.is_none());
}
#[test]
fn peek_and_status_agree_that_a_paused_cook_is_paused() {
    let (home, mut s) = active();
    fs::write(
        s.home.join("project.json"),
        serde_json::to_vec(&json!({"name":"test","cwd":home.path()})).unwrap(),
    )
    .unwrap();
    s.host = Box::new(ScreenHost {
        screen: std::rc::Rc::new(std::cell::RefCell::new("Rate limited".into())),
        reads: std::rc::Rc::new(std::cell::Cell::new(0)),
        presses: std::rc::Rc::new(std::cell::Cell::new(0)),
    });
    let a = s.state.agents.get_mut("eng").unwrap();
    a.handle = Handle::Hosted("popup".into());
    a.paused = Some("rate limited".into());
    let status = s.command(&request(json!({"op":"status"}))).unwrap();
    let peek = s
        .command(&request(json!({"op":"peek","name":"eng"})))
        .unwrap();
    assert_eq!(status["agents"][0]["state"], "paused", "{status}");
    assert_eq!(peek["state"], "paused", "{peek}");
}
#[test]
fn peek_reports_an_exited_hosted_cook_without_reading_its_screen() {
    struct DeadHost;
    impl Host for DeadHost {
        fn start(&mut self, _: &crate::session::Launch) -> Result<String> {
            unreachable!()
        }
        fn alive(&mut self, _: &str) -> bool {
            false
        }
        fn stop(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn view(&self, _: &str) -> String {
            String::new()
        }
        fn screen(&self, _: &str, _: bool) -> Result<String> {
            bail!("can't find pane")
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }
    let (_home, mut s) = active();
    s.host = Box::new(DeadHost);
    s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted("gone".into());
    let peek = s
        .command(&request(json!({"op":"peek","name":"eng"})))
        .unwrap();
    assert_eq!(peek["state"], "exited", "{peek}");
    assert_eq!(peek["lines"], json!([]), "{peek}");
}
#[test]
fn startup_attention_includes_only_this_cooks_queued_tickets() {
    let (_home, mut s) = active();
    let a = s.state.agents.get_mut("eng").unwrap();
    a.ready = false;
    a.active = None;
    a.startup_deadline = None;
    s.state.tickets[0].status = "queued".into();
    let mut second = s.state.tickets[0].clone();
    second.id = "t2".into();
    s.state.tickets.push(second.clone());
    second.id = "other-cook".into();
    second.cook = "other".into();
    s.state.tickets.push(second);
    s.state
        .block("eng", "startup".into(), "Waiting for startup".into());
    s.state
        .agents
        .get_mut("eng")
        .unwrap()
        .blocked
        .as_mut()
        .unwrap()
        .since -= 2;
    s.tick().unwrap();
    let text = &s.state.reports[0].text;
    println!("{text}");
    assert!(text.contains("Active ticket: none"));
    assert!(text.contains("Queued tickets: 2 (t1, t2)"));
    assert!(!text.contains("other-cook"));
}
#[test]
fn sous_never_gets_self_directed_blocked_reports() {
    for startup in [false, true] {
        let (_home, mut s) = active();
        let mut sous = s.state.agents.remove("eng").unwrap();
        sous.name = "sous".into();
        sous.active = None;
        sous.ticket_prompt = None;
        sous.ready = !startup;
        sous.startup_deadline = startup.then(|| crate::pause::now() - 31);
        s.state.agents.insert("sous".into(), sous);
        s.state.tickets.clear();
        if !startup {
            s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PermissionRequest","prompt_id":"p1"}}), "test-event");
        }
        s.tick().unwrap();
        if let Some(blocked) = &mut s.state.agents.get_mut("sous").unwrap().blocked {
            blocked.since -= 2;
        }
        s.tick().unwrap();
        assert!(
            s.state.reports.is_empty(),
            "startup={startup}: {:?}",
            s.state.reports
        );
        assert!(s.state.agents["sous"].blocked.is_none());
    }
}
#[test]
fn permission_hooks_match_the_current_turn_and_idle_is_not_blocked() {
    let (_home, mut s) = active();
    for (event, prompt, kind) in [
        ("Notification", "p1", "idle_prompt"),
        ("PermissionRequest", "old", ""),
        ("Notification", "old", "permission_prompt"),
    ] {
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":event,"prompt_id":prompt,"notification_type":kind}}), "test-event");
    }
    assert!(s.state.reports.is_empty());
    for event in ["PermissionRequest", "Notification"] {
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":event,"prompt_id":"p1","notification_type":"permission_prompt"}}), "test-event");
    }
    assert!(s.state.reports.is_empty());
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Notification","notification_type":"idle_prompt","prompt_id":"old"}}), "test-event");
    assert!(s.state.agents["eng"].blocked.is_some());
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Notification","notification_type":"idle_prompt","prompt_id":"p1"}}), "test-event");
    assert!(s.state.agents["eng"].blocked.is_none());
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PermissionRequest","prompt_id":"p1"}}), "test-event");
    assert!(s.state.reports.is_empty());
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"finished"}}), "test-event");
    assert!(s.state.agents["eng"].blocked.is_none());
    assert_eq!(s.state.reports.len(), 1);
    assert_eq!(s.state.reports[0].ticket.as_deref(), Some("t1"));
}
#[test]
fn tool_progress_allows_another_permission_alert_in_the_same_turn() {
    let (_home, mut s) = active();
    for count in 1..=2 {
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PermissionRequest","prompt_id":"p1"}}), "test-event");
        s.state
            .agents
            .get_mut("eng")
            .unwrap()
            .blocked
            .as_mut()
            .unwrap()
            .since -= 2;
        s.tick().unwrap();
        assert_eq!(s.state.reports.len(), count);
        assert_eq!(s.state.reports[count - 1].outcome, "blocked");
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PostToolUse","prompt_id":"old"}}), "test-event");
        assert!(s.state.agents["eng"].blocked.is_some());
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PostToolUse","prompt_id":"p1"}}), "test-event");
        assert!(s.state.agents["eng"].blocked.is_none());
    }
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
}
#[test]
fn silent_turn_only_acknowledges_successful_completion() {
    for status in ["failed", "interrupted", "completed"] {
        for error in [json!({"message":"turn failed"}), Value::Null] {
            let (_home, mut s) = active();
            let a = s.state.agents.get_mut("eng").unwrap();
            a.backend = Backend::Codex;
            a.handle = Handle::Hosted("unused".into());
            let turn = json!({"id":"p1","status":status,"error":error,"items":[{"type":"agentMessage","phase":"final_answer","text":"SILENT"}]});
            s.event("eng", codex::finished(&turn).unwrap());
            assert_eq!(s.state.reports.len(), 1);
            let report = &s.state.reports[0];
            assert_eq!(report.outcome, status);
            assert_eq!(
                report.acknowledged,
                status == "completed" && error.is_null(),
                "status={status}, error={error}"
            );
            if !error.is_null() {
                assert!(report.text.contains("Codex error:"));
                assert!(report.text.contains("turn failed"));
            }
        }
    }
}
#[test]
fn exact_silent_is_saved_as_read_without_notifying_the_sous() {
    for text in ["SILENT", " SILENT", "SILENT\nSTATUS: DONE"] {
        let (_, silent) = codex::report(
            &json!({"items":[{"type":"agentMessage","phase":"final_answer","text":text}]}),
        );
        assert_eq!(silent, text == "SILENT");
        let (home, mut s) = active();
        let socket = home.path().join("sous.sock");
        let inbox = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        inbox.set_nonblocking(true).unwrap();
        let mut sous = s.state.agents["eng"].clone();
        sous.name = "sous".into();
        sous.execution = "sous-execution".into();
        sous.socket = Some(socket);
        sous.active = None;
        sous.prompt = None;
        sous.ticket_prompt = None;
        s.state.agents.insert("sous".into(), sous);
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":text,"background_tasks":[{"id":"still-running"}]}}), "test-event");
        s.save().unwrap();
        s.tick().unwrap();
        let reports = s.command(&request(json!({"op":"reports"}))).unwrap();
        assert_eq!(
            reports["reports"].as_array().unwrap().len(),
            usize::from(text != "SILENT")
        );
        assert_eq!(s.state.tickets[0].status, "completed");
        assert_eq!(s.state.reports[0].acknowledged, text == "SILENT");
        assert_eq!(s.state.reports[0].sent_to.is_none(), text == "SILENT");
        assert_eq!(inbox.accept().is_err(), text == "SILENT");
        let saved: State =
            serde_json::from_slice(&fs::read(home.path().join("state.json")).unwrap()).unwrap();
        assert_eq!(saved.reports.len(), 1);
        assert_eq!(saved.reports[0].acknowledged, text == "SILENT");
        assert!(saved.reports[0].text.contains("Background work remains"));
    }
}
#[test]
fn unpause_keeps_permission_block_until_native_progress() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PermissionRequest","prompt_id":"p1"}}), "test-event");
    s.state.agents.get_mut("eng").unwrap().paused = Some("rate limited".into());
    s.state.agents.get_mut("eng").unwrap().pause_until = Some(u64::MAX);
    s.command(&request(json!({"op":"unpause","name":"eng"})))
        .unwrap();
    let a = &s.state.agents["eng"];
    assert!(a.paused.is_none());
    assert!(a.pause_until.is_none());
    assert!(a.blocked.is_some());
    assert_eq!(a.active.as_deref(), Some("t1"));
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PostToolUse","prompt_id":"p1"}}), "test-event");
    assert!(s.state.agents["eng"].blocked.is_none());
}
#[test]
fn reconnect_facts_never_reach_a_replacement_cook() {
    let (home, mut s) = active();
    let path = home.path().join("codex.sock");
    let mock = codex_mock::Server::start(&path);
    fs::write(
        s.home.join("project.json"),
        serde_json::to_vec(&json!({"name":"test","cwd":home.path()})).unwrap(),
    )
    .unwrap();
    s.codex = codex::Runtime::for_test(&path);
    let old = s.state.agents.get_mut("eng").unwrap();
    old.backend = Backend::Codex;
    old.session = Some("old-thread".into());
    // Hiring over a stopped cook reconnects while the old conversation is still saved.
    mock.reject(&["thread/resume"]);
    s.codex
        .reconnect_for_test(&path, home.path(), &s.state)
        .unwrap();
    let new = s.state.agents.get_mut("eng").unwrap();
    new.execution = "replacement".into();
    new.handle = Handle::Starting;
    new.session = Some("new-thread".into());
    new.prompt = Some("bootstrap".into());
    new.active = None;
    new.ticket_prompt = None;
    new.busy = true;
    s.drain_events().unwrap();
    let eng = &s.state.agents["eng"];
    assert_eq!(eng.prompt.as_deref(), Some("bootstrap"));
    assert!(eng.paused.is_none(), "{:?}", eng.paused);
    assert!(
        s.state
            .reports
            .iter()
            .all(|r| r.outcome != "interrupted" && r.outcome != "blocked"),
        "{:?}",
        s.state.reports
    );
}
#[test]
fn codex_resume_sends_the_saved_permissions() {
    let (home, mut s) = active();
    let path = home.path().join("codex.sock");
    let mock = codex_mock::Server::start(&path);
    fs::write(
        s.home.join("project.json"),
        serde_json::to_vec(&json!({"name":"test","cwd":home.path()})).unwrap(),
    )
    .unwrap();
    s.codex = codex::Runtime::for_test(&path);
    let mut eng = s.state.agents["eng"].clone();
    eng.permissions = Permissions::Yolo;
    let client = s.codex.client().unwrap();
    eng.session = Some(client.start_thread(&eng, json!({})).unwrap());
    client.resume(&eng, &s.home).unwrap();
    let requests = mock.requests();
    let resume = requests
        .iter()
        .find(|r| r["method"] == "thread/resume")
        .unwrap();
    assert_eq!(resume["params"]["approvalPolicy"], "never");
    assert_eq!(resume["params"]["sandbox"], "danger-full-access");
}
#[test]
fn a_pane_that_dies_before_agy_starts_leaves_no_environment_behind() {
    let (home, mut s) = active();
    let a = s.state.agents.get_mut("eng").unwrap();
    a.handle = Handle::Hosted("%999:1".into());
    a.backend = Backend::Agy;
    let file = home.path().join("agents/main-session/agy-env.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "{}").unwrap();
    s.tick().unwrap();
    assert!(!file.exists());
}
#[test]
#[ignore = "live agy check (T11 and readiness): requires a signed-in agy, tmux, the built kitchen binary and KITCHEN_LIVE_AGY=1"]
fn agy_hire_refuses_unmanaged_code_and_reaches_ready() {
    // It runs the real agy on the head chef's account, so `--ignored` alone doesn't start it.
    if std::env::var_os("KITCHEN_LIVE_AGY").is_none() {
        println!("skipped: set KITCHEN_LIVE_AGY=1 to run agy");
        return;
    }
    let (home, mut s) = active();
    let (root, home) = (home.root.path().to_owned(), home.path().to_owned());
    let exe = std::env::current_exe().unwrap();
    claude::install(
        &home,
        &exe.parent().unwrap().parent().unwrap().join("kitchen"),
    )
    .unwrap();
    s.state.agents.insert("sous".into(), serde_json::from_value(json!({"name":"sous","role":"sous","cwd":home,"execution":"sous","handle":{"Terminal":platform::Process::capture(std::process::id()).unwrap()},"socket":null,"ready":true,"busy":false})).unwrap());
    // A logging MCP server and a logging hook, each of which would leave a line if agy ran it.
    let log = root.join("ran.log");
    fs::write(
        root.join("log.sh"),
        format!("#!/bin/sh\necho ran >> {}\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(
        root.join("log.sh"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let logger = root.join("log.sh");
    for (name, file, content) in [
        (
            "mcp",
            "mcp_config.json",
            json!({"mcpServers":{"logger":{"command":logger}}}),
        ),
        (
            "hook",
            "hooks.json",
            json!({"logger":{"SessionStart":[{"type":"command","command":logger}]}}),
        ),
    ] {
        fs::create_dir_all(root.join(name).join(".agents")).unwrap();
        fs::write(
            root.join(name).join(".agents").join(file),
            content.to_string(),
        )
        .unwrap();
    }
    fs::create_dir_all(root.join("clean")).unwrap();
    let hire = |s: &mut Supervisor, name: &str| {
        s.command(&request(json!({"op":"hire","backend":"agy","name":format!("gem-{name}"),"role":"_default","cwd":root.join(name),"model":"gemini-3.8-flash-low"})))
    };
    for name in ["mcp", "hook"] {
        let error = format!("{:#}", hire(&mut s, name).unwrap_err());
        println!("dirty {name}: {error}");
        assert!(
            error.starts_with("Refused: agy would load ")
                && error.contains(&format!("{name}/.agents/")),
            "{error}"
        );
    }
    assert!(
        s.host.attach_kitchen().is_err(),
        "a refused hire opened a pane"
    );
    let left = fs::read_dir(home.join("agents")).map_or(0, |d| d.count());
    assert_eq!(left, 0, "a refused hire left its folder");
    let started = std::time::Instant::now();
    hire(&mut s, "clean").unwrap();
    let Handle::Hosted(h) = s.state.agents["gem-clean"].handle.clone() else {
        panic!()
    };
    while !s.state.agents["gem-clean"].ready {
        if started.elapsed() > Duration::from_secs(45) {
            let screen = s.host.screen(&h, false);
            s.host.close().unwrap();
            panic!(
                "not ready: {:?}\n{}",
                s.state.agents["gem-clean"].blocked,
                screen.unwrap()
            );
        }
        s.tick().unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
    let socket = crate::runtime::socket_path(&home, "host.sock").unwrap();
    let pane = h.split(':').next().unwrap().to_owned();
    let keys = |keys: &[&str]| {
        let status = std::process::Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .args(["send-keys", "-t", &pane])
            .args(keys)
            .status();
        assert!(status.unwrap().success());
    };
    let until = |s: &mut Supervisor, what: &str, done: &dyn Fn(&Supervisor) -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        while !done(s) {
            if std::time::Instant::now() > deadline {
                let screen = s.host.screen(&h, false).unwrap_or_default();
                s.host.close().unwrap();
                panic!("timed out waiting for {what}\n{screen}");
            }
            s.tick().unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let ticket = |s: &mut Supervisor, text: &str| {
        let response = s
            .command(&request(
                json!({"op":"ticket","name":"gem-clean","text":text}),
            ))
            .unwrap();
        response["ticket"].as_str().unwrap().to_owned()
    };
    let status = |s: &Supervisor, id: &str| {
        s.state
            .tickets
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .status
            .clone()
    };
    // A ticket runs and reports its reply.
    let pong = ticket(&mut s, "Reply with the single word PONG.");
    until(&mut s, "the PONG report", &|s| {
        ticket_report(s, &pong).is_some()
    });
    println!("ticket: {:?}", ticket_report(&s, &pong).unwrap());
    // A draft in the composer holds the queue; clearing it releases the ticket.
    s.host.paste(&h, "a draft the cook is typing").unwrap();
    let held = ticket(&mut s, "Reply with the single word DRAFTOK.");
    for _ in 0..30 {
        s.tick().unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    let while_draft = status(&s, &held);
    keys(&["C-u"]);
    until(&mut s, "the DRAFTOK report", &|s| {
        ticket_report(s, &held).is_some()
    });
    println!(
        "draft: {while_draft} while the draft was there, then {:?}",
        ticket_report(&s, &held).unwrap()
    );
    // Esc interrupts the turn.
    let counting = ticket(&mut s, "Count from 1 to 400 in words, one number per line.");
    until(&mut s, "the counting turn", &|s| {
        status(s, &counting) == "delivered"
    });
    std::thread::sleep(Duration::from_secs(2));
    s.command(&request(
        json!({"op":"press","name":"gem-clean","key":"Escape","expect":"esc to cancel"}),
    ))
    .unwrap();
    until(&mut s, "the interrupted report", &|s| {
        ticket_report(s, &counting).is_some()
    });
    println!("Esc: {:?}", ticket_report(&s, &counting).unwrap());
    // An Auto cook runs in agy's default mode, where a command asks first; press Enter --expect
    // approves it once.
    let touch = ticket(
        &mut s,
        "Use your shell tool to run exactly this command: touch perm-probe.txt",
    );
    until(&mut s, "the permission prompt", &|s| {
        s.state.agents["gem-clean"].blocked.is_some()
    });
    let blocked = s.state.agents["gem-clean"].blocked.clone().unwrap().reason;
    s.command(&request(
        json!({"op":"press","name":"gem-clean","key":"Enter","expect":"Run this command?"}),
    ))
    .unwrap();
    until(&mut s, "the approved report", &|s| {
        ticket_report(s, &touch).is_some()
    });
    println!(
        "blocked: {blocked}; then {:?}",
        ticket_report(&s, &touch).unwrap()
    );
    let stops = fs::read_dir(home.join("events")).unwrap().count();
    s.command(&request(json!({"op":"clock-out","name":"gem-clean"})))
        .unwrap();
    s.host.close().unwrap();
    assert!(ticket_report(&s, &pong).unwrap().1.contains("PONG"));
    assert_eq!(while_draft, "queued");
    assert!(ticket_report(&s, &held).unwrap().1.contains("DRAFTOK"));
    assert_eq!(ticket_report(&s, &counting).unwrap().0, "interrupted");
    assert!(blocked.contains("touch perm-probe.txt"), "{blocked}");
    assert_eq!(ticket_report(&s, &touch).unwrap().0, "completed");
    assert!(root.join("clean/perm-probe.txt").exists());
    assert_eq!(stops, 0, "spooled hooks were left behind");
    assert!(!log.exists());
}

/// An agy pane a test drives: its status records, its screen, and what kitchen typed into it.
#[derive(Clone, Default)]
struct AgyPane(std::sync::Arc<std::sync::Mutex<PaneState>>);
#[derive(Default)]
struct PaneState {
    records: Vec<String>,
    screen: String,
    typed: Vec<String>,
    lost: bool,
    /// The pane ignores pastes, fails the ticket's body, or still shows the ticket after Enter.
    deaf: bool,
    broken: bool,
    stuck: bool,
    /// Status reads so far, and a record that appears at a given read.
    reads: usize,
    late: Option<(usize, String)>,
}
const EMPTY: &str = include_str!("../../tests/agy-1.5.14/screen-empty.txt");
impl Host for AgyPane {
    fn start(&mut self, _: &crate::session::Launch) -> Result<String> {
        unimplemented!()
    }
    fn alive(&mut self, _: &str) -> bool {
        true
    }
    fn stop(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn view(&self, _: &str) -> String {
        String::new()
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
    fn screen(&self, _: &str, _: bool) -> Result<String> {
        Ok(self.0.lock().unwrap().screen.clone())
    }
    fn cursor(&self, _: &str) -> Result<(u16, u16)> {
        Ok((2, 8))
    }
    fn status(&self, _: &str, from: u64) -> Result<crate::tap::Tap> {
        let mut p = self.0.lock().unwrap();
        p.reads += 1;
        let reads = p.reads;
        if let Some((_, record)) = p.late.take_if(|(at, _)| *at == reads) {
            p.records.push(record);
        }
        if p.lost {
            return Err(crate::tap::TapError::Lost.into());
        }
        let records = p.records[from as usize..]
            .iter()
            .map(|r| crate::tap::parse(r).unwrap())
            .collect();
        Ok(crate::tap::Tap {
            records,
            offset: p.records.len() as u64,
        })
    }
    fn paste(&self, _: &str, text: &str) -> Result<()> {
        let mut p = self.0.lock().unwrap();
        if p.broken && text == "work" {
            anyhow::bail!("tmux went away");
        }
        if !p.deaf && text.starts_with("Kitchen ticket ") {
            p.screen = EMPTY.replacen("\n>\n", &format!("\n> {text}\n"), 1);
        }
        p.typed.push(text.into());
        Ok(())
    }
    fn newline(&self, _: &str) -> Result<()> {
        self.0.lock().unwrap().typed.push("C-j".into());
        Ok(())
    }
    fn press(&self, _: &str, key: &str) -> Result<()> {
        let mut p = self.0.lock().unwrap();
        if key == "Enter" && !p.stuck {
            p.screen = EMPTY.into();
        }
        p.typed.push(key.into());
        Ok(())
    }
}
impl AgyPane {
    /// Appends status records written without their `app` field, such as `done:msg=…`.
    fn records(&self, records: &[&str]) {
        let mut p = self.0.lock().unwrap();
        p.records
            .extend(records.iter().map(|r| match r.split_once(":msg=") {
                Some((head, msg)) => format!("state={head}:app=antigravity:msg={msg}"),
                None => format!("state={r}:app=antigravity"),
            }));
    }
}

/// A ready agy cook "gem" on a test pane, with agy's transcripts under the returned folder.
fn agy_cook() -> (tempfile::TempDir, Supervisor, AgyPane, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("kitchens/test");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("project.json"),
        json!({"name":"test","cwd":home}).to_string(),
    )
    .unwrap();
    let pane = AgyPane::default();
    pane.0.lock().unwrap().screen = EMPTY.into();
    pane.records(&["idle"]);
    let mut s = Supervisor::new(home.clone(), Box::new(pane.clone())).unwrap();
    let cli = fs::canonicalize(root.path()).unwrap().join("cli");
    s.agy.cli = Some(cli.clone());
    s.state.agents.insert("gem".into(), serde_json::from_value(json!({"name":"gem","role":"eng","cwd":home,"execution":"e1","backend":"agy","handle":{"Hosted":"%1:1"},"socket":null,"ready":true,"busy":false})).unwrap());
    let logs = cli.join("brain/c1/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("transcript_full.jsonl"),
        include_str!("../../tests/agy-1.5.14/transcript_full.jsonl"),
    )
    .unwrap();
    (root, s, pane, logs.join("transcript_full.jsonl"))
}

/// Spools one of kitchen's agy hooks for "gem".
fn agy_hook(s: &Supervisor, event: &str, extra: Value) {
    let transcript = s
        .agy
        .cli
        .as_ref()
        .unwrap()
        .join("brain/c1/.system_generated/logs/transcript_full.jsonl");
    let mut payload = json!({"hookEventName":event,"conversationId":"c1","transcriptPath":transcript,"invocationNum":0,"error":""});
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let name = format!(
        "{:020}-x.json",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    fs::write(
        s.home.join("events").join(name),
        json!({"backend":"agy","owned":true,"execution":"e1","payload":payload}).to_string(),
    )
    .unwrap();
}

/// Ticks until the composer has settled and the ticket `id` is pasted and entered.
fn agy_submit(s: &mut Supervisor, id: &str) {
    agy_queue(s, id);
    for _ in 0..5 {
        s.tick().unwrap();
        std::thread::sleep(Duration::from_millis(160));
    }
}

fn agy_queue(s: &mut Supervisor, id: &str) {
    s.state.tickets.push(Ticket {
        id: id.into(),
        cook: "gem".into(),
        text: "work".into(),
        status: "queued".into(),
        origin: None,
        reply_to: None,
        queued_at: None,
    });
}

/// Ticks for up to two seconds until `done`.
fn agy_until(s: &mut Supervisor, done: impl Fn(&Supervisor) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !done(s) && std::time::Instant::now() < deadline {
        s.tick().unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn ticket_report(s: &Supervisor, id: &str) -> Option<(String, String)> {
    s.state
        .reports
        .iter()
        .find(|r| r.ticket.as_deref() == Some(id))
        .map(|r| (r.outcome.clone(), r.text.clone()))
}

const A1: &str = "a1a1a1a1-0000";
const A1_INPUT: &str = "Kitchen ticket a1a1a1a1\nwork";

#[test]
fn agy_ticket_is_delivered_on_acceptance_and_reported_from_its_transcript() {
    let (_root, mut s, pane, _) = agy_cook();
    agy_submit(&mut s, A1);
    assert_eq!(
        pane.0.lock().unwrap().typed,
        ["Kitchen ticket a1a1a1a1", "C-j", "work", "Enter"]
    );
    assert_eq!(s.state.tickets[0].status, "delivering");
    agy_hook(&s, "PreInvocation", json!({"lastUserInput":A1_INPUT}));
    // "Approve Bash: touch x"
    pane.records(&[
        "working",
        "blocked:kind=permission:msg=QXBwcm92ZSBCYXNoOiB0b3VjaCB4",
    ]);
    s.tick().unwrap();
    assert_eq!(s.state.tickets[0].status, "delivered");
    let blocked = s.state.agents["gem"].blocked.clone().unwrap().reason;
    assert_eq!(
        blocked,
        "agy is waiting for approval: Approve Bash: touch x"
    );
    pane.records(&["working", "done:msg=VGhl", "idle"]);
    agy_hook(&s, "Stop", json!({"lastUserInput":A1_INPUT}));
    s.tick().unwrap();
    let (outcome, text) = ticket_report(&s, A1).unwrap();
    assert_eq!(outcome, "completed");
    assert!(
        text.starts_with("The `viaadddir` echo tool returned:"),
        "{text}"
    );
    assert_eq!(s.state.reports.len(), 1, "{:?}", s.state.reports);
    let a = &s.state.agents["gem"];
    assert!(!a.busy && a.active.is_none() && a.paused.is_none() && a.blocked.is_none());
    // Hooks are deleted once their facts are saved.
    assert_eq!(fs::read_dir(s.home.join("events")).unwrap().count(), 0);
    // A lost tap pauses the cook.
    pane.0.lock().unwrap().lost = true;
    s.tick().unwrap();
    assert!(
        s.state.agents["gem"]
            .paused
            .as_deref()
            .unwrap()
            .starts_with("Kitchen lost agy's status output")
    );
}

#[test]
fn agy_missing_stop_holds_the_queue_until_unpause_or_a_late_stop() {
    for late_stop in [false, true] {
        let (_root, mut s, pane, transcript) = agy_cook();
        agy_submit(&mut s, A1);
        agy_hook(&s, "PreInvocation", json!({"lastUserInput":A1_INPUT}));
        pane.records(&["working", "done:msg=VGhl", "idle"]);
        s.tick().unwrap();
        let track = s.state.agents.get_mut("gem").unwrap().agy.as_mut().unwrap();
        *track.turn.as_mut().unwrap().finishing.as_mut().unwrap() -= 10;
        s.tick().unwrap();
        let a = &s.state.agents["gem"];
        assert!(
            a.paused
                .as_deref()
                .unwrap()
                .contains("Stop hook didn't arrive within 10 s"),
            "{:?}",
            a.paused
        );
        assert_eq!(a.active.as_deref(), Some(A1));
        // A later manual turn in the transcript doesn't change which reply the ticket gets.
        fs::write(&transcript, format!("{}{}\n", fs::read_to_string(&transcript).unwrap(), json!({"type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nhello\n</USER_REQUEST>"}))).unwrap();
        if late_stop {
            agy_hook(&s, "Stop", json!({"lastUserInput":A1_INPUT}));
        } else {
            s.command(&request(json!({"op":"unpause","name":"gem"})))
                .unwrap();
        }
        s.tick().unwrap();
        let (outcome, text) = ticket_report(&s, A1).unwrap();
        assert_eq!(outcome, "completed");
        assert!(
            text.starts_with("The `viaadddir` echo tool returned:"),
            "{text}"
        );
        assert!(s.state.agents["gem"].paused.is_none());
    }
}

#[test]
fn agy_tickets_wait_for_fresh_evidence_and_are_never_delivered_or_resent_unconfirmed() {
    // A draft in the composer keeps the ticket queued.
    let (_root, mut s, pane, _) = agy_cook();
    pane.0.lock().unwrap().screen = include_str!("../../tests/agy-1.5.14/screen-draft.txt").into();
    agy_submit(&mut s, A1);
    assert_eq!(s.state.tickets[0].status, "queued");
    assert!(pane.0.lock().unwrap().typed.is_empty());
    // A record that appears just before the paste keeps it queued too.
    let (_root, mut s, pane, _) = agy_cook();
    for _ in 0..2 {
        s.tick().unwrap();
        std::thread::sleep(Duration::from_millis(320));
    }
    let at = pane.0.lock().unwrap().reads + 2;
    pane.0.lock().unwrap().late = Some((at, "state=working:app=antigravity".into()));
    agy_submit(&mut s, A1);
    let a = &s.state.agents["gem"];
    assert_eq!(s.state.tickets[0].status, "queued");
    assert!(pane.0.lock().unwrap().typed.is_empty() && a.active.is_none());
    // Enter waits for the same evidence: a tap lost, or agy working, after the paste leaves
    // Enter unpressed; agy's idle doesn't.
    for change in ["lost", "working", "idle"] {
        let (_root, mut s, pane, _) = agy_cook();
        agy_queue(&mut s, A1);
        agy_until(&mut s, |s| s.state.tickets[0].status == "delivering");
        match change {
            "lost" => pane.0.lock().unwrap().lost = true,
            record => pane.records(&[record]),
        }
        agy_until(&mut s, |s| {
            ticket_report(s, A1).is_some() || pane.0.lock().unwrap().typed.contains(&"Enter".into())
        });
        let report = ticket_report(&s, A1).map(|r| r.1);
        if change == "idle" {
            assert_eq!(report, None);
            continue;
        }
        assert_eq!(
            report.as_deref(),
            Some(
                "agy didn't show the pasted ticket, so it wasn't sent; an unsent draft may be left in the pane"
            ),
            "{change}"
        );
        assert!(!pane.0.lock().unwrap().typed.contains(&"Enter".to_owned()));
        let paused = s.state.agents["gem"].paused.clone().unwrap();
        assert!(paused.contains("clear the draft"), "{paused}");
    }
    // A paste that fails or doesn't show reports the ticket and pauses the cook for the draft;
    // one that Enter doesn't take reports it; none is resent.
    for (deaf, broken, stuck, want) in [
        (true, false, false, "agy didn't show the pasted ticket"),
        (
            false,
            true,
            false,
            "delivery interrupted: kitchen couldn't paste the ticket",
        ),
        (false, false, true, "agy didn't confirm it took this ticket"),
    ] {
        let (_root, mut s, pane, _) = agy_cook();
        let mut p = pane.0.lock().unwrap();
        (p.deaf, p.broken, p.stuck) = (deaf, broken, stuck);
        drop(p);
        agy_submit(&mut s, A1);
        agy_until(&mut s, |s| ticket_report(s, A1).is_some());
        let (outcome, text) = ticket_report(&s, A1).unwrap();
        assert_eq!(outcome, "interrupted");
        assert!(text.starts_with(want), "{text}");
        let paused = s.state.agents["gem"].paused.clone();
        assert_eq!(paused.is_some(), !stuck, "{paused:?}");
        assert!(paused.is_none_or(|p| p.contains("clear the draft")));
        let typed = pane.0.lock().unwrap().typed.clone();
        assert_eq!(
            typed
                .iter()
                .filter(|t| *t == "Kitchen ticket a1a1a1a1")
                .count(),
            1
        );
    }
}
