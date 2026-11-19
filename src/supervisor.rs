use crate::{
    claude, codex, platform,
    session::{Backend, Handle, Host, Lifecycle},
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
    codex: codex::Runtime,
}
impl Supervisor {
    pub fn new(home: PathBuf, host: Box<dyn Host>) -> Result<Self> {
        fs::create_dir_all(home.join("events"))?;

        fs::create_dir_all(home.join("notes"))?;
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
            codex: codex::Runtime::default(),
        })
    }
    fn unknown_agent(&self, name: &str) -> String {
        format!(
            "unknown cook {name}; available: {}. Use kitchen hire NAME --role ROLE",
            self.state
                .agents
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )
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
        request: &Value,
    ) -> Result<Value> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        {
            bail!("invalid agent name; use letters, digits, underscore or hyphen");
        }
        self.drain_events()?;
        if let Some(a) = self.state.agents.get(name) {
            if (a.backend == Backend::Codex && a.prompt.is_some())
                || a.handle.alive(&mut *self.host)
            {
                bail!(
                    "agent already running: {name}; send a ticket or clock it out before rehiring"
                );
            }
            self.interrupt(name, "agent replaced before completing its tickets");
        }
        let cwd = fs::canonicalize(cwd)
            .context("working directory does not exist; pass --cwd with an existing folder")?;
        if !cwd.is_dir() {
            bail!("working directory is not a folder; choose a directory with --cwd");
        }
        let backend: Backend =
            serde_json::from_value(request.get("backend").cloned().unwrap_or(json!("claude")))?;
        if role != "sous" && !claude::ROLES.iter().any(|(r, _)| *r == role) {
            bail!("unknown role: {role}; choose eng, reviewer, qa or _default (kitchen roles)");
        }
        if name == "sous" && backend != Backend::Claude {
            bail!("the sous must use Claude");
        }
        let execution = uuid::Uuid::new_v4().to_string();
        let mut agent = Agent {
            name: name.into(),
            role: role.into(),
            cwd: cwd.clone(),
            execution: execution.clone(),
            backend,
            model: backend.model(request["model"].as_str())?,
            effort: backend.effort(request["effort"].as_str()),
            handle: Handle::Starting,
            socket: None,
            ready: false,
            startup_deadline: Some(crate::pause::now() + 30),
            blocked: None,
            busy: false,
            prompt: None,
            active: None,
            paused: None,
            ticket_prompt: None,
            session: Some(execution.clone()),
            last_observed_turn: None,
            pause_until: None,
            context: None,
            transcript: None,
        };
        let mut foreground = None;
        if backend == Backend::Codex {
            codex::check_login()?;
            for (name, fact) in self.codex.connect(&self.home, &self.state)? {
                self.event(&name, "", None, fact);
            }
            agent.session = Some(
                self.codex
                    .client()?
                    .start_thread(&cwd, codex::environment(&self.home, &agent)?)?,
            );
            self.state.agents.insert(name.into(), agent.clone());
            self.save()?;
            self.codex.client()?.request("thread/name/set", json!({"threadId":agent.session,"name":format!("[{}/{}]",crate::project::read(&self.home)?.name,name)}))?;
            let turn = self.codex.client()?.start_turn(
                &agent,
                &codex::role(&self.home, role)?,
                &crate::session::shared_dirs(&self.home)?,
            )?;
            agent.last_observed_turn = Some(turn.clone());
            agent.prompt = Some(turn);
            agent.busy = true;
        } else {
            claude::check_login()?;
            let launch = claude::launch(&self.home, &agent, None)?;
            agent.handle = match terminal {
                Some(pid) => Handle::Terminal(platform::Process::capture(pid)?),
                None => Handle::Hosted(self.host.start(&launch)?),
            };
            if terminal.is_some() {
                foreground = Some(launch);
            }
        }
        let view = agent.handle.view(&*self.host);
        self.state.agents.insert(name.into(), agent);
        self.save()?;
        Ok(json!({"agent":name,"execution":execution,"view":view,"launch":foreground}))
    }
    fn resume_agent(&mut self, name: &str, terminal: Option<u32>) -> Result<Value> {
        self.drain_events()?;
        let mut a = self.state.agents[name].clone();
        if a.backend == Backend::Claude {
            if !claude::can_resume(&a) {
                return self.fresh_after_resume_failure(
                    name,
                    terminal,
                    "saved transcript file is missing",
                );
            }
        } else {
            let attempt = self
                .codex
                .connect(&self.home, &self.state)
                .and_then(|events| {
                    for (name, fact) in events {
                        self.event(&name, "", None, fact);
                    }
                    self.codex.client()?.resume(&a, &self.home)
                });
            if let Err(error) = attempt {
                return self.fresh_after_resume_failure(name, terminal, &format!("{error:#}"));
            }
            self.codex.client()?.prepare_ui_resume(&a)?;
            // Reconciliation may have completed the saved turn.
            a = self.state.agents[name].clone();
        }
        a.execution = uuid::Uuid::new_v4().to_string();
        a.socket = None;
        a.ready = false;
        a.blocked = None;
        a.startup_deadline = Some(crate::pause::now() + 30);
        let launch = if a.backend == Backend::Codex {
            codex::launch(&self.home, &a)?
        } else {
            claude::check_login()?;
            if let Some(ticket) = &a.active {
                self.state.report(
                    ticket,
                    "agent restarted; the interrupted turn was not resent".into(),
                    "interrupted",
                );
            }
            a.prompt = None;
            a.ticket_prompt = None;
            a.active = None;
            a.busy = false;
            claude::launch(&self.home, &a, a.session.as_deref())?
        };
        a.handle = match terminal {
            Some(pid) => Handle::Terminal(platform::Process::capture(pid)?),
            None => Handle::Hosted(self.host.start(&launch)?),
        };
        let result = json!({"agent":name,"execution":a.execution,"session":a.session,"resumed":true,"view":a.handle.view(&*self.host),"launch":terminal.map(|_| launch)});
        self.state.agents.insert(name.into(), a);
        if name == "sous" {
            for report in &mut self.state.reports {
                if !report.acknowledged {
                    report.sent_to = None;
                }
            }
        }
        self.save()?;
        Ok(result)
    }
    fn fresh_after_resume_failure(
        &mut self,
        name: &str,
        terminal: Option<u32>,
        reason: &str,
    ) -> Result<Value> {
        self.drain_events()?;
        let old = self.state.agents[name].clone();
        self.codex.retire(&old);
        self.drain_events()?;
        let old = self.state.agents[name].clone();
        old.handle.stop(&mut *self.host)?;
        self.state.agents.remove(name);
        let fresh = self.add(
            name,
            &old.role,
            old.cwd.clone(),
            terminal,
            &json!({"backend":old.backend,"model":old.model,"effort":old.effort}),
        );
        match fresh {
            Ok(result) => {
                self.interrupt(
                    name,
                    "saved conversation could not resume; tickets were not resent",
                );
                self.state.untracked(name, format!("{}:resume", old.execution), format!(
                    "Could not resume {name} conversation {}: {reason}. Started a fresh conversation.",
                    old.session.as_deref().unwrap_or("unknown")
                ), "warning");
                self.save()?;
                Ok(result)
            }
            Err(error) => {
                self.state.agents.insert(name.into(), old);
                self.save()?;
                Err(error.context(format!(
                    "Could not resume {name}: {reason}; fresh launch also failed"
                )))
            }
        }
    }
    fn opened(&mut self, result: Value) -> Result<Value> {
        self.state.suspended = false;
        self.save()?;
        Ok(result)
    }
    pub fn command(&mut self, r: &Value) -> Result<Value> {
        let arg = |key: &str| r[key].as_str().with_context(|| format!("missing {key}"));
        match arg("op")? {
            "wake" => Ok(json!({"ok":true,"backends":["claude","codex"]})),
            "open" => {
                let mut warnings = Vec::new();
                if r["resume"] == true {
                    let names: Vec<_> = self
                        .state
                        .agents
                        .keys()
                        .filter(|name| name.as_str() != "sous")
                        .cloned()
                        .collect();
                    for name in names {
                        if !self.state.agents[&name].handle.alive(&mut *self.host)
                            && let Err(error) = self.resume_agent(&name, None)
                        {
                            let message = format!(
                                "Could not restore cook {name}: {error:#}. Saved conversation retained; retry kitchen open --resume."
                            );
                            self.state.untracked(
                                &name,
                                uuid::Uuid::new_v4().to_string(),
                                message.clone(),
                                "warning",
                            );
                            warnings.push(message);
                            self.save()?;
                        }
                    }
                }

                if let Some(a) = self.state.agents.get("sous")
                    && a.handle.alive(&mut *self.host)
                {
                    if r["attach"] == true
                        && let Handle::Hosted(h) = &a.handle
                    {
                        let attach = self.host.attach(h)?;
                        return self.opened(json!({"attach":attach,"warnings":warnings}));
                    }
                    if r["resume"] == true {
                        return self.opened(json!({"agent":"sous","already_running":true,"view":a.handle.view(&*self.host),"warnings":warnings}));
                    }
                    if matches!(a.handle, Handle::Terminal(_)) {
                        bail!("kitchen already open in another terminal; switch to that terminal");
                    }
                    bail!("kitchen already open; use kitchen attach sous");
                }
                if r["resume"] == true
                    && self
                        .state
                        .agents
                        .get("sous")
                        .is_some_and(|a| a.session.is_some())
                {
                    let mut result =
                        self.resume_agent("sous", r["terminal_pid"].as_u64().map(|p| p as u32))?;
                    result["warnings"] = json!(warnings);
                    return self.opened(result);
                }
                let result = self.add(
                    "sous",
                    "sous",
                    PathBuf::from(arg("cwd")?),
                    r["terminal_pid"].as_u64().map(|p| p as u32),
                    r,
                )?;
                self.opened(result)
            }
            "hire" => {
                let name = arg("name")?;
                if name == "sous" {
                    bail!("sous is reserved");
                }
                if !self.state.agents.contains_key("sous") {
                    bail!("open the kitchen first");
                }
                self.add(name, arg("role")?, PathBuf::from(arg("cwd")?), None, r)
            }
            "ticket" => {
                let name = arg("name")?;
                let a = self
                    .state
                    .agents
                    .get(name)
                    .with_context(|| self.unknown_agent(name))?;

                if !matches!(a.handle, Handle::Starting) && !a.handle.alive(&mut *self.host) {
                    if name == "sous" {
                        bail!("agent {name} is not running");
                    }
                    bail!("Cook {name} isn't running. Hire it again with kitchen hire {name}.");
                }
                let id = crate::state::short_id();
                self.state.tickets.push(Ticket {
                    id: id.clone(),
                    cook: name.into(),
                    text: arg("text")?.into(),
                    status: "queued".into(),
                    origin: r["origin"].as_str().map(PathBuf::from),
                    reply_to: r["reply_to"].as_str().map(String::from),
                });
                self.save()?;
                Ok(json!({"ticket":id,"status":"queued"}))
            }
            "reports" => {
                if let Some(id) = r["ack"].as_str() {
                    let matches: Vec<_> = self
                        .state
                        .reports
                        .iter()
                        .enumerate()
                        .filter(|(_, r)| r.id.starts_with(id))
                        .map(|(i, _)| i)
                        .collect();
                    let index = match matches.as_slice() {
                        [index] => *index,
                        [] => {
                            bail!("unknown report; run kitchen reports and use a listed report id")
                        }
                        _ => bail!(
                            "ambiguous report id; run kitchen reports and use a longer prefix"
                        ),
                    };
                    let report = &mut self.state.reports[index];
                    report.acknowledged = true;
                    self.save()?;
                    return Ok(json!({"acknowledged":id}));
                }
                Ok(
                    json!({"reports":self.state.reports.iter().filter(|x|!x.acknowledged).map(|r|r.public(&self.state.reports)).collect::<Vec<_>>()}),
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
            "unpause" => {
                let name = arg("name")?;
                let error = self.unknown_agent(name);
                let a = self.state.agents.get_mut(name).context(error)?;
                a.paused = None;
                a.pause_until = None;
                self.save()?;
                Ok(json!({"unpaused":name}))
            }
            "status" => {
                let attach = self.host.attach_kitchen().ok().map(|args| {
                    args.iter()
                        .map(|a| crate::platform::quote(a))
                        .collect::<Vec<_>>()
                        .join(" ")
                });
                if r["full"] != true {
                    let agents:Vec<_>=self.state.agents.values().map(|a| {
                        let alive=a.handle.alive(&mut *self.host);
                        json!({"name":a.name,"role":a.role,"backend":a.backend,"model":a.model,"effort":a.effort,"state":a.state(alive),"active":a.active.as_deref().map(crate::state::short),"queued":self.state.tickets.iter().filter(|t|t.cook==a.name && t.status=="queued").count(),"unread":self.state.reports.iter().filter(|r|r.cook==a.name && !r.acknowledged).count(),"ctx_percent":a.context.as_ref().and_then(|c|c.percent),"pause_until":a.pause_until,"blocked":a.blocked})
                    }).collect();
                    return Ok(
                        json!({"kitchen":crate::project::read(&self.home)?,"kitchen_id":self.home.file_name().map(|s|s.to_string_lossy()),"attach_command":attach,"wiki":crate::project::wiki(&self.home)?.0,"notes":self.home.join("notes"),"agents":agents,"unread":self.state.reports.iter().filter(|r|!r.acknowledged).count()}),
                    );
                }
                let agents:Vec<_>=self.state.agents.values().map(|a|json!({"agent":a,"alive":a.handle.alive(&mut *self.host),"view":a.handle.view(&*self.host)})).collect();
                Ok(
                    json!({"kitchen":crate::project::read(&self.home).ok(),"kitchen_id":self.home.file_name().map(|s|s.to_string_lossy()),"attach_command":attach,"wiki":crate::project::wiki(&self.home)?.0,"notes":self.home.join("notes"),"supervisor_pid":std::process::id(),"agents":agents,"tickets":self.state.tickets.iter().map(crate::state::Ticket::public).collect::<Vec<_>>(),"reports":self.state.reports.iter().map(|r|r.public(&self.state.reports)).collect::<Vec<_>>()}),
                )
            }
            "attach" if r["name"].is_null() => Ok(json!({"attach":self.host.attach_kitchen()?})),
            "attach" => {
                let a = self
                    .state
                    .agents
                    .get(arg("name")?)
                    .with_context(|| self.unknown_agent(r["name"].as_str().unwrap_or("")))?;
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
                    .with_context(|| self.unknown_agent(r["name"].as_str().unwrap_or("")))?;
                let alive = a.handle.alive(&mut *self.host);
                // A dead pane has no screen to capture; its state already says it exited.
                let screen = if !alive && matches!(a.handle, Handle::Hosted(_)) {
                    String::new()
                } else {
                    a.handle
                        .screen(&*self.host, r["full"].as_bool().unwrap_or(false))?
                };
                Ok(
                    json!({"agent":a.name,"state":a.state(alive),"lines":screen.lines().collect::<Vec<_>>()}),
                )
            }
            "press" => {
                let a = self
                    .state
                    .agents
                    .get(arg("name")?)
                    .with_context(|| self.unknown_agent(r["name"].as_str().unwrap_or("")))?;
                let screen = a
                    .handle
                    .screen(&*self.host, r["full"].as_bool().unwrap_or(false))?;
                let expect = arg("expect")?;
                if expect.is_empty() || !screen.contains(expect) {
                    bail!(
                        "STALE_SCREEN: expected text is no longer on screen; run kitchen peek and retry with current text"
                    );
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
                let a = self
                    .state
                    .agents
                    .get(name)
                    .with_context(|| self.unknown_agent(name))?;
                let warnings = self.codex.retire(a);
                self.drain_events()?;
                self.state.agents[name].handle.stop(&mut *self.host)?;
                self.interrupt(name, "cook clocked out");
                self.state.agents.remove(name);
                self.save()?;
                Ok(json!({"clocked_out":name,"warnings":warnings}))
            }
            "close" | "suspend" => {
                let suspend = r["op"] == "suspend";
                self.drain_events()?;
                let mut warnings = Vec::new();
                // An unconfirmed Codex retirement may leave a turn running, so close counts it as not stopped.
                let mut stop_failures = Vec::new();
                for a in self.state.agents.values() {
                    if suspend {
                        warnings.extend(self.codex.interrupt(a));
                    } else {
                        stop_failures.extend(self.codex.retire(a));
                    }
                }
                self.drain_events()?;
                let processes: Vec<_> = self
                    .state
                    .agents
                    .values()
                    .filter_map(|a| a.handle.process(&*self.host).map(|p| (a.name.clone(), p)))
                    .collect();
                for a in self.state.agents.values() {
                    if let Err(error) = a.handle.stop(&mut *self.host) {
                        stop_failures.push(format!("could not stop agent {}: {error}", a.name));
                    }
                }
                stop_failures.extend(crate::session::wait_for_exit(&processes));
                let stopped = stop_failures.is_empty();
                warnings.extend(stop_failures);
                self.host.close()?;
                self.drain_events()?;
                if suspend {
                    for a in self.state.agents.values_mut() {
                        a.ready = false;
                        a.socket = None;
                        a.startup_deadline = None;
                        a.blocked = None;
                    }
                } else {
                    let names: Vec<_> = self.state.agents.keys().cloned().collect();
                    for name in names {
                        self.interrupt(&name, "kitchen closed");
                    }
                    self.state.agents.clear();
                    if self.home.join("notes").exists() {
                        fs::remove_dir_all(self.home.join("notes"))?;
                    }
                }
                self.state.suspended = suspend;
                self.closing = true;
                self.save()?;
                Ok(if suspend {
                    json!({"suspended":true,"warnings":warnings})
                } else {
                    json!({"closed":true,"stopped":stopped,"warnings":warnings})
                })
            }
            _ => bail!("unknown command"),
        }
    }
    fn hook(&mut self, e: &Value, key: &str) {
        let Some(e) = claude::decode(e, key) else {
            return;
        };
        let exec = e.execution;
        let session = e.session;
        let started = matches!(e.kind, Lifecycle::Started);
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
        let same_socket = a.socket.as_ref().is_some_and(|s| e.socket == s.to_str());
        let current = a.session.as_deref().unwrap_or(exec);
        if (started && !e.owned && !same_socket && session != current)
            || (!started && session != current)
            || (!started && a.socket.is_some() && !same_socket)
        {
            return;
        }
        if let Some(path) = e.transcript {
            a.transcript = Some(path.into());
        }
        if e.prompt.is_some()
            && e.prompt == a.prompt.as_deref()
            && !matches!(e.kind, Lifecycle::Blocked { .. })
        {
            a.blocked = None;
        }
        self.event(&name, session, e.socket, e.kind);
    }
    fn event(&mut self, name: &str, session: &str, socket: Option<&str>, kind: Lifecycle<'_>) {
        let Some(a) = self.state.agents.get_mut(name) else {
            return;
        };
        match kind {
            Lifecycle::Started => {
                let changed = a.session.as_deref().unwrap_or(&a.execution) != session;
                a.session = Some(session.into());
                a.socket = socket.map(PathBuf::from);
                if changed {
                    a.busy = false;
                    a.prompt = None;
                    a.blocked = None;
                    a.ticket_prompt = None;
                    a.context = None;
                    if let Some(id) = a.active.take() {
                        self.state.report(&id,"conversation switched before the ticket finished; send a new ticket if needed".into(),"interrupted");
                    }
                }
                self.state.check_in(name);
            }
            Lifecycle::Prompt { prompt, tickets } => {
                a.blocked = None;
                a.busy = true;
                a.paused = None;
                a.pause_until = None;
                a.prompt = prompt.map(String::from);
                if let Some(id) = &a.active
                    && tickets
                        .iter()
                        .any(|marker| *marker == id || *marker == crate::state::short(id))
                    && let Some(t) = self.state.tickets.iter_mut().find(|t| t.id == *id)
                {
                    if name == "sous" {
                        t.status = "completed".into();
                        a.active = None;
                    } else {
                        t.status = "delivered".into();
                        a.ticket_prompt = a.prompt.clone();
                    }
                }
            }
            Lifecycle::Blocked { prompt, text } => {
                if Some(prompt) == a.prompt.as_deref() {
                    self.state.block(name, prompt.into(), text);
                }
            }
            Lifecycle::Progress { prompt } => {
                if Some(prompt) == a.prompt.as_deref() {
                    a.blocked = None;
                }
            }
            Lifecycle::UiRead => {
                if matches!(a.handle, Handle::Hosted(_)) && a.startup_deadline.is_some() {
                    self.state.check_in(name);
                }
            }
            Lifecycle::RequestResolved(id) => {
                if a.blocked.as_ref().is_some_and(|b| b.id == id) {
                    a.blocked = None;
                }
            }
            Lifecycle::Approval { id, text } => self.state.block(name, id, text),
            Lifecycle::Finished {
                prompt,
                text,
                silent,
            } => {
                self.state
                    .finish_turn(name, Some(prompt), text, "completed", silent);
            }
            Lifecycle::Failed {
                key,
                prompt,
                text,
                reset,
            } => {
                if self
                    .state
                    .reports
                    .iter()
                    .any(|r| r.cook == name && r.prompt.as_deref() == Some(key))
                {
                    return;
                }
                let tracked = a.ticket_prompt.is_some()
                    && a.ticket_prompt.as_deref() == prompt.or(a.prompt.as_deref());
                if prompt.is_some() && !tracked && prompt != a.prompt.as_deref() {
                    return;
                }
                a.pause_until = reset;
                a.paused = Some(text.clone());
                if prompt.is_none() || prompt == a.prompt.as_deref() {
                    a.busy = false;
                    a.prompt = None;
                    a.blocked = None;
                }
                if tracked {
                    a.ticket_prompt = None;
                    if let Some(id) = a.active.take() {
                        self.state.report(&id, text, "paused");
                        if let Some(report) = self
                            .state
                            .reports
                            .iter_mut()
                            .find(|r| r.ticket.as_deref() == Some(&id))
                        {
                            report.prompt = Some(key.into());
                        }
                    }
                } else if name != "sous" {
                    self.state.untracked(name, key.into(), text, "paused");
                }
            }
            Lifecycle::Ready(true) => {
                a.ready = !matches!(a.handle, Handle::Starting) && a.startup_deadline.is_none()
            }
            Lifecycle::Ready(false) | Lifecycle::Ended => a.ready = false,
            Lifecycle::TurnStarted(id) => {
                a.busy = true;
                a.prompt = Some(id.clone());
                a.last_observed_turn = Some(id);
            }
            Lifecycle::Context(usage) => a.context = Some(usage),
            Lifecycle::Notice { key, text, outcome } => {
                if outcome == "blocked" {
                    a.paused = Some(text.clone());
                }
                self.state.untracked(name, key, text, outcome);
            }
            Lifecycle::RecoveryFailed { text, interrupted } => {
                a.ready = false;
                a.paused = Some(text.clone());
                let key = format!("{}:recovery", a.execution);
                if interrupted {
                    let prompt = a.prompt.clone();
                    let bootstrap = matches!(a.handle, Handle::Starting);
                    self.state.finish_turn(
                        name,
                        prompt.as_deref(),
                        text.clone(),
                        "interrupted",
                        false,
                    );
                    if bootstrap {
                        self.state.untracked(name, key, text, "interrupted");
                    }
                } else {
                    self.state.untracked(name, key, text, "blocked");
                }
            }
            Lifecycle::TurnFinished(turn) => {
                let Some(id) = turn["id"].as_str() else {
                    return;
                };
                let outcome = turn["status"].as_str().unwrap_or("interrupted");
                let (text, silent) = codex::report(&turn);
                let silent = silent && outcome == "completed" && turn["error"].is_null();
                if !self
                    .state
                    .finish_turn(name, Some(id), text.clone(), outcome, silent)
                {
                    return;
                }
                let a = self.state.agents.get_mut(name).unwrap();
                a.last_observed_turn = Some(id.into());
                if matches!(a.handle, Handle::Starting) {
                    let failure = if outcome == "completed" {
                        match codex::launch(&self.home, a)
                            .and_then(|launch| self.host.start(&launch))
                        {
                            Ok(handle) => {
                                a.handle = Handle::Hosted(handle);
                                a.ready = false;
                                a.startup_deadline = Some(crate::pause::now() + 30);
                                None
                            }
                            Err(error) => Some(format!(
                                "Codex role finished but UI launch failed: {error:#}"
                            )),
                        }
                    } else {
                        Some(format!("Codex role bootstrap {outcome}: {text}"))
                    };
                    if let Some(text) = failure {
                        let fact = self.codex.failed(a, text);
                        self.event(name, session, None, fact);
                    }
                } else if outcome == "failed" {
                    a.paused = Some(text);
                }
            }
        }
    }
    fn drain_events(&mut self) -> Result<()> {
        let mut filled_context = false;
        for a in self
            .state
            .agents
            .values_mut()
            .filter(|a| a.backend == Backend::Claude)
        {
            if let Some(usage) = crate::context::read(&self.home, &a.execution) {
                a.context = Some(usage);
                for report in self.state.reports.iter_mut().filter(|r| {
                    r.cook == a.name
                        && r.execution.as_deref() == Some(a.execution.as_str())
                        && r.context.is_none()
                }) {
                    report.context = a.context.clone();
                    filled_context = true;
                }
            }
        }
        if filled_context {
            self.save()?;
        }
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
            self.hook(
                &e,
                path.file_name()
                    .unwrap()
                    .to_str()
                    .context("invalid event filename")?,
            );
            self.save()?;
            fs::remove_file(path)?;
        }
        let events = self.codex.tick(&self.home, &self.state)?;
        if !events.is_empty() {
            for (name, fact) in events {
                self.event(&name, "", None, fact);
            }
            self.save()?;
        }
        Ok(())
    }
    fn tick(&mut self) -> Result<()> {
        self.drain_events()?;
        let now = crate::pause::now();
        let overdue: Vec<_> = self
            .state
            .agents
            .values()
            .filter(|a| {
                a.startup_deadline.is_some_and(|deadline| now >= deadline) && a.blocked.is_none()
            })
            .map(|a| a.name.clone())
            .collect();
        let startup_changed = !overdue.is_empty();
        for name in overdue {
            self.state.block(
                &name,
                "startup".into(),
                "No startup check-in within 30 seconds; the agent may be waiting at a popup."
                    .into(),
            );
        }
        let pending: Vec<_> = self
            .state
            .agents
            .values()
            .filter_map(|a| {
                a.blocked
                    .as_ref()
                    .filter(|b| !b.reported && now > b.since)
                    .map(|b| (a.name.clone(), b.reason.clone()))
            })
            .collect();
        let attention_changed = !pending.is_empty();
        for (name, reason) in pending {
            let a = &self.state.agents[&name];
            let queued: Vec<_> = self
                .state
                .tickets
                .iter()
                .filter(|t| t.cook == name && t.status == "queued")
                .map(|t| t.id.as_str())
                .collect();
            let text = format!(
                "{reason}\nActive ticket: {}. Queued tickets: {} ({}). Use kitchen peek {name} and kitchen press {name} KEY --expect TEXT, or ask the head chef.",
                a.active.as_deref().unwrap_or("none"),
                queued.len(),
                if queued.is_empty() {
                    "none".into()
                } else {
                    queued.join(", ")
                }
            );
            self.state.untracked(
                &name,
                format!("attention:{}", uuid::Uuid::new_v4()),
                text,
                "blocked",
            );
            self.state
                .agents
                .get_mut(&name)
                .unwrap()
                .blocked
                .as_mut()
                .unwrap()
                .reported = true;
        }
        let mut changed = attention_changed || startup_changed;
        for report in &mut self.state.reports {
            if report.outcome == "blocked" && report.screen.is_none() {
                report.screen = Some(
                    self.state
                        .agents
                        .get(&report.cook)
                        .map(|a| {
                            a.handle
                                .screen(&*self.host, false)
                                .unwrap_or_else(|e| format!("Screen unavailable: {e:#}"))
                        })
                        .unwrap_or_else(|| "Screen unavailable: agent no longer exists".into()),
                );
                changed = true;
            }
        }
        for a in self.state.agents.values_mut() {
            if a.pause_until
                .is_some_and(|until| until <= crate::pause::now())
            {
                a.paused = None;
                a.pause_until = None;
                changed = true;
            }
        }
        if changed {
            self.save()?;
        }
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
                if matches!(a.handle, Handle::Starting) {
                    continue;
                }
                if (a.ready || outstanding || a.startup_deadline.is_some())
                    && !a.handle.alive(&mut *self.host)
                {
                    if a.backend == Backend::Codex {
                        let a = self.state.agents.get_mut(name).unwrap();
                        a.ready = false;
                        a.startup_deadline = None;
                        self.save()?;
                        continue;
                    }
                    if !a.ready && a.session.is_some() {
                        if let Some(ticket) = a.active.clone() {
                            self.state.report(
                                &ticket,
                                "agent process exited".into(),
                                "interrupted",
                            );
                        }
                    } else {
                        self.interrupt(name, "agent process exited");
                    }
                    let a = self.state.agents.get_mut(name).unwrap();
                    a.ready = false;
                    a.startup_deadline = None;
                    a.busy = false;
                    a.active = None;
                    a.prompt = None;
                    a.ticket_prompt = None;
                    a.socket = None;
                    self.save()?;
                }
            }
        }
        for name in names {
            let a = self.state.agents[&name].clone();
            if !a.ready || a.busy || a.active.is_some() || a.paused.is_some() || a.blocked.is_some()
            {
                continue;
            }
            if a.backend == Backend::Claude && a.socket.is_none() {
                continue;
            }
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
            let sender = t.origin.as_ref().and_then(|p| crate::project::read(p).ok());
            let selector = t
                .origin
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|id| id.to_string_lossy());
            let reply = match (&t.reply_to, &selector) {
                (Some(id), _) => format!(
                    "\nAnswer to your ticket {id}. This is not a new work ticket; do not answer it."
                ),
                (None, Some(p)) => format!(
                    "\nReply when ready: kitchen ticket sous --kitchen {} --reply-to {} \"your answer\"",
                    platform::quote(p),
                    t.id
                ),
                _ => String::new(),
            };
            let sender = sender
                .map(|p| format!("{}/sous", p.name))
                .unwrap_or_else(|| "sous".into());
            let frame = claude::frame(
                &sender,
                &format!(
                    "Kitchen ticket {}{reply}\n{}",
                    crate::state::short(&t.id),
                    t.text
                ),
            );
            let delivered = if a.backend == Backend::Codex {
                crate::session::shared_dirs(&self.home)
                    .and_then(|dirs| {
                        self.codex.client()?.start_turn(
                            &a,
                            &format!("Kitchen ticket {}\n{}", t.id, t.text),
                            &dirs,
                        )
                    })
                    .map(|turn| {
                        let a = self.state.agents.get_mut(&name).unwrap();
                        a.prompt = Some(turn.clone());
                        a.ticket_prompt = Some(turn);
                    })
            } else {
                platform::send(a.socket.as_ref().unwrap(), &frame)
            };
            match delivered {
                Ok(()) => self.state.tickets[index].status = "delivered".into(),
                Err(e) => {
                    self.state
                        .report(&t.id, format!("delivery interrupted: {e}"), "interrupted");
                    let a = self.state.agents.get_mut(&name).unwrap();
                    a.active = None;
                    a.busy = false;
                    a.prompt = None;
                    a.ticket_prompt = None;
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
            if r.acknowledged
                || r.sent_to.as_deref() == Some(sous.session.as_deref().unwrap_or(&sous.execution))
            {
                continue;
            }
            let ctx = self
                .state
                .agents
                .get(&r.cook)
                .and_then(|a| a.context.as_ref())
                .and_then(|c| c.percent)
                .or_else(|| r.context.as_ref().and_then(|c| c.percent))
                .map(|n| format!("{n}%"))
                .unwrap_or("unknown".into());
            let text = format!(
                "Cook {} · ticket {} · ctx={}\nReport {} ({})\n{}\nAcknowledge with: kitchen reports --ack {}",
                r.cook,
                r.ticket
                    .as_deref()
                    .map(crate::state::short)
                    .unwrap_or("untracked"),
                ctx,
                r.prefix(&self.state.reports),
                r.outcome,
                format_args!(
                    "{}{}",
                    r.text,
                    r.screen
                        .as_ref()
                        .map(|s| format!("\nScreen snapshot:\n{s}"))
                        .unwrap_or_default()
                ),
                r.prefix(&self.state.reports)
            );
            if platform::send(reply, &claude::frame("kitchen-supervisor", &text)).is_ok() {
                self.state.reports[index].sent_to = Some(
                    sous.session
                        .clone()
                        .unwrap_or_else(|| sous.execution.clone()),
                );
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
            .filter(|t| t.status == "delivering")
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
                    if a.prompt.is_none() {
                        a.busy = false;
                    }
                }
            }
        }
        self.save()?;
        while !self.closing && !platform::termination_requested() {
            match endpoint.listener.accept() {
                Ok((mut stream, _)) => {
                    let mut line = String::new();
                    let result = (|| -> Result<Value> {
                        stream.set_nonblocking(false)?;
                        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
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
            if !self.closing && !self.state.suspended {
                self.tick()?;
            }
        }
        Ok(())
    }
}
pub fn host(home: &Path) -> Result<Box<dyn Host>> {
    let host: Box<dyn Host> = Box::new(crate::host::Multiplexer::new(home)?);
    #[cfg(feature = "test-host")]
    let host: Box<dyn Host> = if std::env::var_os("KITCHEN_TEST_AGENT").is_some() {
        Box::new(crate::test_host::ProcessHost::default())
    } else {
        host
    };
    Ok(host)
}
pub fn run(home: &Path) -> Result<()> {
    Supervisor::new(home.to_owned(), host(home)?)?.run()
}

#[cfg(test)]
mod tests {
    use super::*;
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
        include!("../tests/support/codex.rs");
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
            let response = s.command(&json!({"op":"close"})).unwrap();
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
        let thread = s
            .codex
            .client()
            .unwrap()
            .start_thread(home.path(), json!({}))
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
        s.command(&json!({"op":"clock-out","name":"eng"})).unwrap();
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
            env: std::collections::BTreeMap::from([("KITCHEN_EXECUTION".into(), "native".into()), ("KITCHEN_INSTANCE".into(), home.path().display().to_string())]),
            cwd: home.path().into(),
        };
        let handle = s.host.start(&launch).unwrap();
        s.state.agents.get_mut("eng").unwrap().handle = Handle::Hosted(handle.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !home.path().join("ready").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("{}", s.host.screen(&handle, false).unwrap());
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
            let response = s.command(&json!({"op":operation})).unwrap();
            let finished = home.path().join("finished").exists();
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
                assert_eq!(response["warnings"], json!([]));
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
        s.command(&json!({"op":"close"})).unwrap();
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
                    &json!({}),
                );
            } else {
                s.command(&json!({"op":operation,"name":"eng"})).unwrap();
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
            s.command(&json!({"op":"reports","ack":"12345678"}))
                .is_err()
        );
        s.command(&json!({"op":"reports","ack":"12345678b000"}))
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
            ("sous", "agent sous is not running"),
        ] {
            let (_home, mut s) = active();
            let mut agent = s.state.agents.remove("eng").unwrap();
            agent.name = name.into();
            agent.handle = Handle::Hosted("missing".into());
            s.state.agents.insert(name.into(), agent);
            let error = s
                .command(&json!({"op":"ticket","name":name,"text":"request"}))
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
        s.command(&json!({"op":"press","name":"eng","key":"Enter","expect":"Trust this folder?"}))
            .unwrap();
        *screen.borrow_mut() = "Ready".into();
        let error = s
            .command(
                &json!({"op":"press","name":"eng","key":"Enter","expect":"Trust this folder?"}),
            )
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
        let status = s.command(&json!({"op":"status"})).unwrap();
        let peek = s.command(&json!({"op":"peek","name":"eng"})).unwrap();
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
        let peek = s.command(&json!({"op":"peek","name":"eng"})).unwrap();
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
                s.event("eng", "", None, Lifecycle::TurnFinished(turn));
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
            let reports = s.command(&json!({"op":"reports"})).unwrap();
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
        s.command(&json!({"op":"unpause","name":"eng"})).unwrap();
        let a = &s.state.agents["eng"];
        assert!(a.paused.is_none());
        assert!(a.pause_until.is_none());
        assert!(a.blocked.is_some());
        assert_eq!(a.active.as_deref(), Some("t1"));
        s.hook(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"PostToolUse","prompt_id":"p1"}}), "test-event");
        assert!(s.state.agents["eng"].blocked.is_none());
    }
}
