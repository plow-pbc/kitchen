use crate::{
    claude, codex, platform,
    session::{Backend, Handle, Host},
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
    codex: Option<codex::Client>,
    last_codex_connect: Option<std::time::Instant>,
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
            codex: None,
            last_codex_connect: None,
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
        if let Some(a) = self.state.agents.get(name) {
            if (matches!(a.handle, Handle::Starting) && a.busy) || a.handle.alive(&mut *self.host) {
                bail!(
                    "agent already running: {name}; send a ticket or clock it out before rehiring"
                );
            }
            self.drain_events()?;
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
            model: request["model"].as_str().map(String::from),
            effort: request["effort"].as_str().map(String::from),
            handle: Handle::Starting,
            socket: None,
            ready: false,
            busy: false,
            prompt: None,
            active: None,
            binary: None,
            paused: None,
            ticket_prompt: None,
            session: Some(execution.clone()),
            pause_until: None,
            context: None,
            transcript: None,
        };
        let mut foreground = None;
        if backend == Backend::Codex {
            codex::check_login()?;
            self.connect_codex()?;
            agent.session = Some(
                self.codex
                    .as_mut()
                    .unwrap()
                    .start_thread(&cwd, codex::environment(&self.home, &agent)?)?,
            );
            self.state.agents.insert(name.into(), agent.clone());
            self.save()?;
            let role = fs::read_to_string(self.home.join(format!("plugin/roles/{role}.md")))?;
            let turn = self.codex.as_mut().unwrap().start_turn(&agent,&format!("{role}\nAcknowledge these standing instructions briefly, then wait for your first ticket. Do no work yet."))?;
            agent.prompt = Some(turn);
            agent.busy = true;
        } else {
            claude::check_login()?;
            let mut launch = claude::launch(&self.home, name, role, &execution, cwd)?;
            for (flag, value) in [("--model", &agent.model), ("--effort", &agent.effort)] {
                if let Some(value) = value {
                    launch.args.extend([flag.into(), value.clone()]);
                }
            }
            self.host.prepare(&mut launch);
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
    pub fn command(&mut self, r: &Value) -> Result<Value> {
        let arg = |key: &str| r[key].as_str().with_context(|| format!("missing {key}"));
        match arg("op")? {
            "wake" => Ok(json!({"ok":true})),
            "open" => {
                if let Some(a) = self.state.agents.get("sous")
                    && a.handle.alive(&mut *self.host)
                {
                    bail!("kitchen already open; use kitchen attach sous");
                }
                self.add(
                    "sous",
                    "sous",
                    PathBuf::from(arg("cwd")?),
                    r["terminal_pid"].as_u64().map(|p| p as u32),
                    r,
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
                    bail!("cook {name} is not running; use kitchen hire {name} --role ROLE");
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
                for a in self.state.agents.values_mut() {
                    if let Some(path) = &a.transcript
                        && let Some(usage) = crate::context::read(
                            path,
                            a.context
                                .as_ref()
                                .and_then(|c| c.max)
                                .or_else(|| crate::context::capacity(&self.home, &a.execution)),
                        )
                    {
                        a.context = Some(usage);
                    }
                }
                if r["full"] != true {
                    let agents:Vec<_>=self.state.agents.values().map(|a| {
                        let alive=a.handle.alive(&mut *self.host);
                        json!({"name":a.name,"role":a.role,"backend":a.backend,"model":a.model,"effort":a.effort,"state":if matches!(a.handle,Handle::Starting) {"starting"} else if !alive {"exited"} else if a.paused.is_some(){"paused"} else if !a.ready {"starting"} else if a.busy {"busy"} else {"idle"},"active":a.active.as_deref().map(crate::state::short),"queued":self.state.tickets.iter().filter(|t|t.cook==a.name && t.status=="queued").count(),"unread":self.state.reports.iter().filter(|r|r.cook==a.name && !r.acknowledged).count(),"ctx_percent":a.context.as_ref().and_then(|c|c.percent),"pause_until":a.pause_until})
                    }).collect();
                    return Ok(
                        json!({"kitchen":crate::project::read(&self.home)?,"kitchen_id":self.home.file_name().map(|s|s.to_string_lossy()),"wiki":crate::project::wiki(&self.home)?,"notes":self.home.join("notes"),"agents":agents,"unread":self.state.reports.iter().filter(|r|!r.acknowledged).count()}),
                    );
                }
                let agents:Vec<_>=self.state.agents.values().map(|a|json!({"agent":a,"alive":a.handle.alive(&mut *self.host),"view":a.handle.view(&*self.host)})).collect();
                Ok(
                    json!({"kitchen":crate::project::read(&self.home).ok(),"kitchen_id":self.home.file_name().map(|s|s.to_string_lossy()),"wiki":crate::project::wiki(&self.home)?,"notes":self.home.join("notes"),"supervisor_pid":std::process::id(),"agents":agents,"tickets":self.state.tickets.iter().map(crate::state::Ticket::public).collect::<Vec<_>>(),"reports":self.state.reports.iter().map(|r|r.public(&self.state.reports)).collect::<Vec<_>>()}),
                )
            }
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
                Ok(
                    json!({"agent":a.name,"state":if a.busy {"busy"} else {"idle"},"lines":a.handle.screen(&*self.host, r["full"].as_bool().unwrap_or(false))?.lines().collect::<Vec<_>>()}),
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
                let a = self
                    .state
                    .agents
                    .get(name)
                    .with_context(|| self.unknown_agent(name))?;
                if a.backend == Backend::Codex && a.prompt.is_some() {
                    self.codex
                        .as_mut()
                        .context("Codex control socket unavailable; try again after reconnect")?
                        .interrupt(a)?;
                }
                a.handle.stop(&mut *self.host)?;
                self.drain_events()?;
                self.interrupt(name, "cook clocked out");
                self.state.agents.remove(name);
                self.save()?;
                Ok(json!({"clocked_out":name}))
            }
            "close" => {
                for a in self.state.agents.values() {
                    if a.backend == Backend::Codex && a.prompt.is_some() {
                        self.codex
                            .as_mut()
                            .context("Codex control socket unavailable; try again after reconnect")?
                            .interrupt(a)?;
                    }
                    a.handle.stop(&mut *self.host)?;
                }
                self.drain_events()?;
                self.host.close()?;
                let names: Vec<_> = self.state.agents.keys().cloned().collect();
                for name in names {
                    self.interrupt(&name, "kitchen closed");
                }
                self.state.agents.clear();
                if self.home.join("notes").exists() {
                    fs::remove_dir_all(self.home.join("notes"))?;
                }
                self.closing = true;
                self.save()?;
                Ok(json!({"closed":true}))
            }
            _ => bail!("unknown command"),
        }
    }
    fn event(&mut self, e: &Value) {
        let Some(e) = claude::decode(e) else {
            return;
        };
        let exec = e.execution;
        let session = e.session;
        let started = matches!(e.kind, claude::Lifecycle::Started);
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
        if let Some(usage) = e.context {
            a.context = Some(usage);
        }
        match e.kind {
            claude::Lifecycle::Started => {
                let changed = current != session;
                a.session = Some(session.into());
                a.ready = true;
                a.socket = e.socket.map(PathBuf::from);
                a.binary = e.binary.map(String::from);
                if changed {
                    a.busy = false;
                    a.prompt = None;
                    a.ticket_prompt = None;
                    a.context = None;
                    if let Some(id) = a.active.take() {
                        self.state.report(&id,"conversation switched before the ticket finished; send a new ticket if needed".into(),"interrupted");
                    }
                }
            }
            claude::Lifecycle::Prompt { prompt, tickets } => {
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
            claude::Lifecycle::Finished { prompt, text } => {
                let tracked = a.ticket_prompt.as_deref() == Some(prompt);
                if !tracked && a.prompt.as_deref() != Some(prompt) {
                    return;
                }
                if a.prompt.as_deref() == Some(prompt) {
                    a.busy = false;
                    a.prompt = None;
                }
                if tracked {
                    a.ticket_prompt = None;
                    if let Some(id) = a.active.take() {
                        self.state.report(&id, text, "completed");
                    }
                } else if name != "sous" {
                    self.state
                        .untracked(&name, format!("{session}:{prompt}"), text, "completed");
                }
            }
            claude::Lifecycle::Failed {
                prompt,
                text,
                reset,
            } => {
                if prompt.is_some() && prompt != a.prompt.as_deref() {
                    return;
                }
                let tracked = a.ticket_prompt.is_some() && a.ticket_prompt == a.prompt;
                a.pause_until = reset;
                a.paused = Some(text.clone());
                a.busy = false;
                a.prompt = None;
                if tracked {
                    a.ticket_prompt = None;
                    if let Some(id) = a.active.take() {
                        self.state.report(&id, text, "paused");
                    }
                } else if name != "sous" {
                    self.state.untracked(
                        &name,
                        format!("{session}:{}", prompt.unwrap_or("failed")),
                        text,
                        "paused",
                    );
                }
            }
            claude::Lifecycle::Ended => {
                a.ready = false;
            }
        }
    }
    fn connect_codex(&mut self) -> Result<()> {
        if self.codex.is_some() {
            return Ok(());
        }
        self.last_codex_connect = Some(std::time::Instant::now());
        self.codex = Some(codex::Client::connect()?);
        let agents: Vec<_> = self
            .state
            .agents
            .values()
            .filter(|a| a.backend == Backend::Codex)
            .cloned()
            .collect();
        for agent in agents {
            let result = self.codex.as_mut().unwrap().resume(&agent, &self.home);
            if let Err(error) = result {
                self.codex_failed(
                    &agent.name,
                    format!("cannot reconcile Codex thread: {error:#}"),
                );
                continue;
            }
            if !matches!(agent.handle, Handle::Starting) {
                self.state.agents.get_mut(&agent.name).unwrap().ready = true;
            }
            if matches!(agent.handle, Handle::Starting) && agent.prompt.is_none() {
                self.codex_failed(
                    &agent.name,
                    "Codex role start was interrupted before its turn id was saved".into(),
                );
            }
            if let Some(id) = &agent.prompt {
                match self
                    .codex
                    .as_mut()
                    .unwrap()
                    .turn(agent.session.as_deref().unwrap(), id)
                {
                    Ok(turn) if turn["status"] != "inProgress" => {
                        self.codex_finished(&agent.name, &turn)?
                    }
                    Ok(_) => {}
                    Err(error) => self.codex_failed(
                        &agent.name,
                        format!("Codex turn outcome could not be confirmed: {error:#}"),
                    ),
                }
            }
        }
        self.save()
    }
    fn codex_failed(&mut self, name: &str, text: String) {
        let text =
            format!("{text}\nClock out and rehire {name} to continue; the turn was not resent.");
        let a = self.state.agents.get_mut(name).unwrap();
        let prompt = format!("{}:recovery", a.execution);
        a.ready = false;
        a.busy = false;
        a.prompt = None;
        a.ticket_prompt = None;
        a.paused = Some(text.clone());
        if let Some(id) = a.active.take() {
            self.state.report(&id, text, "interrupted");
        } else {
            self.state.untracked(name, prompt, text, "interrupted");
        }
    }
    fn codex_finished(&mut self, name: &str, turn: &Value) -> Result<()> {
        let Some(id) = turn["id"].as_str() else {
            return Ok(());
        };
        let a = self.state.agents.get_mut(name).unwrap();
        let tracked = a.ticket_prompt.as_deref() == Some(id);
        if !tracked && a.prompt.as_deref() != Some(id) {
            return Ok(());
        }
        if a.prompt.as_deref() == Some(id) {
            a.busy = false;
            a.prompt = None;
        }
        let text = codex::report(turn);
        let outcome = turn["status"].as_str().unwrap_or("interrupted");
        if matches!(a.handle, Handle::Starting) {
            if outcome == "completed" {
                let mut launch = codex::launch(&self.home, a)?;
                self.host.prepare(&mut launch);
                match self.host.start(&launch) {
                    Ok(handle) => {
                        a.handle = Handle::Hosted(handle);
                        a.ready = true;
                    }
                    Err(error) => self.codex_failed(
                        name,
                        format!("Codex role finished but UI launch failed: {error:#}"),
                    ),
                }
            } else {
                self.codex_failed(name, format!("Codex role bootstrap {outcome}: {text}"));
            }
        } else {
            if outcome == "failed" {
                a.paused = Some(text.clone());
            }
            if tracked {
                a.ticket_prompt = None;
                if let Some(ticket) = a.active.take() {
                    self.state.report(&ticket, text, outcome);
                }
            } else {
                self.state.untracked(name, id.into(), text, outcome);
            }
        }
        self.save()
    }
    fn tick_codex(&mut self) -> Result<()> {
        if !self
            .state
            .agents
            .values()
            .any(|a| a.backend == Backend::Codex)
        {
            return Ok(());
        }
        if self.codex.is_none()
            && self
                .last_codex_connect
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
            && let Err(e) = self.connect_codex()
        {
            eprintln!("Codex reconnect: {e:#}");
        }
        loop {
            let event = match self.codex.as_mut().map(codex::Client::poll) {
                Some(Ok(Some(event))) => event,
                Some(Err(error)) => {
                    eprintln!("Codex disconnected: {error:#}");
                    self.codex = None;
                    for a in self
                        .state
                        .agents
                        .values_mut()
                        .filter(|a| a.backend == Backend::Codex)
                    {
                        a.ready = false;
                    }
                    self.save()?;
                    break;
                }
                _ => break,
            };
            let p = &event["params"];
            let Some(name) = self
                .state
                .agents
                .values()
                .find(|a| {
                    a.backend == Backend::Codex && a.session.as_deref() == p["threadId"].as_str()
                })
                .map(|a| a.name.clone())
            else {
                continue;
            };
            match event["method"].as_str().unwrap_or("") {
                "turn/started" => {
                    let a = self.state.agents.get_mut(&name).unwrap();
                    a.busy = true;
                    a.prompt = p["turn"]["id"].as_str().map(String::from);
                    self.save()?;
                }
                "turn/completed" => self.codex_finished(&name, &p["turn"])?,
                "thread/tokenUsage/updated" => {
                    let usage = &p["tokenUsage"];
                    if let Some(input) = usage["last"]["inputTokens"].as_u64() {
                        let max = usage["modelContextWindow"].as_u64();
                        self.state.agents.get_mut(&name).unwrap().context =
                            Some(crate::context::Usage {
                                input,
                                max,
                                percent: max
                                    .filter(|m| *m > 0)
                                    .map(|m| input.saturating_mul(100) / m),
                            });
                        self.save()?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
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
        self.tick_codex()?;
        let mut changed = false;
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
                if (a.ready || outstanding) && !a.handle.alive(&mut *self.host) {
                    if a.backend == Backend::Codex {
                        self.state.agents.get_mut(name).unwrap().ready = false;
                        self.save()?;
                        continue;
                    }
                    self.interrupt(name, "agent process exited");
                    let a = self.state.agents.get_mut(name).unwrap();
                    a.ready = false;
                    a.busy = false;
                    a.socket = None;
                    self.save()?;
                }
            }
        }
        for name in names {
            let a = self.state.agents[&name].clone();
            if !a.ready || a.busy || a.active.is_some() || a.paused.is_some() {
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
                self.codex
                    .as_mut()
                    .context("Codex control socket unavailable")
                    .and_then(|client| {
                        client.start_turn(&a, &format!("Kitchen ticket {}\n{}", t.id, t.text))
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
            let ctx = r
                .context
                .as_ref()
                .and_then(|c| c.percent)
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
                r.text,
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
        let endpoint = platform::Endpoint::bind(&self.home)?;
        claude::install(&self.home, &fs::canonicalize(std::env::current_exe()?)?)?;
        // Hooks may confirm a send or finish a turn while the supervisor is down.
        self.drain_events()?;
        if self
            .state
            .agents
            .values()
            .any(|a| a.backend == Backend::Codex)
            && let Err(e) = self.connect_codex()
        {
            eprintln!("Codex reconnect: {e:#}");
        }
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
                    if a.prompt.is_none() {
                        a.busy = false;
                    }
                }
            }
        }
        self.save()?;
        while !self.closing {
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
            self.tick()?;
        }
        Ok(())
    }
}
pub fn host(home: &Path) -> Box<dyn Host> {
    let host: Box<dyn Host> = Box::new(crate::host::Multiplexer::new(home));
    #[cfg(feature = "test-host")]
    let host: Box<dyn Host> = if std::env::var_os("KITCHEN_TEST_AGENT").is_some() {
        Box::new(crate::test_host::ProcessHost::default())
    } else {
        host
    };
    host
}
pub fn run(home: &Path) -> Result<()> {
    Supervisor::new(home.to_owned(), host(home))?.run()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn active() -> (tempfile::TempDir, Supervisor) {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let mut s = Supervisor::new(
            home.path().into(),
            Box::new(crate::host::Multiplexer::new(home.path())),
        )
        .unwrap();
        s.state.agents.insert("eng".into(),serde_json::from_value(json!({"name":"eng","role":"eng","cwd":home.path(),"execution":"main-session","handle":{"Terminal":platform::Process::capture(std::process::id()).unwrap()},"socket":null,"ready":true,"busy":true,"prompt":"p1","ticket_prompt":"p1","active":"t1","binary":null})).unwrap());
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
                    None,
                    None,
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
        s.event(&json!({"execution":"main-session","recorded_at":1795017600u64,"payload":{"session_id":"main-session","hook_event_name":"StopFailure","prompt_id":"p1","error_details":"resets at 17:00 UTC"}}));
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
    fn manual_turn_reports_without_discarding_ticket() {
        let (_home, mut s) = active();
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"manual","prompt":"head chef request"}}));
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"manual","last_assistant_message":"manual answer"}}));
        assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
        assert_eq!(s.state.reports[0].text, "manual answer");
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"p1","last_assistant_message":"ticket answer"}}));
        assert_eq!(s.state.reports.len(), 2);
        assert_eq!(s.state.reports[1].text, "ticket answer");
    }
    #[test]
    fn session_switch_preserves_queued_work() {
        let (_home, mut s) = active();
        s.state.agents.get_mut("eng").unwrap().socket = Some("/tmp/owner.sock".into());
        s.state.agents.get_mut("eng").unwrap().active = None;
        s.state.tickets[0].status = "queued".into();
        s.event(&json!({"execution":"main-session","socket":"/tmp/owner.sock","payload":{"session_id":"main-session","hook_event_name":"SessionEnd","reason":"clear"}}));
        s.event(&json!({"execution":"main-session","socket":"/tmp/owner.sock","payload":{"session_id":"new-session","hook_event_name":"SessionStart"}}));
        assert!(s.state.agents["eng"].ready);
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
        assert_eq!(s.state.reports.len(), 1);
        assert!(s.state.reports[0].ticket.is_none());
        assert_eq!(s.state.agents["eng"].active.as_deref(), Some("t1"));
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"UserPromptSubmit","prompt_id":"ticket","prompt":"Kitchen ticket t1\nwork"}}));
        s.event(&json!({"execution":"main-session","payload":{"session_id":"main-session","hook_event_name":"Stop","prompt_id":"ticket","last_assistant_message":"real report"}}));
        assert_eq!(s.state.reports[1].text, "real report");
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
