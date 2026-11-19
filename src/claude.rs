use crate::session::{Adapter, Events, Lifecycle};
use crate::state::{Agent, State, Ticket};
use crate::{platform, session::Launch, settings::Permissions};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Read,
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

pub struct Claude;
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
                "\nReply when ready: kitchen ticket sous --kitchen {} --reply-to {} \"your answer\"",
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
    fn poll(&mut self, _: &Path, _: &State) -> Result<Events<'static>> {
        Ok(vec![])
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
        ("roles/sous.md", include_str!("../plugin/roles/sous.md")),
        (
            "skills/using-kitchen/SKILL.md",
            include_str!("../plugin/skills/using-kitchen/SKILL.md"),
        ),
    ] {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap())?;
        fs::write(p, content)?;
    }
    for (role, extra) in ROLES {
        fs::write(
            root.join(format!("roles/{role}.md")),
            format!("{}\n{}", include_str!("../plugin/roles/cook.md"), extra),
        )?;
    }
    if root.join("roles/review.md").exists() {
        fs::remove_file(root.join("roles/review.md"))?;
    }
    fs::create_dir_all(home.join("bin"))?;
    platform::link(binary, &home.join("bin/kitchen"))?;
    platform::link(binary, &root.join("kitchen"))?;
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
        .context("Claude is not installed; install Claude Code and sign in first")?;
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
    // Notes and the wiki sit outside the project folder. Permission rules let the agent read and
    // write them without a prompt; --add-dir would instead stop the launch at Claude's question
    // about trusting a folder it has not worked in.
    let allow = allow_rules(&crate::session::shared_dirs(home)?)?;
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
        if path.contains(['*', '?', '[', ']', '\\']) {
            bail!(
                "kitchen folder path contains * ? [ ] or \\, which Claude permission rules treat as a pattern: {path}; set KITCHEN_HOME to a folder without them"
            );
        }
        rules.extend(["Read", "Edit"].map(|tool| format!("{tool}(/{path}/**)")));
    }
    Ok(rules)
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

pub const ROLES: &[(&str, &str)] = &[
    ("eng", include_str!("../plugin/roles/eng.md")),
    ("reviewer", include_str!("../plugin/roles/reviewer.md")),
    ("qa", include_str!("../plugin/roles/qa.md")),
    ("_default", include_str!("../plugin/roles/_default.md")),
];

pub fn can_resume(agent: &crate::state::Agent) -> bool {
    agent.session.is_some() && agent.transcript.as_ref().is_some_and(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
