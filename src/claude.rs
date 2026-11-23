use crate::session::{Adapter, Events, Lifecycle};
use crate::state::{Agent, State, Ticket};
use crate::{platform, session::Launch, settings::Permissions};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env, fs,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
};

pub struct Event<'a> {
    pub execution: &'a str,
    pub session: &'a str,
    pub prompt: Option<&'a str>,
    pub owned: bool,
    pub socket: Option<&'a str>,
    pub transcript: Option<&'a str>,
    pub kind: Lifecycle<'a>,
}
pub fn decode<'a>(event: &'a Value, key: &'a str) -> Option<Event<'a>> {
    let p = &event["payload"];
    let prompt = p["prompt_id"].as_str();
    let session = p["session_id"].as_str()?;
    let socket = event["socket"].as_str();
    let kind = match p["hook_event_name"].as_str()? {
        "SessionStart" => Lifecycle::Started { session, socket },
        "UserPromptSubmit" => Lifecycle::Prompt {
            prompt,
            tickets: p["prompt"]
                .as_str()
                .unwrap_or("")
                .lines()
                .filter_map(|line| line.strip_prefix("Kitchen ticket "))
                .collect(),
        },
        "Stop" => {
            let mut text = p["last_assistant_message"]
                .as_str()
                .unwrap_or("turn finished without a report")
                .to_owned();
            let silent = text == "SILENT";
            if let Some(tasks) = p["background_tasks"].as_array().filter(|t| !t.is_empty()) {
                text.push_str(&format!("\n\nBackground work remains: {}. The turn has finished; these tasks are not awaited.", serde_json::to_string(tasks).unwrap()));
            }
            Lifecycle::Finished {
                silent,
                prompt: prompt?,
                text,
            }
        }
        "StopFailure" => Lifecycle::Failed {
            key,
            prompt,
            text: format!(
                "{}: {}",
                p["error"].as_str().unwrap_or("turn failed"),
                p["error_details"]
                    .as_str()
                    .or(p["last_assistant_message"].as_str())
                    .unwrap_or("no details supplied")
            ),
            reset: crate::pause::reset(
                p,
                event["recorded_at"]
                    .as_u64()
                    .unwrap_or_else(crate::pause::now),
            ),
        },
        "PermissionRequest" | "Notification"
            if p["hook_event_name"] == "PermissionRequest"
                || p["notification_type"] == "permission_prompt" =>
        {
            Lifecycle::Blocked {
                prompt: prompt?,
                text: format!(
                    "Claude blocked, needs approval: {}",
                    p["message"].as_str().unwrap_or("PermissionRequest")
                ),
            }
        }
        "Notification" | "PostToolUse" => Lifecycle::Progress { prompt: prompt? },
        "SessionEnd" => Lifecycle::Ended,
        _ => return None,
    };
    Some(Event {
        prompt,
        execution: event["execution"].as_str()?,
        session,
        owned: event["owned"].as_bool().unwrap_or(false),
        socket,
        transcript: p["transcript_path"].as_str(),
        kind,
    })
}

/// Turns one spooled hook into facts about the agent whose execution sent it. Hooks from a
/// replaced execution, a nested session or another inbox are dropped.
pub fn signals<'a>(state: &State, event: &'a Value, key: &'a str) -> Events<'a> {
    let Some(e) = decode(event, key) else {
        return vec![];
    };
    let Some(a) = state.agents.values().find(|a| a.execution == e.execution) else {
        return vec![];
    };
    let started = matches!(e.kind, Lifecycle::Started { .. });
    let same_socket = a.socket.as_ref().is_some_and(|s| e.socket == s.to_str());
    let current = a.session.as_deref().unwrap_or(e.execution);
    if (started && !e.owned && !same_socket && e.session != current)
        || (!started && e.session != current)
        || (!started && a.socket.is_some() && !same_socket)
    {
        return vec![];
    }
    let mut facts = Vec::new();
    if let Some(path) = e.transcript {
        facts.push((a.name.clone(), Lifecycle::Transcript(path)));
    }
    // Any other hook for the current prompt shows the agent moved past a permission prompt.
    if let Some(prompt) = e.prompt
        && !matches!(
            e.kind,
            Lifecycle::Blocked { .. } | Lifecycle::Progress { .. }
        )
    {
        facts.push((a.name.clone(), Lifecycle::Progress { prompt }));
    }
    facts.push((a.name.clone(), e.kind));
    facts
}

/// How far back a newly watched transcript is read, so an interrupt written while the
/// supervisor was down is still found. A supervisor restart or a new transcript path starts a
/// fresh lookback, so an older marker is missed. A file truncated and regrown past the saved
/// offset between two polls keeps its inode and length growth, so that rewrite goes unseen.
const LOOKBACK: u64 = 1 << 20;
/// The most bytes read from one transcript in one poll; later polls read the rest.
const CHUNK: u64 = 1 << 20;
/// The most transcript bytes read across every cook in one poll.
const BUDGET: u64 = 4 << 20;

