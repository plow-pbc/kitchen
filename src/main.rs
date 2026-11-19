mod claude;
mod host;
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
    #[arg(long, global = true)]
    kitchen: Option<String>,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    Open {
        #[arg(long)]
        detach: bool,
    },
    Close,
    Hire {
        name: String,
        #[arg(long, default_value = "eng")]
        role: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
    },
    ClockOut {
        name: String,
    },
    Ticket {
        name: String,
        text: String,
    },
    Reports {
        #[arg(long)]
        ack: Option<String>,
    },
    Status,
    Attach {
        name: String,
    },
    Peek {
        name: String,
    },
    Press {
        name: String,
        key: String,
        #[arg(long)]
        expect: String,
    },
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
    let root = home()?;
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
        Action::Open { detach } => {
            ensure_supervisor(&home)?;
            json!({"op":"open","cwd":project::read(&home)?.cwd,"terminal_pid":if detach{None}else{Some(std::process::id())}})
        }
        Action::Close => json!({"op":"close"}),
        Action::Hire {
            name,
            role,
            cwd,
            model,
            effort,
        } => {
            json!({"op":"hire","name":name,"role":role,"cwd":cwd.map(|path| env::current_dir().map(|cwd| cwd.join(path))).transpose()?.unwrap_or(project::read(&home)?.cwd),"model":model,"effort":effort})
        }
        Action::ClockOut { name } => json!({"op":"clock-out","name":name}),
        Action::Ticket { name, text } => json!({"op":"ticket","name":name,"text":text}),
        Action::Reports { ack } => json!({"op":"reports","ack":ack}),
        Action::Attach { name } => json!({"op":"attach","name":name}),
        Action::Status => json!({"op":"status"}),
        Action::Peek { name } => json!({"op":"peek","name":name}),
        Action::Press { name, key, expect } => {
            json!({"op":"press","name":name,"key":key,"expect":expect})
        }
        Action::Hook | Action::Supervisor => unreachable!(),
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
    // Launch configuration contains the inherited environment; never print it.
    let mut response = response;
    if let Value::Object(ref mut obj) = response {
        obj.remove("launch");
    }
    println!("{response}");
    Ok(())
}
fn main() {
    match env::args().nth(1).as_deref() {
        Some("statusline-segment") => return,
        Some("statusline") => {
            let _ = statusline::run();
            return;
        }
        _ => {}
    }
    // A global, unmarked hook must be a silent no-op, including malformed input.
    if env::args().nth(1).as_deref() == Some("hook") {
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
