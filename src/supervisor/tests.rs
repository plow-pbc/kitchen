use super::*;
use std::io::{BufRead, BufReader};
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
/// A supervisor for `home` with the settings its files give, or the defaults.
fn start(home: &Path) -> Supervisor {
    let settings = settings::for_kitchen(home).unwrap_or_else(|_| settings::Effective::defaults());
    Supervisor::new(
        home.into(),
        Box::new(crate::host::Multiplexer::new(home).unwrap()),
        &settings,
    )
    .unwrap()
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
    let mut s = start(home.path());
    s.state.agents.insert("eng".into(),serde_json::from_value(json!({"name":"eng","role":"eng","cwd":home.path(),"execution":"main-session","handle":{"Terminal":platform::Process::capture(std::process::id()).unwrap()},"socket":null,"ready":true,"busy":true,"prompt":"p1","ticket_prompt":"p1","active":"t1"})).unwrap());
    s.state.tickets.push(Ticket {
        id: "t1".into(),
        cook: "eng".into(),
        text: "work".into(),
        status: "delivered".into(),
        origin: None,
        reply_to: None,
        ..Ticket::default()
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
        ..Ticket::default()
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
fn report_prefixes_are_unambiguous_and_ids_remain_full() {
    let (_home, mut s) = active();
    s.state.report("t1", "first".into(), "completed");
    assert_eq!(s.state.reports[0].id.len(), 32);
    s.state.reports[0].id = "12345678a00000000000000000000000".into();
    let mut second = s.state.reports[0].clone();
    second.id = "12345678b00000000000000000000000".into();
    s.state.reports.push(second);
    assert_eq!(
        s.state.reports[0].public(&s.state.reports, true)["id"],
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
    assert_eq!(s.state.reports.last().unwrap().outcome, "paused");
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
    fn type_text(&self, _: &str, _: &str) -> Result<()> {
        self.presses.set(self.presses.get() + 1);
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
}
#[test]
fn startup_attention_reports_once_without_reading_the_screen_and_stale_press_never_sends_a_key() {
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
    s.tick().unwrap();
    assert_eq!(s.state.reports.len(), 1);
    assert_eq!(s.state.reports[0].outcome, "blocked");
    assert!(
        s.state.reports[0].text.contains("kitchen peek eng"),
        "{}",
        s.state.reports[0].text
    );
    assert_eq!(reads.get(), 0);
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
    let typing = |expect| json!({"op":"type","name":"eng","text":"s3cret","expect":expect});
    let error = s
        .command(&request(typing("Trust this folder?")))
        .unwrap_err();
    assert!(error.to_string().contains("STALE_SCREEN"));
    let typed = s.command(&request(typing("Ready"))).unwrap();
    assert!(!typed.to_string().contains("s3cret"), "{typed}");
    assert_eq!(presses.get(), 2);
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
    assert_eq!(s.state.reports.len(), 1);
    assert_eq!(s.state.reports[0].outcome, "blocked");
    assert!(s.state.reports[0].text.contains("kitchen peek eng"));
    assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"finished"}}), "test-event");
    assert!(s.state.agents["eng"].blocked.is_none());
    assert_eq!(s.state.reports.len(), 2);
    assert_eq!(s.state.reports[1].ticket.as_deref(), Some("t1"));
}
#[test]
fn a_block_stays_through_tool_and_idle_hooks_until_the_turn_ends() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PermissionRequest","prompt_id":"p1"}}), "test-event");
    for (event, kind) in [("PostToolUse", ""), ("Notification", "idle_prompt")] {
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":event,"prompt_id":"p1","notification_type":kind}}), "test-event");
        assert!(s.state.agents["eng"].blocked.is_some(), "{event}");
    }
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PermissionRequest","prompt_id":"p1"}}), "test-event");
    s.tick().unwrap();
    assert_eq!(s.state.reports.len(), 1);
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"finished"}}), "test-event");
    assert!(s.state.agents["eng"].blocked.is_none());
}
#[test]
fn successive_codex_approvals_in_one_turn_file_one_report() {
    let (_home, mut s) = active();
    s.state.agents.get_mut("eng").unwrap().backend = Backend::Codex;
    for id in ["0", "1"] {
        s.event(
            "eng",
            Lifecycle::Approval {
                id: id.into(),
                text: "Codex blocked, needs approval".into(),
            },
        );
    }
    assert_eq!(s.state.reports.len(), 1);
    assert_eq!(s.state.reports[0].outcome, "blocked");
    let turn = json!({"id":"p1","status":"completed","items":[{"type":"agentMessage","phase":"final_answer","text":"done"}]});
    s.event("eng", codex::finished(&turn).unwrap());
    assert!(s.state.agents["eng"].blocked.is_none());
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
fn release_frees_the_cook_and_keeps_its_late_reply() {
    let (_home, mut s) = active();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PermissionRequest","prompt_id":"p1"}}), "test-event");
    s.state.agents.get_mut("eng").unwrap().paused = Some("rate limited".into());
    s.state.tickets.push(Ticket {
        status: "queued".into(),
        id: "t2".into(),
        ..s.state.tickets[0].clone()
    });
    s.command(&request(json!({"op":"release","name":"eng"})))
        .unwrap();
    let a = &s.state.agents["eng"];
    assert!(a.paused.is_none() && a.blocked.is_none() && a.active.is_none() && !a.busy);
    assert_eq!(s.state.tickets[0].status, "interrupted");
    assert_eq!(s.state.tickets[1].status, "queued");
    // The queue moves on before the released turn's reply arrives, as a Codex delivery records it.
    let a = s.state.agents.get_mut("eng").unwrap();
    (a.active, a.prompt, a.ticket_prompt) =
        (Some("t2".into()), Some("p2".into()), Some("p2".into()));
    a.busy = true;
    s.state.tickets[1].status = "delivered".into();
    s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"late reply"}}), "late");
    let late = s.state.reports.last().unwrap();
    assert_eq!(
        (late.ticket.as_deref(), late.text.as_str()),
        (None, "late reply")
    );
    let a = &s.state.agents["eng"];
    assert_eq!(
        (a.active.as_deref(), a.prompt.as_deref()),
        (Some("t2"), Some("p2"))
    );
    assert!(a.busy);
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

