mod claude;
mod host;
mod platform;
mod session;
mod state;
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
        .env("KITCHEN_HOME", home)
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
    let home = home()?;
    if matches!(cli.command, Action::Supervisor) {
        return supervisor::run(&home);
    }
    let request = match cli.command {
        Action::Open { detach } => {
            ensure_supervisor(&home)?;
            json!({"op":"open","cwd":env::current_dir()?,"terminal_pid":if detach{None}else{Some(std::process::id())}})
        }
        Action::Close => json!({"op":"close"}),
        Action::Hire { name, role, cwd } => {
            json!({"op":"hire","name":name,"role":role,"cwd":cwd.unwrap_or(env::current_dir()?)})
        }
        Action::ClockOut { name } => json!({"op":"clock-out","name":name}),
        Action::Ticket { name, text } => json!({"op":"ticket","name":name,"text":text}),
        Action::Reports { ack } => json!({"op":"reports","ack":ack}),
        Action::Status => json!({"op":"status"}),
        Action::Peek { name } => json!({"op":"peek","name":name}),
        Action::Press { name, key, expect } => {
            json!({"op":"press","name":name,"key":key,"expect":expect})
        }
        Action::Hook | Action::Supervisor => unreachable!(),
    };
    let response = platform::request(&home, &request)?;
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
