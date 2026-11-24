mod agy;
mod board;
mod board_ui;
mod claude;
mod codex;
mod context;
mod host;
mod pause;
mod platform;
mod project;
mod protocol;
mod rex;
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
        /// The cook to ticket, or sous for another kitchen's sous (with --kitchen).
        name: String,
        /// Full task instructions, including the expected result.
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// A few words naming the work, such as "Add ticket --title": the ticket's first line,
        /// which the board lists, ahead of TEXT. One line, at most 60 characters.
        #[arg(long, value_name = "TITLE", allow_hyphen_values = true)]
        title: Option<String>,
        /// Peer ticket ID to answer without asking for another reply.
        #[arg(long)]
        reply_to: Option<String>,
        /// Board only. Link a new ticket to an open ask on your board. Required when your board is
        /// on. For a reply, use --reply-to.
        #[arg(long, value_name = "ID", conflicts_with = "reply_to")]
        ask: Option<board::AskId>,
        /// Board only. Title the ask created by the receiving kitchen's board. Defaults to the
        /// ticket's first nonblank line. A title that is exactly a flag is written --new-ask=--TITLE.
        #[arg(
            long,
            value_name = "TITLE",
            conflicts_with = "reply_to",
            allow_hyphen_values = true
        )]
        new_ask: Option<String>,
        #[arg(
            long,
            value_name = "KEY",
            help = "Board only. When the receiving kitchen's board is on, the same KEY with the same request returns the first result instead of doing it twice. A kitchen with its board off keeps no keys"
        )]
        request_id: Option<String>,
    },
    /// What the head chef asked for, as a tree: the sous creates and updates asks; the head chef
    /// lists and reads them. Requires board = true.
    #[command(subcommand, after_help = ASK_EXAMPLE)]
    Ask(AskAction),
    /// Decisions the sous needs from the head chef: the sous files them; the head chef lists,
    /// reads and answers them. Requires board = true.
    #[command(subcommand, after_help = ASK_EXAMPLE)]
    Question(QuestionAction),
    /// Show what waits on you, what the sous owes, and every ask. Requires board = true.
    ///
    /// Live in a terminal; on a pipe, or with --digest, plain text; with --json, the digest as
    /// JSON.
    Board {
        /// Print the board once as plain text, wrapped to the terminal or COLUMNS.
        #[arg(long, conflicts_with = "json")]
        digest: bool,
        /// Print the board once as JSON, in the digest's order.
        #[arg(long)]
        json: bool,
        /// Inside Rex: open jumps to an agent in a split of this Rex session instead of in
        /// the board's own pane.
        #[arg(long, value_name = "SESSION", conflicts_with_all = ["digest", "json"], hide = true)]
        rex_session: Option<String>,
        /// Open the live board on this item, with its full detail: an ask, question, ticket or
        /// report ID, such as A3 or Q6.
        #[arg(long, value_name = "ID", conflicts_with_all = ["digest", "json"])]
        select: Option<String>,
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
        /// Only names, states and ids: who is busy, and who ticketed or reported to whom and when. No text.
        #[arg(long, conflicts_with = "full")]
        metadata: bool,
    },
    /// List cook roles.
    Roles {
        /// Print the roles as an AI Catalog.
        #[arg(long)]
        json: bool,
    },
    /// Show this kitchen's settings (permissions, board) as its settings files set them now, and
    /// the file each came from. A running kitchen keeps the board setting it read when it started.
    Config,
    /// List known kitchens and running supervisors.
    Ls,
    /// Free a cook that is idle on screen but still holds a ticket, is paused or is blocked:
    /// its open ticket is reported interrupted and its queue moves on.
    Release { name: String },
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
    /// Type text into an agent, without pressing Enter, when the expected text is present.
    Type {
        name: String,
        /// The text to type, such as a sign-in code or a slash command.
        text: String,
        /// Text that must be present in the visible pane before typing.
        #[arg(long)]
        expect: String,
    },
    /// Update kitchen to the newest release. Running kitchens restart on it and their agents keep running.
    Update,
    #[command(hide = true)]
    Hook,
    #[command(hide = true)]
    Supervisor,
}
/// Whether a request failed without its supervisor deciding it, from a supervisor whose board
/// is off: it couldn't be reached, or answered in a format from before the board that it was too
/// busy or too old to know the request. A board-off send then goes ahead as it would with no
/// supervisor to ask. One that answers in the board's format runs with its board on, whatever
/// the settings say now, so its refusal stands.
fn unanswered(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<protocol::Refusal>() {
        Some(protocol::Refusal(_, version)) if *version >= protocol::VERSION => false,
        Some(protocol::Refusal(text, _)) => {
            text.starts_with("UNSUPPORTED") || text.ends_with("; retry")
        }
        None => true,
    }
}

