use crate::{
    claude, codex, platform,
    protocol::{self, Request},
    session::{Adapter, Backend, Handle, Host, Lifecycle},
    settings::{self, Permissions},
    state::{Agent, State, Ticket},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Supervisor {
    pub home: PathBuf,
    pub state: State,
    /// The version its state file is saved with.
    format: u64,
    /// The permissions setting it started with.
    permissions: Permissions,
    host: Box<dyn Host>,
    closing: bool,
    last_liveness: Option<std::time::Instant>,
    /// Each agent's process as the last liveness beat found it; an agent not yet checked since
    /// it started is absent, and snapshots show it as unknown.
    liveness: std::collections::BTreeMap<String, bool>,
    claude: claude::Claude,
    codex: codex::Runtime,
    hub: stream::Hub,
}
/// The one place core picks a backend.
fn adapter<'a>(
    claude: &'a mut claude::Claude,
    codex: &'a mut codex::Runtime,
    backend: Backend,
) -> &'a mut dyn Adapter {
    match backend {
        Backend::Claude => claude,
        Backend::Codex => codex,
    }
}
impl Supervisor {
    /// Loads the kitchen at `home` with `settings`, read once by the caller: a second read could
    /// find them changed or broken and start the kitchen as something its state is not.
    pub fn new(home: PathBuf, host: Box<dyn Host>, settings: &settings::Effective) -> Result<Self> {
        fs::create_dir_all(home.join("events"))?;

        fs::create_dir_all(home.join("notes"))?;
        let path = home.join("state.json");
        let (mut state, saved): (State, _) = if path.exists() {
            let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let value: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display()))?;
            let what = format!("state file {}", path.display());
            let saved = protocol::version_of(&value, &what)?;
            (protocol::read(value, &what)?, saved)
        } else {
            (State::default(), 0)
        };
        state.fold_board_times();
        // Decided once, so every board check in this supervisor agrees.
        state.board.on = settings.board;
        // With the board off a kitchen keeps the format of the release before the board, so that
        // release can still take it over. One that has saved the board's format keeps it.
        let format = if state.board.on {
            protocol::VERSION
        } else {
            saved.max(protocol::BOARD_OFF_VERSION)
        };
        if state.board.on && state.board.history.is_empty() {
            state.board.history = uuid::Uuid::new_v4().simple().to_string();
        }
        if !state.board.on {
            state.forget_interim_links();
        }
        Ok(Self {
            home,
            state,
            format,
            permissions: settings.permissions,
            host,
            closing: false,
            last_liveness: None,
            liveness: Default::default(),
            claude: claude::Claude,
            codex: codex::Runtime::default(),
            hub: stream::Hub::default(),
        })
    }
    /// The version this supervisor's answers carry: the board's only while it is on, so a CLI
    /// from before the board can still drive a kitchen without it.
    fn wire_version(&self) -> u64 {
        if self.state.board.on {
            protocol::VERSION
        } else {
            protocol::BOARD_OFF_VERSION
        }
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
    /// Queues a ticket for agent `name`, linked to its board ask when the board is on. The
    /// caller saves.
    fn ticket(
        &mut self,
        name: &str,
        text: &str,
        origin: &Option<PathBuf>,
        reply_to: &Option<String>,
        ask: Option<crate::board::AskId>,
        new_ask: Option<&str>,
    ) -> Result<Value> {
        let a = self
            .state
            .agents
            .get(name)
            .with_context(|| self.unknown_agent(name))?;

        if !matches!(a.handle, Handle::Starting) && !a.handle.alive(&mut *self.host) {
            if name == "sous" {
                let kitchen = self
                    .home
                    .file_name()
                    .context("kitchen home has no id")?
                    .to_string_lossy()
                    .into_owned();
                let kitchen = if kitchen
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                {
                    kitchen
                } else {
                    platform::quote(&kitchen)
                };
                bail!(
                    "The sous isn't running. Start it in the background with kitchen --kitchen-id {kitchen} open --resume --detach."
                );
            }
            bail!("Cook {name} isn't running. Hire it again with kitchen hire {name}.");
        }
        let ask = self.ticket_ask(text, origin.as_deref(), reply_to.as_deref(), ask, new_ask)?;
        let id = self.state.queue_ticket(Ticket {
            cook: name.into(),
            text: text.into(),
            origin: origin.clone(),
            reply_to: reply_to.clone(),
            ask,
            ..Ticket::default()
        });
        let mut response = json!({"ticket":id,"status":"queued"});
        if let Some(ask) = ask {
            response["ask"] = json!(ask);
            // The sender reads this answer, so say whose IDs these are and that the link is made.
            if let (Some(original), Some(_)) = (reply_to, origin) {
                let kitchen = crate::project::read(&self.home)
                    .map(|p| p.name)
                    .unwrap_or_default();
                response["answer_to"] = json!(original);
                response["linked"] = json!(format!(
                    "Kitchen {kitchen} queued this answer as its ticket {id} and filed it under its own ask {ask}, the ask its ticket {original} came from. Those IDs are that kitchen's; there is nothing to relink on yours."
                ));
            }
        }
        Ok(response)
    }
    /// Saves state, then tells subscribers: they never see a change that isn't on disk. Once the
    /// file is written the save has succeeded, so a snapshot that can't be built is only logged.
    fn save(&self) -> Result<()> {
        platform::atomic(
            &self.home.join("state.json"),
            &serde_json::to_vec_pretty(&protocol::stamp_as(&self.state, self.format)?)?,
        )?;
        self.publish();
        Ok(())
    }
    /// Sends subscribers the board as it is now. A snapshot that can't be built is logged: the
    /// change it would show has already been saved, or isn't saved state at all.
    fn publish(&self) {
        if let Err(error) = self.hub.publish(|revision| {
            protocol::stamped_line(&self.state.snapshot(revision, &self.liveness)?)
        }) {
            eprintln!("could not send a board snapshot: {error:#}");
        }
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
            let outlives = adapter(&mut self.claude, &mut self.codex, a.backend).turns_outlive_ui();
            if (outlives && a.prompt.is_some()) || a.handle.alive(&mut *self.host) {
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
            permissions,
        } = profile;
        if role != "sous" && !claude::has_role(role)? {
            bail!("unknown role: {role}; choose eng, reviewer, qa or _default (kitchen roles)");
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
            permissions,
            board: name == "sous" && self.state.board.on,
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
            imported: false,
            rex: None,
        };
        let mut foreground = None;
        let hired = adapter(&mut self.claude, &mut self.codex, backend).hire(
            &self.home,
            &self.state,
            &mut agent,
        )?;
        if let Some(launch) = hired {
            agent.handle = match terminal {
                Some(pid) => Handle::Terminal(platform::Process::capture(pid)?),
                None => Handle::Hosted(self.host.start(&launch)?),
            };
            if terminal.is_some() {
                foreground = Some(launch);
            }
        } else {
            // The conversation already exists outside kitchen, so save it before its first turn.
            self.state.agents.insert(name.into(), agent.clone());
            self.save()?;
            let turn = adapter(&mut self.claude, &mut self.codex, backend)
                .bootstrap(&self.home, &agent)?;
            agent.last_observed_turn = Some(turn.clone());
            agent.prompt = Some(turn);
            agent.busy = true;
        }
        let view = agent.handle.view(&*self.host);
        // A new process: what the last beat found is about the one it replaced.
        self.liveness.remove(name);
        self.state.agents.insert(name.into(), agent);
        self.save()?;
        Ok(json!({"agent":name,"execution":execution,"view":view,"launch":foreground}))
    }
    /// Gives every stopped agent the permissions in effect now, so that its next launch and every
    /// Codex resume of its thread use them. Running agents keep the mode they started with.
    fn apply_permissions_to_stopped(&mut self, permissions: Permissions) {
        for a in self.state.agents.values_mut() {
            if !a.handle.alive(&mut *self.host) {
                a.permissions = permissions;
            }
        }
    }
    fn resume_agent(&mut self, name: &str, terminal: Option<u32>) -> Result<Value> {
        self.drain_events()?;
        let saved = &self.state.agents[name];
        let backend = saved.backend;
        let reopened = adapter(&mut self.claude, &mut self.codex, backend).reopen(
            &self.home,
            &self.state,
            saved,
        );
        if let Err(error) = reopened {
            return self.fresh_after_resume_failure(name, terminal, &format!("{error:#}"));
        }
        // Reconnecting may have reconciled the saved turn.
        self.drain_events()?;
        let mut a = self.state.agents[name].clone();
        a.execution = uuid::Uuid::new_v4().to_string();
        a.socket = None;
        a.ready = false;
        a.blocked = None;
        a.startup_deadline = Some(crate::pause::now() + 30);
        a.board = name == "sous" && self.state.board.on;
        let adapter = adapter(&mut self.claude, &mut self.codex, backend);
        let launch = adapter.launch(&self.home, &a, true)?;
        if !adapter.turns_outlive_ui() {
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
        }
        a.handle = match terminal {
            Some(pid) => Handle::Terminal(platform::Process::capture(pid)?),
            None => Handle::Hosted(self.host.start(&launch)?),
        };
        let result = json!({"agent":name,"execution":a.execution,"session":a.session,"resumed":true,"view":a.handle.view(&*self.host),"launch":terminal.map(|_| launch)});
        self.liveness.remove(name);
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
                permissions: old.permissions,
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
    /// Records the Rex block the sous's own terminal is, for the board's jumps; a hosted sous,
    /// or one with the board off, has none.
    fn place_sous(&mut self, rex: &Option<crate::rex::Place>) {
        let board = self.state.board.on;
        if let Some(a) = self.state.agents.get_mut("sous") {
            a.rex = rex
                .clone()
                .filter(|_| board && matches!(a.handle, Handle::Terminal(_)));
        }
    }
    fn opened(&mut self, result: Value) -> Result<Value> {
        self.state.suspended = false;
        self.save()?;
        Ok(result)
    }
    /// `status --metadata`: who is busy, and who ticketed or reported to whom and when.
    /// Names, states, ids and times only: never a ticket, report, prompt or screen text,
    /// so a dashboard can read it without seeing the work.
    fn metadata(&mut self) -> Value {
        let kitchen = self
            .home
            .file_name()
            .map(|s| s.to_string_lossy().into_owned());
        let sous = self.state.agents.get("sous").map(|a| a.name.clone());
        let other = |path: &Option<PathBuf>| {
            path.as_ref()
                .and_then(|p| p.file_name())
                .map(|k| format!("kitchen:{}", k.to_string_lossy()))
        };
        let agents: Vec<_> = self
            .state
            .agents
            .values()
            .map(|a| {
                let state = a.state(a.handle.alive(&mut *self.host));
                let own_sous = if a.name == "sous" { None } else { sous.clone() };
                json!({"name": a.name, "role": a.role, "state": state, "busy": state == "busy", "sous": own_sous})
            })
            .collect();
        let tickets: Vec<_> = self
            .state
            .tickets
            .iter()
            .map(|t| {
                // From another kitchen when it names one; else the sous, unless the ticket is to the sous itself.
                let from = other(&t.origin).or_else(|| sous.clone().filter(|s| *s != t.cook));
                json!({"id": crate::state::short(&t.id), "from": from, "to": t.cook, "state": t.status, "first_seen": t.queued_at})
            })
            .collect();
        let reports: Vec<_> = self
            .state
            .reports
            .iter()
            .map(|r| {
                // To whoever sent its ticket: another kitchen, or the sous.
                let origin = r.ticket.as_ref().and_then(|id| self.state.tickets.iter().find(|t| &t.id == id)).and_then(|t| other(&t.origin));
                let to = origin.or_else(|| sous.clone().filter(|s| *s != r.cook));
                json!({"id": r.prefix(&self.state.reports), "from": r.cook, "to": to, "ticket": r.ticket.as_deref().map(crate::state::short), "outcome": r.outcome, "first_seen": r.received_at})
            })
            .collect();
        json!({"kitchen_id": kitchen, "sous": sous, "agents": agents, "tickets": tickets, "reports": reports})
    }
    pub fn command(&mut self, request: &Request) -> Result<Value> {
        match request {
            Request::Wake => {
                let mut wake = json!({"ok": true, "backends": ["claude", "codex"]});
                if self.state.board.on {
                    wake["board_revision"] = json!(self.hub.revision());
                }
                Ok(wake)
            }
            Request::Open {
                resume,
                attach,
                model,
                effort,
                cwd,
                terminal_pid,
                rex,
            } => {
                // A broken settings file refuses the open, even when every agent resumes.
                let permissions = settings::for_kitchen(&self.home)?.permissions;
                let mut warnings = Vec::new();
                if *resume {
                    self.apply_permissions_to_stopped(permissions);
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
                    self.place_sous(rex);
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
                        permissions,
                    },
                )?;
                self.place_sous(rex);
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
                        permissions: settings::for_kitchen(&self.home)?.permissions,
                    },
                )
            }
            Request::Ticket {
                origin,
                replay_only: true,
                ..
            } => self.replay(request, origin.as_deref()),
            Request::Ticket {
                name,
                text,
                origin,
                reply_to,
                ask,
                new_ask,
                request_id,
                sender_ask: _,
                replay_only: false,
            } => {
                // Another kitchen's board may send a key; this kitchen's own sends need the board.
                if !self.state.board.on && origin.is_none() && request_id.is_some() {
                    bail!(
                        "Refused: --request-id needs the board, and this kitchen's board is off. Send the ticket without --request-id."
                    );
                }
                // Only a board keeps receipts: a board-off kitchen's file is one a release from
                // before the board may load and save without them. The answer names the key
                // when it was kept, so a sender knows whether a resend is safe.
                let key = request_id.as_deref().filter(|_| self.state.board.on);
                let mut answer = self.retry_safe(request, key, |s| {
                    s.ticket(name, text, origin, reply_to, *ask, new_ask.as_deref())
                })?;
                if let Some(key) = key {
                    answer["request_id"] = json!(key);
                }
                Ok(answer)
            }
            Request::PeerTicket { .. }
            | Request::TicketRelink { .. }
            | Request::AskCreate { .. }
            | Request::AskUpdate { .. }
            | Request::AskList { .. }
            | Request::AskRefreshExplainer { .. }
            | Request::AskThread { .. }
            | Request::AskMessage { .. }
            | Request::QuestionFile { .. }
            | Request::QuestionAnswer { .. }
            | Request::QuestionWithdraw { .. }
            | Request::QuestionList { .. }
            | Request::Snapshot => self.board_request(request),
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
            Request::StatusMetadata => Ok(self.metadata()),
            Request::Status { full, .. } => {
                let attach = self.host.attach_kitchen().ok().map(|args| {
                    args.iter()
                        .map(|a| crate::platform::quote(a))
                        .collect::<Vec<_>>()
                        .join(" ")
                });
                if !*full {
                    let agents:Vec<_>=self.state.agents.values().map(|a| {
                        let alive=a.handle.alive(&mut *self.host);
                        let mut row = json!({"name":a.name,"role":a.role,"backend":a.backend,"model":a.model,"effort":a.effort,"state":a.state(alive),"active":a.active.as_deref().map(crate::state::short),"queued":self.state.tickets.iter().filter(|t|t.cook==a.name && t.status=="queued").count(),"unread":self.state.reports.iter().filter(|r|r.cook==a.name && !r.acknowledged).count(),"ctx_percent":a.context.as_ref().and_then(|c|c.percent),"pause_until":a.pause_until,"blocked":a.blocked});
                        if a.permissions != Permissions::Auto {
                            row["permissions"] = json!(a.permissions);
                        }
                        row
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
            Request::Jump { .. } | Request::SweepViews | Request::EndView { .. }
                if !self.state.board.on =>
            {
                Err(self.board_off())
            }
            Request::Jump { name, viewer } => self.jump(name, viewer),
            Request::TagSous {
                ask,
                viewer,
                check,
                last,
                by,
                ..
            } => {
                self.same_board(request)?;
                self.tag_sous(*ask, viewer.as_deref(), *check, *last, by)
            }
            Request::SweepViews => Ok(json!({"swept": self.host.sweep_views()?})),
            Request::EndView { viewer } => {
                self.host.end_view(viewer)?;
                Ok(json!({"ended": viewer}))
            }
            Request::Unknown => bail!("unknown request op"),
            Request::Subscribe => bail!("subscribe needs a connection that stays open"),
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
                // Agents whose shutdown close couldn't confirm; close keeps them for a retry.
                let mut unconfirmed = std::collections::BTreeSet::new();
                for a in self.state.agents.values() {
                    if suspend {
                        warnings.extend(self.codex.interrupt(a));
                    } else {
                        let failures = self.codex.retire(a);
                        if !failures.is_empty() {
                            unconfirmed.insert(a.name.clone());
                        }
                        stop_failures.extend(failures);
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
                        unconfirmed.insert(a.name.clone());
                        stop_failures.push(format!("could not stop agent {}: {error}", a.name));
                    }
                }
                stop_failures.extend(crate::session::wait_for_exit(&processes));
                for (name, process) in &processes {
                    if process.alive() {
                        unconfirmed.insert(name.clone());
                    }
                }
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
                    let names: Vec<_> = self
                        .state
                        .agents
                        .keys()
                        .filter(|name| !unconfirmed.contains(*name))
                        .cloned()
                        .collect();
                    for name in names {
                        self.interrupt(&name, "kitchen closed");
                        self.state.agents.remove(&name);
                    }
                    if self.home.join("notes").exists() {
                        fs::remove_dir_all(self.home.join("notes"))?;
                    }
                }
                self.state.suspended = suspend;
                self.closing = true;
                self.save()?;
                if suspend {
                    return Ok(json!({"suspended":true,"warnings":warnings}));
                }
                // This supervisor has held the lifecycle lock since it started, so no open can
                // take the kitchen between its shutdown and its deletion.
                let mut response = json!({"closed":true,"stopped":stopped});
                if let Some(worktree) = crate::project::remove_worktree(&self.home, stopped)? {
                    response["worktree"] = worktree;
                }
                // An agent that may still run keeps its record, so a later close can find it.
                let kept = if stopped {
                    match crate::project::forget(&self.home) {
                        Ok(0) => None,
                        Ok(1) => {
                            warnings.push("1 unread report was deleted with the kitchen".into());
                            None
                        }
                        Ok(unread) => {
                            warnings.push(format!(
                                "{unread} unread reports were deleted with the kitchen"
                            ));
                            None
                        }
                        Err(error) => Some((format!("{error:#}"), "")),
                    }
                } else {
                    Some((
                        "an agent may still be running".into(),
                        " once it has stopped",
                    ))
                };
                // The retry names the kitchen, so it closes this one wherever it is run from.
                if let Some((reason, when)) = kept {
                    let id = self.home.file_name().unwrap_or_default().to_string_lossy();
                    warnings.push(format!(
                        "The kitchen wasn't deleted: {reason}. Run kitchen close --kitchen-id {id} again{when}."
                    ));
                }
                response["deleted"] = json!(!self.home.exists());
                response["warnings"] = json!(warnings);
                Ok(response)
            }
        }
    }
    fn hook(&mut self, e: &Value, key: &str) {
        for (name, fact) in claude::signals(&self.state, e, key) {
            self.event(&name, fact);
        }
    }
    fn event(&mut self, name: &str, kind: Lifecycle<'_>) {
        let Some(a) = self.state.agents.get_mut(name) else {
            return;
        };
        match kind {
            Lifecycle::Started { session, socket } => {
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
                {
                    let prompt = a.prompt.clone();
                    self.state.accept_ticket(name, prompt);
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
                            .find(|r| r.ticket.as_deref() == Some(&id) && !r.interim)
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
            Lifecycle::Transcript(path) => a.transcript = Some(path.into()),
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
            Lifecycle::TurnFinished {
                id,
                outcome,
                text,
                silent,
            } => {
                if !self
                    .state
                    .finish_turn(name, Some(&id), text.clone(), &outcome, silent)
                {
                    return;
                }
                let a = self.state.agents.get_mut(name).unwrap();
                a.last_observed_turn = Some(id);
                if matches!(a.handle, Handle::Starting) {
                    let failure = if outcome == "completed" {
                        match adapter(&mut self.claude, &mut self.codex, a.backend)
                            .launch(&self.home, a, false)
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
                        self.event(name, fact);
                    }
                } else if outcome == "failed" {
                    a.paused = Some(text);
                }
            }
        }
    }
    fn drain_events(&mut self) -> Result<()> {
        let mut filled_context = false;
        for a in self.state.agents.values_mut() {
            let adapter = adapter(&mut self.claude, &mut self.codex, a.backend);
            if let Some(usage) = adapter.context(&self.home, a) {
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
        for &backend in <Backend as clap::ValueEnum>::value_variants() {
            let events = adapter(&mut self.claude, &mut self.codex, backend)
                .poll(&self.home, &self.state)?;
            if !events.is_empty() {
                for (name, fact) in events {
                    self.event(&name, fact);
                }
                self.save()?;
            }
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
            let mut liveness_changed = false;
            for name in &names {
                let a = &self.state.agents[name];
                let outstanding = self.state.tickets.iter().any(|t| {
                    t.cook == *name
                        && ["queued", "delivering", "delivered"].contains(&t.status.as_str())
                });
                if matches!(a.handle, Handle::Starting) {
                    continue;
                }
                let checked = a.ready || outstanding || a.startup_deadline.is_some();
                // A live board shows every agent's liveness, so with the board on each agent is
                // checked on every beat; otherwise only those whose work depends on it.
                let alive =
                    (checked || self.state.board.on).then(|| a.handle.alive(&mut *self.host));
                if let Some(alive) = alive
                    && self.liveness.insert(name.clone(), alive) != Some(alive)
                {
                    liveness_changed = true;
                }
                if checked && alive == Some(false) {
                    // The turn keeps running in the backend; only its UI is gone.
                    if adapter(&mut self.claude, &mut self.codex, a.backend).turns_outlive_ui() {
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
            // Liveness isn't saved state, so a change in it alone is published here.
            if liveness_changed {
                self.publish();
            }
        }
        for name in names {
            let a = self.state.agents[&name].clone();
            if !a.ready || a.busy || a.active.is_some() || a.paused.is_some() || a.blocked.is_some()
            {
                continue;
            }
            if !adapter(&mut self.claude, &mut self.codex, a.backend).accepts_tickets(&a) {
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
            let delivered =
                adapter(&mut self.claude, &mut self.codex, a.backend).deliver(&self.home, &a, &t);
            match delivered {
                Ok(prompt) => {
                    // A head-chef message stays in flight until the sous's prompt names it, so
                    // a restart that never saw that prompt reports it uncertain.
                    if prompt.is_some() || !t.head_chef {
                        self.state.tickets[index].status = "delivered".into();
                    }
                    // A turn ID means the backend accepted the ticket; otherwise its prompt hook
                    // confirms it later.
                    if let Some(turn) = prompt {
                        let a = self.state.agents.get_mut(&name).unwrap();
                        a.prompt = Some(turn.clone());
                        a.ticket_prompt = Some(turn);
                        self.state.ticket_started(&t.id);
                    }
                }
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
    /// Answers one request from a connection's thread. A closing supervisor waits for its
    /// answer to be written before the process exits.
    fn answer(&mut self, call: stream::Call) {
        let reply = if call.request == Request::Subscribe {
            let subscribed = if self.state.board.on {
                self.hub.subscribe(|revision| {
                    protocol::stamped_line(&self.state.snapshot(revision, &self.liveness)?)
                })
            } else {
                Err(self.board_off())
            };
            match subscribed {
                Ok(mailbox) => stream::Reply::Subscribed(mailbox),
                Err(e) => stream::Reply::Answer(json!({"error":format!("{e:#}")})),
            }
        } else {
            stream::Reply::Answer(
                self.command(&call.request)
                    .unwrap_or_else(|e| json!({"error":format!("{e:#}")})),
            )
        };
        if call.reply.send(reply).is_ok() && self.closing {
            let _ = call.written.recv_timeout(stream::WRITE_DEADLINE);
        }
    }
    /// After a restart has drained the saved hooks: a send whose prompt never confirmed it has
    /// an uncertain outcome. It is reported interrupted, never resent, and frees its agent.
    fn recover_unconfirmed(&mut self) {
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
    }
    pub fn run(mut self, lock: platform::KitchenLock) -> Result<()> {
        platform::watch_termination()?;
        let endpoint = platform::Endpoint::bind(&self.home, lock)?;
        let kitchen = self
            .home
            .file_name()
            .context("kitchen home has no id")?
            .to_string_lossy()
            .into_owned();
        claude::install(
            &self.home,
            &fs::canonicalize(std::env::current_exe()?)?,
            self.state.board.on,
        )?;
        // Before the first drain reconnects Codex and resumes each saved thread.
        self.apply_permissions_to_stopped(self.permissions);
        // Hooks may confirm a send or finish a turn while the supervisor is down.
        self.drain_events()?;
        self.recover_unconfirmed();
        self.save()?;
        let (calls, incoming) = stream::channel();
        let listener = endpoint.listener.try_clone()?;
        listener.set_nonblocking(false)?;
        stream::accept(listener, calls, kitchen, self.wire_version())?;
        while !self.closing && !platform::termination_requested() {
            match incoming.recv_timeout(Duration::from_millis(50)) {
                Ok(call) => self.answer(call),
                // An idle moment: forget subscribers whose clients have gone.
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => self.hub.prune(),
                Err(error) => return Err(error.into()),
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
    permissions: Permissions,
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
    #[cfg(feature = "test-host")]
    if let Ok(reply) = std::env::var("KITCHEN_TEST_SUPERVISOR_REPLY") {
        return stand_in(home, &reply);
    }
    let lock = lifecycle_lock(home)?;
    // Read once, before anything else: settings that can't be read stop the kitchen rather than
    // start it with its board off, which would reshape a board kitchen's saved state.
    let settings = settings::for_kitchen(home)?;
    Supervisor::new(home.to_owned(), host(home)?, &settings)?.run(lock)
}

/// Closes kitchen `home`, whose supervisor isn't running, in this process: the close a supervisor
/// runs, with no ticket dispatched first. The caller holds the kitchen's supervisor locks from
/// before shutdown through deletion. Returns the answer a supervisor would send.
pub fn close_stopped(home: &Path) -> Result<Value> {
    if !home.join("project.json").exists() {
        bail!("kitchen {} was already closed", home.display());
    }
    let settings = settings::for_kitchen(home)?;
    let mut supervisor = Supervisor::new(home.to_owned(), host(home)?, &settings)?;
    let response = supervisor.command(&Request::Close)?;
    protocol::stamp_as(&response, supervisor.wire_version())
}

/// Takes the kitchen's lifecycle lock before the supervisor writes anything in its folder, and
/// refuses a kitchen that close deleted meanwhile.
fn lifecycle_lock(home: &Path) -> Result<platform::KitchenLock> {
    let lock = platform::lock_kitchen(home, Duration::ZERO)?;
    if !home.join("project.json").exists() {
        bail!(
            "kitchen {} was closed; run kitchen open again",
            home.display()
        );
    }
    Ok(lock)
}

/// A supervisor from another release, for tests: it holds the lock and answers every request
/// with `reply`. On SIGTERM it keeps running with KITCHEN_TEST_IGNORE_TERM, or with
/// KITCHEN_TEST_TERM_BECOMES turns into that program while still holding the lock.
#[cfg(feature = "test-host")]
fn stand_in(home: &Path, reply: &str) -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    if std::env::var_os("KITCHEN_TEST_IGNORE_TERM").is_some() {
        // SAFETY: SIG_IGN installs no handler code; signal touches no memory of ours.
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
        }
    }
    let becomes = std::env::var("KITCHEN_TEST_TERM_BECOMES").ok();
    if becomes.is_some() {
        platform::watch_termination()?;
    }
    let endpoint = platform::Endpoint::bind(home, lifecycle_lock(home)?)?;
    loop {
        if let Some(program) = &becomes
            && platform::termination_requested()
        {
            // SAFETY: fcntl only changes the descriptor's flags, so the lock survives exec.
            unsafe { libc::fcntl(endpoint.lock_fd(), libc::F_SETFD, 0) };
            let mut words = program.split(' ');
            let mut command = std::process::Command::new(words.next().unwrap());
            command.args(words);
            return platform::exec(command);
        }
        match endpoint.listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line)?;
                // A request that records a sent ticket can get a reply of its own.
                let reply = match std::env::var("KITCHEN_TEST_SUPERVISOR_RECORD_REPLY") {
                    Ok(record)
                        if line.contains(r#""op":"peer-ticket""#)
                            && line.contains(r#""ticket":""#) =>
                    {
                        record
                    }
                    _ => reply.to_owned(),
                };
                writeln!(stream, "{reply}")?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) => return Err(e.into()),
        }
    }
}

mod board;
mod jump;
mod stream;
#[cfg(test)]
mod tests;
