use crate::{
    platform,
    session::{self, Events, Lifecycle},
    state::{Agent, State},
};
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
        Self::connect_at(&path)
    }
    fn connect_at(path: &Path) -> Result<Self> {
        loop {
            match Self::connect_once(path) {
                Err(error)
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == ErrorKind::Interrupted)
                    }) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
    fn connect_once(path: &Path) -> Result<Self> {
        let mut client = Self {
            socket: platform::codex_socket(path)?,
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
            Err(Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                Ok(None)
            }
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
    /// `writable` adds folders outside the agent's cwd that the sandbox lets it write.
    pub fn start_turn(
        &mut self,
        agent: &Agent,
        text: &str,
        writable: &[std::path::PathBuf],
    ) -> Result<String> {
        let response = self.request("turn/start",json!({"threadId":agent.session,"input":[{"type":"text","text":text}],"approvalPolicy":"on-request","approvalsReviewer":"auto_review","sandboxPolicy":{"type":"workspaceWrite","networkAccess":false,"writableRoots":writable},"model":agent.model,"effort":agent.effort}))?;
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
    pub fn prepare_ui_resume(&mut self, agent: &Agent) -> Result<()> {
        let thread = self.request(
            "thread/read",
            json!({"threadId":agent.session,"includeTurns":false}),
        )?;
        if thread["readState"]["firstUnread"].is_null() {
            let revision = thread["readState"]["revision"]
                .as_str()
                .context("Codex returned no read-state revision")?;
            // A read thread emits no new check-in when its UI opens unless it is first marked unread.
            self.request("thread/readState/update", json!({"threadId":agent.session,"expectedRevision":revision,"operation":{"type":"unread"}}))?;
        }
        Ok(())
    }
    pub fn turn(&mut self, thread: &str, id: &str) -> Result<Value> {
        Ok(self.turns_through(thread, id)?.pop().unwrap())
    }
    fn turns_through(&mut self, thread: &str, marker: &str) -> Result<Vec<Value>> {
        let mut cursor = Value::Null;
        let mut turns = Vec::new();
        loop {
            let page = self.request("thread/turns/list", json!({"threadId":thread,"cursor":cursor,"itemsView":"full","sortDirection":"desc","limit":50}))?;
            for turn in page["data"].as_array().context("Codex returned no turns")? {
                turns.push(turn.clone());
                if turn["id"].as_str() == Some(marker) {
                    return Ok(turns);
                }
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                bail!("Codex no longer has observed turn {marker}");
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
    #[cfg(test)]
    pub fn for_test(path: &Path) -> Self {
        Self {
            client: Some(Client::connect_at(path).unwrap()),
            last_connect: None,
        }
    }

    pub fn client(&mut self) -> Result<&mut Client> {
        self.client
            .as_mut()
            .context("Codex control socket unavailable; try again after reconnect")
    }
    pub fn interrupt(&mut self, agent: &Agent) -> Vec<String> {
        let mut warnings = Vec::new();
        if agent.backend == session::Backend::Codex
            && let Some(turn) = &agent.prompt
            && let Err(error) = self.client().and_then(|c| c.interrupt(agent))
        {
            warnings.push(format!(
                        "{}: turn/interrupt failed for thread {} turn {turn}: {error:#}. Remote turn may still be running.",
                        agent.name, agent.session.as_deref().unwrap_or("unknown")
                    ));
        }
        warnings
    }
    pub fn retire(&mut self, agent: &Agent) -> Vec<String> {
        let mut warnings = self.interrupt(agent);
        if agent.backend == session::Backend::Codex
            && let Err(error) = self
                .client()
                .and_then(|c| c.request("thread/archive", json!({"threadId":agent.session})))
        {
            warnings.push(format!(
                "{}: thread/archive failed for thread {}: {error:#}",
                agent.name,
                agent.session.as_deref().unwrap_or("unknown")
            ));
        }
        warnings
    }
    pub fn connect(&mut self, home: &Path, state: &State) -> Result<Events> {
        if self.client.is_some() {
            return Ok(vec![]);
        }
        self.last_connect = Some(Instant::now());
        self.client = Some(Client::connect()?);
        let mut events = Vec::new();
        for agent in state
            .agents
            .values()
            .filter(|a| a.backend == session::Backend::Codex)
        {
            let mut emit = |fact| events.push((agent.name.clone(), fact));
            let thread = agent
                .session
                .as_deref()
                .context("missing Codex thread id")?;
            if let Err(error) = self.client()?.resume(agent, home) {
                emit(self.failed(agent, format!("cannot reconcile Codex thread: {error:#}")));
                continue;
            }
            emit(Lifecycle::Ready(true));
            if let Some(id) = &agent.prompt {
                match self.client()?.turn(thread, id) {
                    Ok(turn) if turn["status"] != "inProgress" => {
                        emit(Lifecycle::TurnFinished(turn))
                    }
                    Ok(_) => {}
                    Err(error) => emit(self.failed(
                        agent,
                        format!("Codex turn outcome could not be confirmed: {error:#}"),
                    )),
                }
            } else if matches!(agent.handle, session::Handle::Starting) {
                emit(self.failed(
                    agent,
                    "Codex role start was interrupted before its turn id was saved".into(),
                ));
            }
            let Some(marker) = agent.last_observed_turn.as_deref() else {
                continue;
            };
            match self.client()?.turns_through(thread, marker) {
                Ok(turns) => {
                    for turn in turns.into_iter().rev().skip(1) {
                        let Some(id) = turn["id"].as_str() else {
                            continue;
                        };
                        if Some(id) == agent.prompt.as_deref() {
                            continue;
                        }
                        emit(Lifecycle::TurnStarted(id.into()));
                        if turn["status"] != "inProgress" {
                            emit(Lifecycle::TurnFinished(turn));
                        }
                    }
                }
                Err(error) => emit(Lifecycle::Notice {
                    outcome: "warning",
                    key: format!("{}:turn-history", agent.execution),
                    text: format!("Could not reconcile later Codex turns: {error:#}"),
                }),
            }
        }
        Ok(events)
    }
    pub fn failed(&mut self, agent: &Agent, text: String) -> Lifecycle<'static> {
        let interrupted = self.client().and_then(|c| c.interrupt(agent));
        let text = match &interrupted {
            Ok(()) => text,
            Err(error) => format!(
                "{text}\nTurn interrupt failed: {error:#}. The saved turn is retained for clock-out."
            ),
        };
        Lifecycle::RecoveryFailed {
            text: format!(
                "{text}\nClock out and rehire {} to continue; the turn was not resent.",
                agent.name
            ),
            interrupted: interrupted.is_ok(),
        }
    }
    pub fn tick(&mut self, home: &Path, state: &State) -> Result<Events> {
        let mut events = Vec::new();
        if !state
            .agents
            .values()
            .any(|a| a.backend == session::Backend::Codex)
        {
            return Ok(events);
        }
        if self.client.is_none()
            && self
                .last_connect
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            match self.connect(home, state) {
                Ok(recovered) => events.extend(recovered),
                Err(e) => eprintln!("Codex reconnect: {e:#}"),
            }
        }
        loop {
            let event = match self.client.as_mut().map(Client::poll) {
                Some(Ok(Some(event))) => event,
                Some(Err(error)) => {
                    eprintln!("Codex disconnected: {error:#}");
                    self.client = None;
                    events.extend(
                        state
                            .agents
                            .values()
                            .filter(|a| a.backend == session::Backend::Codex)
                            .map(|a| (a.name.clone(), Lifecycle::Ready(false))),
                    );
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
            // Server requests are not notifications; a person must answer in the native UI.
            if event.get("id").is_some() && event["method"].is_string() {
                let cook = name.as_deref().unwrap_or("sous");
                let text = format!(
                    "Codex blocked, needs approval: {} (request {}). Inspect with kitchen attach {cook}; resolve the request there.",
                    event["method"], event["id"]
                );
                let fact = if name.is_some() {
                    Lifecycle::Approval {
                        id: event["id"].to_string(),
                        text,
                    }
                } else {
                    Lifecycle::Notice {
                        key: format!("codex-request:{}", event["id"]),
                        text,
                        outcome: "blocked",
                    }
                };
                events.push((cook.into(), fact));
                continue;
            }
            let Some(name) = name else {
                continue;
            };
            let kind = match event["method"].as_str().unwrap_or("") {
                "thread/readState/changed" if p["readState"]["firstUnread"].is_null() => {
                    Lifecycle::UiRead
                }
                "serverRequest/resolved" => Lifecycle::RequestResolved(p["requestId"].to_string()),
                "turn/started" => {
                    let Some(id) = p["turn"]["id"].as_str() else {
                        continue;
                    };
                    Lifecycle::TurnStarted(id.into())
                }
                "turn/completed" => {
                    let mut turn = p["turn"].clone();
                    if turn["items"]
                        .as_array()
                        .is_none_or(|items| items.is_empty())
                    {
                        turn = self.client()?.turn(
                            thread.unwrap(),
                            turn["id"]
                                .as_str()
                                .context("Codex completion has no turn id")?,
                        )?;
                    }
                    Lifecycle::TurnFinished(turn)
                }
                "thread/tokenUsage/updated" => {
                    let usage = &p["tokenUsage"];
                    let Some(input) = usage["last"]["inputTokens"].as_u64() else {
                        continue;
                    };
                    let max = usage["modelContextWindow"].as_u64();
                    Lifecycle::Context(crate::context::Usage {
                        input: Some(input),
                        max,
                        percent: max
                            .filter(|m| *m > 0)
                            .map(|m| (input.saturating_mul(100) / m) as f64),
                    })
                }
                _ => continue,
            };
            events.push((name, kind));
        }
        Ok(events)
    }
}

pub fn role(home: &Path, role: &str) -> Result<String> {
    let role = std::fs::read_to_string(home.join(format!("plugin/roles/{role}.md")))?;
    Ok(format!(
        "{role}\nWhen a sandbox restriction blocks work required by your ticket (network or writing outside the folder), request the native permission escalation with a concrete justification; do not report failure without requesting it. Acknowledge these standing instructions briefly, then wait for your first ticket. Do no work yet."
    ))
}
