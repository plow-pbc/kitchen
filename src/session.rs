use crate::state::{Agent, Ticket};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}
impl Launch {
    pub fn shell(&self) -> String {
        let mut script = format!("unset {}; ", SESSION_VARS.join(" "));
        for (key, value) in &self.env {
            script.push_str(&format!(
                "export {}; ",
                crate::platform::quote(&format!("{key}={value}"))
            ));
        }
        if let Some(home) = self.env.get("KITCHEN_INSTANCE") {
            script.push_str(&format!(
                "export PATH={}:\"$PATH\"; ",
                crate::platform::quote(&Path::new(home).join("bin").to_string_lossy())
            ));
        }
        script.push_str("exec ");
        script.push_str(&crate::platform::quote(&self.program));
        for arg in &self.args {
            script.push(' ');
            script.push_str(&crate::platform::quote(arg));
        }
        script
    }
    pub fn command(&self) -> Command {
        let mut command = Command::new("bash");
        command.args(["-lc", &self.shell()]).current_dir(&self.cwd);
        command
    }
}

pub trait Host {
    fn process(&self, _handle: &str) -> Option<crate::platform::Process> {
        None
    }
    fn start(&mut self, launch: &Launch) -> Result<String>;
    fn alive(&mut self, handle: &str) -> bool;
    fn owns_hook(&self, _handle: &str, _parent: u32) -> bool {
        false
    }
    fn stop(&mut self, handle: &str) -> Result<()>;
    fn view(&self, handle: &str) -> String;
    fn attach(&self, _handle: &str) -> Result<Vec<String>> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    /// The command that shows every hosted agent at once.
    fn attach_kitchen(&self) -> Result<Vec<String>> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    fn screen(&self, _handle: &str, _full: bool) -> Result<String> {
        bail!("UNSUPPORTED: host has no screen")
    }
    fn press(&self, _handle: &str, _key: &str) -> Result<()> {
        bail!("UNSUPPORTED: host has no keyboard")
    }
    /// Pastes `text` as one bracketed paste, without pressing Enter.
    fn paste(&self, _handle: &str, _text: &str) -> Result<()> {
        bail!("UNSUPPORTED: host cannot paste")
    }
    /// Starts a new line in the pane's input without submitting it.
    fn newline(&self, _handle: &str) -> Result<()> {
        bail!("UNSUPPORTED: host has no keyboard")
    }
    /// The program status records the pane printed after byte offset `from`. A tap that can't
    /// be trusted is a `crate::tap::TapError`.
    fn status(&self, _handle: &str, _from: u64) -> Result<crate::tap::Tap> {
        bail!("UNSUPPORTED: host has no status tap")
    }
    /// The pane's cursor as (column, row), both from 0.
    fn cursor(&self, _handle: &str) -> Result<(u16, u16)> {
        bail!("UNSUPPORTED: host has no cursor")
    }
    fn close(&mut self) -> Result<()>;
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Handle {
    Starting,
    Hosted(String),
    Terminal(crate::platform::Process),
}
impl Handle {
    pub fn process(&self, host: &dyn Host) -> Option<crate::platform::Process> {
        match self {
            Self::Hosted(h) => host.process(h),
            Self::Terminal(p) => Some(p.clone()),
            Self::Starting => None,
        }
    }
    pub fn owns_hook(&self, host: &dyn Host, parent: u32) -> bool {
        match self {
            Self::Starting => false,
            Self::Hosted(h) => host.owns_hook(h, parent),
            Self::Terminal(p) => p.alive() && crate::platform::owned_hook(parent, p.pid),
        }
    }
    pub fn alive(&self, host: &mut dyn Host) -> bool {
        match self {
            Self::Starting => false,
            Self::Hosted(h) => host.alive(h),
            Self::Terminal(p) => p.alive(),
        }
    }
    pub fn stop(&self, host: &mut dyn Host) -> Result<()> {
        match self {
            Self::Starting => Ok(()),
            Self::Hosted(h) => host.stop(h),
            Self::Terminal(p) => {
                p.stop();
                Ok(())
            }
        }
    }
    pub fn view(&self, host: &dyn Host) -> String {
        match self {
            Self::Starting => "waiting for role bootstrap before attaching the UI".into(),
            Self::Hosted(h) => host.view(h),
            Self::Terminal(p) => format!("user terminal (pid {})", p.pid),
        }
    }
    pub fn screen(&self, host: &dyn Host, full: bool) -> Result<String> {
        match self {
            Self::Hosted(h) => host.screen(h, full),
            _ => bail!("UNSUPPORTED: foreground terminal has no screen capture"),
        }
    }
}

pub fn environment(home: &Path, name: &str, execution: &str) -> Result<BTreeMap<String, String>> {
    let mut vars: BTreeMap<String, String> = env::vars()
        .filter(|(k, _)| k.starts_with("KITCHEN_"))
        .collect();
    vars.insert(
        "KITCHEN_HOME".into(),
        std::fs::canonicalize(home)?
            .parent()
            .and_then(Path::parent)
            .context("invalid kitchen instance path")?
            .display()
            .to_string(),
    );
    vars.insert("KITCHEN_INSTANCE".into(), home.display().to_string());
    let project = crate::project::read(home)?;
    vars.insert("KITCHEN_NAME".into(), project.name.clone());
    let [notes, wiki] = shared_dirs(home)?;
    vars.insert("KITCHEN_WIKI".into(), wiki.display().to_string());
    vars.insert("KITCHEN_NOTES".into(), notes.display().to_string());
    vars.insert("KITCHEN_EXECUTION".into(), execution.into());
    vars.insert("KITCHEN_AGENT".into(), name.into());
    Ok(vars)
}

/// The kitchen's notes and wiki folders. They sit outside every project folder, so agents
/// must be granted them explicitly to read and write handoffs without a permission prompt.
pub fn shared_dirs(home: &Path) -> Result<[PathBuf; 2]> {
    Ok([home.join("notes"), crate::project::wiki(home)?.0])
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Claude,
    Codex,
    /// Experimental: Google's Antigravity CLI.
    Agy,
}

impl Backend {
    pub fn model(self, model: Option<&str>) -> Result<Option<String>> {
        match (self, model) {
            (Self::Codex, Some("astra")) => Ok(Some("gpt-6-astra".into())),
            (Self::Claude, Some("astra"))
            | (Self::Codex, Some("fable" | "sonnet" | "opus"))
            | (Self::Agy, Some("astra" | "fable" | "sonnet" | "opus")) => {
                bail!("model shorthand belongs to the other backend; select the matching backend")
            }
            (_, model) => Ok(model.map(String::from)),
        }
    }
    pub fn effort(self, effort: Option<&str>) -> Option<String> {
        effort.map(|e| {
            if self != Self::Codex && e == "ultra" {
                "max"
            } else {
                e
            }
            .into()
        })
    }
}

pub const SESSION_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_PARENT_SESSION_ID",
    "CLAUDE_CODE_LAUNCHED_BY_SESSION_IDS",
    "CLAUDE_CODE_SESSION_LOG",
    "CLAUDE_CODE_SESSION_NAME",
    "CLAUDE_CODE_SESSION_KIND",
    "CLAUDE_CODE_SESSION_ORIGIN",
    "CLAUDE_CODE_SESSION_CREATED_AT_MS",
    "CLAUDE_CODE_SESSION_BEGAN_AS_COPY",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "CLAUDE_CODE_RESUME_FROM_SESSION",
    "CLAUDE_CODE_REMOTE_SESSION_ID",
    "CLAUDE_CODE_REMOTE_SESSION_UUID",
    "CLAUDE_CODE_REMOTE_SESSION_ORIGIN",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_BRIDGE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "AGENT_NAME",
    "AGENT_KITCHEN",
    "STATUS_DIR",
    "CODEX_SESSION_ID",
    "CODEX_THREAD_ID",
    "CODEX_TOOL_CALL_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
];

