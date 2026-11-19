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
    let vars: std::collections::BTreeMap<_, _> = vars
        .into_iter()
        .filter(|(k, _)| {
            k.starts_with("KITCHEN_") && !k.starts_with("KITCHEN_TEST_") || k == "PATH"
        })
        .collect();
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
pub fn report(turn: &Value) -> String {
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
    if turn["error"].is_null() {
        text.into()
    } else {
        format!("{text}\nCodex error: {}", turn["error"])
    }
}