/// A kitchen whose idle sous reads its inbox on `socket`, with the board on.
fn board_with_sous(home: &TestHome, s: &mut Supervisor) -> std::os::unix::net::UnixListener {
    s.state.board.on = true;
    let socket = home.path().join("sous.sock");
    let inbox = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut sous = s.state.agents["eng"].clone();
    sous.name = "sous".into();
    sous.execution = "sous-execution".into();
    sous.socket = Some(socket);
    sous.busy = false;
    sous.active = None;
    sous.prompt = None;
    sous.ticket_prompt = None;
    s.state.agents.insert("sous".into(), sous);
    s.state
        .create_ask("Ship", None, None, crate::board::Source::HeadChef)
        .unwrap();
    inbox
}

#[test]
fn an_unconfirmed_head_chef_message_is_uncertain_after_a_restart_and_frees_the_sous() {
    use crate::board::{AskId, Author, Delivery};
    let (home, mut s) = active();
    let inbox = board_with_sous(&home, &mut s);
    let first = s
        .state
        .post(AskId(1), Author::HeadChef, "keep the old flag")
        .unwrap()
        .unwrap();
    s.tick().unwrap();
    let (stream, _) = inbox.accept().unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert!(line.contains("[A1] From the head chef"), "{line}");
    // Written to the inbox, but no prompt has named it: still in flight, holding the sous.
    let ticket =
        |s: &Supervisor, id: &str| s.state.tickets.iter().find(|t| t.id == id).unwrap().clone();
    assert_eq!(ticket(&s, &first).status, "delivering");
    assert_eq!(
        s.state.agents["sous"].active.as_deref(),
        Some(first.as_str())
    );
    let delivery = |s: &Supervisor| s.state.thread(AskId(1)).unwrap()[1].delivery;
    assert_eq!(delivery(&s), Some(Delivery::Sent));

    // The prompt hook never arrives. A restarted supervisor drains what was saved, then gives
    // up on the send without resending it.
    drop(s);
    let mut s = start(home.path());
    s.state.board.on = true;
    s.drain_events().unwrap();
    s.recover_unconfirmed();
    assert_eq!(ticket(&s, &first).status, "interrupted");
    assert_eq!(delivery(&s), Some(Delivery::Uncertain));
    assert!(s.state.agents["sous"].active.is_none() && !s.state.agents["sous"].busy);

    // The queue moves on: the next message goes out and is delivered once its prompt names it.
    let second = s
        .state
        .post(AskId(1), Author::HeadChef, "and the docs")
        .unwrap()
        .unwrap();
    s.tick().unwrap();
    let (stream, _) = inbox.accept().unwrap();
    line.clear();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert!(line.contains("and the docs") && !line.contains("keep the old flag"));
    s.event(
        "sous",
        Lifecycle::Prompt {
            prompt: Some("p2"),
            tickets: vec![second.as_str()],
        },
    );
    assert_eq!(ticket(&s, &second).status, "completed");
    assert_eq!(ticket(&s, &first).status, "interrupted");
}