pub fn wait_for_exit(processes: &[(String, crate::platform::Process)]) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let running: Vec<_> = processes
            .iter()
            .filter(|(_, process)| process.alive())
            .collect();
        if running.is_empty() || std::time::Instant::now() >= deadline {
            return running
                .into_iter()
                .map(|(name, process)| {
                    format!(
                        "agent {name} (pid {}) is still running after shutdown",
                        process.pid
                    )
                })
                .collect();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub enum Lifecycle<'a> {
    Started {
        session: &'a str,
        socket: Option<&'a str>,
    },
    Prompt {
        prompt: Option<&'a str>,
        tickets: Vec<&'a str>,
    },
    Finished {
        silent: bool,
        prompt: &'a str,
        text: String,
    },
    Failed {
        key: &'a str,
        prompt: Option<&'a str>,
        text: String,
        reset: Option<u64>,
    },
    Blocked {
        prompt: &'a str,
        text: String,
    },
    Progress {
        prompt: &'a str,
    },
    UiRead,
    RequestResolved(String),
    Approval {
        id: String,
        text: String,
    },
    Ended,
    Ready(bool),
    TurnStarted(String),
    TurnFinished {
        id: String,
        outcome: String,
        text: String,
        silent: bool,
    },
    RecoveryFailed {
        text: String,
        interrupted: bool,
    },
    Notice {
        key: String,
        text: String,
        outcome: &'static str,
    },
    Context(crate::context::Usage),
    /// Where the backend keeps the conversation it can resume from.
    Transcript(&'a str),
    /// A turn `prompt` started; it delivers `ticket` when that is the active ticket's marker.
    Accepted {
        prompt: String,
        ticket: Option<String>,
    },
    /// The active ticket ended without a turn report, for example because it was never accepted.
    Reported {
        ticket: String,
        text: String,
        outcome: &'static str,
    },
    /// Lifts a pause the backend raised.
    Unpaused,
    AgyCheckpoint(Box<crate::agy::Track>),
}

/// What sending a ticket did.
pub enum Delivery {
    /// Sent, with the prompt id when the backend assigns one at send time.
    Sent(Option<String>),
    /// Sent but not yet accepted: the ticket stays delivering until `Lifecycle::Accepted`.
    Pending,
    /// Nothing was sent, because the agent turned out not to be ready: the ticket stays queued.
    NotReady,
}

/// A backend's facts, and the spooled event files they came from, which the supervisor deletes
/// once the facts are saved.
pub struct Observed {
    pub events: Events<'static>,
    pub receipts: Vec<PathBuf>,
}

pub type Events<'a> = Vec<(String, Lifecycle<'a>)>;