/// The refusal of `--ask` on a ticket from a kitchen whose board is off.
pub const BOARD_OFF_ASK: &str = "Refused: --ask names an ask on your own kitchen's board, and your kitchen's board is off. Send without --ask.";

const REQUEST_ID: &str = "Makes a retry safe: the same KEY with the same request returns the first result instead of doing it twice";

const ASK_EXAMPLE: &str = "\
Example, from the sous (each command prints the new ID; use the one you get):
  # prints A1
  kitchen ask create \"Fix the login bug\"
  # prints A2
  kitchen ask create \"Add a regression test\" --parent A1
  kitchen ticket eng \"Write a failing test for the login bug; report DONE.\" \\
      --title \"Login bug regression test\" --ask A2
  # prints Q1
  kitchen question file A1 \"Ship today?
The login fix is ready; review would take a day.\" \\
      --option \"Ship today\" \"users are locked out now\" \\
      --option \"Wait for review\" \"the fix touches session handling\" \\
      --recommend 1
  # the head chef said so in chat
  kitchen question answer Q1 --choice 1
  # the ask and its events, oldest first
  kitchen ask thread A1

Text may start with a hyphen. When the text of --title, --drop or --reason is exactly one of
the command's flags, join them with =, as in --title=--done.";

#[derive(Subcommand)]
enum AskAction {
    /// Record something the head chef asked for. Prints the new ask.
    Create {
        #[arg(allow_hyphen_values = true)]
        title: String,
        /// Put it under this ask.
        #[arg(long, value_name = "ID")]
        parent: Option<board::AskId>,
        /// Its 1-based position among its siblings; last by default.
        #[arg(long, value_name = "N")]
        rank: Option<usize>,
        #[arg(long, value_name = "KEY", help = REQUEST_ID)]
        request_id: Option<String>,
    },
    /// Change an ask: retitle, move, re-rank, finish, reopen or drop it.
    #[command(group(clap::ArgGroup::new("change").required(true).multiple(true)
        .args(["title", "parent", "root", "rank", "done", "reopen", "drop", "explainer",
            "no_explainer"])))]
    Update {
        /// The ask to change, such as A3.
        ask: board::AskId,
        /// Its new title.
        #[arg(long, allow_hyphen_values = true)]
        title: Option<String>,
        /// Move it under this ask.
        #[arg(long, value_name = "ID", conflicts_with = "root")]
        parent: Option<board::AskId>,
        /// Move it to the top level.
        #[arg(long)]
        root: bool,
        /// Its 1-based position among its siblings.
        #[arg(long, value_name = "N")]
        rank: Option<usize>,
        /// It is finished. Withdraws its open questions.
        #[arg(long, conflicts_with_all = ["reopen", "drop"])]
        done: bool,
        /// Make a done or dropped ask open again.
        #[arg(long, conflicts_with = "drop")]
        reopen: bool,
        /// It won't be done, and why. Withdraws its open questions.
        #[arg(long, value_name = "REASON", allow_hyphen_values = true)]
        drop: Option<String>,
        /// Attach a page explaining the ask: an existing .html or .htm file, or a full http(s)
        /// URL. Attach it again after refreshing it, so the board shows its new age.
        #[arg(long, value_name = "LINK", conflicts_with = "no_explainer")]
        explainer: Option<String>,
        /// Detach the ask's explainer.
        #[arg(long)]
        no_explainer: bool,
    },
    /// From the head chef's shell: ask the sous to refresh an ask's explainer.
    RefreshExplainer { ask: board::AskId },
    /// List asks in tree order, with whether each waits on the head chef or is owed a reply.
    List {
        #[arg(long, value_enum, default_value_t)]
        state: board::AskFilter,
    },
    /// Show an ask and its thread: messages and events, oldest first.
    Thread { ask: board::AskId },
    /// Move a ticket to another ask, for example when an ask splits; both threads record it.
    Relink {
        /// The full or displayed ticket ID.
        ticket: String,
        /// The ask to link it to.
        #[arg(long, value_name = "ID")]
        ask: board::AskId,
    },
    /// Post in an ask's thread. From the head chef's shell, the message also goes to the sous.
    Message {
        ask: board::AskId,
        #[arg(allow_hyphen_values = true)]
        text: String,
        #[arg(long, value_name = "KEY", help = REQUEST_ID)]
        request_id: Option<String>,
    },
}

