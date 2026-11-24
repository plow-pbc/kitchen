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

/// Why a paste did not certainly go through.
#[derive(Debug)]
pub enum NotPasted {
    /// Refused before anything was sent: the input is as it was.
    Refused,
    /// Sent, and it failed after: the text may be in the input.
    Unknown(anyhow::Error),
}
impl From<anyhow::Error> for NotPasted {
    /// A failed check is a refusal; only a send that failed is unknown, and says so.
    fn from(_: anyhow::Error) -> NotPasted {
        NotPasted::Refused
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
    /// The command that shows the agent through a viewer of its own named `viewer`, so every
    /// other viewer keeps the agent it shows and its size. The viewer ends when it detaches.
    fn jump(&self, _handle: &str, _viewer: &str) -> Result<Vec<String>> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    /// Whether viewer `viewer` is attached and showing the agent.
    fn viewing(&self, _handle: &str, _viewer: &str) -> Result<bool> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    /// Shows `text` briefly in viewer `viewer`.
    fn tell(&self, _viewer: &str, _text: &str) -> Result<()> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    /// Ends viewer `viewer` if it is still there.
    fn end_view(&self, _viewer: &str) -> Result<()> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    /// Ends every viewer named `board-…` that nobody is attached to, such as one a board left
    /// behind when it crashed or its setup stopped halfway. Returns how many it ended.
    fn sweep_views(&self) -> Result<usize> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    /// Puts `text` in the agent's input as one bracketed paste, refusing when the agent did not
    /// ask for bracketed paste or the text holds control characters. Never presses Enter.
    fn paste(&self, _handle: &str, _text: &str) -> Result<(), NotPasted> {
        Err(NotPasted::Refused)
    }
    fn screen(&self, _handle: &str, _full: bool) -> Result<String> {
        bail!("UNSUPPORTED: host has no screen")
    }
    fn press(&self, _handle: &str, _key: &str) -> Result<()> {
        bail!("UNSUPPORTED: host has no keyboard")
    }
    fn type_text(&self, _handle: &str, _text: &str) -> Result<()> {
        bail!("UNSUPPORTED: host has no keyboard")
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
    Agy,
}

impl Backend {
    pub fn model(self, model: Option<&str>) -> Result<Option<String>> {
        match (self, model) {
            (Self::Codex, Some("astra")) => Ok(Some("gpt-6-astra".into())),
            (Self::Claude, Some("astra")) | (Self::Codex, Some("fable" | "sonnet" | "opus")) => {
                bail!("model shorthand belongs to the other backend; select the matching backend")
            }
            (_, model) => Ok(model.map(String::from)),
        }
    }
    pub fn effort(self, effort: Option<&str>) -> Option<String> {
        effort.map(|e| {
            if self == Self::Claude && e == "ultra" {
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
    },
    Blocked {
        prompt: &'a str,
        text: String,
    },
    UiRead,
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
    /// How many of the conversation's finished turns have been reported, saved with those reports.
    Checkpoint(u64),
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
    /// Whether `screen` shows the agent's own input, empty, with no menu or dialog open: the
    /// only screen where pasted text is sure to land as typed input. False when unsure.
    fn input_is_empty(&self, _screen: &str) -> bool {
        false
    }
}