/// One agent backend as core sees it: launch, ticket delivery and backend signals turned into
/// `Lifecycle` facts. Adapters report what happened; the supervisor decides what it means for
/// tickets, readiness and state, and only it writes state.
pub trait Adapter {
    /// Checks a new agent can start and opens its conversation. Returns the UI launch, or `None`
    /// when the conversation lives outside the UI: the supervisor then saves the agent and calls
    /// `bootstrap`, and the UI opens once that first turn finishes.
    fn hire(
        &mut self,
        home: &Path,
        state: &crate::state::State,
        agent: &mut Agent,
    ) -> Result<Option<Launch>>;
    /// Sends the role as the first turn of a conversation `hire` opened without a UI and
    /// returns that turn's prompt id.
    fn bootstrap(&mut self, _home: &Path, _agent: &Agent) -> Result<String> {
        bail!("invariant: only an agent hired without a UI is bootstrapped")
    }
    /// Reattaches a saved conversation. An error means it cannot resume and a fresh one starts.
    fn reopen(&mut self, home: &Path, state: &crate::state::State, agent: &Agent) -> Result<()>;
    /// The UI launch for an agent whose conversation already exists.
    fn launch(&mut self, home: &Path, agent: &Agent, resume: bool) -> Result<Launch>;
    /// Whether a turn keeps running in the backend after the agent's UI process exits.
    fn turns_outlive_ui(&self) -> bool;
    /// Whether a ready agent has a channel a ticket can be sent through yet.
    fn accepts_tickets(&self, agent: &Agent) -> bool;
    /// Sends a ticket. Returns the prompt id when the backend assigns one at send time.
    fn deliver(&mut self, home: &Path, agent: &Agent, ticket: &Ticket) -> Result<Option<String>>;
    /// The agent's latest context usage, for backends that report it outside their events.
    fn context(&self, _home: &Path, _agent: &Agent) -> Option<crate::context::Usage> {
        None
    }
    /// Facts the backend reported since the last call.
    fn poll(&mut self, home: &Path, state: &crate::state::State) -> Result<Events<'static>>;
    /// `poll`, for a backend that also reads its agents' panes or its own spooled hooks.
    fn observe(
        &mut self,
        home: &Path,
        _host: &dyn Host,
        state: &crate::state::State,
    ) -> Result<Observed> {
        Ok(Observed {
            events: self.poll(home, state)?,
            receipts: Vec::new(),
        })
    }
    /// `deliver`, for a backend that sends through the agent's pane.
    fn submit(
        &mut self,
        home: &Path,
        _host: &dyn Host,
        agent: &Agent,
        ticket: &Ticket,
    ) -> Result<Delivery> {
        self.deliver(home, agent, ticket).map(Delivery::Sent)
    }
    /// Warnings from the last `hire`, for its output.
    fn warnings(&mut self) -> Vec<String> {
        Vec::new()
    }
}
