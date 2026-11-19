use crate::{platform, session::Launch};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Event<'a> {
    pub execution: &'a str,
    pub session: &'a str,
    pub owned: bool,
    pub socket: Option<&'a str>,
    pub transcript: Option<&'a str>,
    pub context: Option<crate::context::Usage>,
    pub kind: Lifecycle<'a>,
}
pub enum Lifecycle<'a> {
    Started,
    Prompt {
        prompt: Option<&'a str>,
        tickets: Vec<&'a str>,
    },
    Finished {
        prompt: &'a str,
        text: String,
    },
    Failed {
        key: &'a str,
        prompt: Option<&'a str>,
        text: String,
        reset: Option<u64>,
    },
    Ended,
}
pub fn decode(event: &Value) -> Option<Event<'_>> {
    let p = &event["payload"];
    let prompt = p["prompt_id"].as_str();
    let kind = match p["hook_event_name"].as_str()? {
        "SessionStart" => Lifecycle::Started,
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
            if let Some(tasks) = p["background_tasks"].as_array().filter(|t| !t.is_empty()) {
                text.push_str(&format!("\n\nBackground work remains: {}. The turn has finished; these tasks are not awaited.", serde_json::to_string(tasks).unwrap()));
            }
            Lifecycle::Finished {
                prompt: prompt?,
                text,
            }
        }
        "StopFailure" => Lifecycle::Failed {
            key: prompt.or(event["id"].as_str())?,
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
        "SessionEnd" => Lifecycle::Ended,
        _ => return None,
    };
    Some(Event {
        execution: event["execution"].as_str()?,
        session: p["session_id"].as_str()?,
        owned: event["owned"].as_bool().unwrap_or(false),
        socket: event["socket"].as_str(),
        transcript: p["transcript_path"].as_str(),
        context: serde_json::from_value(event["context"].clone()).ok(),
        kind,
    })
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
pub fn launch(
    home: &Path,
    name: &str,
    role: &str,
    execution: &str,
    cwd: PathBuf,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Launch> {
    if role != "sous" && !ROLES.iter().any(|(name, _)| *name == role) {
        bail!("unknown role: {role}; choose eng, reviewer, qa or _default (kitchen roles)");
    }
    let dir = home.join("agents").join(execution);
    fs::create_dir_all(&dir)?;
    let settings = json!({"crossSessionInbound":"accept", "statusLine":{"type":"command","command":format!("{} statusline",platform::quote(&home.join("bin/kitchen").to_string_lossy()))}});
    fs::write(
        dir.join("settings.json"),
        serde_json::to_vec_pretty(&settings)?,
    )?;
    let mut vars: BTreeMap<String, String> = env::vars().collect();
    for k in [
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
    ] {
        vars.remove(k);
    }
    vars.insert(
        "PATH".into(),
        format!(
            "{}:{}",
            home.join("bin").display(),
            env::var("PATH").unwrap_or_default()
        ),
    );
    vars.insert(
        "KITCHEN_HOME".into(),
        fs::canonicalize(home)?
            .parent()
            .and_then(Path::parent)
            .context("invalid kitchen instance path")?
            .display()
            .to_string(),
    );
    vars.insert("KITCHEN_INSTANCE".into(), home.display().to_string());
    let project = crate::project::read(home)?;
    vars.insert("KITCHEN_NAME".into(), project.name.clone());
    vars.insert(
        "KITCHEN_WIKI".into(),
        crate::project::wiki(home)?.display().to_string(),
    );
    vars.insert(
        "KITCHEN_NOTES".into(),
        home.join("notes").display().to_string(),
    );
    if let Some(command) = crate::statusline::user_command() {
        vars.insert("KITCHEN_USER_STATUSLINE".into(), command);
    } else {
        vars.remove("KITCHEN_USER_STATUSLINE");
    }
    vars.insert("KITCHEN_EXECUTION".into(), execution.into());
    vars.insert("KITCHEN_AGENT".into(), name.into());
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
        cwd,
        env: vars,
        args: vec![
            "--permission-mode".into(),
            "auto".into(),
            "--disallowedTools".into(),
            "AskUserQuestion".into(),
            "--session-id".into(),
            execution.into(),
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
    for (flag, value) in [("--model", model), ("--effort", effort)] {
        if let Some(value) = value {
            launch.args.extend([flag.into(), value.into()]);
        }
    }
    Ok(launch)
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
        let state = fs::read(home.join("state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<crate::state::State>(&bytes).ok());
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
    let max = crate::context::capacity(&home, &execution);
    let context = payload["transcript_path"]
        .as_str()
        .and_then(|p| crate::context::read(Path::new(p), max));
    let id = uuid::Uuid::new_v4().to_string();
    let event = json!({"id":id,"owned":true,"recorded_at":crate::pause::now(),"context":context,"execution":execution,"payload":payload,"socket":env::var("CLAUDE_CODE_MESSAGING_SOCKET").ok()});
    let path = home.join("events").join(format!(
        "{:020}-{}.json",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos(),
        id
    ));
    platform::atomic(&path, &serde_json::to_vec(&event)?)?;
    let _ = platform::request(&home, &json!({"op":"wake"}));
    Ok(())
}

pub const ROLES: &[(&str, &str)] = &[
    ("eng", include_str!("../plugin/roles/eng.md")),
    ("reviewer", include_str!("../plugin/roles/reviewer.md")),
    ("qa", include_str!("../plugin/roles/qa.md")),
    ("_default", include_str!("../plugin/roles/_default.md")),
];

#[cfg(test)]
mod tests {
    use super::*;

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
