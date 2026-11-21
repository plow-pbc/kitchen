mod claude;
mod codex;
mod context;
mod host;
mod pause;
mod platform;
mod project;
mod protocol;
mod runtime;
mod session;
mod settings;
mod state;
mod statusline;
mod supervisor;
#[cfg(feature = "test-host")]
mod test_host;
mod update;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use protocol::Request;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::IsTerminal,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Parser)]
#[command(
    version = update::version(),
    about = "Run a team of Claude Code and Codex agents in tmux, led by a Claude Code session you talk to."
)]
struct Cli {
    /// Indent JSON output; errors are unchanged.
    #[arg(long, global = true)]
    pretty: bool,
    /// Select a kitchen by name or ID; a matching name takes precedence over an ID. Inside a repo,
    /// the NAME you'd give kitchen open also works. Use --kitchen-id to select by ID only.
    #[arg(long, global = true)]
    kitchen: Option<String>,
    /// Select a kitchen by the exact ID shown by kitchen ls.
    #[arg(long, global = true)]
    kitchen_id: Option<String>,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Start the sous of this folder, or of worktree NAME.
    Open {
        /// Worktree to open: the folder NAME beside this checkout, or CLONE-NAME beside a plain clone. A missing one is added on branch NAME.
        name: Option<String>,
        /// Start the sous in tmux; view it with kitchen attach sous.
        #[arg(long)]
        detach: bool,
        /// Restore saved conversations and restart stopped agents.
        #[arg(long)]
        resume: bool,
        /// Model name passed to Claude Code.
        #[arg(long)]
        model: Option<String>,
        /// Reasoning effort passed to Claude Code.
        #[arg(long)]
        effort: Option<String>,
    },
    /// Stop the kitchen and delete its agents, their conversations, notes, tickets and reports. Your project files and the wiki are kept.
    ///
    /// If kitchen open NAME added this kitchen's worktree, close also removes it, unless an agent is still running, it has uncommitted, untracked or ignored files, or its detached HEAD is on no branch or tag. The branch is never deleted.
    Close,
    /// Stop the kitchen and save its agents’ conversations, queued tickets, and notes for `kitchen open --resume`.
    Suspend,
    /// Launch a cook; use kitchen roles to list roles.
    Hire {
        /// Agent runtime; the sous uses Claude Code.
        #[arg(long, value_enum, default_value = "claude")]
        backend: session::Backend,
        name: String,
        /// Use kitchen roles to list roles.
        #[arg(long, default_value = "_default")]
        role: String,
        /// Working folder; defaults to the selected project.
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Model ID or shorthand: astra for Codex; fable, sonnet, or opus for Claude Code.
        #[arg(long)]
        model: Option<String>,
        /// Reasoning effort; Claude Code maps ultra to max.
        #[arg(long)]
        effort: Option<String>,
    },
    /// Stop a cook and mark its outstanding work interrupted.
    ClockOut { name: String },
    /// Queue a task for a cook or another kitchen’s sous.
    Ticket {
        name: String,
        /// Full task instructions, including the expected result.
        text: String,
        /// Peer ticket ID to answer without asking for another reply.
        #[arg(long)]
        reply_to: Option<String>,
    },
    /// List unread reports or acknowledge one.
    Reports {
        /// Unique report ID prefix to acknowledge after reading.
        #[arg(long)]
        ack: Option<String>,
    },
    /// Show agent state and reports.
    Status {
        /// Include ticket and report history.
        #[arg(long)]
        full: bool,
    },
    /// List cook roles.
    Roles,
    /// Show this kitchen's permissions setting and the file it came from.
    Config,
    /// List known kitchens and running supervisors.
    Ls,
    /// Clear a cook’s pause and release queued tickets.
    Unpause { name: String },
    /// Watch an agent, or every agent when no name is given. Press Ctrl-b, then d, to leave.
    Attach { name: Option<String> },
    /// Show agent state and screen lines as JSON.
    Peek {
        name: String,
        /// Include all available scrollback.
        #[arg(long)]
        full: bool,
    },
    /// Press one key when the expected text is present.
    Press {
        name: String,
        /// One letter or digit, Enter, Escape, Up, Down, Left, Right, or Tab.
        key: String,
        /// Text that must be present in the visible pane before pressing the key.
        #[arg(long)]
        expect: String,
    },
    /// Update kitchen to the newest release. Running kitchens restart on it and their agents keep running.
    Update,
    #[command(hide = true)]
    Hook,
    #[command(hide = true)]
    Supervisor {
        /// Only close the kitchen: answer wake and close, and never dispatch a ticket.
        #[arg(long)]
        close_only: bool,
    },
}
fn home() -> Result<PathBuf> {
    let p = env::var_os("KITCHEN_HOME")
        .map(PathBuf::from)
        .unwrap_or(PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".kitchen"));
    fs::create_dir_all(&p)?;
    Ok(fs::canonicalize(p)?)
}
fn ensure_supervisor(home: &std::path::Path, exe: &std::path::Path) -> Result<()> {
    start_supervisor(home, exe, false)
}
fn start_supervisor(home: &std::path::Path, exe: &std::path::Path, close_only: bool) -> Result<()> {
    crate::runtime::socket_path(home, "control.sock")?;
    if platform::answers(home) {
        return Ok(());
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("supervisor.log"))?;
    let mut command = Command::new(exe);
    command
        .arg("supervisor")
        .args(close_only.then_some("--close-only"))
        .env("KITCHEN_INSTANCE", home)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    platform::detach(&mut command);
    let mut child = command.spawn()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if platform::answers(home) {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            bail!(
                "supervisor exited ({status}); see {}/supervisor.log",
                home.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!(
        "supervisor did not start; see {}/supervisor.log",
        home.display()
    )
}
fn run(cli: Cli) -> Result<()> {
    // Global flags can sit on either side of the subcommand, where clap doesn't check conflicts.
    if cli.kitchen.is_some() && cli.kitchen_id.is_some() {
        bail!("Refused: pass --kitchen NAME or --kitchen-id ID, not both.");
    }
    if matches!(cli.command, Action::Roles) {
        return output(
            &json!({"roles":claude::ROLES.iter().map(|(name,_)|name).collect::<Vec<_>>()}),
            cli.pretty,
        );
    }
    let root = home()?;
    if matches!(cli.command, Action::Ls) {
        return output(&project::list(&root)?, cli.pretty);
    }
    if matches!(cli.command, Action::Update) {
        return output(&update::run(&root)?, cli.pretty);
    }
    if let Action::Supervisor { close_only } = cli.command {
        return supervisor::run(&PathBuf::from(env::var("KITCHEN_INSTANCE")?), close_only);
    }
    let (home, created) = match &cli.command {
        Action::Open {
            name: Some(name), ..
        } => {
            let flag = if cli.kitchen_id.is_some() {
                Some("--kitchen-id")
            } else {
                cli.kitchen.as_ref().map(|_| "--kitchen")
            };
            if let Some(flag) = flag {
                bail!("kitchen open NAME selects its own kitchen; drop {flag}");
            }
            project::open_worktree(&root, &env::current_dir()?, name)?
        }
        _ if let Some(id) = &cli.kitchen_id => (project::by_id(&root, id)?, false),
        command => project::resolve(
            &root,
            cli.kitchen.as_deref(),
            &env::current_dir()?,
            match command {
                Action::Open { resume: true, .. } => project::Lookup::Resume,
                Action::Open { .. } => project::Lookup::Open,
                _ => project::Lookup::Find,
            },
        )?,
    };
    if matches!(cli.command, Action::Config) {
        return output(
            &serde_json::to_value(settings::for_kitchen(&home)?)?,
            cli.pretty,
        );
    }
    let mut warnings = Vec::new();
    let mut extra = serde_json::Map::new();
    let request = match cli.command {
        Action::Open {
            name: _,
            detach,
            resume,
            model,
            effort,
        } => {
            // Held while this open writes the kitchen's files, so a close deleting the kitchen
            // finishes first; released before the supervisor starts, since it takes it too.
            let lock = project::lock_for_open(&home)?;
            if !home.join("project.json").exists() {
                bail!("kitchen close just deleted this kitchen; run kitchen open again");
            }
            if created {
                let project = project::read(&home)?;
                extra.insert(
                    "created".into(),
                    json!({"name": project.name, "folder": project.cwd}),
                );
                warnings.extend(project::script(&home, "on-open"));
            }
            let (wiki, new) = project::wiki(&home)?;
            if new {
                extra.insert("wiki_created".into(), json!(wiki));
            }
            drop(lock);
            ensure_supervisor(&home, &fs::canonicalize(env::current_exe()?)?)?;
            // From a terminal, a kitchen that is already running shows its sous instead of an answer.
            let attach = !detach && std::io::stdin().is_terminal();
            Request::Open {
                resume,
                attach,
                model,
                effort,
                cwd: project::read(&home)?.cwd,
                terminal_pid: (!detach).then(std::process::id),
            }
        }
        Action::Close => {
            project::check_deletable(&root, &home)?;
            // A stopped kitchen still has saved agents, and possibly leftover agent processes or a
            // Codex thread. A supervisor that only closes stops and retires them as for a running
            // kitchen, without first delivering a queued ticket.
            if !platform::supervisor_running(&home) {
                start_supervisor(&home, &fs::canonicalize(env::current_exe()?)?, true)?;
            }
            warnings.extend(project::script(&home, "on-close"));
            Request::Close
        }
        Action::Suspend => Request::Suspend,
        Action::Hire {
            backend,
            name,
            role,
            cwd,
            model,
            effort,
        } => {
            if backend == session::Backend::Codex {
                let capabilities = platform::request(&home, &Request::Wake)?;
                if !capabilities["backends"]
                    .as_array()
                    .is_some_and(|backends| backends.contains(&json!("codex")))
                {
                    bail!(
                        "The running supervisor doesn't support Codex cooks. Restart it with this binary: kitchen close, then kitchen open. Closing forgets agents."
                    );
                }
            }
            let cwd = match cwd {
                Some(path) => env::current_dir()?.join(path),
                None => project::read(&home)?.cwd,
            };
            Request::Hire {
                backend,
                name,
                role,
                cwd,
                model,
                effort,
            }
        }
        Action::ClockOut { name } => Request::ClockOut { name },
        Action::Ticket {
            name,
            text,
            reply_to,
        } => {
            if reply_to.is_some() && name != "sous" {
                bail!("--reply-to is for sous-to-sous answers only");
            }
            let origin = if name == "sous" {
                // Kitchens are compared canonically, so an alias of the target is the target.
                let target = fs::canonicalize(&home)?;
                // An agent sends from its own kitchen. A shell, or an agent whose marker names
                // no saved kitchen, sends from its folder's kitchen, or from outside when it has
                // none or it is the target.
                match project::agent_instance(&root)? {
                    Some(own) if own == target => bail!(
                        "Refused: an agent can't ticket its own kitchen's sous. Use --kitchen NAME to ticket another sous."
                    ),
                    Some(own) => Some(own),
                    None => {
                        project::resolve(&root, None, &env::current_dir()?, project::Lookup::Find)
                            .ok()
                            .map(|(origin, _)| fs::canonicalize(origin))
                            .transpose()?
                            .filter(|origin| *origin != target)
                    }
                }
            } else {
                None
            };
            if reply_to.is_some() && origin.is_none() {
                bail!(
                    "Refused: --reply-to requires a sending kitchen. Run it from the replying kitchen's sous and use --kitchen to name the original sender."
                );
            }
            Request::Ticket {
                name,
                text,
                origin,
                reply_to,
            }
        }
        Action::Reports { ack } => Request::Reports { ack },
        Action::Attach { name } => Request::Attach { name },
        Action::Status { full } => Request::Status { full },
        Action::Unpause { name } => Request::Unpause { name },
        Action::Peek { name, full } => Request::Peek { name, full },
        Action::Press { name, key, expect } => Request::Press { name, key, expect },
        Action::Hook
        | Action::Supervisor { .. }
        | Action::Roles
        | Action::Ls
        | Action::Update
        | Action::Config => {
            unreachable!()
        }
    };
    let closing = request == Request::Close;
    let mut response = platform::request(&home, &request)?;
    if closing {
        let stopped = response["stopped"] != Value::Bool(false);
        if let Some(worktree) = project::remove_worktree(&home, stopped)? {
            extra.insert("worktree".into(), worktree);
        }
        // An agent that may still run keeps its record, so a later close can find it.
        let kept = if stopped {
            match project::forget(&root, &home) {
                Ok(0) => None,
                Ok(unread) => {
                    warnings.push(format!(
                        "{unread} unread {} deleted with the kitchen",
                        if unread == 1 {
                            "report was"
                        } else {
                            "reports were"
                        }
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
            let id = home.file_name().unwrap_or_default().to_string_lossy();
            warnings.push(format!(
                "The kitchen wasn't deleted: {reason}. Run kitchen close --kitchen-id {id} again{when}."
            ));
        }
    }
    if !warnings.is_empty() {
        extra.insert("warnings".into(), json!(warnings));
    }
    if let Value::Object(ref mut obj) = response {
        for (key, value) in extra.clone() {
            match (obj.get_mut(&key), value) {
                (Some(Value::Array(existing)), Value::Array(more)) => existing.extend(more),
                (_, value) => {
                    obj.insert(key, value);
                }
            }
        }
    }
    if let Some(args) = response.get("attach") {
        let args: Vec<String> = serde_json::from_value(args.clone())?;
        if let Some(warnings) = response["warnings"].as_array().filter(|w| !w.is_empty()) {
            output(&json!({ "warnings": warnings }), cli.pretty)?;
        }
        let mut command = Command::new(&args[0]);
        command.args(&args[1..]);
        return platform::exec(command);
    }
    if let Some(launch) = response.get("launch").filter(|x| !x.is_null()) {
        let launch: session::Launch = serde_json::from_value(launch.clone())?;
        if !extra.is_empty() {
            output(&Value::Object(extra), cli.pretty)?;
        }
        return platform::exec(launch.command());
    }
    // Launch configuration is internal; return only the command result.
    if let Value::Object(ref mut obj) = response {
        obj.remove("launch");
    }
    output(&response, cli.pretty)
}
fn output(value: &Value, pretty: bool) -> Result<()> {
    println!(
        "{}",
        if pretty {
            serde_json::to_string_pretty(value)?
        } else {
            serde_json::to_string(value)?
        }
    );
    Ok(())
}

fn main() {
    let mut args = env::args().skip(1);
    let command = loop {
        match args.next() {
            Some(arg)
                if arg == "--pretty"
                    || arg.starts_with("--kitchen=")
                    || arg.starts_with("--kitchen-id=") =>
            {
                continue;
            }
            Some(arg) if arg == "--kitchen" || arg == "--kitchen-id" => {
                args.next();
            }
            command => break command,
        }
    };
    match command.as_deref() {
        Some("statusline-segment") => return,
        Some("statusline") => {
            let _ = statusline::run();
            return;
        }
        _ => {}
    }
    // A global, unmarked hook must be a silent no-op, including malformed input.
    if command.as_deref() == Some("hook") {
        let _ = claude::hook();
        return;
    }
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                print!("{e}");
                return;
            }
            eprintln!("ERR_USAGE {}", e.to_string().replace('\n', " "));
            std::process::exit(2);
        }
    };
    if let Err(e) = run(cli) {
        eprintln!("ERR_KITCHEN {}", format!("{e:#}").replace('\n', " "));
        std::process::exit(1);
    }
}
