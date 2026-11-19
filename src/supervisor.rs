use crate::{
    claude, codex, platform,
    protocol::{self, Request},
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
            let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            protocol::read(
                serde_json::from_slice(&bytes)
                    .with_context(|| format!("parsing {}", path.display()))?,
                &format!("state file {}", path.display()),
            )?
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
            &serde_json::to_vec_pretty(&protocol::stamp(&self.state)?)?,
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
        profile: Profile,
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
        let Profile {
            backend,
            model,
            effort,
        } = profile;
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
            model: backend.model(model.as_deref())?,
            effort: backend.effort(effort.as_deref()),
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
            Profile {
                backend: old.backend,
                model: old.model.clone(),
                effort: old.effort.clone(),
            },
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
    pub fn command(&mut self, request: &Request) -> Result<Value> {
        match request {
            Request::Wake => Ok(json!({"ok":true,"backends":["claude","codex"]})),
            Request::Open {
                resume,
                attach,
                model,
                effort,
                cwd,
                terminal_pid,
            } => {
                let mut warnings = Vec::new();
                if *resume {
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
                    if *attach && let Handle::Hosted(h) = &a.handle {
                        let attach = self.host.attach(h)?;
                        return self.opened(json!({"attach":attach,"warnings":warnings}));
                    }
                    if *resume {
                        return self.opened(json!({"agent":"sous","already_running":true,"view":a.handle.view(&*self.host),"warnings":warnings}));
                    }
                    if matches!(a.handle, Handle::Terminal(_)) {
                        bail!("kitchen already open in another terminal; switch to that terminal");
                    }
                    bail!("kitchen already open; use kitchen attach sous");
                }
                if *resume
                    && self
                        .state
                        .agents
                        .get("sous")
                        .is_some_and(|a| a.session.is_some())
                {
                    let mut result = self.resume_agent("sous", *terminal_pid)?;
                    result["warnings"] = json!(warnings);
                    return self.opened(result);
                }
                let result = self.add(
                    "sous",
                    "sous",
                    cwd.clone(),
                    *terminal_pid,
                    Profile {
                        backend: Backend::Claude,
                        model: model.clone(),
                        effort: effort.clone(),
                    },
                )?;
                self.opened(result)
            }
            Request::Hire {
                backend,
                name,
                role,
                cwd,
                model,
                effort,
            } => {
                if name == "sous" {
                    bail!("sous is reserved");
                }
                if !self.state.agents.contains_key("sous") {
                    bail!("open the kitchen first");
                }
                self.add(
                    name,
                    role,
                    cwd.clone(),
                    None,
                    Profile {
                        backend: *backend,
                        model: model.clone(),
                        effort: effort.clone(),
                    },
                )
            }
            Request::Ticket {
                name,
                text,
                origin,
                reply_to,
            } => {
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
                    cook: name.clone(),
                    text: text.clone(),
                    status: "queued".into(),
                    origin: origin.clone(),
                    reply_to: reply_to.clone(),
                });
                self.save()?;
                Ok(json!({"ticket":id,"status":"queued"}))
            }
            Request::Reports { ack } => {
                if let Some(id) = ack {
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
            Request::Statusline => {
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
            Request::Unpause { name } => {
                let error = self.unknown_agent(name);
                let a = self.state.agents.get_mut(name).context(error)?;
                a.paused = None;
                a.pause_until = None;
                self.save()?;
                Ok(json!({"unpaused":name}))
            }
            Request::Status { full } => {
                let attach = self.host.attach_kitchen().ok().map(|args| {
                    args.iter()
                        .map(|a| crate::platform::quote(a))
                        .collect::<Vec<_>>()
                        .join(" ")
                });
                if !*full {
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
            Request::Attach { name: None } => Ok(json!({"attach":self.host.attach_kitchen()?})),
            Request::Attach { name: Some(name) } => {
                let a = self
                    .state
                    .agents
                    .get(name)
                    .with_context(|| self.unknown_agent(name))?;
                let Handle::Hosted(h) = &a.handle else {
                    bail!("UNSUPPORTED: agent already runs in a user terminal");
                };
                Ok(json!({"attach":self.host.attach(h)?}))
            }
            Request::Peek { name, full } => {
                let a = self
                    .state
                    .agents
                    .get(name)
                    .with_context(|| self.unknown_agent(name))?;
                let alive = a.handle.alive(&mut *self.host);
                // A dead pane has no screen to capture; its state already says it exited.
                let screen = if !alive && matches!(a.handle, Handle::Hosted(_)) {
                    String::new()
                } else {
                    a.handle.screen(&*self.host, *full)?
                };
                Ok(
                    json!({"agent":a.name,"state":a.state(alive),"lines":screen.lines().collect::<Vec<_>>()}),
                )
            }
            Request::Press { name, key, expect } => {
                let a = self
                    .state
                    .agents
                    .get(name)
                    .with_context(|| self.unknown_agent(name))?;
                let screen = a.handle.screen(&*self.host, false)?;
                if expect.is_empty() || !screen.contains(expect) {
                    bail!(
                        "STALE_SCREEN: expected text is no longer on screen; run kitchen peek and retry with current text"
                    );
                }
                if let Handle::Hosted(h) = &a.handle {
                    self.host.press(h, key)?;
                } else {
                    bail!("UNSUPPORTED: foreground keyboard");
                }
                Ok(json!({"pressed":key}))
            }
            Request::ClockOut { name } => {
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
            Request::Close | Request::Suspend => {
                let suspend = *request == Request::Suspend;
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
                        self.command(&protocol::decode_request(&line)?)
                    })();
                    let response = match result {
                        Ok(v) => v,
                        Err(e) => json!({"error":format!("{e:#}")}),
                    };
                    let response = protocol::stamp(&response).unwrap_or(response);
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
/// The backend and its options for a new agent.
struct Profile {
    backend: Backend,
    model: Option<String>,
    effort: Option<String>,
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
mod tests;