pub struct Claude {
    /// Only transcripts under this folder are read: the path comes from hook input.
    projects: PathBuf,
    transcripts: HashMap<String, Tail>,
    /// Where the next poll starts among the cooks, so the byte budget is shared fairly.
    next: usize,
}
impl Default for Claude {
    fn default() -> Self {
        let config = env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".claude")
            });
        Self::reading(config.join("projects"))
    }
}
impl Claude {
    pub fn reading(projects: PathBuf) -> Self {
        Self {
            projects,
            transcripts: HashMap::new(),
            next: 0,
        }
    }
}
/// The read position in one agent's transcript.
struct Tail {
    /// The path as the agent's hook gave it.
    source: PathBuf,
    /// That path with its folders resolved, checked to be inside the projects folder.
    path: PathBuf,
    inode: u64,
    offset: u64,
    /// The file size at the last read, so an unchanged file costs one stat.
    seen: u64,
}
impl Tail {
    fn open(projects: &Path, source: &Path) -> Option<Self> {
        let root = fs::canonicalize(projects).ok()?;
        let path = fs::canonicalize(source.parent()?)
            .ok()?
            .join(source.file_name()?);
        if !path.starts_with(&root) {
            return None;
        }
        let meta = fs::symlink_metadata(&path).ok()?;
        meta.file_type().is_file().then(|| Self {
            source: source.into(),
            path,
            inode: meta.ino(),
            offset: meta.len().saturating_sub(LOOKBACK),
            seen: u64::MAX,
        })
    }
    /// Prompts newly marked as interrupted, reading at most `budget` bytes of complete lines
    /// appended since the last read. A replaced or truncated file is read again from its
    /// start; a missing, special or symlinked one yields nothing.
    fn interrupts(&mut self, budget: &mut u64) -> Vec<String> {
        if *budget == 0 {
            return vec![];
        }
        let Ok(meta) = fs::symlink_metadata(&self.path) else {
            return vec![];
        };
        if meta.ino() == self.inode && meta.len() == self.seen {
            return vec![];
        }
        // O_NONBLOCK keeps a FIFO from stalling the event loop if one replaced the file.
        let Ok(mut file) = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
        else {
            return vec![];
        };
        let Ok(meta) = file.metadata() else {
            return vec![];
        };
        if !meta.file_type().is_file() {
            return vec![];
        }
        if meta.ino() != self.inode || meta.len() < self.offset {
            self.inode = meta.ino();
            self.offset = 0;
        }
        if meta.len() == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return vec![];
        }
        let mut bytes = Vec::new();
        if file
            .take(CHUNK.min(*budget))
            .read_to_end(&mut bytes)
            .is_err()
        {
            return vec![];
        }
        *budget -= bytes.len() as u64;
        // A read that stopped short of the end looks again next poll even if the file is unchanged.
        self.seen = if self.offset + bytes.len() as u64 >= meta.len() {
            meta.len()
        } else {
            u64::MAX
        };
        let complete = match bytes.iter().rposition(|b| *b == b'\n') {
            Some(end) => end + 1,
            // A line longer than a whole chunk can't be a marker; step past it.
            None if bytes.len() as u64 == CHUNK => {
                self.offset += CHUNK;
                return vec![];
            }
            // The line is still being written, or the budget ran out mid-line.
            None => return vec![],
        };
        self.offset += complete as u64;
        bytes[..complete]
            .split(|b| *b == b'\n')
            .filter_map(interrupted)
            .collect()
    }
}
/// The prompt a transcript line records as interrupted by the user, if it is such a line.
/// A line naming the interrupted message counts. Claude Code writes some markers, such as the
/// one for an interrupted tool call, without that id, so a user line whose whole text is a
/// marker counts too. Nothing else tells those apart from a prompt: a person who types exactly
/// a marker into a cook ends its ticket as interrupted, a risk accepted to release real ones.
fn interrupted(line: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(line).ok()?;
    if v["type"] != "user" {
        return None;
    }
    let named = v["interruptedMessageId"]
        .as_str()
        .is_some_and(|id| !id.is_empty());
    let content = &v["message"]["content"];
    let text = content
        .as_str()
        .or_else(|| match content.as_array()?.as_slice() {
            [block] if block["type"] == "text" => block["text"].as_str(),
            _ => None,
        });
    let marker = matches!(
        text,
        Some("[Request interrupted by user]" | "[Request interrupted by user for tool use]")
    );
    (named || marker).then(|| v["promptId"].as_str().map(String::from))?
}

impl Adapter for Claude {
    fn hire(&mut self, home: &Path, _: &State, agent: &mut Agent) -> Result<Option<Launch>> {
        self.launch(home, agent, false).map(Some)
    }
    fn reopen(&mut self, _: &Path, _: &State, agent: &Agent) -> Result<()> {
        if !can_resume(agent) {
            bail!("saved transcript file is missing");
        }
        Ok(())
    }
    fn launch(&mut self, home: &Path, agent: &Agent, resume: bool) -> Result<Launch> {
        check_login()?;
        launch(home, agent, agent.session.as_deref().filter(|_| resume))
    }
    fn turns_outlive_ui(&self) -> bool {
        false
    }
    fn accepts_tickets(&self, agent: &Agent) -> bool {
        agent.socket.is_some()
    }
    fn deliver(&mut self, _: &Path, agent: &Agent, t: &Ticket) -> Result<Option<String>> {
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
                "\nReply when ready: kitchen ticket sous --kitchen-id {} --reply-to {} \"your answer\"",
                platform::quote(p),
                t.id
            ),
            _ => String::new(),
        };
        // A ticket to the sous with no sending kitchen came from a shell or a script.
        let outside = agent.name == "sous" && t.origin.is_none();
        let reply = if outside {
            "\nFrom outside any kitchen (a shell or script). There is no reply route; report the result to the head chef.".into()
        } else {
            reply
        };
        let sender = match sender {
            Some(p) => format!("{}/sous", p.name),
            None if outside => "outside".into(),
            None => "sous".into(),
        };
        let body = format!(
            "Kitchen ticket {}{reply}\n{}",
            crate::state::short(&t.id),
            t.text
        );
        let socket = agent
            .socket
            .as_ref()
            .context("invariant: delivery waits for the agent's inbox")?;
        platform::send(socket, &frame(&sender, &body))?;
        Ok(None)
    }
    fn context(&self, home: &Path, agent: &Agent) -> Option<crate::context::Usage> {
        crate::context::read(home, &agent.execution)
    }
    fn poll(&mut self, _: &Path, state: &State) -> Result<Events<'static>> {
        self.transcripts.retain(|name, tail| {
            state
                .agents
                .get(name)
                .is_some_and(|a| a.transcript.as_deref() == Some(tail.source.as_path()))
        });
        let mut budget = BUDGET;
        let mut facts = vec![];
        let count = state.agents.len().max(1);
        let start = self.next % count;
        self.next = start + 1;
        for a in state.agents.values().cycle().skip(start).take(count) {
            let (crate::session::Backend::Claude, Some(path)) = (a.backend, &a.transcript) else {
                continue;
            };
            let open = [a.prompt.as_deref(), a.ticket_prompt.as_deref()];
            if open.iter().all(Option::is_none) {
                continue;
            }
            if !self.transcripts.contains_key(&a.name) {
                let Some(tail) = Tail::open(&self.projects, path) else {
                    continue;
                };
                self.transcripts.insert(a.name.clone(), tail);
            }
            let tail = self.transcripts.get_mut(&a.name).unwrap();
            // Any read counts, including a backlog the tail had not reached yet.
            let offset = tail.offset;
            let marked = tail.interrupts(&mut budget);
            if tail.offset != offset {
                facts.push((a.name.clone(), Lifecycle::Wrote));
            }
            for prompt in marked {
                if open.contains(&Some(prompt.as_str())) {
                    facts.push((a.name.clone(), Lifecycle::Interrupted { prompt }));
                }
            }
        }
        Ok(facts)
    }
}

