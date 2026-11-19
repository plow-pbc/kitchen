use crate::{platform, session, state::Agent};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    env,
    io::ErrorKind,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use tungstenite::{Error, Message};

pub struct Client {
    socket: platform::CodexSocket,
    sequence: u64,
    events: VecDeque<Value>,
}
impl Client {
    pub fn connect() -> Result<Self> {
        let home = env::var_os("CODEX_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or(
                std::path::PathBuf::from(env::var_os("HOME").context("HOME is not set")?)
                    .join(".codex"),
            );
        let path = home.join("app-server-control/app-server-control.sock");
        #[cfg(feature = "test-host")]
        let path = env::var_os("KITCHEN_TEST_CODEX_SOCKET")
            .map(std::path::PathBuf::from)
            .unwrap_or(path);
        if !path.exists() {
            let output = Command::new("codex")
                .args(["app-server", "daemon", "start"])
                .output()
                .context("Codex is not installed; install it and sign in first")?;
            if !output.status.success() {
                bail!(
                    "cannot start Codex's shared daemon: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        let mut client = Self {
            socket: platform::codex_socket(&path)?,
            sequence: 0,
            events: VecDeque::new(),
        };
        client.request("initialize", json!({"clientInfo":{"name":"kitchen","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}))?;
        client.socket.send(Message::Text(
            json!({"method":"initialized","params":{}})
                .to_string()
                .into(),
        ))?;
        Ok(client)
    }
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.socket.get_mut().set_nonblocking(false)?;
        let result = (|| {
            self.sequence += 1;
            let id = self.sequence;
            self.socket.send(Message::Text(
                json!({"id":id,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))?;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if Instant::now() >= deadline {
                    bail!("Codex {method} timed out; outcome is unknown");
                }
                let Some(value) = self.receive()? else {
                    continue;
                };
                if value["id"] == id && value.get("method").is_none() {
                    if let Some(error) = value.get("error") {
                        bail!("Codex {method}: {error}");
                    }
                    return Ok(value["result"].clone());
                }
                self.events.push_back(value);
            }
        })();
        self.socket.get_mut().set_nonblocking(true)?;
        result
    }
    fn receive(&mut self) -> Result<Option<Value>> {
        match self.socket.read() {
            Ok(Message::Text(text)) => Ok(Some(serde_json::from_str(&text)?)),
            Ok(Message::Close(_)) => bail!("Codex control socket closed"),
            Ok(_) => Ok(None),
            Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub fn poll(&mut self) -> Result<Option<Value>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        self.receive()
    }
    pub fn start_thread(&mut self, cwd: &Path, environment: Value) -> Result<String> {
        let response = self.request("thread/start",json!({"cwd":cwd,"ephemeral":false,"approvalPolicy":"on-request","approvalsReviewer":"auto_review","sandbox":"workspace-write","config":environment}))?;
        Ok(response["thread"]["id"]
            .as_str()
            .context("Codex returned no thread id")?
            .into())
    }
    pub fn start_turn(&mut self, agent: &Agent, text: &str) -> Result<String> {
        let response = self.request("turn/start",json!({"threadId":agent.session,"input":[{"type":"text","text":text}],"approvalPolicy":"on-request","approvalsReviewer":"auto_review","sandboxPolicy":{"type":"workspaceWrite","networkAccess":false,"writableRoots":[]},"model":agent.model,"effort":agent.effort}))?;
        Ok(response["turn"]["id"]
            .as_str()
            .context("Codex returned no turn id")?
            .into())
    }
    pub fn resume(&mut self, agent: &Agent, home: &Path) -> Result<()> {
        self.request(
            "thread/resume",
            json!({"threadId":agent.session,"excludeTurns":true,"config":environment(home,agent)?}),
        )?;
        Ok(())
    }
    pub fn turn(&mut self, thread: &str, id: &str) -> Result<Value> {
        let mut cursor = Value::Null;
        loop {
            let page = self.request(
                "thread/turns/list",
                json!({"threadId":thread,"cursor":cursor,"itemsView":"full","limit":50}),
            )?;
            if let Some(turn) = page["data"]
                .as_array()
                .and_then(|turns| turns.iter().find(|t| t["id"] == id))
            {
                return Ok(turn.clone());
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                bail!("Codex has no saved outcome for turn {id}");
            }
        }
    }
    pub fn turns_since(&mut self, thread: &str, marker: Option<&str>) -> Result<Vec<Value>> {
        let mut cursor = Value::Null;
        let mut turns = Vec::new();
        loop {
            let page = self.request("thread/turns/list", json!({"threadId":thread,"cursor":cursor,"itemsView":"full","sortDirection":"desc","limit":50}))?;
            for turn in page["data"].as_array().context("Codex returned no turns")? {
                if turn["id"].as_str() == marker {
                    turns.reverse();
                    return Ok(turns);
                }
                turns.push(turn.clone());
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                if let Some(marker) = marker {
                    bail!("Codex no longer has observed turn {marker}");
                }
                turns.reverse();
                return Ok(turns);
            }
        }
    }
    pub fn interrupt(&mut self, agent: &Agent) -> Result<()> {
        if let Some(turn) = &agent.prompt {
            self.request(
                "turn/interrupt",
                json!({"threadId":agent.session,"turnId":turn}),
            )?;
        }
        Ok(())
    }
}
pub fn check_login() -> Result<()> {
    #[cfg(feature = "test-host")]
    if env::var_os("KITCHEN_TEST_CODEX_SOCKET").is_some() {
        return Ok(());
    }
    let output = Command::new("codex")
        .args(["login", "status"])
        .output()
        .context("Codex is not installed; install it and sign in first")?;
    if !output.status.success() {
        bail!("Codex is not logged in; sign in before hiring a Codex cook");
    }
    Ok(())
}
pub fn environment(home: &Path, agent: &Agent) -> Result<Value> {
    let vars = session::environment(home, &agent.name, &agent.execution)?;
    let mut vars: std::collections::BTreeMap<_, _> = vars
        .into_iter()
        .filter(|(k, _)| !k.starts_with("KITCHEN_TEST_"))
        .collect();
    let path = Command::new("bash")
        .args(["-lc", "printf %s \"$PATH\""])
        .output()?;
    if !path.status.success() {
        bail!("cannot read PATH from the login shell");
    }
    vars.insert(
        "PATH".into(),
        format!(
            "{}:{}",
            home.join("bin").display(),
            String::from_utf8(path.stdout)?
        ),
    );
    Ok(json!({"shell_environment_policy.set":vars}))
}
pub fn launch(home: &Path, agent: &Agent) -> Result<session::Launch> {
    std::fs::create_dir_all(home.join("agents").join(&agent.execution))?;
    let program = String::from("codex");
    #[cfg(feature = "test-host")]
    let program = env::var("KITCHEN_TEST_AGENT").unwrap_or(program);
    Ok(session::Launch {
        program,
        args: vec![
            "resume".into(),
            agent.session.clone().context("missing Codex thread id")?,
        ],
        cwd: agent.cwd.clone(),
        env: session::environment(home, &agent.name, &agent.execution)?,
    })
}
pub fn report(turn: &Value) -> (String, bool) {
    let items = turn["items"].as_array();
    let text = items
        .and_then(|items| {
            items
                .iter()
                .rev()
                .find(|i| i["type"] == "agentMessage" && i["phase"] == "final_answer")
        })
        .or_else(|| {
            items.and_then(|items| items.iter().rev().find(|i| i["type"] == "agentMessage"))
        })
        .and_then(|item| item["text"].as_str())
        .unwrap_or("turn ended without a final report");
    let report = if turn["error"].is_null() {
        text.into()
    } else {
        format!("{text}\nCodex error: {}", turn["error"])
    };
    (report, text == "SILENT")
}

#[derive(Default)]
pub struct Runtime {
    client: Option<Client>,
    last_connect: Option<Instant>,
}
impl Runtime {
    pub fn client(&mut self) -> Result<&mut Client> {
        self.client
            .as_mut()
            .context("Codex control socket unavailable; try again after reconnect")
    }
    pub fn retire(&mut self, agent: &Agent) -> Vec<String> {
        let mut warnings = Vec::new();
        if agent.backend == session::Backend::Codex {
            if let Some(turn) = &agent.prompt
                && let Err(error) = self.client().and_then(|c| c.interrupt(agent))
            {
                warnings.push(format!(
                        "{}: turn/interrupt failed for thread {} turn {turn}: {error:#}. Remote turn may still be running.",
                        agent.name, agent.session.as_deref().unwrap_or("unknown")
                    ));
            }
            if let Err(error) = self
                .client()
                .and_then(|c| c.request("thread/archive", json!({"threadId":agent.session})))
            {
                warnings.push(format!(
                    "{}: thread/archive failed for thread {}: {error:#}",
                    agent.name,
                    agent.session.as_deref().unwrap_or("unknown")
                ));
            }
        }
        warnings
    }
    pub fn connect(
        &mut self,
        home: &Path,
        state: &mut crate::state::State,
        host: &mut dyn session::Host,
    ) -> Result<()> {
        if self.client.is_some() {
            return Ok(());
        }
        self.last_connect = Some(Instant::now());
        self.client = Some(Client::connect()?);
        let agents: Vec<_> = state
            .agents
            .values()
            .filter(|a| a.backend == session::Backend::Codex)
            .cloned()
            .collect();
        for agent in agents {
            if let Err(error) = self.client()?.resume(&agent, home) {
                self.failed(
                    state,
                    &agent.name,
                    format!("cannot reconcile Codex thread: {error:#}"),
                );
                continue;
            }
            if !matches!(agent.handle, session::Handle::Starting) {
                state.agents.get_mut(&agent.name).unwrap().ready = agent.startup_deadline.is_none();
            }
            if let Some(id) = &agent.prompt {
                match self.client()?.turn(agent.session.as_deref().unwrap(), id) {
                    Ok(turn) if turn["status"] != "inProgress" => {
                        self.finished(home, state, host, &agent.name, &turn)?
                    }
                    Ok(_) => {}
                    Err(error) => self.failed(
                        state,
                        &agent.name,
                        format!("Codex turn outcome could not be confirmed: {error:#}"),
                    ),
                }
            } else if matches!(agent.handle, session::Handle::Starting) {
                self.failed(
                    state,
                    &agent.name,
                    "Codex role start was interrupted before its turn id was saved".into(),
                );
            }
            let marker = agent
                .last_observed_turn
                .as_deref()
                .or(agent.prompt.as_deref());
            match self
                .client()?
                .turns_since(agent.session.as_deref().unwrap(), marker)
            {
                Ok(turns) => {
                    for turn in turns {
                        let Some(id) = turn["id"].as_str() else {
                            continue;
                        };
                        if Some(id) == agent.prompt.as_deref() {
                            continue;
                        }
                        // Older state has no observation boundary; establish one without replaying its history.
                        if marker.is_none() {
                            state
                                .agents
                                .get_mut(&agent.name)
                                .unwrap()
                                .last_observed_turn = Some(id.into());
                            continue;
                        }
                        let a = state.agents.get_mut(&agent.name).unwrap();
                        a.prompt = Some(id.into());
                        a.last_observed_turn = Some(id.into());
                        a.busy = true;
                        if turn["status"] != "inProgress" {
                            self.finished(home, state, host, &agent.name, &turn)?;
                        }
                    }
                }
                Err(error) => state.untracked(
                    &agent.name,
                    format!("{}:turn-history", agent.execution),
                    format!("Could not reconcile later Codex turns: {error:#}"),
                    "warning",
                ),
            }
        }
        Ok(())
    }
    fn failed(&mut self, state: &mut crate::state::State, name: &str, text: String) {
        let a = &state.agents[name];
        let interrupted = self.client().and_then(|c| c.interrupt(a));
        let text = match &interrupted {
            Ok(()) => text,
            Err(error) => format!(
                "{text}\nTurn interrupt failed: {error:#}. The saved turn is retained for clock-out."
            ),
        };
        let text =
            format!("{text}\nClock out and rehire {name} to continue; the turn was not resent.");
        let a = state.agents.get_mut(name).unwrap();
        a.ready = false;
        a.paused = Some(text.clone());
        // Do not lose the only address of a turn we could not interrupt.
        if interrupted.is_err() {
            let key = format!("{}:recovery", a.execution);
            state.untracked(name, key, text, "blocked");
            return;
        }
        let prompt = a.prompt.clone();
        let bootstrap = matches!(a.handle, session::Handle::Starting);
        let key = format!("{}:recovery", a.execution);
        state.finish_turn(name, prompt.as_deref(), text.clone(), "interrupted", false);
        if bootstrap {
            state.untracked(name, key, text, "interrupted");
        }
    }
    fn finished(
        &mut self,
        home: &Path,
        state: &mut crate::state::State,
        host: &mut dyn session::Host,
        name: &str,
        turn: &Value,
    ) -> Result<()> {
        let Some(id) = turn["id"].as_str() else {
            return Ok(());
        };
        let outcome = turn["status"].as_str().unwrap_or("interrupted");
        let (text, silent) = report(turn);
        if !state.finish_turn(name, Some(id), text.clone(), outcome, silent) {
            return Ok(());
        }
        let a = state.agents.get_mut(name).unwrap();
        a.last_observed_turn = Some(id.into());
        if matches!(a.handle, session::Handle::Starting) {
            if outcome == "completed" {
                let launch = launch(home, a)?;
                match host.start(&launch) {
                    Ok(handle) => {
                        a.handle = session::Handle::Hosted(handle);
                        a.ready = false;
                        a.startup_deadline = Some(crate::pause::now() + 30);
                        if a.blocked.as_ref().is_some_and(|b| b.id == "startup") {
                            a.blocked = None;
                        }
                    }
                    Err(error) => self.failed(
                        state,
                        name,
                        format!("Codex role finished but UI launch failed: {error:#}"),
                    ),
                }
            } else {
                self.failed(
                    state,
                    name,
                    format!("Codex role bootstrap {outcome}: {text}"),
                );
            }
        } else if outcome == "failed" {
            a.paused = Some(text);
        }
        Ok(())
    }
    pub fn tick(
        &mut self,
        home: &Path,
        state: &mut crate::state::State,
        host: &mut dyn session::Host,
    ) -> Result<bool> {
        if !state
            .agents
            .values()
            .any(|a| a.backend == session::Backend::Codex)
        {
            return Ok(false);
        }
        let mut changed = false;
        if self.client.is_none()
            && self
                .last_connect
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            changed = true;
            if let Err(e) = self.connect(home, state, host) {
                eprintln!("Codex reconnect: {e:#}");
            }
        }
        loop {
            let event = match self.client.as_mut().map(Client::poll) {
                Some(Ok(Some(event))) => event,
                Some(Err(error)) => {
                    eprintln!("Codex disconnected: {error:#}");
                    self.client = None;
                    for a in state
                        .agents
                        .values_mut()
                        .filter(|a| a.backend == session::Backend::Codex)
                    {
                        a.ready = false;
                    }
                    changed = true;
                    break;
                }
                _ => break,
            };
            let p = &event["params"];
            let thread = p["threadId"].as_str().or(p["conversationId"].as_str());
            let name = state
                .agents
                .values()
                .find(|a| a.backend == session::Backend::Codex && a.session.as_deref() == thread)
                .map(|a| a.name.clone());
            // Server requests are not notifications. Keep the turn pending and tell the sous
            // where a person must respond; never fabricate approval on their behalf.
            if event.get("id").is_some() && event["method"].is_string() {
                let cook = name.as_deref().unwrap_or("sous");
                let text = format!(
                    "Codex blocked, needs approval: {} (request {}). Inspect with kitchen attach {cook}; resolve the request there.",
                    event["method"], event["id"]
                );
                if let Some(name) = &name {
                    state.block(name, event["id"].to_string(), text);
                } else {
                    state.untracked(
                        cook,
                        format!("codex-request:{}", event["id"]),
                        text,
                        "blocked",
                    );
                }
                changed = true;
                continue;
            }
            let Some(name) = name else {
                continue;
            };
            match event["method"].as_str().unwrap_or("") {
                "thread/readState/changed"
                    if p["readState"]["firstUnread"].is_null()
                        && matches!(state.agents[&name].handle, session::Handle::Hosted(_))
                        && state.agents[&name].startup_deadline.is_some() =>
                {
                    state.check_in(&name);
                    changed = true;
                }
                "serverRequest/resolved" => {
                    let id = p["requestId"].to_string();
                    let a = state.agents.get_mut(&name).unwrap();
                    if a.blocked.as_ref().is_some_and(|b| b.id == id) {
                        a.blocked = None;
                        changed = true;
                    }
                }
                "turn/started" => {
                    changed = true;
                    let a = state.agents.get_mut(&name).unwrap();
                    a.busy = true;
                    a.prompt = p["turn"]["id"].as_str().map(String::from);
                    a.last_observed_turn = a.prompt.clone();
                }
                "turn/completed" => {
                    self.finished(home, state, host, &name, &p["turn"])?;
                    changed = true;
                }
                "thread/tokenUsage/updated" => {
                    changed = true;
                    let usage = &p["tokenUsage"];
                    if let Some(input) = usage["last"]["inputTokens"].as_u64() {
                        let max = usage["modelContextWindow"].as_u64();
                        state.agents.get_mut(&name).unwrap().context =
                            Some(crate::context::Usage {
                                input,
                                max,
                                percent: max
                                    .filter(|m| *m > 0)
                                    .map(|m| input.saturating_mul(100) / m),
                            });
                    }
                }
                _ => {}
            }
        }
        Ok(changed)
    }
}

pub fn role(home: &Path, role: &str) -> Result<String> {
    let role = std::fs::read_to_string(home.join(format!("plugin/roles/{role}.md")))?;
    Ok(format!(
        "{role}\nWhen a sandbox restriction blocks work required by your ticket (network or writing outside the folder), request the native permission escalation with a concrete justification; do not report failure without requesting it. Acknowledge these standing instructions briefly, then wait for your first ticket. Do no work yet."
    ))
}