#[derive(Subcommand)]
enum QuestionAction {
    /// File a decision for the head chef on an ask, with options and a recommendation.
    File {
        ask: board::AskId,
        /// The question, written to stand alone for someone who has read nothing else. Its
        /// first line is a pithy title of a few words, such as "Which layout to keep?": the
        /// board's lists show only that line. Put the detail after a newline; the board shows
        /// it all where the question is opened.
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// One option and the short reason for it; give at least two.
        #[arg(long = "option", value_names = ["LABEL", "REASON"], num_args = 2, required = true, allow_hyphen_values = true)]
        options: Vec<String>,
        /// The 1-based option you recommend.
        #[arg(long, value_name = "N")]
        recommend: usize,
        #[arg(long, value_name = "KEY", help = REQUEST_ID)]
        request_id: Option<String>,
    },
    /// Record the head chef's answer: an option number or their own words. Run from the head
    /// chef's shell, it also tells the sous.
    #[command(group(clap::ArgGroup::new("reply").required(true).args(["choice", "text"])))]
    Answer {
        question: board::QuestionId,
        /// The 1-based option the head chef picked.
        #[arg(long, value_name = "N")]
        choice: Option<usize>,
        /// The head chef's answer, in their own words.
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
    },
    /// Withdraw an open question; its history stays in the thread.
    Withdraw {
        question: board::QuestionId,
        /// Why it no longer needs an answer.
        #[arg(long, allow_hyphen_values = true)]
        reason: Option<String>,
    },
    /// List questions; open ones by default.
    List {
        /// Only the questions on this ask.
        #[arg(long, value_name = "ID")]
        ask: Option<board::AskId>,
        /// Which questions to list.
        #[arg(long, value_enum, default_value_t)]
        state: board::QuestionFilter,
    },
}

/// An answer to a peer ticket, to record on the replying kitchen's own board once queued.
struct Answer {
    own: PathBuf,
    kitchen: String,
    instance: PathBuf,
    /// The peer ticket being answered, as this kitchen knows it.
    original: String,
}

/// A peer ticket to record on the sender's own board once the receiver has queued it.
struct Peer {
    own: PathBuf,
    ask: board::AskId,
    kitchen: String,
    instance: PathBuf,
    /// The send's request ID.
    key: String,
}

/// An explainer link as the supervisor stores it: a URL as given, a path made absolute
/// against the caller's folder.
fn absolute_link(link: &str) -> Result<String> {
    if link.starts_with("https://") || link.starts_with("http://") {
        return Ok(link.into());
    }
    Ok(env::current_dir()?.join(link).display().to_string())
}

/// Who is calling, from the agent environment kitchen gives each agent it launches.
fn caller(root: &std::path::Path, home: &std::path::Path) -> Result<protocol::Caller> {
    let Ok(name) = env::var("KITCHEN_AGENT") else {
        return Ok(protocol::Caller::HeadChef);
    };
    let own = project::agent_instance(root)?;
    Ok(
        if name == "sous" && own.as_deref() == Some(fs::canonicalize(home)?.as_path()) {
            protocol::Caller::Sous
        } else {
            protocol::Caller::Agent(name)
        },
    )
}