pub fn install(home: &Path, binary: &Path) -> Result<()> {
    let root = home.join("plugin");
    for (path, content) in [
        (
            ".claude-plugin/plugin.json",
            include_str!("../plugin/.claude-plugin/plugin.json"),
        ),
        (
            "hooks/hooks.json",
            include_str!("../plugin/hooks/hooks.json"),
        ),
        ("roles/cook.md", include_str!("../plugin/roles/cook.md")),
        (
            "skills/using-kitchen/SKILL.md",
            include_str!("../plugin/skills/using-kitchen/SKILL.md"),
        ),
    ] {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap())?;
        fs::write(p, content)?;
    }
    fs::write(
        root.join("roles/sous.md"),
        format!(
            "{}\n\n{}",
            include_str!("../plugin/roles/sous.md"),
            role_lines()?
        ),
    )?;
    for role in roles()? {
        fs::write(
            root.join(format!("roles/{}.md", role.name)),
            format!("{}\n{}", include_str!("../plugin/roles/cook.md"), role.body),
        )?;
    }
    fs::write(
        root.join("ai-catalog.json"),
        serde_json::to_vec_pretty(&catalog()?)?,
    )?;
    if root.join("roles/review.md").exists() {
        fs::remove_file(root.join("roles/review.md"))?;
    }
    fs::create_dir_all(home.join("bin"))?;
    platform::link(binary, &home.join("bin/kitchen"))?;
    platform::link(binary, &root.join("kitchen"))?;
    Ok(())
}
/// Links each skill in the operator's reviewed company wiki (`COMPANY_RUNBOOK_REVIEWED` in
/// `~/.config/kitchen/operator.env`) into the kitchen's plugin, so every Claude it launches lists
/// them. Only a reviewed copy is linked: a live wiki agents write would load unreviewed text into
/// every agent. A name already taken stays as it is; a link whose skill is gone is dropped.
fn link_company_skills(home: &Path, user: &Path) -> Result<()> {
    let plugin = home.join("plugin/skills");
    fs::create_dir_all(&plugin)?;
    for entry in fs::read_dir(&plugin)? {
        let path = entry?.path();
        if path.is_symlink() && !path.exists() {
            fs::remove_file(path)?;
        }
    }
    let settings =
        fs::read_to_string(user.join(".config/kitchen/operator.env")).unwrap_or_default();
    let Some(value) = settings
        .lines()
        .find_map(|l| l.strip_prefix("COMPANY_RUNBOOK_REVIEWED="))
    else {
        return Ok(());
    };
    let value = value.trim().trim_matches(['"', '\'']);
    let wiki = match value.strip_prefix("~/") {
        Some(rest) => user.join(rest),
        None => PathBuf::from(value),
    };
    let Ok(dir) = fs::canonicalize(wiki.join("skills")) else {
        return Ok(());
    };
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        // A SKILL.md reached through a symlink out of the wiki is not that wiki's to offer.
        let inside =
            fs::canonicalize(entry.path().join("SKILL.md")).is_ok_and(|p| p.starts_with(&dir));
        let link = plugin.join(entry.file_name());
        if inside && fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(entry.path(), link)?;
        }
    }
    Ok(())
}
pub fn check_login() -> Result<()> {
    #[cfg(feature = "test-host")]
    if env::var_os("KITCHEN_TEST_AGENT").is_some() {
        return Ok(());
    }
    let out = Command::new("claude")
        .args(["auth", "status"])
        .output()
        .with_context(|| {
            let path = env::var("PATH").unwrap_or_default();
            format!("Claude Code not found in PATH {path}; install it or add its directory to PATH")
        })?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .context("cannot read Claude login status; check claude auth status")?;
    if !out.status.success() || v["loggedIn"] != true {
        bail!("Claude is not logged in; sign in before opening a kitchen");
    }
    Ok(())
}
pub fn launch(home: &Path, agent: &crate::state::Agent, resume: Option<&str>) -> Result<Launch> {
    let name = agent.name.as_str();
    let role = agent.role.as_str();
    let execution = agent.execution.as_str();
    let project = crate::project::read(home)?;
    let dir = home.join("agents").join(execution);
    fs::create_dir_all(&dir)?;
    let env_home = env::var_os("HOME").map(PathBuf::from);
    if let Some(user) = &env_home {
        link_company_skills(home, user)?;
    }
    // Notes and the wiki sit outside the project folder. Permission rules let the agent read and
    // write them without a prompt; --add-dir would instead stop the launch at Claude's question
    // about trusting a folder it has not worked in.
    let mut allow = allow_rules(&crate::session::shared_dirs(home)?)?;
    allow.extend(read_rules(
        home,
        &agent.cwd,
        platform::account_home().as_deref(),
        env_home.as_deref(),
    )?);
    let mut settings = json!({"crossSessionInbound":"accept", "permissions":{"allow":allow}, "statusLine":{"type":"command","command":format!("{} statusline",platform::quote(&home.join("bin/kitchen").to_string_lossy()))}});
    // A project's MCP servers act as the sous (its accounts and credentials); cooks keep every
    // other MCP source. --strict-mcp-config would drop those too.
    if name != "sous" {
        settings["disabledMcpjsonServers"] = json!(project_mcp_servers(&agent.cwd)?);
    }
    let permissions: &[&str] = match agent.permissions {
        Permissions::Auto => &["--permission-mode", "auto"],
        Permissions::Yolo => {
            // Bypass mode otherwise asks for confirmation on a screen no ticket can answer.
            settings["skipDangerousModePermissionPrompt"] = json!(true);
            &["--dangerously-skip-permissions"]
        }
    };
    fs::write(
        dir.join("settings.json"),
        serde_json::to_vec_pretty(&settings)?,
    )?;
    let mut vars = crate::session::environment(home, name, execution)?;
    if let Some(command) = crate::statusline::user_command() {
        vars.insert("KITCHEN_USER_STATUSLINE".into(), command);
    } else {
        vars.remove("KITCHEN_USER_STATUSLINE");
    }
    vars.insert("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "1".into());
    vars.insert(
        "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION".into(),
        "false".into(),
    );
    let program = String::from("claude");
    #[cfg(feature = "test-host")]
    let program = env::var("KITCHEN_TEST_AGENT").unwrap_or(program);
    let mut launch = Launch {
        program,
        cwd: agent.cwd.clone(),
        env: vars,
        args: vec![
            "--disallowedTools".into(),
            "AskUserQuestion".into(),
            if resume.is_some() {
                "--resume"
            } else {
                "--session-id"
            }
            .into(),
            resume.unwrap_or(execution).into(),
            format!("--remote-control={}/{name}", project.name),
            "--name".into(),
            name.into(),
            "--settings".into(),
            dir.join("settings.json").display().to_string(),
            "--plugin-dir".into(),
            home.join("plugin").display().to_string(),
            "--append-system-prompt-file".into(),
            home.join(format!("plugin/roles/{role}.md"))
                .display()
                .to_string(),
        ],
    };
    launch
        .args
        .extend(permissions.iter().map(|arg| arg.to_string()));
    for (flag, value) in [("--model", &agent.model), ("--effort", &agent.effort)] {
        if let Some(value) = value {
            launch.args.extend([flag.into(), value.clone()]);
        }
    }
    Ok(launch)
}

const MCP_CONFIG_LIMIT: u64 = 1024 * 1024;

/// Names of the servers in every `.mcp.json` Claude loads for `cwd`: the folder's own and each
/// one above it. Settings name these servers exactly, with no pattern that would cover them all.
/// A file that cannot be read or parsed with certainty is an error, so a cook never starts with
/// servers it was meant to skip.
fn project_mcp_servers(cwd: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for dir in cwd.ancestors() {
        let path = dir.join(".mcp.json");
        if fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        let servers = mcp_config_servers(&path).map_err(|reason| {
            anyhow::anyhow!(
                "Can't start the cook: {} {reason}. Kitchen reads every .mcp.json from the cook's folder upward to keep the project's MCP servers away from cooks. Fix or remove that file, then try again.",
                path.display()
            )
        })?;
        names.extend(servers);
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// The server names in one `.mcp.json`, or why the file can't be trusted to list them.
fn mcp_config_servers(path: &Path) -> std::result::Result<Vec<String>, String> {
    let bytes = read_mcp_config(path)?;
    let config: Value = std::str::from_utf8(&bytes)
        .map_err(|e| e.to_string())
        .and_then(|text| {
            let json = text.strip_prefix('\u{feff}').unwrap_or(text);
            serde_json::from_str(json).map_err(|e| e.to_string())
        })
        .map_err(|e| format!("isn't valid JSON ({e})"))?;
    match &config["mcpServers"] {
        Value::Null => Ok(vec![]),
        Value::Object(servers) => Ok(servers.keys().cloned().collect()),
        _ => Err("has an mcpServers entry that isn't a list of named servers".into()),
    }
}

/// Reads a regular file (through symlinks) of bounded size. A FIFO or device is refused before
/// it is opened, and opening without blocking covers one swapped in after that check.
fn read_mcp_config(path: &Path) -> std::result::Result<Vec<u8>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let unreadable = |e: std::io::Error| format!("can't be read ({e})");
    let not_file = || "isn't a regular file".to_string();
    if !fs::metadata(path).map_err(unreadable)?.is_file() {
        return Err(not_file());
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(unreadable)?;
    let meta = file.metadata().map_err(unreadable)?;
    if !meta.is_file() {
        return Err(not_file());
    }
    let mut bytes = Vec::new();
    file.take(MCP_CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if meta.len() > MCP_CONFIG_LIMIT || bytes.len() as u64 > MCP_CONFIG_LIMIT {
        return Err("is larger than 1 MiB".into());
    }
    Ok(bytes)
}

/// Read and Edit allow rules for whole folders. Rule paths are gitignore-style patterns, so a
/// pattern character in a folder's path could match its siblings too; such a path is refused.
fn allow_rules(dirs: &[PathBuf]) -> Result<Vec<String>> {
    let mut rules = Vec::new();
    for dir in dirs {
        let path = dir.display().to_string();
        if !pattern_free(&path) {
            bail!(
                "kitchen folder path contains * ? [ ] or \\, which Claude permission rules treat as a pattern: {path}; set KITCHEN_HOME to a folder without them"
            );
        }
        rules.extend(["Read", "Edit"].map(|tool| format!("{tool}(/{path}/**)")));
    }
    Ok(rules)
}

fn pattern_free(path: &str) -> bool {
    !path.contains(['*', '?', '[', ']', '\\'])
}

/// Read-only rules for folders kitchen points an agent at beyond its own notes and wiki: every
/// kitchen's notes (cross-kitchen tickets cite them; the wildcard covers kitchens added later) and
/// every work tree of the agent's repository (a cook may sit in one worktree while its ticket
/// names files in another). A work tree whose path has pattern characters is left out rather than
/// matching its neighbours, and so is one that would open a home folder (see [`protected`]).
fn read_rules(
    home: &Path,
    cwd: &Path,
    account_home: Option<&Path>,
    env_home: Option<&Path>,
) -> Result<Vec<String>> {
    let root = home
        .parent()
        .and_then(Path::parent)
        .context("invalid kitchen home")?;
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let kitchens = root.join("kitchens").display().to_string();
    if !pattern_free(&kitchens) {
        bail!(
            "kitchen folder path contains * ? [ ] or \\, which Claude permission rules treat as a pattern: {kitchens}; set KITCHEN_HOME to a folder without them"
        );
    }
    let mut rules = vec![format!("Read(/{kitchens}/*/notes/**)")];
    let Some(protected) = protected(account_home, env_home, &root) else {
        return Ok(rules);
    };
    for tree in crate::project::worktrees(cwd) {
        let path = tree.display().to_string();
        if pattern_free(&path) && grantable(&tree, &protected) {
            rules.push(format!("Read(/{path}/**)"));
        }
    }
    Ok(rules)
}

/// The real paths no work tree rule may cover: the account's home folder from the user database,
/// `$HOME` when set, and the kitchen root, which holds every kitchen's state wherever it lies. None
/// when the account home is unknown or a home cannot be resolved, so the caller grants no work
/// trees rather than guess.
fn protected(
    account_home: Option<&Path>,
    env_home: Option<&Path>,
    root: &Path,
) -> Option<Vec<PathBuf>> {
    let mut homes = vec![fs::canonicalize(account_home?).ok()?];
    if let Some(home) = env_home {
        homes.push(fs::canonicalize(home).ok()?);
    }
    homes.push(root.to_owned());
    Some(homes)
}

/// Whether a work tree (a real path) may get a read rule. A filesystem root, or a tree that is or
/// contains a protected folder (a dotfiles repo checked out at `~`), would open `~/.ssh` and
/// every other credential to reads without a prompt.
fn grantable(tree: &Path, protected: &[PathBuf]) -> bool {
    tree.parent().is_some() && !protected.iter().any(|p| p.starts_with(tree))
}

// Display the sender without an automatic SendMessage reply route.
pub fn frame(name: &str, body: &str) -> Value {
    let name = name.replace(['"', '<', '>'], "");
    let body = body
        .replace("<cross-session-message", "<\\cross-session-message")
        .replace("</cross-session-message", "<\\/cross-session-message");
    let content = format!(
        "<cross-session-message from-name=\"{name}\" from-mode=\"prompting\">\n{body}\n</cross-session-message>"
    );
    json!({"msgV":1,"msg_id":uuid::Uuid::new_v4().to_string(),"type":"user","message":{"role":"user","content":content},"priority":"later"})
}

pub fn hook() -> Result<()> {
    if !env::args().any(|a| a == "--marker") {
        return Ok(());
    }
    let execution = env::var("KITCHEN_EXECUTION")?;
    let home = PathBuf::from(env::var("KITCHEN_INSTANCE")?);
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    let payload: Value = serde_json::from_str(&text)?;
    // The launching process may still be saving its handle when SessionStart fires.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let state: Option<crate::state::State> = match fs::read(home.join("state.json")) {
            Ok(bytes) => {
                // A newer kitchen owns this state, and corrupt state names no agent: neither
                // records the event.
                let Some(state) = serde_json::from_slice(&bytes)
                    .ok()
                    .and_then(|state| crate::protocol::read(state, "state file").ok())
                else {
                    return Ok(());
                };
                Some(state)
            }
            Err(_) => None,
        };
        if payload["hook_event_name"] == "PostToolUse"
            && !state.as_ref().is_some_and(|s| {
                s.agents
                    .values()
                    .any(|a| a.execution == execution && a.blocked.is_some())
            })
        {
            return Ok(());
        }
        if let Some(agent) = state
            .as_ref()
            .and_then(|s| s.agents.values().find(|a| a.execution == execution))
        {
            if !agent
                .handle
                .owns_hook(&*crate::supervisor::host(&home)?, platform::parent_pid())
            {
                return Ok(());
            }
            break;
        }
        if std::time::Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if payload["hook_event_name"] == "SessionStart"
        && let Ok(path) = env::var("CLAUDE_ENV_FILE")
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)?;
        writeln!(f, "export PATH={}", platform::quote(&env::var("PATH")?))?;
    }
    let event = json!({"owned":true,"recorded_at":crate::pause::now(),"execution":execution,"payload":payload,"socket":env::var("CLAUDE_CODE_MESSAGING_SOCKET").ok()});
    let path = home.join("events").join(format!(
        "{:020}-{}.json",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos(),
        uuid::Uuid::new_v4()
    ));
    platform::atomic(&path, &serde_json::to_vec(&event)?)?;
    let _ = platform::request(&home, &crate::protocol::Request::Wake);
    Ok(())
}

const ROLE_SOURCES: &[&str] = &[
    include_str!("../plugin/roles/eng.md"),
    include_str!("../plugin/roles/reviewer.md"),
    include_str!("../plugin/roles/qa.md"),
    include_str!("../plugin/roles/_default.md"),
];

#[derive(Deserialize)]
struct RoleMetadata {
    name: String,
    description: String,
    #[serde(default)]
    tags: Vec<String>,
}

struct Role<'a> {
    name: String,
    description: String,
    tags: Vec<String>,
    body: &'a str,
}