#[test]
fn a_failed_save_keeps_no_change_or_receipt_and_the_retry_does_the_work_once() {
    use std::os::unix::fs::PermissionsExt;
    let (home, mut s) = active();
    s.state.board.on = true;
    let create = request(json!({"op":"ask-create","title":"Ship","request_id":"k1","by":"sous"}));
    let mode = |m| fs::set_permissions(home.path(), fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    let failed = s.command(&create);
    mode(0o755);
    assert!(failed.is_err());
    assert!(s.state.board.asks.is_empty() && s.state.receipts.is_empty());

    let first = s.command(&create).unwrap();
    assert_eq!(first["ask"]["id"], "A1");
    assert_eq!(s.command(&create).unwrap(), first);
    // After a restart the saved receipt still answers the retry, and there is one ask.
    let mut s = start(home.path());
    s.state.board.on = true;
    assert_eq!(s.command(&create).unwrap(), first);
    assert_eq!(s.state.board.asks.len(), 1);
}

#[test]
fn a_blocked_cooks_report_stays_under_its_tickets_ask_and_the_finish_still_reports() {
    for board in [true, false] {
        let (_home, mut s) = active();
        s.state.board.on = board;
        if board {
            s.state
                .create_ask("Ship", None, None, crate::board::Source::HeadChef)
                .unwrap();
            s.state.tickets[0].ask = Some(crate::board::AskId(1));
        }
        s.event(
            "eng",
            Lifecycle::Blocked {
                prompt: "p1",
                text: "Claude blocked, needs approval".into(),
            },
        );
        s.state
            .agents
            .get_mut("eng")
            .unwrap()
            .blocked
            .as_mut()
            .unwrap()
            .since = 0;
        s.tick().unwrap();
        let blocked = s
            .state
            .reports
            .iter()
            .find(|r| r.outcome == "blocked")
            .unwrap();
        if board {
            assert_eq!(
                (blocked.ticket.as_deref(), blocked.interim),
                (Some("t1"), true)
            );
            let snapshot =
                serde_json::to_value(s.state.snapshot(1, &Default::default()).unwrap()).unwrap();
            assert_eq!(snapshot["reports"][0]["ticket"], "t1");
        } else {
            // With the board off a blocked report is exactly as before.
            assert_eq!((blocked.ticket.as_deref(), blocked.interim), (None, false));
        }

        // The ticket still finishes with a report of its own.
        s.event(
            "eng",
            Lifecycle::Finished {
                prompt: "p1",
                text: "DONE".into(),
                silent: false,
            },
        );
        let finished: Vec<_> = s
            .state
            .reports
            .iter()
            .filter(|r| r.ticket.as_deref() == Some("t1") && !r.interim)
            .map(|r| r.outcome.as_str())
            .collect();
        assert_eq!(finished, ["completed"], "board {board}");
        assert_eq!(s.state.tickets[0].status, "completed");
        if board {
            let kinds: Vec<_> = s
                .state
                .thread(crate::board::AskId(1))
                .unwrap()
                .iter()
                .map(|e| serde_json::to_value(e).unwrap()["kind"].clone())
                .collect();
            assert!(kinds.contains(&json!("ticket_finished")), "{kinds:?}");
        }
    }
}

#[test]
fn turning_the_board_off_shows_a_saved_interim_report_untracked_again() {
    let (home, mut s) = active();
    let inbox = board_with_sous(&home, &mut s);
    s.state.tickets[0].ask = Some(crate::board::AskId(1));
    s.event(
        "eng",
        Lifecycle::Blocked {
            prompt: "p1",
            text: "Claude blocked, needs approval".into(),
        },
    );
    s.state
        .agents
        .get_mut("eng")
        .unwrap()
        .blocked
        .as_mut()
        .unwrap()
        .since = 0;
    s.tick().unwrap();
    let read = |inbox: &std::os::unix::net::UnixListener| {
        let (stream, _) = inbox.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    };
    assert!(read(&inbox).contains("Cook eng · ticket t1"));
    s.save().unwrap();
    drop(s);

    // Restarted with the board off (no setting), and the sous replaying its unread reports.
    let mut s = start(home.path());
    assert!(!s.state.board.on);
    for report in &mut s.state.reports {
        report.sent_to = None;
    }
    s.tick().unwrap();
    let replayed = read(&inbox);
    assert!(
        replayed.contains("Cook eng · ticket untracked"),
        "{replayed}"
    );
    let listed = s.command(&request(json!({"op":"reports"}))).unwrap();
    assert_eq!(listed["reports"][0]["ticket"], Value::Null);
    assert!(listed["reports"][0].get("interim").is_none(), "{listed}");
}

#[test]
fn settings_that_break_after_they_were_read_change_neither_the_board_nor_saved_state() {
    let (home, s) = active();
    s.save().unwrap();
    drop(s);
    fs::write(home.path().join("config.toml"), "board = true\n").unwrap();
    let mut s = start(home.path());
    assert!(s.state.board.on);
    s.state.tickets[0].ask = Some(crate::board::AskId(1));
    let ticket = s.state.tickets[0].id.clone();
    s.state.agents.get_mut("eng").unwrap().active = Some(ticket.clone());
    s.state
        .untracked("eng", "mid".into(), "BLOCKED".into(), "blocked");
    assert!(s.state.reports.iter().any(|r| r.interim));
    s.save().unwrap();
    drop(s);

    // Read at start; the file breaks before the state loads.
    let settings = settings::for_kitchen(home.path()).unwrap();
    fs::write(home.path().join("config.toml"), "board = \"yes\"\n").unwrap();
    let path = home.path().join("state.json");
    let saved = fs::read_to_string(&path).unwrap();
    let s = Supervisor::new(
        home.path().into(),
        Box::new(crate::host::Multiplexer::new(home.path()).unwrap()),
        &settings,
    )
    .unwrap();
    assert!(s.state.board.on, "the board stays as it was read");
    assert!(
        s.state
            .reports
            .iter()
            .any(|r| r.interim && r.ticket.as_deref() == Some(ticket.as_str())),
        "the mid-ticket report keeps its ticket"
    );
    s.save().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
}

#[test]
fn status_shows_how_long_the_active_ticket_has_been_open() {
    let (_home, mut s) = active();
    s.state.tickets[0].queued_at = Some(crate::pause::now() - 90);
    let v = s.command(&request(json!({"op":"status"}))).unwrap();
    let open = v["agents"][0]["active_seconds"].as_u64().unwrap();
    assert!((90..95).contains(&open), "{open}");
}
#[test]
fn a_released_codex_turn_that_ends_while_disconnected_reports_once() {
    for newer_ticket in [false, true] {
        let (home, mut s) = active();
        let path = home.path().join("codex.sock");
        let _mock = codex_mock::Server::start(&path);
        s.codex = codex::Runtime::for_test(&path);
        let mut a = s.state.agents["eng"].clone();
        a.backend = Backend::Codex;
        let client = s.codex.client().unwrap();
        a.session = Some(client.start_thread(&a, json!({})).unwrap());
        client.start_turn(&a, "role", &[]).unwrap();
        let p1 = client.start_turn(&a, "first", &[]).unwrap();
        (a.prompt, a.ticket_prompt) = (Some(p1.clone()), Some(p1.clone()));
        a.last_observed_turn = Some(p1);
        s.state.agents.insert("eng".into(), a);
        s.command(&request(json!({"op":"release","name":"eng"})))
            .unwrap();
        if newer_ticket {
            s.state.tickets.push(Ticket {
                id: "t2".into(),
                ..s.state.tickets[0].clone()
            });
            let a = s.state.agents.get_mut("eng").unwrap();
            let p2 = s.codex.client().unwrap().start_turn(a, "second", &[]);
            (a.active, a.ticket_prompt) = (Some("t2".into()), Some(p2.unwrap()));
            (a.prompt, a.busy) = (a.ticket_prompt.clone(), true);
        }
        // The turns complete while kitchen is disconnected; only reconciliation can see them.
        std::thread::sleep(Duration::from_millis(300));
        for _ in 0..2 {
            s.codex
                .reconnect_for_test(&path, home.path(), &s.state)
                .unwrap();
            s.drain_events().unwrap();
        }
        let count = |text: &str, ticket: Option<&str>| {
            (s.state.reports.iter())
                .filter(|r| r.text == text && r.ticket.as_deref() == ticket)
                .count()
        };
        assert_eq!(count("DONE: first", None), 1, "{newer_ticket}");
        let newer = usize::from(newer_ticket);
        assert_eq!(count("DONE: second", Some("t2")), newer, "{newer_ticket}");
        let second = s.state.reports.iter().filter(|r| r.text == "DONE: second");
        assert_eq!(second.count(), newer, "{newer_ticket}");
    }
}
#[test]
fn a_released_turn_reported_with_its_start_leaves_the_cook_idle() {
    let (_home, mut s) = active();
    s.command(&request(json!({"op":"release","name":"eng"})))
        .unwrap();
    // agy reports a turn's start together with its end.
    s.event("eng", Lifecycle::TurnStarted("p1".into()));
    s.event(
        "eng",
        Lifecycle::TurnFinished {
            id: "p1".into(),
            outcome: "completed".into(),
            text: "late reply".into(),
            silent: false,
        },
    );
    let late = s.state.reports.last().unwrap();
    assert_eq!(
        (late.ticket.as_deref(), late.text.as_str()),
        (None, "late reply")
    );
    let a = &s.state.agents["eng"];
    assert!(!a.busy && a.prompt.is_none(), "{:?}", a.prompt);
}

#[test]
fn a_board_file_from_before_version_4_is_saved_as_4_even_with_the_board_off() {
    let (home, s) = active();
    s.save().unwrap();
    drop(s);
    fs::write(home.path().join("config.toml"), "board = true\n").unwrap();
    let mut s = start(home.path());
    s.state
        .create_ask("Ship", None, None, crate::board::Source::HeadChef)
        .unwrap();
    s.save().unwrap();
    drop(s);
    // As a board build before version 4 saved it: version 3, which a release reads as its own.
    let path = home.path().join("state.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["version"] = json!(3);
    fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();

    fs::remove_file(home.path().join("config.toml")).unwrap();
    let s = start(home.path());
    assert!(!s.state.board.on);
    s.save().unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["version"], protocol::STATE_VERSION);
    assert_eq!(saved["board"]["asks"][0]["title"], "Ship");
}

/// The keys main's release writes for a ticket, a report, an agent and the state itself.
const MAIN_TICKET: [&str; 7] = [
    "cook",
    "id",
    "origin",
    "queued_at",
    "reply_to",
    "status",
    "text",
];
const MAIN_REPORT: [&str; 11] = [
    "acknowledged",
    "context",
    "cook",
    "execution",
    "id",
    "outcome",
    "prompt",
    "received_at",
    "sent_to",
    "text",
    "ticket",
];
const MAIN_AGENT: [&str; 25] = [
    "active",
    "backend",
    "blocked",
    "busy",
    "context",
    "cwd",
    "effort",
    "execution",
    "handle",
    "imported",
    "last_observed_turn",
    "model",
    "name",
    "paused",
    "permissions",
    "prompt",
    "ready",
    "released",
    "reported_turns",
    "role",
    "session",
    "socket",
    "startup_deadline",
    "ticket_prompt",
    "transcript",
];

fn keys(value: &Value) -> Vec<String> {
    value.as_object().unwrap().keys().cloned().collect()
}

/// Every board-only field a ticket, report and agent can carry, set as a board kitchen sets them.
fn with_every_board_field(s: &mut Supervisor) {
    let t = &mut s.state.tickets[0];
    (t.ask, t.head_chef) = (Some(crate::board::AskId(1)), true);
    (t.started_at, t.finished_at) = (Some(1), Some(2));
    s.state.agents.get_mut("eng").unwrap().board = true;
    s.state
        .untracked("eng", "mid".into(), "BLOCKED".into(), "blocked");
    s.state.reports.last_mut().unwrap().interim = true;
}

#[test]
fn a_board_off_state_file_has_exactly_mains_keys_at_every_level() {
    let (home, mut s) = active();
    // Every field set, so none is left out as a default and each main key is checked against
    // the allowlist: one missing from it would save this file in the board's format.
    let usage = || crate::context::Usage {
        input: Some(1),
        max: Some(2),
        percent: Some(50.0),
    };
    let a = s.state.agents.get_mut("eng").unwrap();
    (a.model, a.effort) = (Some("m".into()), Some("e".into()));
    a.startup_deadline = Some(1);
    a.blocked = Some(crate::state::Blocked {
        id: "b".into(),
        reason: "r".into(),
        since: 1,
        reported: true,
    });
    (a.paused, a.ticket_prompt) = (Some("p".into()), Some("tp".into()));
    (a.session, a.last_observed_turn) = (Some("s".into()), Some("o".into()));
    (a.released, a.reported_turns) = (Some("x".into()), Some(1));
    (a.context, a.transcript) = (Some(usage()), Some("/t".into()));
    let t = &mut s.state.tickets[0];
    (t.origin, t.reply_to, t.queued_at) = (Some("/o".into()), Some("r".into()), Some(1));
    s.state.report("t1", "DONE".into(), "completed");
    let r = s.state.reports.last_mut().unwrap();
    (r.execution, r.prompt, r.context) = (Some("x".into()), Some("p".into()), Some(usage()));
    (r.sent_to, r.received_at) = (Some("sous".into()), Some(1));
    s.save().unwrap();
    let saved: Value =
        serde_json::from_slice(&fs::read(home.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["version"], 3, "{saved}");
    assert_eq!(saved["reports"].as_array().unwrap().len(), 1);
    assert_eq!(
        keys(&saved),
        ["agents", "reports", "suspended", "tickets", "version"]
    );
    for agent in saved["agents"].as_object().unwrap().values() {
        assert_eq!(keys(agent), MAIN_AGENT);
    }
    for ticket in saved["tickets"].as_array().unwrap() {
        assert_eq!(keys(ticket), MAIN_TICKET);
    }
    for report in saved["reports"].as_array().unwrap() {
        assert_eq!(keys(report), MAIN_REPORT);
    }
}

#[test]
fn a_board_only_field_anywhere_saves_the_boards_format_with_the_board_off() {
    let (home, mut s) = active();
    assert!(!s.state.board.on);
    // As recovering an unlinked delivery leaves it: no ask, only a board time.
    s.state.tickets[0].finished_at = Some(1);
    s.save().unwrap();
    let path = home.path().join("state.json");
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["version"], protocol::STATE_VERSION);
    assert_eq!(saved["tickets"][0]["finished_at"], 1);
    s.state.tickets[0].finished_at = None;
    with_every_board_field(&mut s);
    s.save().unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["version"], protocol::STATE_VERSION);
}

#[test]
fn board_off_replies_carry_only_mains_fields() {
    let (_home, mut s) = active();
    with_every_board_field(&mut s);
    let status = s
        .command(&request(json!({"op":"status","full":true})))
        .unwrap();
    for ticket in status["tickets"].as_array().unwrap() {
        assert_eq!(keys(ticket), MAIN_TICKET, "{ticket}");
    }
    for report in status["reports"].as_array().unwrap() {
        assert_eq!(keys(report), MAIN_REPORT, "{report}");
    }
    for row in status["agents"].as_array().unwrap() {
        assert_eq!(keys(&row["agent"]), MAIN_AGENT, "{row}");
    }
    let reports = s.command(&request(json!({"op":"reports"}))).unwrap();
    for report in reports["reports"].as_array().unwrap() {
        assert_eq!(keys(report), MAIN_REPORT, "{report}");
    }
    let line = s.command(&request(json!({"op":"statusline"}))).unwrap();
    for report in line["reports"].as_array().unwrap() {
        assert_eq!(keys(report), MAIN_REPORT, "{report}");
    }
    for row in line["agents"].as_array().unwrap() {
        assert_eq!(keys(&row["agent"]), MAIN_AGENT, "{row}");
    }
}