fn home() -> Result<PathBuf> {
    let p = env::var_os("KITCHEN_HOME")
        .map(PathBuf::from)
        .unwrap_or(PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".kitchen"));
    fs::create_dir_all(&p)?;
    Ok(fs::canonicalize(p)?)
}
fn ensure_supervisor(home: &std::path::Path, exe: &std::path::Path) -> Result<()> {
    crate::runtime::socket_path(home, "control.sock")?;
    if platform::answers(home) {
        return Ok(());
    }
    // The supervisor refuses settings it can't read; checked here, the error is shown, not logged.
    settings::for_kitchen(home)?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("supervisor.log"))?;
    let mut command = Command::new(exe);
    command
        .arg("supervisor")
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
    if let Action::Roles { json: catalog } = &cli.command {
        let roles = if *catalog {
            claude::catalog()?
        } else {
            json!({"roles":claude::role_names()?})
        };
        return output(&roles, cli.pretty);
    }
    let root = home()?;
    if matches!(cli.command, Action::Ls) {
        return output(&project::list(&root)?, cli.pretty);
    }
    if matches!(cli.command, Action::Update) {
        return output(&update::run(&root)?, cli.pretty);
    }
    if matches!(cli.command, Action::Supervisor) {
        return supervisor::run(&PathBuf::from(env::var("KITCHEN_INSTANCE")?));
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
    if let Action::Board {
        digest,
        json,
        rex_session,
        select,
    } = cli.command
    {
        let form = match (digest, json) {
            (_, true) => board_ui::Form::Json,
            (true, _) => board_ui::Form::Digest,
            _ => board_ui::Form::Live(rex_session, select),
        };
        return board_ui::run(&home, caller(&root, &home)?, form, cli.pretty);
    }
    if matches!(cli.command, Action::Config) {
        return output(
            &serde_json::to_value(settings::for_kitchen(&home)?)?,
            cli.pretty,
        );
    }
    let mut warnings = Vec::new();
    let mut extra = serde_json::Map::new();
    let mut stopped = None;
    let mut peer = None;
    let mut answer = None;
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
                rex: (!detach)
                    .then(|| rex::here(|key| env::var(key).ok()))
                    .flatten(),
            }
        }
        Action::Close => {
            project::check_deletable(&root, &home)?;
            // With no supervisor running, close holds the lifecycle lock and the lock older
            // supervisors take, from before the on-close hook through deletion, so no open or
            // supervisor of any build starts in between.
            if let Some(lifecycle) = project::lock_for_open(&home)? {
                stopped = platform::lock_supervisor(&home)?.map(|own| (lifecycle, own));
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
            if backend != session::Backend::Claude {
                let capabilities = platform::request(&home, &Request::Wake)?;
                if !capabilities["backends"]
                    .as_array()
                    .is_some_and(|backends| backends.contains(&json!(backend)))
                {
                    bail!(
                        "The running supervisor doesn't support {backend:?} cooks. Restart it with this binary: kitchen close, then kitchen open. Closing forgets agents."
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
            title,
            reply_to,
            ask,
            new_ask,
            request_id,
        } => {
            if reply_to.is_some() && name != "sous" {
                bail!("--reply-to is for sous-to-sous answers only");
            }
            let text = match title {
                Some(title) => titled(&title, &text)?,
                None => text,
            };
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
            match &origin {
                // The sender's own board links its asks to the peer tickets it sends; the
                // receiving kitchen links the ticket to an ask of its own.
                Some(own) => {
                    let kitchen = project::read(&home)?.name;
                    let instance = fs::canonicalize(&home)?;
                    // A linked send records its link in a second request, so the receiver keeps
                    // its answer under a key. The check uses it too, so a retry passes it after
                    // the ask has closed.
                    let mut request_id = request_id;
                    if ask.is_some() && request_id.is_none() {
                        request_id = Some(uuid::Uuid::new_v4().simple().to_string());
                    }
                    let mut replay_only = false;
                    // The sender's running supervisor decided at start whether its board is on,
                    // whatever the settings say now, so it is asked. One too old to know the board
                    // answers UNSUPPORTED; then, as when it is stopped, a sender whose settings
                    // leave the board off, or can't be read, sends exactly as before the board.
                    let off = !settings::for_kitchen(own).is_ok_and(|s| s.board);
                    let check = platform::answers(own).then(|| {
                        platform::request(
                            own,
                            &Request::PeerTicket {
                                kitchen: kitchen.clone(),
                                instance: instance.clone(),
                                ask,
                                reply: reply_to.is_some(),
                                ticket: None,
                                request_id: request_id.clone().filter(|_| ask.is_some()),
                                answer_to: None,
                            },
                        )
                    });
                    let board = match check {
                        Some(Ok(check)) => {
                            replay_only = check["replay_only"] == true;
                            check["board"] == true
                        }
                        Some(Err(error)) if !(off && unanswered(&error)) => return Err(error),
                        _ if off => {
                            if ask.is_some() {
                                bail!("{BOARD_OFF_ASK}");
                            }
                            false
                        }
                        _ => {
                            let id = own.file_name().unwrap_or_default().to_string_lossy();
                            bail!(
                                "Refused: your kitchen's supervisor isn't running, so it can't check this ticket's --ask. Start it with kitchen --kitchen-id {} open --resume --detach, then send again.",
                                platform::quote(&id)
                            );
                        }
                    };
                    if let Some(original) = reply_to.clone().filter(|_| board) {
                        answer = Some(Answer {
                            own: own.clone(),
                            kitchen: kitchen.clone(),
                            instance: instance.clone(),
                            original,
                        });
                    }
                    let sender_ask = ask.filter(|_| board);
                    if let Some(ask) = sender_ask {
                        let key = request_id
                            .clone()
                            .expect("invariant: a linked send has a request ID");
                        peer = Some(Peer {
                            own: own.clone(),
                            ask,
                            kitchen,
                            instance,
                            key,
                        });
                    }
                    Request::Ticket {
                        name,
                        text,
                        origin,
                        reply_to,
                        ask: None,
                        new_ask,
                        request_id,
                        sender_ask,
                        replay_only,
                    }
                }
                None => Request::Ticket {
                    name,
                    text,
                    origin,
                    reply_to,
                    ask,
                    new_ask,
                    request_id,
                    sender_ask: None,
                    replay_only: false,
                },
            }
        }
        Action::Ask(action) => {
            let by = caller(&root, &home)?;
            match action {
                AskAction::Create {
                    title,
                    parent,
                    rank,
                    request_id,
                } => Request::AskCreate {
                    title,
                    parent,
                    rank,
                    request_id,
                    by,
                },
                AskAction::Update {
                    ask,
                    title,
                    parent,
                    root: top,
                    rank,
                    done,
                    reopen,
                    drop,
                    explainer,
                    no_explainer,
                } => Request::AskUpdate {
                    ask,
                    changes: board::AskChanges {
                        title,
                        parent: if top { Some(None) } else { parent.map(Some) },
                        rank,
                        state: if done {
                            Some(board::StateChange::Done)
                        } else if reopen {
                            Some(board::StateChange::Reopen)
                        } else {
                            drop.map(board::StateChange::Drop)
                        },
                        explainer: if no_explainer {
                            Some(None)
                        } else {
                            explainer
                                .map(|link| absolute_link(&link))
                                .transpose()?
                                .map(Some)
                        },
                    },
                    by,
                },
                AskAction::List { state } => Request::AskList { state },
                AskAction::Thread { ask } => Request::AskThread { ask },
                AskAction::RefreshExplainer { ask } => Request::AskRefreshExplainer {
                    ask,
                    by,
                    history: None,
                },
                AskAction::Relink { ticket, ask } => Request::TicketRelink { ticket, ask, by },
                AskAction::Message {
                    ask,
                    text,
                    request_id,
                } => Request::AskMessage {
                    ask,
                    text,
                    request_id,
                    by,
                    history: None,
                },
            }
        }
        Action::Question(action) => {
            let by = caller(&root, &home)?;
            match action {
                QuestionAction::File {
                    ask,
                    text,
                    options,
                    recommend,
                    request_id,
                } => Request::QuestionFile {
                    ask,
                    text,
                    options: options
                        .chunks(2)
                        .map(|pair| board::Choice {
                            label: pair[0].clone(),
                            reason: pair[1].clone(),
                        })
                        .collect(),
                    recommend,
                    request_id,
                    by,
                },
                QuestionAction::Answer {
                    question,
                    choice,
                    text,
                } => Request::QuestionAnswer {
                    question,
                    reply: match (choice, text) {
                        (Some(n), _) => board::Reply::Choice(n),
                        (None, text) => board::Reply::Text(text.unwrap_or_default()),
                    },
                    by,
                    history: None,
                },
                QuestionAction::Withdraw { question, reason } => Request::QuestionWithdraw {
                    question,
                    reason,
                    by,
                },
                QuestionAction::List { ask, state } => Request::QuestionList { ask, state },
            }
        }
        Action::Reports { ack } => Request::Reports { ack },
        Action::Attach { name } => Request::Attach { name },
        Action::Status { metadata: true, .. } => Request::StatusMetadata,
        Action::Status { full, .. } => Request::Status { full },
        Action::Release { name } => Request::Release { name },
        Action::Peek { name, full } => Request::Peek { name, full },
        Action::Press { name, key, expect } => Request::Press { name, key, expect },
        Action::Type { name, text, expect } => Request::Type { name, text, expect },
        Action::Hook
        | Action::Supervisor
        | Action::Roles { .. }
        | Action::Ls
        | Action::Update
        | Action::Board { .. }
        | Action::Config => {
            unreachable!()
        }
    };
    // A stopped kitchen still has saved agents, and possibly leftover agent processes or a Codex
    // thread. Close stops and retires them here as its supervisor would, without delivering a
    // queued ticket first.
    let mut response = match stopped {
        Some(_locks) => supervisor::close_stopped(&home)?,
        None => platform::request(&home, &request)?,
    };
    if let (Some(peer), Some(ticket)) = (peer, response["ticket"].as_str()) {
        // A receiver that kept the request ID names it; one that didn't would queue a resend
        // again, so the sender's board keeps the ID to refuse one.
        let kept = response["request_id"] == json!(peer.key);
        let record = Request::PeerTicket {
            kitchen: peer.kitchen.clone(),
            instance: peer.instance,
            ask: Some(peer.ask),
            reply: false,
            ticket: Some(ticket.into()),
            request_id: (!kept).then_some(peer.key),
            answer_to: None,
        };
        match platform::request(&peer.own, &record) {
            Ok(linked) if linked["linked_elsewhere"] == true => warnings.push(format!(
                "Ticket {ticket} was queued in {} and is already linked to ask {} on your board, so it stays linked there. Nothing to retry.",
                peer.kitchen,
                linked["ask"].as_str().unwrap_or_default()
            )),
            Ok(_) => {}
            // The receiver may not keep the key by the time a resend arrives, so none is advised.
            Err(error) => warnings.push(format!(
                "Ticket {ticket} was queued in {}; only your board's link to it under {} failed: {error:#}. Don't send it again.",
                peer.kitchen, peer.ask
            )),
        }
    }
    if let (Some(answer), Some(ticket)) = (answer, response["ticket"].as_str()) {
        let record = Request::PeerTicket {
            kitchen: answer.kitchen.clone(),
            instance: answer.instance,
            ask: None,
            reply: true,
            ticket: Some(ticket.into()),
            request_id: None,
            answer_to: Some(answer.original),
        };
        if let Err(error) = platform::request(&answer.own, &record) {
            warnings.push(format!(
                "The answer was queued in {} as ticket {ticket}, but your board couldn't record it: {error:#}",
                answer.kitchen
            ));
        }
    }
    // A supervisor from an older build closes without deleting the kitchen or saying whether it did.
    if response["closed"] == true
        && response.get("deleted").is_none()
        && home.join("project.json").exists()
    {
        let id = home.file_name().unwrap_or_default().to_string_lossy();
        warnings.push(format!(
            "The kitchen wasn't deleted: its supervisor is from an older build. Run kitchen close --kitchen-id {id} again."
        ));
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

/// An error as one line of plain text. Errors quote titles, names and other text people typed,
/// so newlines and terminal control sequences become spaces rather than reaching the terminal.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Free-text options take values that start with a hyphen, so `ask update A1 --title --done`
/// would title the ask "--done" and never mark it done. A value that is exactly one of the
/// command's own flags is refused instead; `--title=--done` still sets that text.
/// A standalone word of `kitchen ticket` that looks like a flag but is none, as a typo such as
/// `--titel` does: without `--` before it, it would be queued as the ticket's text.
fn flag_shaped_text(command: &clap::Command, flags: &[String], words: &[String]) -> Option<String> {
    let mut name = None;
    let mut words = words.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            return None;
        }
        let long = word
            .strip_prefix("--")
            .map(|rest| rest.split_once('=').map_or(rest, |(name, _)| name))
            .and_then(|long| command.get_arguments().find(|a| a.get_long() == Some(long)));
        if let Some(arg) = long {
            if !word.contains('=') && arg.get_action().takes_values() {
                let count = arg.get_num_args().map_or(1, |n| n.min_values().max(1));
                words.nth(count - 1);
            }
            continue;
        }
        if word.len() > 1
            && word.starts_with('-')
            && !word.contains(char::is_whitespace)
            && !flags.contains(word)
        {
            let name = name.unwrap_or("NAME");
            return Some(format!(
                "{word} is not an option of kitchen ticket. To send it as the ticket's text, put -- before it: kitchen ticket {name} -- {word}"
            ));
        }
        if !word.starts_with('-') {
            name = name.or(Some(word.as_str()));
        }
    }
    None
}

fn swallowed_flag(args: &[String]) -> Option<String> {
    use clap::CommandFactory;
    let mut command = Cli::command();
    command.build();
    let mut at = 1;
    // Find the subcommand being run, skipping options and their values on the way.
    while let Some(word) = args.get(at) {
        if let Some(sub) = command.find_subcommand(word).cloned() {
            command = sub;
        } else if word.starts_with("--") && !word.contains('=') {
            let name = &word[2..];
            let takes = command
                .get_arguments()
                .find(|a| a.get_long() == Some(name))
                .is_some_and(|a| a.get_action().takes_values());
            at += usize::from(takes);
        } else if !word.starts_with('-') && command.has_subcommands() {
            return None;
        } else if !command.has_subcommands() {
            break;
        }
        at += 1;
        if !command.has_subcommands() {
            break;
        }
    }
    let flags: Vec<String> = command
        .get_arguments()
        .filter_map(|a| a.get_long())
        .map(|long| format!("--{long}"))
        .chain(["--help".into(), "-h".into()])
        .collect();
    if command.get_name() == "ticket"
        && let Some(problem) = flag_shaped_text(&command, &flags, &args[at.min(args.len())..])
    {
        return Some(problem);
    }
    for (i, word) in args.iter().enumerate().skip(at) {
        let Some(arg) = word.strip_prefix("--").and_then(|name| {
            command
                .get_arguments()
                .find(|a| a.get_long() == Some(name) && a.is_allow_hyphen_values_set())
        }) else {
            continue;
        };
        let count = arg.get_num_args().map_or(1, |n| n.min_values().max(1));
        for (n, value) in args.iter().skip(i + 1).take(count).enumerate() {
            if flags.contains(value) {
                // `--flag=value` gives a flag only its first value, so it helps only when there
                // is one.
                return Some(if count == 1 {
                    format!(
                        "{word} needs a value, but the next word is the flag {value}. Give {word} its value, or to use the text {value} itself, write {word}={value}."
                    )
                } else {
                    let names = arg
                        .get_value_names()
                        .map(|names| {
                            names
                                .iter()
                                .map(|n| n.as_str())
                                .collect::<Vec<_>>()
                                .join(" and ")
                        })
                        .unwrap_or_else(|| format!("{count} values"));
                    format!(
                        "{word} takes {names}, but value {} is the flag {value}. Give it all its values; a value can't be exactly one of this command's flags, so reword it, as in \"{value} flag\".",
                        n + 1
                    )
                });
            }
        }
    }
    None
}

fn main() {
    // The scans before parsing only look for flags, so a word that isn't UTF-8 is read lossily
    // there and left for clap to refuse.
    let words = || env::args_os().map(|a| a.to_string_lossy().into_owned());
    let mut args = words().skip(1);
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
    let args: Vec<String> = words().collect();
    if let Some(problem) = swallowed_flag(&args) {
        eprintln!("ERR_USAGE {}", one_line(&problem));
        std::process::exit(2);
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
            eprintln!("ERR_USAGE {}", one_line(&e.to_string()));
            std::process::exit(2);
        }
    };
    if let Err(e) = run(cli) {
        eprintln!("ERR_KITCHEN {}", one_line(&format!("{e:#}")));
        std::process::exit(1);
    }
}

/// The longest a ticket's --title may be, in characters.
const TITLE_MAX: usize = 60;

/// A ticket's text with `title` as its first line, then a blank line, then `text`.
fn titled(title: &str, text: &str) -> Result<String> {
    let title = title.trim();
    if title.is_empty() {
        bail!("Refused: --title is empty; give the ticket a few words, or leave --title out.");
    }
    if title.contains(['\n', '\r']) {
        bail!("Refused: a ticket title is one line; put the detail in the ticket text.");
    }
    let length = title.chars().count();
    if length > TITLE_MAX {
        bail!("Refused: the ticket title is {length} characters; keep it to {TITLE_MAX} or fewer.");
    }
    Ok(format!("{title}\n\n{text}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn errors_print_as_one_line_without_control_characters() {
        assert_eq!(
            super::one_line("Open asks: A1 \u{1b}[31mred\u{7}\nnext\ttab\u{9b}2J"),
            "Open asks: A1  [31mred  next tab 2J"
        );
    }
}
