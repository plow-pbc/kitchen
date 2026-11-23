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
    let root = tempfile::tempdir_in(
        std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
    )
    .unwrap();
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
    });
    (home, s)
}
#[allow(dead_code)]
mod codex_mock {
    include!("../../tests/support/codex.rs");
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

/// An eng cook whose ticket t1 runs as prompt p1, with ticket t2 queued behind it and a
/// transcript at `transcript.jsonl` holding the interrupt marker for `marked`.
fn interrupted_cook(marked: &str) -> (TestHome, Supervisor, std::os::unix::net::UnixListener) {
    let (home, mut s) = active();
    let marker = include_str!("../../tests/transcripts/claude-interrupted.jsonl")
        .replace("47568338-8645-4a16-846e-29608d9c2b1a", marked);
    let transcript = home.path().join("transcript.jsonl");
    fs::write(&transcript, format!("{{\"type\":\"user\",\"promptId\":\"p1\",\"message\":{{\"content\":\"Kitchen ticket t1\"}}}}\n{marker}")).unwrap();
    let socket = home.path().join("eng.sock");
    let inbox = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    inbox.set_nonblocking(true).unwrap();
    s.claude = claude::Claude::reading(home.path().into());
    let a = s.state.agents.get_mut("eng").unwrap();
    a.transcript = Some(transcript);
    a.socket = Some(socket);
    s.state.tickets.push(Ticket {
        id: "t2".into(),
        cook: "eng".into(),
        text: "next".into(),
        status: "queued".into(),
        origin: None,
        reply_to: None,
    });
    (home, s, inbox)
}
#[test]
fn an_interrupted_claude_turn_reports_and_frees_the_queue() {
    let (_home, mut s, _inbox) = interrupted_cook("p1");
    s.tick().unwrap();
    assert_eq!(s.state.tickets[0].status, "interrupted");
    assert_eq!(s.state.reports.len(), 1);
    assert_eq!(s.state.reports[0].ticket.as_deref(), Some("t1"));
    assert_eq!(s.state.reports[0].outcome, "interrupted");
    assert!(!s.state.reports[0].acknowledged);
    assert_eq!(s.state.tickets[1].status, "delivered");
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t2"));
}
#[test]
fn an_interrupt_for_another_prompt_leaves_the_ticket_running() {
    let (_home, mut s, _inbox) = interrupted_cook("earlier-prompt");
    let socket = s.state.agents["eng"].socket.clone().unwrap();
    s.tick().unwrap();
    assert!(s.state.reports.is_empty());
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    assert_eq!(s.state.tickets[1].status, "queued");
    s.hook(&json!({"execution":"main-session","socket":socket,"payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"done"}}), "test-event");
    assert_eq!(s.state.reports[0].outcome, "completed");
    assert_eq!(s.state.reports[0].text, "done");
}
#[test]
fn a_prompt_typed_after_an_interrupt_still_releases_the_ticket() {
    let (_home, mut s, _inbox) = interrupted_cook("p1");
    let socket = s.state.agents["eng"].socket.clone().unwrap();
    s.hook(&json!({"execution":"main-session","socket":socket,"payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"typed","prompt":"do something else"}}), "test-event");
    s.hook(&json!({"execution":"main-session","socket":socket,"payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"typed","last_assistant_message":"typed answer"}}), "test-event");
    s.tick().unwrap();
    let ticket = s
        .state
        .reports
        .iter()
        .find(|r| r.ticket.as_deref() == Some("t1"))
        .unwrap();
    assert_eq!(ticket.outcome, "interrupted");
    assert!(
        s.state
            .reports
            .iter()
            .any(|r| r.ticket.is_none() && r.text == "typed answer")
    );
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t2"));
}
#[test]
fn a_turn_that_both_stops_and_is_interrupted_finishes_once() {
    for stop_first in [true, false] {
        let (_home, mut s, _inbox) = interrupted_cook("p1");
        let socket = s.state.agents["eng"].socket.clone().unwrap();
        let stop = json!({"execution":"main-session","socket":socket,"payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"done"}});
        if stop_first {
            s.hook(&stop, "test-event");
        }
        s.drain_events().unwrap();
        s.hook(&stop, "test-event");
        s.tick().unwrap();
        let t1: Vec<_> = s
            .state
            .reports
            .iter()
            .filter(|r| r.ticket.as_deref() == Some("t1"))
            .collect();
        assert_eq!(t1.len(), 1, "stop first: {stop_first}");
        assert_eq!(
            t1[0].outcome,
            if stop_first {
                "completed"
            } else {
                "interrupted"
            }
        );
        assert_eq!(s.state.reports.len(), 1, "stop first: {stop_first}");
        assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t2"));
    }
}
fn quiet_for(s: &mut Supervisor, secs: u64) {
    let since = std::time::Instant::now()
        .checked_sub(Duration::from_secs(secs))
        .unwrap();
    s.activity.insert("eng".into(), since);
}
fn hook_event(s: &mut Supervisor, event: &str, prompt: &str, extra: Value) {
    let mut payload =
        json!({"session_id":"main-session","hook_event_name":event,"prompt_id":prompt});
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    s.hook(
        &json!({"execution":"main-session","payload":payload}),
        "test-event",
    );
}
#[test]
fn a_cook_left_idle_with_its_ticket_open_is_reported_blocked() {
    let (_home, mut s) = active();
    // A typed prompt replaced the ticket's turn, so its Stop leaves the ticket open.
    hook_event(&mut s, "UserPromptSubmit", "typed", json!({"prompt":"hi"}));
    hook_event(
        &mut s,
        "Stop",
        "typed",
        json!({"last_assistant_message":"hello"}),
    );
    assert!(!s.state.agents["eng"].busy);
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    quiet_for(&mut s, QUIET_IDLE - 5);
    s.tick().unwrap();
    assert!(s.state.agents["eng"].blocked.is_none());
    quiet_for(&mut s, QUIET_IDLE);
    s.tick().unwrap();
    let blocked = s.state.agents["eng"].blocked.clone().unwrap();
    assert_eq!(blocked.id, QUIET);
    s.state
        .agents
        .get_mut("eng")
        .unwrap()
        .blocked
        .as_mut()
        .unwrap()
        .since -= 1;
    s.tick().unwrap();
    let report = s
        .state
        .reports
        .iter()
        .find(|r| r.outcome == "blocked")
        .unwrap();
    assert_eq!(
        report.text,
        "Idle for 10 minutes with its ticket still open, so the turn may have ended without a report, and its queued tickets are held. Peek it: if it is waiting for an answer, ask the head chef; if the work is done or abandoned, check what it left and clock it out to release the queue.\nActive ticket: t1. Queued tickets: 0 (none). Use kitchen peek eng, or ask the head chef."
    );
    hook_event(
        &mut s,
        "Notification",
        "typed",
        json!({"notification_type":"idle_prompt"}),
    );
    assert!(s.state.agents["eng"].blocked.is_none());
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    assert_eq!(s.state.tickets[0].status, "delivered");
}
#[test]
fn a_busy_cook_is_reported_only_after_the_longer_quiet() {
    let (_home, mut s) = active();
    // One foreground Bash call can run for 10 minutes with no hook.
    quiet_for(&mut s, QUIET_IDLE + 60);
    s.tick().unwrap();
    assert!(s.state.agents["eng"].blocked.is_none());
    quiet_for(&mut s, QUIET_BUSY);
    s.tick().unwrap();
    let blocked = s.state.agents["eng"].blocked.clone().unwrap();
    assert_eq!(blocked.id, QUIET);
    assert_eq!(
        blocked.reason,
        "Busy for 30 minutes with no activity from its session. It may be running a long command or subagent, or it may be stuck. Peek it: if it is still working, wait; if it is stuck, ask the head chef or clock it out. This clears when the session is active again."
    );
    hook_event(&mut s, "PostToolUse", "p1", json!({}));
    let a = &s.state.agents["eng"];
    assert!(a.blocked.is_none() && a.busy);
    assert_eq!(a.active.as_deref(), Some("t1"));
}
#[test]
fn an_idle_cook_without_a_ticket_is_never_reported_quiet() {
    let (_home, mut s) = active();
    let a = s.state.agents.get_mut("eng").unwrap();
    a.busy = false;
    a.active = None;
    a.prompt = None;
    a.ticket_prompt = None;
    s.state.tickets[0].status = "completed".into();
    quiet_for(&mut s, QUIET_BUSY * 2);
    s.tick().unwrap();
    assert!(s.state.agents["eng"].blocked.is_none());
}
#[test]
fn transcript_writes_keep_a_busy_cook_unreported_but_not_an_idle_one() {
    let (home, mut s) = active();
    let transcript = home.path().join("transcript.jsonl");
    let write = |line: &str| {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    };
    write(r#"{"type":"user","promptId":"p1","message":{"content":"Kitchen ticket t1"}}"#);
    s.claude = claude::Claude::reading(home.path().into());
    s.state.agents.get_mut("eng").unwrap().transcript = Some(transcript.clone());
    s.tick().unwrap();
    // A long turn: no hooks, but Claude Code keeps writing its transcript.
    quiet_for(&mut s, QUIET_BUSY);
    write(r#"{"type":"assistant","promptId":"p1"}"#);
    s.tick().unwrap();
    assert!(s.state.agents["eng"].blocked.is_none());
    // An idle session compacting its context writes too, and still gets reported.
    let a = s.state.agents.get_mut("eng").unwrap();
    a.busy = false;
    a.prompt = None;
    quiet_for(&mut s, QUIET_IDLE);
    write(r#"{"type":"system","subtype":"compact_boundary"}"#);
    s.tick().unwrap();
    assert_eq!(
        s.state.agents["eng"]
            .blocked
            .as_ref()
            .map(|b| b.id.as_str()),
        Some(QUIET)
    );
    write(r#"{"type":"user","promptId":"p1","isCompactSummary":true}"#);
    s.tick().unwrap();
    assert!(s.state.agents["eng"].blocked.is_some());
}
#[test]
fn unpause_clears_a_quiet_block_and_restarts_its_timer() {
    let (_home, mut s) = active();
    quiet_for(&mut s, QUIET_BUSY);
    s.tick().unwrap();
    assert_eq!(
        s.state.agents["eng"]
            .blocked
            .as_ref()
            .map(|b| b.id.as_str()),
        Some(QUIET)
    );
    s.command(&request(json!({"op":"unpause","name":"eng"})))
        .unwrap();
    s.tick().unwrap();
    let a = &s.state.agents["eng"];
    assert!(a.blocked.is_none() && a.busy);
    assert_eq!(a.active.as_deref(), Some("t1"));
    assert_eq!(s.state.tickets[0].status, "delivered");
    // Unpause leaves any other block for its own prompt to clear.
    s.state.block("eng", "p1".into(), "needs approval".into());
    s.command(&request(json!({"op":"unpause","name":"eng"})))
        .unwrap();
    assert!(s.state.agents["eng"].blocked.is_some());
}
#[test]
fn quiet_reasons_name_the_overridden_duration() {
    assert_eq!(minutes(60), "1 minute");
    assert_eq!(minutes(180), "3 minutes");
}
