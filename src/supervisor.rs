use crate::{
    claude, platform,
    session::{Handle, Host},
    state::{Agent, State, Ticket},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Supervisor {
    pub home: PathBuf,
    pub state: State,
    host: Box<dyn Host>,
    closing: bool,
    last_liveness: Option<std::time::Instant>,
}
impl Supervisor {
    pub fn new(home: PathBuf, host: Box<dyn Host>) -> Result<Self> {
        fs::create_dir_all(home.join("events"))?;
        let path = home.join("state.json");
        let state = if path.exists() {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            State::default()
        };
        Ok(Self {
            home,
            state,
            host,
            closing: false,
            last_liveness: None,
        })
    }
    fn save(&self) -> Result<()> {
        platform::atomic(
            &self.home.join("state.json"),
            &serde_json::to_vec_pretty(&self.state)?,
        )
    }
    fn interrupt(&mut self, name: &str, reason: &str) {
        let ids: Vec<_> = self
            .state
            .tickets
            .iter()
            .filter(|t| {
                t.cook == name && ["queued", "delivering", "delivered"].contains(&t.status.as_str())
            })
            .map(|t| t.id.clone())
            .collect();
        for id in ids {
            self.state.report(&id, reason.into(), "interrupted");
        }
        if let Some(a) = self.state.agents.get_mut(name) {
            a.active = None;
            a.ticket_prompt = None;
        }
    }
    fn add(
        &mut self,
        name: &str,
        role: &str,
        cwd: PathBuf,
        terminal: Option<u32>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Value> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        {
            bail!("invalid agent name");
        }
        self.drain_events()?;
        if let Some(a) = self.state.agents.get(name) {
            if a.handle.alive(&mut *self.host) {
                bail!("agent already running: {name}");
            }
            self.interrupt(name, "agent replaced before completing its tickets");
        }
        let cwd = fs::canonicalize(cwd).context("working directory does not exist")?;
        if !cwd.is_dir() {
            bail!("working directory is not a folder");
        }
        claude::check_login()?;
        let execution = uuid::Uuid::new_v4().to_string();
        let mut launch = claude::launch(&self.home, name, role, &execution, cwd.clone())?;
        for (flag, value) in [("--model", model), ("--effort", effort)] {
            if let Some(value) = value {
                launch.args.extend([flag.into(), value.into()]);
            }
        }
        self.host.prepare(&mut launch);
        let handle = match terminal {
            Some(pid) => Handle::Terminal(platform::Process::capture(pid)?),
            None => Handle::Hosted(self.host.start(&launch)?),
        };
        let view = handle.view(&*self.host);
        self.state.agents.insert(
            name.into(),
            Agent {
                name: name.into(),
                role: role.into(),
                cwd,
                execution: execution.clone(),
                handle,
                socket: None,
                ready: false,
                busy: false,
                prompt: None,
                active: None,
                paused: None,
                ticket_prompt: None,
            },
        );
        self.save()?;
        Ok(
            json!({"agent":name,"execution":execution,"view":view,"launch":if terminal.is_some(){Some(launch)}else{None}}),
        )
    }
    pub fn command(&mut self, r: &Value) -> Result<Value> {
        let arg = |key: &str| r[key].as_str().with_context(|| format!("missing {key}"));
        match arg("op")? {
            "wake" => Ok(json!({"ok":true})),
            "open" => {
                if let Some(a) = self.state.agents.get("sous")
                    && a.handle.alive(&mut *self.host)
                {
                    return Ok(
                        json!({"agent":"sous","already_running":true,"view":a.handle.view(&*self.host)}),
                    );
                }
                self.add(
                    "sous",
                    "sous",
                    PathBuf::from(arg("cwd")?),
                    r["terminal_pid"].as_u64().map(|p| p as u32),
                    None,
                    None,
                )
            }
            "hire" => {
                let name = arg("name")?;
                if name == "sous" {
                    bail!("sous is reserved");
                }
                if !self.state.agents.contains_key("sous") {
                    bail!("open the kitchen first");
                }
                self.add(
                    name,
                    arg("role")?,
                    PathBuf::from(arg("cwd")?),
                    None,
                    r["model"].as_str(),
                    r["effort"].as_str(),
                )
            }
            "ticket" => {
                let name = arg("name")?;
                let a = self.state.agents.get(name).context("unknown cook")?;
                if name == "sous" {
                    bail!("tickets are for cooks");
                }
                if !a.handle.alive(&mut *self.host) {
                    bail!("cook is not running");
                }
                let id = uuid::Uuid::new_v4().to_string();
                self.state.tickets.push(Ticket {
                    id: id.clone(),
                    cook: name.into(),
                    text: arg("text")?.into(),
                    status: "queued".into(),
                });
                self.save()?;
                Ok(json!({"ticket":id,"status":"queued"}))
            }
            "reports" => {
                if let Some(id) = r["ack"].as_str() {
                    let report = self
                        .state
                        .reports
                        .iter_mut()
                        .find(|x| x.id == id)
                        .context("unknown report")?;
                    report.acknowledged = true;
                    self.save()?;
                    return Ok(json!({"acknowledged":id}));
                }
                Ok(
                    json!({"reports":self.state.reports.iter().filter(|x|!x.acknowledged).collect::<Vec<_>>()}),
                )
            }
            "statusline" => {
                let agents: Vec<_> = self
                    .state
                    .agents
                    .values()
                    .map(|a| json!({"agent":a,"alive":a.ready}))
                    .collect();
                Ok(
                    json!({"kitchen":crate::project::read(&self.home)?,"agents":agents,"reports":self.state.reports}),
                )
            }
            "status" => {
                let agents:Vec<_>=self.state.agents.values().map(|a|json!({"agent":a,"alive":a.handle.alive(&mut *self.host),"view":a.handle.view(&*self.host)})).collect();
                Ok(
                    json!({"kitchen":crate::project::read(&self.home).ok(),"kitchen_id":self.home.file_name().map(|s|s.to_string_lossy()),"supervisor_pid":std::process::id(),"agents":agents,"tickets":self.state.tickets,"reports":self.state.reports}),
                )
            }
            "attach" => {
                let a = self
                    .state
                    .agents
                    .get(arg("name")?)
                    .context("unknown agent")?;
                let Handle::Hosted(h) = &a.handle else {
                    bail!("UNSUPPORTED: agent already runs in a user terminal");
                };
                Ok(json!({"attach":self.host.attach(h)?}))
            }
            "peek" => {
                let a = self
                    .state
                    .agents
                    .get(arg("name")?)
                    .context("unknown agent")?;
                Ok(json!({"agent":a.name,"screen":a.handle.screen(&*self.host)?}))
            }
            "press" => {
                let a = self
                    .state
                    .agents
                    .get(arg("name")?)
                    .context("unknown agent")?;
                let screen = a.handle.screen(&*self.host)?;
                let expect = arg("expect")?;
                if expect.is_empty() || !screen.contains(expect) {
                    bail!("STALE_SCREEN: expected text is no longer on screen");
                }
                if let Handle::Hosted(h) = &a.handle {
                    self.host.press(h, arg("key")?)?;
                } else {
                    bail!("UNSUPPORTED: foreground keyboard");
                }
                Ok(json!({"pressed":arg("key")?}))
            }
            "clock-out" => {
                let name = arg("name")?;
                if name == "sous" {
                    bail!("use close to stop the sous");
                }
                self.drain_events()?;
                let a = self.state.agents.get(name).context("unknown cook")?;
                a.handle.stop(&mut *self.host)?;
                self.interrupt(name, "cook clocked out");
                self.state.agents.remove(name);
                self.save()?;
                Ok(json!({"clocked_out":name}))
            }
            "close" => {
                self.drain_events()?;
                let mut warnings = Vec::new();
                let processes: Vec<_> = self
                    .state
                    .agents
                    .values()
                    .filter_map(|a| a.handle.process(&*self.host).map(|p| (a.name.clone(), p)))
                    .collect();
                for a in self.state.agents.values() {
                    if let Err(error) = a.handle.stop(&mut *self.host) {
                        warnings.push(format!("could not stop agent {}: {error}", a.name));
                    }
                }
                warnings.extend(crate::session::wait_for_exit(&processes));
                self.host.close()?;
                let names: Vec<_> = self.state.agents.keys().cloned().collect();
                for name in names {
                    self.interrupt(&name, "kitchen closed");
                }
                self.state.agents.clear();
                self.closing = true;
                self.save()?;
                Ok(json!({"closed":true,"warnings":warnings}))
            }
            _ => bail!("unknown command"),
        }
    }
    fn event(&mut self, e: &Value) {
        let Some(exec) = e["execution"].as_str() else {
            return;
        };
        let p = &e["payload"];
        if p["session_id"].as_str() != Some(exec) {
            return;
        }
        let Some(name) = self
            .state
            .agents
            .values()
            .find(|a| a.execution == exec)
            .map(|a| a.name.clone())
        else {
            return;
        };
        let a = self.state.agents.get_mut(&name).unwrap();
        match p["hook_event_name"].as_str().unwrap_or("") {
            "SessionStart" => {
                a.ready = true;
                a.socket = e["socket"].as_str().map(PathBuf::from);
            }
            "UserPromptSubmit" => {
                a.busy = true;
                a.paused = None;
                a.prompt = p["prompt_id"].as_str().map(String::from);
                if let Some(id) = &a.active {
                    let marker = format!("Kitchen ticket {id}\n");
                    if p["prompt"].as_str().unwrap_or("").contains(&marker) {
                        a.ticket_prompt = a.prompt.clone();
                        if let Some(ticket) = self.state.tickets.iter_mut().find(|t| t.id == *id) {
                            ticket.status = "delivered".into();
                        }
                    } else if a.ticket_prompt.take().is_some() {
                        let id = a.active.take().unwrap();
                        self.state.report(
                            &id,
                            "another prompt replaced the ticket turn".into(),
                            "interrupted",
                        );
                    }
                }
            }
            "Stop" => {
                if a.prompt.as_deref() != p["prompt_id"].as_str() || a.prompt.is_none() {
                    return;
                }
                a.busy = false;
                a.prompt = None;
                if a.ticket_prompt.as_deref() != p["prompt_id"].as_str() {
                    return;
                }
                a.ticket_prompt = None;
                if let Some(id) = a.active.take() {
                    let mut report = p["last_assistant_message"]
                        .as_str()
                        .unwrap_or("turn finished without a report")
                        .to_owned();
                    if let Some(tasks) = p["background_tasks"]
                        .as_array()
                        .filter(|tasks| !tasks.is_empty())
                    {
                        report.push_str(&format!("\n\nBackground work remains: {}. The turn has finished; these tasks are not awaited.", serde_json::to_string(tasks).unwrap()));
                    }
                    self.state.report(&id, report, "completed");
                }
            }
            "StopFailure" => {
                if p["prompt_id"].is_string() && p["prompt_id"].as_str() != a.prompt.as_deref() {
                    return;
                }
                let detail = format!(
                    "{}: {}",
                    p["error"].as_str().unwrap_or("turn failed"),
                    p["error_details"]
                        .as_str()
                        .or(p["last_assistant_message"].as_str())
                        .unwrap_or("no details supplied")
                );
                let owns_ticket = a.ticket_prompt.is_some();
                a.ticket_prompt = None;
                a.paused = Some(detail.clone());
                a.busy = false;
                a.prompt = None;
                if owns_ticket && let Some(id) = a.active.take() {
                    self.state.report(&id, detail, "paused");
                }
            }
            "SessionEnd" => {
                a.ready = false;
                a.busy = false;
                a.socket = None;
                self.interrupt(&name, "agent session ended");
            }
            _ => {}
        }
    }
    fn drain_events(&mut self) -> Result<()> {
        // Events are durable until the state change has been saved.
        let mut events = Vec::new();
        for entry in fs::read_dir(self.home.join("events"))? {
            let path = entry?.path();
            if path.extension().is_some_and(|x| x == "json") {
                let bytes = fs::read(&path)?;
                let v: Value = serde_json::from_slice(&bytes)?;
                events.push((path, v));
            }
        }
        // Files may be enumerated out of order. Hooks carry their submission order in the spool name.
        events.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (path, e) in events {
            self.event(&e);
            self.save()?;
            fs::remove_file(path)?;
        }
        Ok(())
    }
    fn tick(&mut self) -> Result<()> {
        self.drain_events()?;
        let names: Vec<_> = self.state.agents.keys().cloned().collect();
        if self
            .last_liveness
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(3))
        {
            self.last_liveness = Some(std::time::Instant::now());
            for name in &names {
                let a = &self.state.agents[name];
                let outstanding = self.state.tickets.iter().any(|t| {
                    t.cook == *name
                        && ["queued", "delivering", "delivered"].contains(&t.status.as_str())
                });
                if (a.ready || outstanding) && !a.handle.alive(&mut *self.host) {
                    self.interrupt(name, "agent process exited");
                    let a = self.state.agents.get_mut(name).unwrap();
                    a.ready = false;
                    a.busy = false;
                    a.socket = None;
                    self.save()?;
                }
            }
        }
        for name in names.into_iter().filter(|n| n != "sous") {
            let a = self.state.agents[&name].clone();
            if !a.ready || a.busy || a.active.is_some() || a.paused.is_some() {
                continue;
            }
            let Some(socket) = a.socket else { continue };
            let Some(index) = self
                .state
                .tickets
                .iter()
                .position(|t| t.cook == name && t.status == "queued")
            else {
                continue;
            };
            let t = self.state.tickets[index].clone();
            self.state.tickets[index].status = "delivering".into();
            self.state.agents.get_mut(&name).unwrap().active = Some(t.id.clone());
            self.state.agents.get_mut(&name).unwrap().busy = true;
            self.save()?;
            let frame = claude::frame("sous", &format!("Kitchen ticket {}\n{}", t.id, t.text));
            match platform::send(&socket, &frame) {
                Ok(()) => self.state.tickets[index].status = "delivered".into(),
                Err(e) => {
                    self.state
                        .report(&t.id, format!("delivery interrupted: {e}"), "interrupted");
                    let a = self.state.agents.get_mut(&name).unwrap();
                    a.active = None; /* Keep busy: a partial write may have reached the cook. */
                }
            }
            self.save()?;
        }
        let Some(sous) = self.state.agents.get("sous").cloned() else {
            return Ok(());
        };
        if !sous.ready {
            return Ok(());
        }
        let Some(reply) = &sous.socket else {
            return Ok(());
        };
        for index in 0..self.state.reports.len() {
            let r = self.state.reports[index].clone();
            if r.acknowledged || r.sent_to.as_deref() == Some(&sous.execution) {
                continue;
            }
            let text = format!(
                "Cook {} · ticket {}\nReport {} ({})\n{}\nAcknowledge with: kitchen reports --ack {}",
                r.cook, r.ticket, r.id, r.outcome, r.text, r.id
            );
            if platform::send(reply, &claude::frame("kitchen-supervisor", &text)).is_ok() {
                self.state.reports[index].sent_to = Some(sous.execution.clone());
                self.save()?;
            }
        }
        Ok(())
    }
    pub fn run(mut self) -> Result<()> {
        platform::watch_termination()?;
        let endpoint = platform::Endpoint::bind(&self.home)?;
        claude::install(&self.home, &fs::canonicalize(std::env::current_exe()?)?)?;
        // Hooks may confirm a send or finish a turn while the supervisor is down.
        self.drain_events()?;
        // Only a send without a confirmed prompt has an uncertain outcome.
        let active: Vec<_> = self
            .state
            .tickets
            .iter()
            .filter(|t| {
                t.status == "delivering"
                    && self
                        .state
                        .agents
                        .get(&t.cook)
                        .is_none_or(|a| a.ticket_prompt.is_none())
            })
            .map(|t| t.id.clone())
            .collect();
        for id in active {
            self.state.report(
                &id,
                "supervisor restarted during delivery; ticket was not resent".into(),
                "interrupted",
            );
            for a in self.state.agents.values_mut() {
                if a.active.as_deref() == Some(&id) {
                    a.active = None;
                }
            }
        }
        self.save()?;
        while !self.closing && !platform::termination_requested() {
            match endpoint.listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false)?;
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    let mut line = String::new();
                    let result = (|| -> Result<Value> {
                        BufReader::new(&stream).read_line(&mut line)?;
                        let r: Value = serde_json::from_str(&line)?;
                        self.command(&r)
                    })();
                    let response = match result {
                        Ok(v) => v,
                        Err(e) => json!({"error":format!("{e:#}")}),
                    };
                    let _ = writeln!(stream, "{response}");
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                Err(e) => return Err(e.into()),
            }
            self.tick()?;
        }
        Ok(())
    }
}
pub fn run(home: &Path) -> Result<()> {
    let host: Box<dyn Host> = Box::new(crate::host::Multiplexer::new(home)?);
    #[cfg(feature = "test-host")]
    let host: Box<dyn Host> = if std::env::var_os("KITCHEN_TEST_AGENT").is_some() {
        Box::new(crate::test_host::ProcessHost::default())
    } else {
        host
    };
    Supervisor::new(home.to_owned(), host)?.run()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn active() -> (tempfile::TempDir, Supervisor) {
        let home = tempfile::tempdir_in(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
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
        });
        (home, s)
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
    fn buffered_completion_survives_clock_out() {
        let (home, mut s) = active();
        s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted("missing".into());
        fs::write(home.path().join("events/1.json"), serde_json::to_vec(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"done"}})).unwrap()).unwrap();
        s.command(&json!({"op":"clock-out","name":"eng"})).unwrap();
        assert_eq!(s.state.reports[0].outcome, "completed");
    }
    #[test]
    #[ignore = "live host check: requires the installed session host"]
    fn close_waits_after_host_pane_disappears() {
        let (home, mut s) = active();
        fs::create_dir_all(home.path().join("agents/native")).unwrap();
        let launch = crate::session::Launch {
            program: "/usr/bin/python3".into(),
            args: vec!["-c".into(), "import pathlib, signal, sys, time\np=pathlib.Path(sys.argv[1])\ndef stop(*args):\n time.sleep(0.3)\n (p/'finished').touch()\n sys.exit(0)\nsignal.signal(signal.SIGHUP, stop)\nsignal.signal(signal.SIGTERM, stop)\nprint('READY: delayed-exit agent', flush=True)\n(p/'ready').touch()\ntime.sleep(15)".into(), home.path().display().to_string()],
            env: std::collections::BTreeMap::from([("KITCHEN_EXECUTION".into(), "native".into()), ("KITCHEN_HOME".into(), home.path().display().to_string())]),
            cwd: home.path().into(),
        };
        let handle = s.host.start(&launch).unwrap();
        s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted(handle.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !home.path().join("ready").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("{}", s.host.screen(&handle).unwrap());
        let process = s.host.process(&handle).unwrap();
        let response = s.command(&json!({"op":"close"})).unwrap();
        println!(
            "close result: {response}; process alive: {}",
            process.alive()
        );
        assert!(home.path().join("finished").exists());
        assert!(!process.alive());
        assert_eq!(response["warnings"], json!([]));
    }
    #[test]
    fn close_waits_for_agent_exit_and_reports_survivors() {
        for slow in [false, true] {
            let (home, mut s) = active();
            let script = "import pathlib, signal, sys, time\np=pathlib.Path(sys.argv[1])\ndef stop(*args):\n time.sleep(float(sys.argv[2]))\n (p/'finished').touch()\n sys.exit(0)\nsignal.signal(signal.SIGTERM, stop)\n(p/'ready').touch()\ntime.sleep(15)";
            let mut child = std::process::Command::new("python3")
                .args(["-c", script])
                .arg(home.path())
                .arg(if slow { "10" } else { "0.3" })
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !home.path().join("ready").exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            s.state.agents.get_mut("eng").unwrap().handle =
                Handle::Terminal(platform::Process::capture(child.id()).unwrap());
            let start = std::time::Instant::now();
            let response = s.command(&json!({"op":"close"})).unwrap();
            let finished = home.path().join("finished").exists();
            let exited = child.try_wait().unwrap().is_some();
            let _ = child.kill();
            child.wait().unwrap();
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
                assert_eq!(response["warnings"], json!([]));
            }
        }
    }
    #[test]
    fn dead_cook_before_checkin_reports_queued_work() {
        let (_home, mut s) = active();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        s.host = Box::new(CountingHost(calls, false));
        let a = s.state.agents.get_mut("eng").unwrap();
        a.handle = Handle::Hosted("dead".into());
        a.ready = false;
        a.active = None;
        s.state.tickets[0].status = "queued".into();
        s.tick().unwrap();
        assert_eq!(s.state.reports[0].outcome, "interrupted");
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
    fn another_prompt_cannot_orphan_an_active_ticket() {
        let (_home, mut s) = active();
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"p2","prompt":"unrelated manual message"}}));
        assert_eq!(s.state.reports.len(), 1);
        assert_eq!(s.state.reports[0].outcome, "interrupted");
        assert!(s.state.agents["eng"].busy);
    }
    #[test]
    fn failure_pauses_queue_and_preserves_reset_message() {
        let (_home, mut s) = active();
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"StopFailure","prompt_id":"p1","error":"rate_limit","error_details":"Limit reached; resets at 17:00 UTC"}}));
        assert_eq!(s.state.reports.len(), 1);
        assert!(s.state.reports[0].text.contains("resets at 17:00 UTC"));
        assert!(serde_json::to_value(&s.state.agents["eng"]).unwrap()["paused"].is_string());
    }
    #[test]
    fn background_work_does_not_hold_the_queue() {
        let (_home, mut s) = active();
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","background_tasks":[{"id":"bg","type":"shell","status":"running"}],"last_assistant_message":"server started"}}));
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
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"other","prompt":"unrelated"}}));
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"other","last_assistant_message":"not the ticket"}}));
        assert!(s.state.reports.is_empty());
        assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"ticket","prompt":"Kitchen ticket t1\nwork"}}));
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"ticket","last_assistant_message":"real report"}}));
        assert_eq!(s.state.reports[0].text, "real report");
    }
    #[test]
    fn nested_and_replaced_sessions_cannot_complete_ticket() {
        let (_home, mut s) = active();
        for (execution, session) in [("main-session", "nested"), ("old-session", "old-session")] {
            s.event(&json!({"execution":execution,"payload":{"session_id":session,"hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"wrong"}}));
        }
        assert!(s.state.reports.is_empty());
        assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
    }
}