fn roles() -> Result<Vec<Role<'static>>> {
    ROLE_SOURCES
        .iter()
        .map(|source| {
            let source = source
                .strip_prefix("+++\n")
                .context("role is missing frontmatter")?;
            let (frontmatter, body) = source
                .split_once("\n+++\n")
                .context("role frontmatter is not closed")?;
            let metadata: RoleMetadata = toml::from_str(frontmatter)?;
            Ok(Role {
                name: metadata.name,
                description: metadata.description,
                tags: metadata.tags,
                body,
            })
        })
        .collect()
}

pub fn role_names() -> Result<Vec<String>> {
    Ok(roles()?.into_iter().map(|role| role.name).collect())
}

pub fn has_role(name: &str) -> Result<bool> {
    Ok(roles()?.iter().any(|role| role.name == name))
}

fn role_lines() -> Result<String> {
    Ok(format!(
        "## Available cook roles\n\n{}",
        roles()?
            .into_iter()
            .map(|role| format!("- `{}`: {}", role.name, role.description))
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

pub fn catalog() -> Result<Value> {
    let entries = roles()?
        .into_iter()
        .map(|role| {
            json!({
                "identifier": format!("urn:air:plow.co:kitchen.{}:role", role.name),
                "displayName": role.name,
                "type": "text/markdown",
                "data": role.body,
                "description": role.description,
                "tags": role.tags,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"specVersion":"0.9","entries":entries}))
}

pub fn can_resume(agent: &crate::state::Agent) -> bool {
    agent.session.is_some() && agent.transcript.as_ref().is_some_and(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    const INTERRUPTED: &str = include_str!("../tests/transcripts/claude-interrupted.jsonl");
    const INTERRUPTED_PROMPT: &str = "47568338-8645-4a16-846e-29608d9c2b1a";
    const TOOL_USE: &str = include_str!("../tests/transcripts/claude-interrupted-tool-use.jsonl");

    #[test]
    fn a_whole_line_interrupt_marker_names_its_prompt() {
        let line = |v: Value| v.to_string().into_bytes();
        assert_eq!(
            interrupted(INTERRUPTED.trim_end().as_bytes()).as_deref(),
            Some(INTERRUPTED_PROMPT)
        );
        // Interrupting a tool call writes the marker without an id.
        assert_eq!(
            interrupted(TOOL_USE.trim_end().as_bytes()).as_deref(),
            Some("9d3f2c1e-5b7a-4e8d-a1c2-3f4e5d6c7b8a")
        );
        let plain = json!({"type":"user","promptId":"p3","message":{"content":"[Request interrupted by user]"}});
        assert_eq!(interrupted(&line(plain)).as_deref(), Some("p3"));
        for v in [
            json!({"type":"user","promptId":"p3","message":{"content":"[Request interrupted by user] is what the pane said; carry on"}}),
            json!({"type":"user","promptId":"p3","message":{"content":" [Request interrupted by user]"}}),
            json!({"type":"user","promptId":"p3","message":{"content":[{"type":"text","text":"Kitchen ticket t1"},{"type":"text","text":"[Request interrupted by user]"}]}}),
            json!({"type":"user","promptId":"p3","interruptedMessageId":false,"message":{"content":"hello"}}),
            json!({"type":"user","promptId":"p3","interruptedMessageId":"","message":{"content":"hello"}}),
            json!({"type":"assistant","promptId":"p4","interruptedMessageId":"msg_1","message":{"content":"[Request interrupted by user]"}}),
        ] {
            assert_eq!(interrupted(&line(v.clone())), None, "{v}");
        }
        assert_eq!(interrupted(b"{\"type\":\"user\",\"promptId\":"), None);
    }

    fn projects() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        (dir, path)
    }

    #[test]
    fn a_transcript_tail_reads_only_complete_new_lines() {
        let (dir, path) = projects();
        let marker = |prompt: &str| {
            format!(
                "{}\n",
                INTERRUPTED.trim_end().replace(INTERRUPTED_PROMPT, prompt)
            )
        };
        assert!(Tail::open(dir.path(), &path).is_none());
        fs::write(
            &path,
            format!("{}\n{}", "x".repeat(LOOKBACK as usize + 10), marker("old")),
        )
        .unwrap();
        let mut tail = Tail::open(dir.path(), &path).unwrap();
        let mut budget = BUDGET;
        // The lookback starts inside the long first line, which is skipped as unparsable.
        assert_eq!(tail.interrupts(&mut budget), ["old"]);
        assert!(tail.interrupts(&mut budget).is_empty());
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        let next = marker("p1");
        std::io::Write::write_all(&mut file, &next.as_bytes()[..20]).unwrap();
        assert!(tail.interrupts(&mut budget).is_empty());
        let unchanged = budget;
        assert!(tail.interrupts(&mut budget).is_empty());
        assert_eq!(
            budget, unchanged,
            "an unchanged partial line is not read again"
        );
        std::io::Write::write_all(&mut file, &next.as_bytes()[20..]).unwrap();
        std::io::Write::write_all(&mut file, next.as_bytes()).unwrap();
        assert_eq!(tail.interrupts(&mut budget), ["p1", "p1"]);
        fs::write(&path, marker("short")).unwrap();
        assert_eq!(
            tail.interrupts(&mut budget),
            ["short"],
            "a truncated file is read from its start"
        );
        let replaced = dir.path().join("new.jsonl");
        fs::write(&replaced, marker("fresh")).unwrap();
        fs::rename(&replaced, &path).unwrap();
        assert_eq!(
            tail.interrupts(&mut budget),
            ["fresh"],
            "a replaced file is read from its start"
        );
        let mut none = 0;
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, marker("budget").as_bytes()).unwrap();
        assert!(
            tail.interrupts(&mut none).is_empty(),
            "nothing is read without budget"
        );
        assert_eq!(tail.interrupts(&mut budget), ["budget"]);
        fs::remove_file(&path).unwrap();
        assert!(tail.interrupts(&mut budget).is_empty());
    }

    #[test]
    fn a_transcript_outside_the_projects_folder_or_not_a_file_is_not_read() {
        let (dir, path) = projects();
        let projects = dir.path().join("projects");
        fs::create_dir(&projects).unwrap();
        fs::write(&path, INTERRUPTED).unwrap();
        assert!(
            Tail::open(&projects, &path).is_none(),
            "outside the projects folder"
        );
        let link = projects.join("link.jsonl");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(
            Tail::open(&projects, &link).is_none(),
            "a symlink to a file outside"
        );
        let fifo = projects.join("fifo.jsonl");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(Tail::open(&projects, &fifo).is_none(), "a FIFO");
        // A FIFO that replaces a watched file is refused without blocking.
        let watched = projects.join("t.jsonl");
        fs::write(&watched, INTERRUPTED).unwrap();
        let mut tail = Tail::open(&projects, &watched).unwrap();
        fs::remove_file(&watched).unwrap();
        fs::rename(&fifo, &watched).unwrap();
        assert!(tail.interrupts(&mut BUDGET.clone()).is_empty());
    }

    #[test]
    fn every_cook_gets_a_turn_at_the_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let filler = format!("{}\n", "x".repeat(1023));
        let mut state = State::default();
        let mut paths = vec![];
        for n in 0..5 {
            let path = dir.path().join(format!("{n}.jsonl"));
            let prompt = format!("p{n}");
            let lines = filler.repeat((CHUNK as usize - 4096) / filler.len());
            let marker = INTERRUPTED.replace(INTERRUPTED_PROMPT, &prompt);
            fs::write(&path, format!("{lines}{marker}")).unwrap();
            let mut agent: Agent = serde_json::from_value(json!({"name":format!("eng{n}"),"role":"eng","cwd":dir.path(),"execution":format!("e{n}"),"handle":"Starting","socket":null,"ready":true,"busy":true,"prompt":prompt,"active":null})).unwrap();
            agent.transcript = Some(path.clone());
            state.agents.insert(agent.name.clone(), agent);
            paths.push(path);
        }
        let mut claude = Claude::reading(dir.path().into());
        let names = |facts: Events<'static>| -> Vec<String> {
            facts
                .into_iter()
                .filter(|(_, fact)| matches!(fact, Lifecycle::Interrupted { .. }))
                .map(|(name, _)| name)
                .collect()
        };
        assert_eq!(
            names(claude.poll(dir.path(), &state).unwrap()),
            ["eng0", "eng1", "eng2", "eng3"]
        );
        // The first cooks keep writing a chunk a poll; the last one still gets read.
        for path in &paths[..4] {
            let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
            std::io::Write::write_all(&mut file, filler.repeat(1100).as_bytes()).unwrap();
        }
        assert_eq!(names(claude.poll(dir.path(), &state).unwrap()), ["eng4"]);
    }

    #[test]
    fn poll_reports_an_interrupt_only_for_the_cooks_open_prompt() {
        let (dir, path) = projects();
        fs::write(&path, INTERRUPTED).unwrap();
        let mut state = State::default();
        let mut agent: Agent = serde_json::from_value(json!({"name":"eng","role":"eng","cwd":dir.path(),"execution":"e","handle":"Starting","socket":null,"ready":true,"busy":true,"prompt":"other","active":null})).unwrap();
        agent.transcript = Some(path.clone());
        state.agents.insert("eng".into(), agent);
        let fresh = || Claude::reading(dir.path().into());
        let mut claude = fresh();
        let facts = claude.poll(dir.path(), &state).unwrap();
        assert!(
            matches!(facts.as_slice(), [(name, Lifecycle::Wrote)] if name == "eng"),
            "a new line shows the session is writing, whatever it marks"
        );
        let mut claude = fresh();
        state.agents.get_mut("eng").unwrap().ticket_prompt = Some(INTERRUPTED_PROMPT.into());
        let facts = claude.poll(dir.path(), &state).unwrap();
        assert!(
            matches!(facts.as_slice(), [(_, Lifecycle::Wrote), (name, Lifecycle::Interrupted { prompt })] if name == "eng" && prompt == INTERRUPTED_PROMPT)
        );
        assert!(
            claude.poll(dir.path(), &state).unwrap().is_empty(),
            "each line is read once"
        );
        assert!(
            Claude::default()
                .poll(dir.path(), &state)
                .unwrap()
                .is_empty(),
            "a transcript outside Claude's projects folder is not read"
        );
        state.agents.get_mut("eng").unwrap().backend = crate::session::Backend::Codex;
        assert!(fresh().poll(dir.path(), &state).unwrap().is_empty());
        assert!(
            claude
                .poll(dir.path(), &State::default())
                .unwrap()
                .is_empty()
        );
        assert!(
            claude.transcripts.is_empty(),
            "a removed agent's position is dropped"
        );
    }

    #[test]
    fn shared_folder_rules_refuse_pattern_characters() {
        let plain = allow_rules(&[PathBuf::from("/k/notes")]).unwrap();
        assert_eq!(plain, ["Read(//k/notes/**)", "Edit(//k/notes/**)"]);
        for odd in ["/k*/notes", "/k?/notes", "/k[1]/notes", "/k\\x/notes"] {
            let error = allow_rules(&[PathBuf::from(odd)]).unwrap_err().to_string();
            assert!(
                error.contains(odd) && error.contains("KITCHEN_HOME"),
                "{error}"
            );
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    }

    /// A temp base folder holding a kitchen home and an account home that holds no repository.
    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let account = base.join("account");
        fs::create_dir(&account).unwrap();
        (dir, base.clone(), base.join("kh/kitchens/k1"), account)
    }

    fn worktree_rules(rules: &[String]) -> Vec<String> {
        let mut rules = rules[1..].to_vec();
        rules.sort();
        rules
    }

    #[test]
    fn read_rules_cover_all_notes_and_the_repos_worktrees_only() {
        let (_dir, base, home, account) = setup();
        let main = base.join("repo");
        repo(&main);
        fs::create_dir(base.join("elsewhere")).unwrap();
        git(
            &main,
            &["worktree", "add", "-q", "-b", "side", "../repo-side"],
        );
        git(
            &main,
            &["worktree", "add", "-q", "-b", "odd", "../repo-[odd]"],
        );
        // A worktree added through a symlink is granted at its real path, not the link's.
        std::os::unix::fs::symlink(base.join("elsewhere"), base.join("link")).unwrap();
        git(
            &main,
            &["worktree", "add", "-q", "-b", "linked", "../link/wt"],
        );
        let rules = read_rules(&home, &base.join("repo-side"), Some(&account), None).unwrap();
        assert_eq!(
            rules[0],
            format!("Read(/{}/kh/kitchens/*/notes/**)", base.display())
        );
        assert_eq!(
            worktree_rules(&rules),
            ["elsewhere/wt", "repo-side", "repo"]
                .map(|p| format!("Read(/{}/{p}/**)", base.display()))
        );

        // Outside git there is no repository to grant.
        let plain = base.join("plain");
        fs::create_dir(&plain).unwrap();
        assert_eq!(
            read_rules(&home, &plain, Some(&account), None)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_stale_worktree_path_now_holding_something_else_gets_no_rule() {
        let (_dir, base, home, account) = setup();
        let main = base.join("repo");
        let other = base.join("other");
        repo(&main);
        repo(&other);
        fs::create_dir_all(main.join("sub")).unwrap();
        fs::create_dir(base.join("plain")).unwrap();
        let mut targets = vec![other.clone(), base.join("plain"), main.join("sub")];
        // Moving a worktree by hand leaves git's record at the old path; a symlink then puts
        // another repository, a plain folder, or a folder inside the main checkout there.
        for (i, target) in targets.drain(..).enumerate() {
            let old = base.join(format!("wt{i}"));
            let branch = format!("b{i}");
            git(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &branch,
                    old.to_str().unwrap(),
                ],
            );
            fs::rename(&old, base.join(format!("moved{i}"))).unwrap();
            std::os::unix::fs::symlink(&target, &old).unwrap();
        }
        let rules = read_rules(&home, &main, Some(&account), None).unwrap();
        assert_eq!(
            worktree_rules(&rules),
            [format!("Read(/{}/repo/**)", base.display())],
            "{rules:?}"
        );
    }

    #[test]
    fn read_rules_skip_a_worktree_that_is_or_contains_a_home_folder() {
        let (_dir, base, home, _) = setup();
        let user = base.join("users/me");
        fs::create_dir_all(user.join("project")).unwrap();
        // A dotfiles repo checked out at the home folder itself, from the user database or $HOME.
        repo(&user);
        for (account, env_home) in [(&user, None), (&base.join("kh"), Some(user.as_path()))] {
            let rules = read_rules(&home, &user.join("project"), Some(account), env_home).unwrap();
            assert_eq!(rules.len(), 1, "{rules:?}");
        }
        // Paths are compared real: a home given through a symlink still matches.
        std::os::unix::fs::symlink(&user, base.join("home-link")).unwrap();
        let rules = read_rules(&home, &user, Some(&base.join("home-link")), None).unwrap();
        assert_eq!(rules.len(), 1, "{rules:?}");

        // A repo above the home folder contains it; its sibling worktree is still granted.
        fs::remove_dir_all(user.join(".git")).unwrap();
        let users = base.join("users");
        repo(&users);
        git(
            &users,
            &["worktree", "add", "-q", "-b", "side", "../users-side"],
        );
        let rules = read_rules(&home, &users, Some(&user), None).unwrap();
        assert_eq!(
            worktree_rules(&rules),
            [format!("Read(/{}/users-side/**)", base.display())]
        );
    }

    #[test]
    fn a_worktree_holding_the_kitchen_home_never_gets_a_rule() {
        let (_dir, base, home, account) = setup();
        // The kitchen home sits inside a repository, outside or inside the account home.
        repo(&base);
        fs::create_dir_all(&home).unwrap();
        let rules = read_rules(&home, &base, Some(&account), None).unwrap();
        assert_eq!(rules.len(), 1, "{rules:?}");
        let rules = read_rules(&home, &base, Some(&base), None).unwrap();
        assert_eq!(rules.len(), 1, "{rules:?}");

        // Inside the home folder too: KITCHEN_HOME=~/repo/.kitchen, with the agent in the sibling
        // worktree ~/repo-side. ~/repo holds every kitchen's state and gets no rule.
        let user = base.join("user");
        let main = user.join("repo");
        repo(&main);
        let home = main.join(".kitchen/kitchens/k1");
        fs::create_dir_all(&home).unwrap();
        git(
            &main,
            &["worktree", "add", "-q", "-b", "side", "../repo-side"],
        );
        let rules = read_rules(&home, &user.join("repo-side"), Some(&user), None).unwrap();
        assert_eq!(
            worktree_rules(&rules),
            [format!("Read(/{}/repo-side/**)", user.display())],
            "{rules:?}"
        );
    }

    #[test]
    fn worktree_rules_fail_closed_when_a_home_cannot_be_resolved() {
        let (_dir, base, home, account) = setup();
        let main = base.join("repo");
        repo(&main);
        let granted = format!("Read(/{}/repo/**)", base.display());
        // $HOME unset: the account home alone protects, and worktrees are still granted.
        let rules = read_rules(&home, &main, Some(&account), None).unwrap();
        assert_eq!(worktree_rules(&rules), [granted]);
        let missing = base.join("missing");
        for (account, env_home) in [
            (None, None),
            (None, Some(account.as_path())),
            (Some(missing.as_path()), None),
            (Some(account.as_path()), Some(missing.as_path())),
        ] {
            let rules = read_rules(&home, &main, account, env_home).unwrap();
            assert_eq!(
                rules,
                [format!("Read(/{}/kh/kitchens/*/notes/**)", base.display())],
                "{account:?} {env_home:?}"
            );
        }
    }

    #[test]
    fn the_account_home_comes_from_the_user_database() {
        let home = platform::account_home().unwrap();
        assert!(home.is_absolute() && home.is_dir(), "{home:?}");
    }

    #[test]
    fn a_filesystem_root_is_never_a_grantable_worktree() {
        let me = [PathBuf::from("/Users/me")];
        assert!(!grantable(Path::new("/"), &[]));
        assert!(!grantable(Path::new("/"), &me));
        assert!(grantable(Path::new("/srv/repo"), &me));
        assert!(!grantable(Path::new("/Users"), &me));
        assert!(!grantable(Path::new("/Users/me"), &me));
        assert!(grantable(Path::new("/Users/me/repo"), &me));
    }

    #[test]
    fn project_mcp_servers_read_bom_and_symlinks_and_refuse_unreliable_files() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        fs::create_dir(&cwd).unwrap();
        fs::write(
            root.path().join("real.json"),
            "\u{feff}{\"mcpServers\":{\"account\":{\"command\":\"true\"}}}",
        )
        .unwrap();
        std::os::unix::fs::symlink(root.path().join("real.json"), cwd.join(".mcp.json")).unwrap();
        assert_eq!(project_mcp_servers(&cwd).unwrap(), ["account"]);

        let refused = |setup: &dyn Fn(&Path), expected: &str| {
            let dir = tempfile::tempdir().unwrap();
            setup(&dir.path().join(".mcp.json"));
            let (tx, rx) = std::sync::mpsc::channel();
            let cwd = dir.path().to_owned();
            std::thread::spawn(move || {
                tx.send(project_mcp_servers(&cwd).map_err(|e| format!("{e:#}")))
            });
            let error = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("reading .mcp.json blocked")
                .unwrap_err();
            let path = dir.path().join(".mcp.json").display().to_string();
            assert!(
                error.starts_with(&format!("Can't start the cook: {path} {expected}"))
                    && error.ends_with(
                        "Kitchen reads every .mcp.json from the cook's folder upward to keep the project's MCP servers away from cooks. Fix or remove that file, then try again."
                    ),
                "{error}"
            );
        };
        refused(
            &|path| {
                let status = Command::new("mkfifo").arg(path).status().unwrap();
                assert!(status.success());
            },
            "isn't a regular file",
        );
        refused(
            &|path| fs::write(path, " ".repeat(MCP_CONFIG_LIMIT as usize + 1)).unwrap(),
            "is larger than 1 MiB",
        );
        refused(
            &|path| fs::write(path, "{not json").unwrap(),
            "isn't valid JSON (",
        );
        refused(
            &|path| fs::write(path, r#"{"mcpServers":["account"]}"#).unwrap(),
            "has an mcpServers entry that isn't a list of named servers",
        );
        refused(
            &|path| std::os::unix::fs::symlink("/nonexistent/kitchen-mcp", path).unwrap(),
            "can't be read (",
        );
    }

    #[test]
    fn named_ticket_has_no_reply_route_and_waits_for_idle() {
        let frame = frame("sous", "Kitchen ticket abc\nDo the work");
        assert_eq!(frame["priority"], "later");
        assert_eq!(frame["msgV"], 1);
        assert!(frame["msg_id"].is_string());
        assert!(frame.get("from").is_none());
        let content = frame["message"]["content"].as_str().unwrap();
        assert!(!content.contains("from="));
        assert!(content.contains("from-name=\"sous\""));
        assert_eq!(content.lines().nth(1), Some("Kitchen ticket abc"));
    }

    #[test]
    fn launches_list_only_the_reviewed_company_skills() {
        let (_dir, base, home, user) = setup();
        let skill = |wiki: &str, name: &str| {
            let d = base.join(wiki).join("skills").join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("SKILL.md"), wiki).unwrap();
        };
        skill("reviewed", "how-to-merge");
        skill("reviewed", "how-to-gone");
        skill("reviewed", "using-kitchen");
        skill("live", "how-to-unreviewed");
        skill("personal", "how-to-ask");
        let escaping = base.join("reviewed/skills/how-to-escape");
        fs::create_dir_all(&escaping).unwrap();
        std::os::unix::fs::symlink(
            base.join("personal/skills/how-to-ask/SKILL.md"),
            escaping.join("SKILL.md"),
        )
        .unwrap();
        fs::create_dir_all(home.join("plugin/skills/using-kitchen")).unwrap();
        fs::create_dir_all(user.join(".config/kitchen")).unwrap();
        fs::write(
            user.join(".config/kitchen/operator.env"),
            format!(
                "# wikis\nCOMPANY_RUNBOOK=~/../live\nCOMPANY_RUNBOOK_REVIEWED=\"{}\"\nPERSONAL_RUNBOOK=~/../personal\n",
                base.join("reviewed").display()
            ),
        )
        .unwrap();
        link_company_skills(&home, &user).unwrap();
        fs::remove_dir_all(base.join("reviewed/skills/how-to-gone")).unwrap();
        link_company_skills(&home, &user).unwrap();

        let plugin = home.join("plugin/skills");
        let mut listed: Vec<_> = fs::read_dir(&plugin)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        listed.sort();
        assert_eq!(listed, ["how-to-merge", "using-kitchen"]);
        assert!(!plugin.join("using-kitchen").is_symlink());
    }
}
