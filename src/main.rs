mod claude;
mod codex;
mod context;
mod host;
mod pause;
mod platform;
mod project;
mod session;
mod state;
mod statusline;
mod supervisor;
#[cfg(feature = "test-host")]
mod test_host;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Parser)]
#[command(version, about = "An isolated local kitchen for Claude cooks")]
struct Cli {
    /// Indent JSON output; errors are unchanged.
    #[arg(long, global = true)]
    pretty: bool,
    /// Select a kitchen by project name or the id printed by status.
    #[arg(long, global = true)]
    kitchen: Option<String>,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Start this folder's sous (use --detach to host it).
    Open {
        /// Run the sous in a separate hosted window.
        #[arg(long)]
        detach: bool,
        /// Pass a model name through to the sous.
        #[arg(long)]
        model: Option<String>,
        /// Pass a reasoning effort through to the sous.
        #[arg(long)]
        effort: Option<String>,
    },
    /// Stop this kitchen; keep its wiki, clear its notes.
    Close,
    /// Launch a cook; use roles to list role choices.
    Hire {
        /// Agent runtime (the sous always uses Claude).
        #[arg(long, value_enum, default_value = "claude")]
        backend: session::Backend,
        /// Agent name (use status to see running agents).
        name: String,
        /// Cook contract: eng, reviewer, qa or _default.
        #[arg(long, default_value = "_default")]
        role: String,
        /// Working folder; defaults to the selected project.
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Model ID or shorthand: astra (Codex), fable/sonnet/opus (Claude).
        #[arg(long)]
        model: Option<String>,
        /// Reasoning effort; Claude maps ultra to max.
        #[arg(long)]
        effort: Option<String>,
    },
    /// Stop a cook and report its outstanding work as interrupted.
    ClockOut { name: String },
    /// Queue the full task text for a cook, or another kitchen's sous.
    Ticket {
        name: String,
        text: String,
        /// Answer this peer ticket without asking for another reply (sous only).
        #[arg(long)]
        reply_to: Option<String>,
    },
    /// List unread reports, or acknowledge one by its short ID.
    Reports {
        /// Acknowledge this short report ID after reading it.
        #[arg(long)]
        ack: Option<String>,
    },
    /// Show compact agent state; --full includes tickets and report history.
    Status {
        #[arg(long)]
        full: bool,
    },
    /// List the shipped cook roles.
    Roles,
    /// List known kitchens and whether their supervisors are running.
    Ls,
    /// Clear a cook's pause and allow queued tickets to continue.
    Unpause { name: String },
    /// Attach this terminal to a hosted agent (Ctrl-b d detaches).
    Attach { name: String },
    /// Read an agent's screen and busy/idle state; --full includes scrollback.
    Peek {
        /// Agent name (use status to see running agents).
        name: String,
        #[arg(long)]
        full: bool,
    },
    /// Press a key only if the expected text is still visible.
    Press {
        /// Agent name (use status to see running agents).
        name: String,
        key: String,
        /// Text that must still be visible before pressing the key.
        #[arg(long)]
        expect: String,
    },
    /// Internal silent lifecycle hook; unmarked calls do nothing.
    Hook,
    #[command(hide = true)]
    Supervisor,
}
fn home() -> Result<PathBuf> {
    let p = env::var_os("KITCHEN_HOME").map(PathBuf::from).unwrap_or(
        PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".kitchen-poc"),
    );
    fs::create_dir_all(&p)?;
    Ok(fs::canonicalize(p)?)
}
fn ensure_supervisor(home: &std::path::Path) -> Result<()> {
    if platform::request(home, &json!({"op":"wake"})).is_ok() {
        return Ok(());
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("supervisor.log"))?;
    let mut command = Command::new(fs::canonicalize(env::current_exe()?)?);
    command
        .arg("supervisor")
        .env("KITCHEN_INSTANCE", home)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    platform::detach(&mut command);
    let mut child = command.spawn()?;
    for _ in 0..100 {
        if platform::request(home, &json!({"op":"wake"})).is_ok() {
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
    if matches!(cli.command, Action::Supervisor) {
        return supervisor::run(&PathBuf::from(env::var("KITCHEN_INSTANCE")?));
    }
    let home = project::resolve(
        &root,
        cli.kitchen.as_deref(),
        &env::current_dir()?,
        matches!(cli.command, Action::Open { .. }),
    )?;
    let request = match cli.command {
        Action::Open {
            detach,
            model,
            effort,
        } => {
            ensure_supervisor(&home)?;
            json!({"op":"open","model":model,"effort":effort,"cwd":project::read(&home)?.cwd,"terminal_pid":if detach{None}else{Some(std::process::id())}})
        }
        Action::Close => json!({"op":"close"}),
        Action::Hire {
            backend,
            name,
            role,
            cwd,
            model,
            effort,
        } => {
            json!({"op":"hire","backend":backend,"name":name,"role":role,"cwd":cwd.map(|path| env::current_dir().map(|cwd| cwd.join(path))).transpose()?.unwrap_or(project::read(&home)?.cwd),"model":model,"effort":effort})
        }
        Action::ClockOut { name } => json!({"op":"clock-out","name":name}),
        Action::Ticket {
            name,
            text,
            reply_to,
        } => {
            if reply_to.is_some() && name != "sous" {
                bail!("--reply-to is for sous-to-sous answers only");
            }
            let origin = if name == "sous" {
                Some(project::resolve(&root, None, &env::current_dir()?, false)?)
            } else {
                None
            };
            if origin.as_ref() == Some(&home) {
                bail!(
                    "to talk to this sous use kitchen attach sous; use --kitchen NAME to ticket another sous"
                );
            }
            json!({"op":"ticket","name":name,"text":text,"origin":origin,"reply_to":reply_to})
        }
        Action::Reports { ack } => json!({"op":"reports","ack":ack}),
        Action::Attach { name } => json!({"op":"attach","name":name}),
        Action::Status { full } => json!({"op":"status","full":full}),
        Action::Unpause { name } => json!({"op":"unpause","name":name}),
        Action::Peek { name, full } => json!({"op":"peek","name":name,"full":full}),
        Action::Press { name, key, expect } => {
            json!({"op":"press","name":name,"key":key,"expect":expect})
        }
        Action::Hook | Action::Supervisor | Action::Roles | Action::Ls => unreachable!(),
    };
    let response = platform::request(&home, &request)?;
    if let Some(args) = response.get("attach") {
        let args: Vec<String> = serde_json::from_value(args.clone())?;
        let mut command = Command::new(&args[0]);
        command.args(&args[1..]);
        return platform::exec(command);
    }
    if let Some(launch) = response.get("launch").filter(|x| !x.is_null()) {
        let launch: session::Launch = serde_json::from_value(launch.clone())?;
        return platform::exec(launch.command());
    }
    // Launch configuration is internal; return only the command result.
    let mut response = response;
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
            Some(arg) if arg == "--pretty" || arg.starts_with("--kitchen=") => continue,
            Some(arg) if arg == "--kitchen" => {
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
        eprintln!(
            "ERR_KITCHEN {}. Run kitchen --help for commands and options.",
            format!("{e:#}").replace('\n', " ")
        );
        std::process::exit(1);
    }
}
