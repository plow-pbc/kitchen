//! The experimental Antigravity CLI (`agy`) backend. agy's own TUI runs in the cook's pane, the
//! role reaches it as an always-on rule in a kitchen folder added to its workspace, and turn state
//! comes from the pane's OSC 7501 status tap.
mod scan;
mod signals;

pub use signals::Track;

use crate::session::{
    self, Adapter, Backend, Delivery, Events, Handle, Host, Launch, Lifecycle, Observed,
};
use crate::state::{Agent, State, Ticket};
use crate::{platform, settings::Permissions, tap};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

/// The agy release kitchen's pinned formats come from.
const TESTED: &str = "1.5.14";
/// What `agy models` prints when nobody is signed in.
const SIGN_IN: &str = "Please sign in to view available models";
/// The placeholder agy's composer shows until the first key, in place of a bare `>`.
const START_HINT: &str = "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
const ROLE_LINES: &str = "\nYou are running in Antigravity CLI. Tickets arrive as messages whose first line is `Kitchen ticket <id>`; your final reply to a ticket is its report. When a ticket names a tool or command, use exactly that one.\n";
const HOOK_EVENTS: [&str; 3] = ["SessionStart", "PreInvocation", "Stop"];
/// How long the empty composer must hold still before the cook counts as ready.
const SETTLE: Duration = Duration::from_millis(300);
/// How long agy's startup sign-in record may last before it means nobody is signed in.
const SIGN_IN_GRACE: Duration = Duration::from_secs(10);
/// How long agy may take to show a paste, or to take a ticket on Enter.
const CONFIRM: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Agy {
    warnings: Vec<String>,
    starting: HashMap<String, Startup>,
    /// The composer each ready cook has shown, sampled across ticks like readiness.
    settling: HashMap<String, Startup>,
    /// Cooks whose empty composer has settled, so a ticket can be pasted.
    submittable: std::collections::HashSet<String>,
    /// Pauses a failed submit raised, by execution.
    pauses: HashMap<String, String>,
    /// The tickets being typed into composers, by execution.
    typing: HashMap<String, Typing>,
    /// The agy hooks the supervisor read from the spool this tick, in spool order.
    pub spool: Vec<(PathBuf, serde_json::Value)>,
    /// agy's folder for transcripts, when not `~/.gemini/antigravity-cli`.
    pub cli: Option<PathBuf>,
}

/// A ticket kitchen has pasted, confirmed one step per tick: the composer shows its marker, then
/// Enter clears it.
struct Typing {
    marker: String,
    entered: bool,
    since: Instant,
}

/// What readiness has seen of a starting cook's pane, across supervisor ticks.
#[derive(Default)]
struct Startup {
    screen: Option<String>,
    /// When the current screen first showed the empty composer.
    settled: Option<Instant>,
    signing_in: Option<Instant>,
}

/// The environment agy's checks and its pane both run in: the supervisor's, without tmux's or a
/// parent session's variables, plus the cook's own.
fn environment(home: &Path, agent: &Agent) -> Result<BTreeMap<String, String>> {
    let valid = |k: &str| {
        k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let mut vars: BTreeMap<_, _> = env::vars()
        .filter(|(k, _)| {
            valid(k)
                && !["TMUX", "TMUX_PANE", "TERM"].contains(&k.as_str())
                && !session::SESSION_VARS.contains(&k.as_str())
        })
        .collect();
    vars.extend(session::environment(home, &agent.name, &agent.execution)?);
    vars.remove("KITCHEN_USER_STATUSLINE");
    vars.insert(tap::OSC_ENV.into(), "on".into());
    Ok(vars)
}

fn run(agy: &Path, vars: &BTreeMap<String, String>, args: &[String], cwd: &Path) -> Result<Output> {
    Command::new(agy)
        .env_clear()
        .envs(vars)
        .args(args)
        .current_dir(cwd)
        .output()
        .with_context(|| format!("can't run agy {}", args.join(" ")))
}

/// Why a command failed: its stderr, or else its exit status.
fn failure(output: &Output, what: &str) -> String {
    match String::from_utf8_lossy(&output.stderr).trim() {
        "" => format!("{what} exited with {}", output.status),
        stderr => stderr.to_owned(),
    }
}

/// The pane's launch through the hidden `kitchen agy-exec`, which runs agy with exactly `vars`
/// in `cwd`. The pane starts through a login shell, which may change HOME, USER, PATH or the
/// folder; agy still sees what its checks saw. The values travel in a private file, never in
/// arguments tmux shows.
fn pinned(
    home: &Path,
    agent: &Agent,
    vars: &BTreeMap<String, String>,
    agy: &Path,
    args: Vec<String>,
) -> Result<Vec<String>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = home
        .join("agents")
        .join(&agent.execution)
        .join("agy-env.json");
    let _ = fs::remove_file(&file);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &serde_json::to_vec(vars)?))
        .with_context(|| format!("can't write {}", file.display()))?;
    let mut argv = vec!["agy-exec".to_owned()];
    argv.extend(
        [home, Path::new(&agent.execution), &agent.cwd, agy].map(|p| p.display().to_string()),
    );
    argv.extend(args);
    Ok(argv)
}

/// The hidden `kitchen agy-exec HOME EXECUTION CWD PROGRAM ARGS…`: runs PROGRAM with only the
/// variables in that execution's handoff file, which it deletes first, plus the pane's TERM.
/// Like a Claude cook, agy gets the supervisor's whole environment.
pub fn exec(mut args: impl Iterator<Item = String>) -> anyhow::Error {
    use std::os::unix::process::CommandExt;
    let result = (|| -> Result<std::io::Error> {
        let mut next = || {
            args.next()
                .context("usage: kitchen agy-exec HOME EXECUTION CWD PROGRAM ARGS…")
        };
        let (home, execution, cwd, program) = (next()?, next()?, next()?, next()?);
        let file = handoff(Path::new(&home), &execution)?;
        let vars: BTreeMap<String, String> = serde_json::from_slice(&fs::read(&file)?)?;
        fs::remove_file(&file)?;
        let mut command = Command::new(program);
        command.env_clear().envs(vars).current_dir(cwd).args(args);
        if let Ok(term) = env::var("TERM") {
            command.env("TERM", term);
        }
        Ok(command.exec())
    })();
    match result {
        Ok(error) => error.into(),
        Err(error) => error,
    }
}

/// `<home>/agents/<execution>/agy-env.json`, resolved, if `home` is a kitchen under
/// `kitchens/` and the file is a regular file; anything else is refused untouched.
fn handoff(home: &Path, execution: &str) -> Result<PathBuf> {
    let refuse = || anyhow::anyhow!("{} has no agy handoff file for {execution}", home.display());
    let home = fs::canonicalize(home).map_err(|_| refuse())?;
    let single = Path::new(execution).components().count() == 1
        && matches!(
            Path::new(execution).components().next(),
            Some(std::path::Component::Normal(_))
        );
    let file = home.join("agents").join(execution).join("agy-env.json");
    let kitchens = home
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == "kitchens");
    // No link on the way may lead to another execution's folder.
    let regular = fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_file())
        && fs::canonicalize(home.join("agents").join(execution)).ok()
            == Some(home.join("agents").join(execution));
    if single && kitchens && home.join("project.json").is_file() && regular {
        Ok(file)
    } else {
        Err(refuse())
    }
}

/// The variables the host itself reads from a launch: where the tap goes, the window's name and
/// whether to tap. Every other value reaches agy through the handoff file only.
fn routing(vars: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let keys = ["KITCHEN_EXECUTION", "KITCHEN_AGENT", tap::OSC_ENV];
    vars.iter()
        .filter(|(k, _)| keys.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The pause for a status tap kitchen can't read any more; unpausing doesn't restart it.
fn tap_lost(name: &str) -> String {
    // Tests never run the real agy, which would use the head chef's account.
    let path = env::var_os("PATH").filter(|_| !cfg!(test));
    let version = program(&path.unwrap_or_default())
        .and_then(|p| {
            version(
                Command::new(p)
                    .arg("--version")
                    .output()
                    .map_err(Into::into),
            )
        })
        .unwrap_or_else(|e| format!("version unknown: {e:#}"));
    format!(
        "Kitchen lost agy's status output, so it can't tell when {name}'s turns start or end (agy {version}; kitchen was tested with {TESTED}). Check kitchen peek {name}. If it happens again, clock it out and hire it again."
    )
}

fn untested(version: Result<String>) -> Option<String> {
    match version {
        Ok(v) if v == TESTED => None,
        Ok(v) => Some(format!(
            "agy {v} is untested; kitchen was tested with {TESTED}. If the cook doesn't start or stays paused, use agy {TESTED}."
        )),
        Err(e) => Some(format!(
            "Can't read agy's version ({e:#}); kitchen was tested with {TESTED}."
        )),
    }
}

fn version(output: Result<Output>) -> Result<String> {
    let output = output?;
    match String::from_utf8_lossy(&output.stdout).trim() {
        v if output.status.success() && !v.is_empty() => Ok(v.to_owned()),
        _ => bail!("{}", failure(&output, "agy --version")),
    }
}

/// Reads `agy models`, which lists models only for a signed-in account.
fn signed_in(models: &Output) -> Result<()> {
    let stdout = String::from_utf8_lossy(&models.stdout);
    if stdout.contains(SIGN_IN) || String::from_utf8_lossy(&models.stderr).contains(SIGN_IN) {
        bail!("agy is not signed in; run agy once and sign in, then hire again.");
    }
    if !models.status.success() {
        bail!(
            "Can't check agy sign-in: {}. Run agy models to see why, then hire again.",
            failure(models, "agy models")
        );
    }
    if !stdout.lines().any(|line| line.contains('\t')) {
        bail!(
            "agy models lists no models for this account. Check its access or quota, then hire again."
        );
    }
    Ok(())
}

fn hook_command(home: &Path) -> String {
    format!(
        "{} hook --marker --agy",
        platform::quote(&home.join("bin/kitchen").to_string_lossy())
    )
}

/// Rewrites the cook's kitchen folder, which agy reads as part of its workspace: kitchen's hooks
/// and the role as an always-on rule.
fn write_folder(home: &Path, agent: &Agent) -> Result<PathBuf> {
    let dir = home.join("agents").join(&agent.execution).join("agy");
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(dir.join(".agents/rules"))?;
    let hook = json!([{"type":"command","command":hook_command(home),"timeout":10}]);
    let hooks: serde_json::Map<_, _> = HOOK_EVENTS
        .iter()
        .map(|e| (e.to_string(), hook.clone()))
        .collect();
    fs::write(
        dir.join(".agents/hooks.json"),
        serde_json::to_vec_pretty(&json!({ "kitchen": hooks }))?,
    )?;
    let role = fs::read_to_string(home.join(format!("plugin/roles/{}.md", agent.role)))?;
    fs::write(
        dir.join(".agents/rules/kitchen-role.md"),
        format!("---\ntrigger: always_on\n---\n{role}{ROLE_LINES}"),
    )?;
    Ok(dir)
}

/// The workspace flags: the kitchen folder, notes and wiki, and the session-only settings.
fn workspace(home: &Path, agent: &Agent, dirs: &[PathBuf; 3]) -> Result<Vec<String>> {
    let [dir, notes, wiki] = dirs.each_ref().map(|d| d.display().to_string());
    // Rules use agy's own `read_file(<dir>)` / `write_file(<dir>)` grammar, read from the agy
    // binary. agy accepts any rule string without complaint, so a rule it doesn't understand
    // would grant nothing; notes and wiki are trusted workspaces either way.
    let allow: Vec<_> = [&notes, &wiki]
        .iter()
        .flat_map(|d| [format!("read_file({d})"), format!("write_file({d})")])
        .collect();
    let mut settings = json!({
        "trustedWorkspaces": [agent.cwd.display().to_string(), &dir, &notes, &wiki],
        "permissions": {"allow": allow},
    });
    // agy's own default mode asks before risky commands; 1.5.14 names it with an empty value.
    if agent.permissions == Permissions::Auto {
        settings["agentMode"] = json!("");
    }
    let path = home
        .join("agents")
        .join(&agent.execution)
        .join("agy-settings.json");
    fs::write(&path, serde_json::to_vec_pretty(&settings)?)?;
    let mut args = Vec::new();
    for added in [dir, notes, wiki] {
        args.extend(["--add-dir".into(), added]);
    }
    args.extend(["--settings".into(), path.display().to_string()]);
    Ok(args)
}

/// The launch flags beyond the workspace: model, effort and permissions.
fn options(agent: &Agent) -> Vec<String> {
    let mut args = Vec::new();
    for (flag, value) in [("--model", &agent.model), ("--effort", &agent.effort)] {
        if let Some(value) = value {
            args.extend([flag.into(), value.clone()]);
        }
    }
    if agent.permissions == Permissions::Yolo {
        args.push("--dangerously-skip-permissions".into());
    }
    args
}

/// The row of agy's empty composer, when `screen` ends with it: a rule line, the prompt alone
/// (or its first-start placeholder), a rule line and the `? for shortcuts` footer.
fn empty_composer(screen: &str) -> Option<usize> {
    let lines: Vec<_> = screen.lines().collect();
    let [.., above, prompt, below, footer] = lines[..] else {
        return None;
    };
    let rule = |line: &str| !line.is_empty() && line.chars().all(|c| c == '─');
    (rule(above)
        && rule(below)
        && [">", START_HINT].contains(&prompt.trim_end())
        && footer.starts_with("? for shortcuts"))
    .then_some(lines.len() - 3)
}

/// Whether agy shows its default mode: a footer naming only the model and effort from its
/// banner, as in `? for shortcuts   Gemini 3.8 Flash · low` under `Gemini 3.8 Flash (Low)`.
/// Its other modes put their name first.
fn default_mode(screen: &str) -> bool {
    let footer = screen
        .lines()
        .last()
        .and_then(|f| f.strip_prefix("? for shortcuts  "));
    let Some((model, effort)) = footer.and_then(|f| f.trim().split_once(" · ")) else {
        return false;
    };
    // The banner's model line is two below its `Antigravity CLI <version>` line.
    let text = |l: &str| {
        l.trim_start_matches([' ', '▀', '▄'])
            .trim_end()
            .to_lowercase()
    };
    let lines: Vec<_> = screen.lines().map(text).collect();
    let banner = lines
        .iter()
        .position(|l| l.starts_with("antigravity cli "))
        .and_then(|i| lines.get(i + 2));
    !format!("{model}{effort}").contains('·')
        && banner == Some(&format!("{model} ({effort})").to_lowercase())
}

/// Refuses `kitchen press` input that would answer agy's open approval menu with anything but
/// its one-shot "Yes": option 3 of a command menu persists the approval to agy's own settings.
/// The open menu is a known question, the numbered options right below it and agy's
/// navigation hint; a menu kitchen can't read that way takes neither Enter nor a digit.
pub fn check_press(screen: &str, key: &str) -> Result<()> {
    let lines: Vec<_> = screen.lines().map(str::trim).collect();
    let hint = |l: &&str| l.starts_with("↑/↓ Navigate");
    if !lines.iter().any(hint) {
        return Ok(());
    }
    let one = lines
        .iter()
        .rposition(|l| *l == "Run this command?" || l.starts_with("Allow ") && l.ends_with('?'))
        .is_some_and(|question| {
            let rest = &lines[question + 1..];
            let options = rest
                .iter()
                .take_while(|l| {
                    l.trim_start_matches("> ")
                        .starts_with(|c: char| c.is_ascii_digit())
                })
                .count();
            let chosen: Vec<_> = rest[..options]
                .iter()
                .filter(|l| l.starts_with("> "))
                .collect();
            chosen.len() == 1
                && chosen[0].starts_with("> 1. ")
                && rest[options..]
                    .iter()
                    .find(|l| !l.is_empty())
                    .is_some_and(hint)
        });
    let digit = key.chars().all(|c| c.is_ascii_digit());
    if digit && key != "1" || (key == "Enter" || digit) && !one {
        bail!(
            "Refused: in agy's approval menu kitchen approves only option 1, which allows this one action. Select option 1, then press Enter."
        );
    }
    Ok(())
}

fn notice(a: &Agent, key: &str, text: String) -> (String, Lifecycle<'static>) {
    let key = format!("{}:{key}", a.execution);
    (
        a.name.clone(),
        Lifecycle::Notice {
            key,
            text,
            outcome: "blocked",
        },
    )
}

impl Agy {
    /// One readiness step for a starting cook. It reads the screen, then the cursor, then the tap,
    /// so a status change during the screen reads still counts.
    fn starting(
        &mut self,
        a: &Agent,
        host: &dyn Host,
        handle: &str,
    ) -> Option<(String, Lifecycle<'static>)> {
        let s = self.starting.entry(a.execution.clone()).or_default();
        let seen = match host.screen(handle, false) {
            Err(_) => Seen::Gone,
            Ok(screen) => {
                let row = empty_composer(&screen);
                let cursor =
                    row.is_some_and(|row| host.cursor(handle).ok() == Some((2, row as u16)));
                let status = match host.status(handle, 0) {
                    Ok(status) => status,
                    Err(e) => {
                        e.downcast_ref::<tap::TapError>()?;
                        let text = tap_lost(&a.name);
                        return Some(notice(a, "tap", text));
                    }
                };
                let last = status.records.last();
                Seen::Pane {
                    screen,
                    composer: cursor
                        && last.is_some_and(|r| {
                            matches!(r.state, tap::State::Idle | tap::State::Done)
                        }),
                    signing_in: last.is_some_and(|r| {
                        r.kind == Some(tap::Kind::Auth)
                            && r.msg.as_deref() == Some("Sign in required")
                    }),
                }
            }
        };
        let fact = match step(s, Instant::now(), seen) {
            Step::Wait => return None,
            // An Auto cook runs in agy's default mode, which asks before risky commands. The
            // footer is read once the screen has settled, and its model and mode arrive after
            // the rest of it.
            Step::Ready
                if a.permissions == Permissions::Auto
                    && !s.screen.as_deref().is_some_and(default_mode) =>
            {
                let screen = s.screen.as_deref().unwrap_or_default();
                let footer = screen.lines().last().unwrap_or_default().trim();
                if footer == "? for shortcuts" {
                    return None;
                }
                let text = format!(
                    "agy started {} without showing its default mode (its footer reads \"{footer}\"), so kitchen can't confirm it would ask before risky commands. Clock it out and hire it again.",
                    a.name
                );
                return Some(notice(a, "mode", text));
            }
            Step::Ready => Lifecycle::UiRead,
            Step::SignedOut => Lifecycle::Approval {
                id: "sign-in".into(),
                text: signals::signed_out(&a.name),
            },
            Step::Exited(text) => return Some(notice(a, "exited", text)),
        };
        self.starting.remove(&a.execution);
        Some((a.name.clone(), fact))
    }
}

/// The composer's first line, a `>` line below a full-width rule, and the rows down to the
/// rule below it. Narrower rules head the prompts echoed in the conversation above it.
fn composer(screen: &str) -> Option<(String, std::ops::Range<u16>)> {
    let lines: Vec<_> = screen.lines().collect();
    let rule = |line: &str| !line.is_empty() && line.chars().all(|c| c == '─');
    let width = lines
        .iter()
        .filter(|l| rule(l))
        .map(|l| l.chars().count())
        .max()?;
    let top = (1..lines.len()).rev().find(|&i| {
        rule(lines[i - 1]) && lines[i - 1].chars().count() == width && lines[i].starts_with('>')
    })?;
    let end = (top..lines.len()).find(|&i| rule(lines[i]))?;
    Some((lines[top].trim_end().to_owned(), top as u16..end as u16))
}

/// The spooled agy hooks, by execution and in spool order, and the files of hooks no agy cook
/// owns any more.
type Spool = HashMap<String, Vec<(PathBuf, serde_json::Value)>>;
fn spooled(events: Vec<(PathBuf, serde_json::Value)>, state: &State) -> (Spool, Vec<PathBuf>) {
    let (mut hooks, mut stale) = (Spool::new(), Vec::new());
    for (path, event) in events {
        let execution = event["execution"].as_str().unwrap_or_default();
        let owner = state
            .agents
            .values()
            .find(|a| a.backend == Backend::Agy && a.execution == execution);
        match owner {
            Some(a) if a.startup_deadline.is_some() => {}
            Some(_) if event["owned"] == true => hooks
                .entry(execution.to_owned())
                .or_default()
                .push((path, event["payload"].clone())),
            _ => stale.push(path),
        }
    }
    (hooks, stale)
}

/// What a readiness step read from a starting cook's pane.
enum Seen {
    Gone,
    Pane {
        screen: String,
        composer: bool,
        signing_in: bool,
    },
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    Ready,
    SignedOut,
    Exited(String),
}

/// Ready needs the same empty composer, with current idle or done evidence, for `SETTLE`; a
/// sign-in record that outlasts `SIGN_IN_GRACE` means nobody is signed in.
fn step(s: &mut Startup, now: Instant, seen: Seen) -> Step {
    let Seen::Pane {
        screen,
        composer,
        signing_in,
    } = seen
    else {
        return Step::Exited(match &s.screen {
            Some(screen) => {
                let lines: Vec<_> = screen.lines().collect();
                format!("agy exited before it was ready. Its last screen lines:\n{}", lines[lines.len().saturating_sub(10)..].join("\n"))
            }
            None => "agy exited before it was ready, and tmux has already removed its pane, so there are no screen lines to show.".into(),
        });
    };
    if !signing_in {
        s.signing_in = None;
    } else if now - *s.signing_in.get_or_insert(now) >= SIGN_IN_GRACE {
        return Step::SignedOut;
    }
    let same = s.screen.as_deref() == Some(&screen);
    s.screen = Some(screen);
    match s.settled {
        Some(since) if composer && same && now - since >= SETTLE => Step::Ready,
        Some(_) if composer && same => Step::Wait,
        _ => {
            s.settled = composer.then_some(now);
            Step::Wait
        }
    }
}

impl Agy {
    /// One step for a ready cook: the screen and cursor first, then its new status records and
    /// hooks, then the ticket being typed, then whether its composer has settled empty for a
    /// ticket. Returns the facts and the spooled hooks they consumed.
    fn running(
        &mut self,
        home: &Path,
        a: &Agent,
        host: &dyn Host,
        handle: &str,
        hooks: Vec<(PathBuf, serde_json::Value)>,
    ) -> (Events<'static>, Vec<PathBuf>) {
        let now = crate::pause::now();
        let screen = host.screen(handle, false).ok();
        let cursor = screen
            .as_deref()
            .and_then(empty_composer)
            .is_some_and(|row| host.cursor(handle).ok() == Some((2, row as u16)));
        let saved = a.agy.clone().unwrap_or_default();
        let mut track = saved.clone();
        if track.pane != handle {
            track = Track {
                pane: handle.into(),
                spool: track.spool,
                ..Track::default()
            };
        }
        let cli = self.cli.clone().unwrap_or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".gemini/antigravity-cli")
        });
        let hooks_file = home
            .join("agents")
            .join(&a.execution)
            .join("agy/.agents/hooks.json");
        let mut signals = signals::Signals::new(a, track, cli, hooks_file);
        let mut events = Vec::new();
        let mut quiet = false;
        let records = match host.status(handle, signals.track.offset) {
            Ok(status) => {
                signals.track.offset = status.offset;
                // agy's idle often follows its done a moment later, and says it's still idle.
                quiet = status.records.iter().all(|r| r.state == tap::State::Idle);
                status.records
            }
            Err(e) => {
                if e.downcast_ref::<tap::TapError>().is_some() && a.paused.is_none() {
                    let text = tap_lost(&a.name);
                    events.push(notice(a, "tap", text));
                }
                Vec::new()
            }
        };
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        let (old, new): (Vec<_>, Vec<_>) = hooks
            .into_iter()
            .partition(|(p, _)| name(p) <= signals.track.spool);
        let payloads: Vec<_> = new.iter().map(|(_, v)| v.clone()).collect();
        signals.batch(&records, &payloads, now);
        signals.tick(now);
        let mut receipts: Vec<_> = old.into_iter().map(|(p, _)| p).collect();
        for (path, _) in new.into_iter().take(signals.used) {
            signals.track.spool = name(&path);
            receipts.push(path);
        }
        let idle = signals.track.idle
            && signals.track.turn.is_none()
            && a.active.is_none()
            && !a.busy
            && a.paused.is_none()
            && a.blocked.is_none();
        let track = std::mem::take(&mut signals.track);
        events.extend(signals.events);
        if let Some(text) = self.pauses.remove(&a.execution) {
            events.push(notice(a, "submit", text));
        }
        events.extend(self.typed(a, host, handle, screen.as_deref(), quiet, &track));
        let settle = self.settling.entry(a.execution.clone()).or_default();
        let ready = screen.is_some_and(|screen| {
            step(
                settle,
                Instant::now(),
                Seen::Pane {
                    screen,
                    composer: idle && cursor,
                    signing_in: false,
                },
            ) == Step::Ready
        });
        if ready {
            self.submittable.insert(a.execution.clone());
        } else {
            self.submittable.remove(&a.execution);
        }
        if track != saved || a.agy.is_none() {
            events.push((a.name.clone(), Lifecycle::AgyCheckpoint(Box::new(track))));
        }
        (events, receipts)
    }
    /// The next step of the ticket being typed into `a`'s composer: Enter once the composer shows
    /// the ticket's marker, then done once it clears or agy opens the ticket's turn. A step that
    /// doesn't happen within `CONFIRM` reports the ticket interrupted.
    fn typed(
        &mut self,
        a: &Agent,
        host: &dyn Host,
        handle: &str,
        screen: Option<&str>,
        quiet: bool,
        track: &Track,
    ) -> Events<'static> {
        let Some(typing) = self.typing.get_mut(&a.execution) else {
            return Vec::new();
        };
        let composer = screen
            .and_then(composer)
            .filter(|(line, _)| *line == typing.marker);
        let accepted =
            track.turn.as_ref().and_then(|t| t.line.as_deref()) == Some(&typing.marker[2..]);
        let late = typing.since.elapsed() >= CONFIRM;
        let unshown = "agy didn't show the pasted ticket, so it wasn't sent; an unsent draft may be left in the pane";
        let failure = match (typing.entered, composer) {
            _ if a.active.is_none() || accepted => None,
            // Enter needs the same evidence as the paste: a quiet tap and the cursor in the
            // composer that shows the ticket.
            (false, _) if !quiet => Some((unshown.into(), true)),
            (false, Some((_, rows))) => match host.cursor(handle) {
                Err(_) => Some((unshown.into(), true)),
                Ok((_, row)) if !rows.contains(&row) && !late => return Vec::new(),
                Ok((_, row)) if !rows.contains(&row) => Some((unshown.into(), true)),
                Ok(_) => match host.press(handle, "Enter") {
                    Ok(()) => {
                        (typing.entered, typing.since) = (true, Instant::now());
                        return Vec::new();
                    }
                    Err(e) => Some((
                        format!(
                            "kitchen couldn't press Enter in agy ({e:#}), so the ticket wasn't sent; an unsent draft may be left in the pane"
                        ),
                        true,
                    )),
                },
            },
            (false, None) if late => Some((unshown.into(), true)),
            (true, Some(_)) if late => Some((signals::unacknowledged(&a.name), false)),
            (true, None) => None,
            _ => return Vec::new(),
        };
        self.typing.remove(&a.execution);
        let Some((text, draft)) = failure else {
            return Vec::new();
        };
        let mut events = vec![(
            a.name.clone(),
            Lifecycle::Reported {
                ticket: a.active.clone().unwrap(),
                text,
                outcome: "interrupted",
            },
        )];
        if draft {
            events.push(notice(a, "submit", unsent(&a.name)));
        }
        events
    }
}

/// The pause after kitchen may have left part of a ticket in a cook's composer.
fn unsent(name: &str) -> String {
    format!(
        "The ticket wasn't sent, and an unsent draft may be left in the pane. Check kitchen peek {name}, clear the draft, run kitchen unpause {name}, then ticket the work again."
    )
}

fn program(path: &std::ffi::OsStr) -> Result<PathBuf> {
    platform::find_executable("agy", path).with_context(|| {
        format!(
            "agy isn't on PATH ({}). Install Antigravity CLI, then hire again.",
            path.to_string_lossy()
        )
    })
}

impl Adapter for Agy {
    fn hire(&mut self, home: &Path, _: &State, agent: &mut Agent) -> Result<Option<Launch>> {
        if agent.name == "sous" {
            bail!("the sous must use Claude");
        }
        let vars = environment(home, agent)?;
        let agy = program(vars.get("PATH").map_or("".as_ref(), |p| p.as_ref()))?;
        let here = |args: &[&str]| {
            run(
                &agy,
                &vars,
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
                &agent.cwd,
            )
        };
        let mut warnings: Vec<_> = untested(version(here(&["--version"])))
            .into_iter()
            .collect();
        signed_in(&here(&["models"])?)?;
        let plugins = here(&["plugin", "list", "--json"])
            .map_err(|e| format!("{e:#}"))
            .and_then(|o| {
                o.status
                    .success()
                    .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
                    .ok_or_else(|| failure(&o, "agy plugin list --json"))
            });
        let gemini = PathBuf::from(vars.get("HOME").context("HOME is not set")?).join(".gemini");
        warnings.extend(scan::global_tools(&gemini, plugins));
        // Only agy names the conversation, once it starts.
        agent.session = None;
        let launch = self.launch(home, agent, false).inspect_err(|_| {
            let _ = fs::remove_dir_all(home.join("agents").join(&agent.execution));
        })?;
        self.warnings = warnings;
        Ok(Some(launch))
    }
    fn reopen(&mut self, _: &Path, _: &State, _: &Agent) -> Result<()> {
        Ok(())
    }
    fn launch(&mut self, home: &Path, agent: &Agent, resume: bool) -> Result<Launch> {
        if resume {
            bail!(
                "agy cooks can't resume their conversation in this kitchen build, so {} stays stopped and keeps its queued tickets. Clock it out and hire it again to start a new conversation.",
                agent.name
            );
        }
        let vars = environment(home, agent)?;
        let agy = program(vars.get("PATH").map_or("".as_ref(), |p| p.as_ref()))?;
        scan::global_hooks(
            &PathBuf::from(vars.get("HOME").context("HOME is not set")?).join(".gemini"),
        )?;
        let dir = write_folder(home, agent)?;
        let [notes, wiki] = session::shared_dirs(home)?;
        let dirs = [dir, notes, wiki];
        let user = vars.get("USER").cloned().or_else(platform::account_name).context(
            "Can't find your user name, which agy uses for its personal folder. Set USER, then hire again.",
        )?;
        let roots: Vec<_> = std::iter::once(agent.cwd.clone())
            .chain(dirs.iter().cloned())
            .collect();
        scan::project(&roots, &dirs[0], &user)?;
        let mut args = workspace(home, agent, &dirs)?;
        let listing = run(
            &agy,
            &vars,
            &[args.clone(), vec!["-p".into(), "/hooks".into()]].concat(),
            &agent.cwd,
        )?;
        if !listing.status.success() {
            bail!(
                "Can't check agy hooks: {}. Run agy -p /hooks to see why, then hire again.",
                failure(&listing, "agy -p /hooks")
            );
        }
        let ours = hook_command(home);
        let expected: Vec<_> = HOOK_EVENTS
            .iter()
            .map(|e| format!("kitchen\tenabled\t{e}\t-\tcommand\t{ours}"))
            .collect();
        scan::hooks(&String::from_utf8_lossy(&listing.stdout), &expected)?;
        args.extend(options(agent));
        let env = routing(&vars);
        Ok(Launch {
            program: home.join("bin/kitchen").display().to_string(),
            args: pinned(home, agent, &vars, &agy, args)?,
            env,
            cwd: agent.cwd.clone(),
        })
    }
    fn turns_outlive_ui(&self) -> bool {
        false
    }
    fn accepts_tickets(&self, agent: &Agent) -> bool {
        self.submittable.contains(&agent.execution)
    }
    fn deliver(&mut self, _: &Path, _: &Agent, _: &Ticket) -> Result<Option<String>> {
        bail!("invariant: agy tickets are submitted through the pane")
    }
    /// Pastes the ticket under its marker line into the empty composer that `observe` saw
    /// settle, if the screen, cursor and tap still show it; `observe` then presses Enter once
    /// the composer shows the marker. The ticket is delivered once agy's turn opens with it.
    fn submit(&mut self, _: &Path, host: &dyn Host, agent: &Agent, t: &Ticket) -> Result<Delivery> {
        let Handle::Hosted(h) = &agent.handle else {
            bail!("invariant: agy cooks run in a hosted pane");
        };
        self.submittable.remove(&agent.execution);
        let settled = self
            .settling
            .get(&agent.execution)
            .and_then(|s| s.screen.as_ref());
        let track = agent.agy.clone().unwrap_or_default();
        let ready = (|| -> Result<bool> {
            let screen = host.screen(h, false)?;
            let row = empty_composer(&screen).map(|row| (2, row as u16));
            Ok(settled == Some(&screen)
                && row.is_some()
                && Some(host.cursor(h)?) == row
                && track.pane == *h
                && track.idle
                && host.status(h, track.offset)?.records.is_empty())
        })();
        if !matches!(ready, Ok(true)) {
            return Ok(Delivery::NotReady);
        }
        let marker = format!("Kitchen ticket {}", crate::state::short(&t.id));
        // A long body collapses into a placeholder, so the marker goes in its own paste and line.
        let typed = host
            .paste(h, &marker)
            .and_then(|()| host.newline(h))
            .and_then(|()| host.paste(h, &t.text));
        if let Err(e) = typed {
            self.pauses
                .insert(agent.execution.clone(), unsent(&agent.name));
            bail!(
                "kitchen couldn't paste the ticket into agy ({e:#}), so it wasn't sent; an unsent draft may be left in the pane"
            );
        }
        let typing = Typing {
            marker: format!("> {marker}"),
            entered: false,
            since: Instant::now(),
        };
        self.typing.insert(agent.execution.clone(), typing);
        Ok(Delivery::Pending)
    }
    fn poll(&mut self, _: &Path, _: &State) -> Result<Events<'static>> {
        Ok(vec![])
    }
    fn observe(&mut self, home: &Path, host: &dyn Host, state: &State) -> Result<Observed> {
        let mut events = Vec::new();
        let mut seen = Vec::new();
        let (mut hooks, mut receipts) = spooled(std::mem::take(&mut self.spool), state);
        for a in state.agents.values() {
            let Handle::Hosted(handle) = &a.handle else {
                continue;
            };
            if a.backend != Backend::Agy {
                continue;
            }
            seen.push(a.execution.clone());
            if a.startup_deadline.is_some() {
                if a.paused.is_none() {
                    events.extend(self.starting(a, host, handle));
                }
                continue;
            }
            let hooks = hooks.remove(&a.execution).unwrap_or_default();
            let (facts, consumed) = self.running(home, a, host, handle, hooks);
            events.extend(facts);
            receipts.extend(consumed);
        }
        for map in [&mut self.starting, &mut self.settling] {
            map.retain(|execution, _| seen.contains(execution));
        }
        self.typing.retain(|execution, _| seen.contains(execution));
        self.submittable
            .retain(|execution| seen.contains(execution));
        Ok(Observed { events, receipts })
    }
    fn warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    const START: &str = include_str!("../tests/agy-1.5.14/screen-start.txt");

    fn agent(home: &Path, json: serde_json::Value) -> Agent {
        let mut base = json!({"name":"gem","role":"eng","cwd":home,"execution":"x1","backend":"agy","handle":"Starting","socket":null,"ready":false,"busy":false});
        base.as_object_mut()
            .unwrap()
            .extend(json.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn launch_flags_settings_and_kitchen_folder() {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap().join("kh/kitchens/k1");
        fs::create_dir_all(home.join("plugin/roles")).unwrap();
        fs::create_dir_all(home.join("agents/x1/agy/stale")).unwrap();
        fs::write(home.join("plugin/roles/eng.md"), "ROLE TEXT\n").unwrap();
        fs::write(
            home.join("project.json"),
            json!({"name":"k","cwd":home}).to_string(),
        )
        .unwrap();
        let a = agent(
            &home,
            json!({"model":"gemini-3.8-flash-low","effort":"max","permissions":"yolo"}),
        );
        let folder = write_folder(&home, &a).unwrap();
        assert!(!folder.join("stale").exists());
        let [notes, wiki] = session::shared_dirs(&home).unwrap();
        let dirs = [folder.clone(), notes.clone(), wiki.clone()];
        let mut args = workspace(&home, &a, &dirs).unwrap();
        args.extend(options(&a));
        let settings = home.join("agents/x1/agy-settings.json");
        let d = |p: &Path| p.display().to_string();
        assert_eq!(
            args,
            [
                "--add-dir",
                &d(&folder),
                "--add-dir",
                &d(&notes),
                "--add-dir",
                &d(&wiki),
                "--settings",
                &d(&settings),
                "--model",
                "gemini-3.8-flash-low",
                "--effort",
                "max",
                "--dangerously-skip-permissions",
            ]
        );
        let kitchen = platform::quote(&d(&home.join("bin/kitchen")));
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({
                "trustedWorkspaces": [d(&home), d(&folder), d(&notes), d(&wiki)],
                "permissions": {"allow": [format!("read_file({})", d(&notes)), format!("write_file({})", d(&notes)), format!("read_file({})", d(&wiki)), format!("write_file({})", d(&wiki))]},
            })
        );
        let hooks: serde_json::Value =
            serde_json::from_slice(&fs::read(folder.join(".agents/hooks.json")).unwrap()).unwrap();
        let hook = json!([{"type":"command","command":format!("{kitchen} hook --marker --agy"),"timeout":10}]);
        assert_eq!(
            hooks,
            json!({"kitchen":{"SessionStart":hook,"PreInvocation":hook,"Stop":hook}})
        );
        let rule = fs::read_to_string(folder.join(".agents/rules/kitchen-role.md")).unwrap();
        assert!(
            rule.starts_with(
                "---\ntrigger: always_on\n---\nROLE TEXT\n\nYou are running in Antigravity CLI."
            ),
            "{rule}"
        );
        assert_eq!(
            options(&agent(&home, json!({"permissions":"auto"}))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn models_and_effort_map_for_agy() {
        assert_eq!(
            Backend::Agy
                .model(Some("gemini-3.8-flash-low"))
                .unwrap()
                .as_deref(),
            Some("gemini-3.8-flash-low")
        );
        for shorthand in ["astra", "fable", "sonnet", "opus"] {
            assert!(Backend::Agy.model(Some(shorthand)).is_err(), "{shorthand}");
        }
        assert_eq!(Backend::Agy.effort(Some("ultra")).as_deref(), Some("max"));
        assert_eq!(Backend::Agy.effort(Some("low")).as_deref(), Some("low"));
    }

    #[test]
    fn the_sous_cannot_be_an_agy_agent() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = agent(dir.path(), json!({"name":"sous"}));
        let error = Agy::default()
            .hire(dir.path(), &State::default(), &mut a)
            .unwrap_err();
        assert_eq!(error.to_string(), "the sous must use Claude");
    }

    #[test]
    fn start_errors_name_their_cause() {
        let error = program("/nonexistent".as_ref()).unwrap_err().to_string();
        assert_eq!(
            error,
            "agy isn't on PATH (/nonexistent). Install Antigravity CLI, then hire again."
        );
        let models = "Fetching available models...\ngemini-3.8-flash-low\tGemini 3.8 Flash (Low)\n";
        signed_in(&output(0, models, "")).unwrap();
        for (out, want) in [
            (
                output(1, "", "network down\n"),
                "Can't check agy sign-in: network down. Run agy models to see why, then hire again.",
            ),
            (
                output(2, "", ""),
                "Can't check agy sign-in: agy models exited with exit status: 2. Run agy models to see why, then hire again.",
            ),
            (
                output(0, "Fetching available models...\n", ""),
                "agy models lists no models for this account. Check its access or quota, then hire again.",
            ),
            (
                output(
                    1,
                    "Please sign in to view available models. Launch the CLI without arguments to sign in.\n",
                    "",
                ),
                "agy is not signed in; run agy once and sign in, then hire again.",
            ),
        ] {
            assert_eq!(signed_in(&out).unwrap_err().to_string(), want);
        }
    }

    #[test]
    fn other_agy_versions_warn() {
        assert_eq!(untested(version(Ok(output(0, "1.5.14\n", "")))), None);
        assert_eq!(
            untested(version(Ok(output(0, "1.6.0\n", "")))).unwrap(),
            "agy 1.6.0 is untested; kitchen was tested with 1.5.14. If the cook doesn't start or stays paused, use agy 1.5.14."
        );
        assert_eq!(
            untested(version(Ok(output(1, "", "boom")))).unwrap(),
            "Can't read agy's version (boom); kitchen was tested with 1.5.14."
        );
    }

    #[test]
    fn the_checks_and_the_pane_share_one_environment() {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap().join("kh/kitchens/k1");
        fs::create_dir_all(home.join("agents/x1")).unwrap();
        fs::write(
            home.join("project.json"),
            json!({"name":"k","cwd":home}).to_string(),
        )
        .unwrap();
        let a = agent(&home, json!({}));
        let vars = environment(&home, &a).unwrap();
        for key in ["HOME", "USER", "PATH"] {
            assert_eq!(vars.get(key).cloned(), env::var(key).ok(), "{key}");
        }
        for key in [
            "TMUX",
            "TMUX_PANE",
            "TERM",
            "CLAUDECODE",
            "KITCHEN_USER_STATUSLINE",
        ] {
            assert!(!vars.contains_key(key), "{key}");
        }
        assert_eq!(vars[tap::OSC_ENV], "on");
        let argv = pinned(&home, &a, &vars, Path::new("/x/agy"), vec!["--flag".into()]).unwrap();
        let file = home.join("agents/x1/agy-env.json");
        assert_eq!(
            argv,
            [
                "agy-exec",
                &home.display().to_string(),
                "x1",
                &home.display().to_string(),
                "/x/agy",
                "--flag"
            ]
        );
        let written: BTreeMap<String, String> =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(written, vars);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn press_answers_the_permission_menu_only_with_its_one_shot_yes() {
        let menu = fs::read_to_string("tests/agy-1.5.14/screen-permission.txt").unwrap();
        check_press(&menu, "Enter").unwrap();
        check_press(&menu, "1").unwrap();
        for key in ["3", "2"] {
            assert!(
                check_press(&menu, key)
                    .unwrap_err()
                    .to_string()
                    .starts_with("Refused: ")
            );
        }
        let third = menu
            .replace("> 1. Yes", "  1. Yes")
            .replace("  3. Yes", "> 3. Yes");
        assert!(check_press(&third, "Enter").is_err());
        check_press("no menu here", "3").unwrap();
        // Only the open menu counts, not a "> 1. Yes" echoed above it.
        let stray = third.replace(
            "> Use your shell",
            "> 1. Yes, run command\n> Use your shell",
        );
        assert!(check_press(&stray, "Enter").is_err());
        let create = fs::read_to_string("tests/agy-1.5.14/screen-allow.txt").unwrap();
        check_press(&create, "Enter").unwrap();
        assert!(check_press(&create, "2").is_err());
        let second = create
            .replace("> 1. Yes", "  1. Yes")
            .replace("  2. No", "> 2. No");
        assert!(check_press(&second, "Enter").is_err());
        // A menu whose question kitchen can't see, or doesn't know, is refused.
        let lines: Vec<_> = create.lines().collect();
        let clipped = lines[lines.len() - 5..].join("\n");
        let unknown = create.replace("Allow creation of this file?", "Proceed?");
        for menu in [clipped, unknown] {
            assert!(check_press(&menu, "Enter").is_err(), "{menu}");
            assert!(check_press(&menu, "1").is_err(), "{menu}");
        }
    }

    /// A pane that shows `screen` and has printed `records`.
    struct Pane(String, Vec<&'static str>);
    impl Host for Pane {
        fn start(&mut self, _: &Launch) -> Result<String> {
            unimplemented!()
        }
        fn alive(&mut self, _: &str) -> bool {
            true
        }
        fn stop(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn view(&self, _: &str) -> String {
            String::new()
        }
        fn close(&mut self) -> Result<()> {
            Ok(())
        }
        fn screen(&self, _: &str, _: bool) -> Result<String> {
            Ok(self.0.clone())
        }
        fn cursor(&self, _: &str) -> Result<(u16, u16)> {
            Ok((2, empty_composer(&self.0).unwrap_or(0) as u16))
        }
        fn status(&self, _: &str, _: u64) -> Result<tap::Tap> {
            let records = self.1.iter().map(|r| tap::parse(r).unwrap()).collect();
            Ok(tap::Tap { records, offset: 0 })
        }
    }

    #[test]
    fn an_auto_cook_is_ready_only_in_agys_default_mode() {
        let dir = tempfile::tempdir().unwrap();
        let a = agent(dir.path(), json!({}));
        let default = fs::read_to_string("tests/agy-1.5.14/screen-default.txt").unwrap();
        let footer = default.lines().last().unwrap().to_owned();
        let idle = vec!["state=idle:app=antigravity"];
        // What a settled screen gives: ready, refused, or a wait for the footer to fill in.
        let settled = |screen: String| {
            let mut agy = Agy::default();
            let s = agy.starting.entry("x1".into()).or_default();
            (s.screen, s.settled) = (Some(screen.clone()), Some(Instant::now() - SETTLE));
            match agy.starting(&a, &Pane(screen, idle.clone()), "%1") {
                Some((_, Lifecycle::UiRead)) => "ready",
                Some((_, Lifecycle::Notice { key, .. })) if key == "x1:mode" => "refused",
                None => "wait",
                _ => "other",
            }
        };
        assert_eq!(settled(default.clone()), "ready");
        assert_eq!(settled(START.into()), "refused");
        for (right, want) in [
            ("turbo · Gemini 3.8 Flash · low", "refused"),
            ("Gemini 3.8 Flash", "refused"),
            ("Gemini 3.9 Pro · low", "refused"),
            ("", "wait"),
        ] {
            let screen = default.replace(&footer, &format!("? for shortcuts{right:>100}"));
            // Only agy's banner names the model, not a folder that happens to.
            let folder = screen.replace("/tmp/cook", "/tmp/Gemini 3.9 Pro (low)");
            assert_eq!(settled(folder), want, "{right} in a folder");
            assert_eq!(settled(screen), want, "{right}");
        }
    }

    #[test]
    fn a_sign_in_that_outlasts_startup_says_who_signs_in_and_how_to_continue() {
        let dir = tempfile::tempdir().unwrap();
        let a = agent(dir.path(), json!({}));
        let mut agy = Agy::default();
        let since = Instant::now() - SIGN_IN_GRACE;
        agy.starting.entry("x1".into()).or_default().signing_in = Some(since);
        let screen = fs::read_to_string("tests/agy-1.5.14/screen-default.txt").unwrap();
        let auth = "state=blocked:kind=auth:app=antigravity:msg=U2lnbiBpbiByZXF1aXJlZA==";
        let fact = agy.starting(&a, &Pane(screen, vec![auth]), "%1");
        let Some((_, Lifecycle::Approval { text, .. })) = fact else {
            panic!()
        };
        assert_eq!(
            text,
            "agy is signed out. Ask the head chef to sign in from kitchen attach gem, then kitchen unpause gem."
        );
    }

    #[test]
    fn agy_exec_takes_only_a_kitchen_handoff_file_and_tmux_sees_only_routing() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let kitchen = base.join("kh/kitchens/k1");
        fs::create_dir_all(kitchen.join("agents/x1")).unwrap();
        fs::write(kitchen.join("project.json"), "{}").unwrap();
        let file = kitchen.join("agents/x1/agy-env.json");
        fs::write(&file, "{}").unwrap();
        assert_eq!(handoff(&kitchen, "x1").unwrap(), file);
        // Only the named execution's own file, in a kitchen, as a regular file.
        let stray = base.join("kh/agents/x1/agy-env.json");
        fs::create_dir_all(stray.parent().unwrap()).unwrap();
        fs::write(&stray, "{}").unwrap();
        let link = kitchen.join("agents/x2/agy-env.json");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        // An execution folder that links to another's.
        std::os::unix::fs::symlink(kitchen.join("agents/x1"), kitchen.join("agents/x4")).unwrap();
        for (home, execution) in [
            (kitchen.clone(), "x4"),
            (base.join("kh"), "x1"),
            (kitchen.clone(), "x2"),
            (kitchen.clone(), "../k1/agents/x1"),
            (kitchen.clone(), "x3"),
        ] {
            let args = [
                home.display().to_string(),
                execution.into(),
                "/".into(),
                "/bin/true".into(),
            ];
            let error = exec(args.into_iter());
            assert!(
                error.to_string().contains("has no agy handoff file for"),
                "{error}"
            );
        }
        assert!(file.exists() && stray.exists() && fs::symlink_metadata(&link).is_ok());
        let vars = BTreeMap::from([
            ("KITCHEN_FAKE_TOKEN", "t"),
            ("KITCHEN_EXECUTION", "x1"),
            ("KITCHEN_AGENT", "gem"),
            (tap::OSC_ENV, "on"),
            ("HOME", "/h"),
        ]);
        let vars: BTreeMap<String, String> = vars
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        assert_eq!(
            routing(&vars).keys().collect::<Vec<_>>(),
            [tap::OSC_ENV, "KITCHEN_AGENT", "KITCHEN_EXECUTION"]
        );
    }

    #[test]
    #[ignore = "live host check: requires tmux and the built kitchen binary"]
    fn a_login_shell_cannot_change_what_agy_sees_and_tmux_shows_no_values() {
        let root = tempfile::Builder::new()
            .prefix("env-test-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = fs::canonicalize(root.path()).unwrap();
        let (home, profile, work) = (
            root.join("kh/kitchens/k1"),
            root.join("profile"),
            root.join("work"),
        );
        for dir in [
            home.join("agents/x1"),
            home.join("bin"),
            profile.clone(),
            work.clone(),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(home.join("project.json"), "{}").unwrap();
        let exe = env::current_exe().unwrap();
        std::os::unix::fs::symlink(
            exe.parent().unwrap().parent().unwrap().join("kitchen"),
            home.join("bin/kitchen"),
        )
        .unwrap();
        // A login profile that records it ran, then moves HOME, USER, PATH and the folder.
        let marker = root.join("profile-ran");
        fs::write(
            profile.join(".bash_profile"),
            format!(
                "touch {}; export HOME=/elsewhere USER=other PATH=/nowhere; cd /\n",
                marker.display()
            ),
        )
        .unwrap();
        let mut host = crate::host::Multiplexer::new(&home).unwrap();
        host.start(&Launch {
            program: "/bin/sleep".into(),
            args: vec!["30".into()],
            env: BTreeMap::new(),
            cwd: work.clone(),
        })
        .unwrap();
        let socket = crate::runtime::socket_path(&home, "host.sock").unwrap();
        let tmux = |args: &[&str]| {
            Command::new("tmux")
                .arg("-S")
                .arg(&socket)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(
            tmux(&["set-environment", "-g", "HOME", profile.to_str().unwrap()])
                .status
                .success()
        );
        let mut vars: BTreeMap<_, _> = ["HOME", "USER", "PATH"]
            .map(|k| (k.to_owned(), env::var(k).unwrap()))
            .into();
        vars.insert("KITCHEN_FAKE_TOKEN".into(), "sekrit-4711".into());
        vars.insert("KITCHEN_EXECUTION".into(), "x1".into());
        let out = root.join("seen");
        let dump = format!(
            "{{ /usr/bin/env; /bin/pwd; }} > {0}.tmp && /bin/mv {0}.tmp {0}; exec /bin/sleep 30",
            out.display()
        );
        let a = agent(&work, json!({}));
        let args = pinned(
            &home,
            &a,
            &vars,
            Path::new("/bin/sh"),
            vec!["-c".into(), dump],
        )
        .unwrap();
        let program = home.join("bin/kitchen").display().to_string();
        let h = host
            .start(&Launch {
                program,
                args,
                env: routing(&vars),
                cwd: work.clone(),
            })
            .unwrap();
        let mut seen = None;
        for _ in 0..250 {
            seen = fs::read_to_string(&out).ok();
            if seen.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let command = tmux(&[
            "display-message",
            "-p",
            "-t",
            h.split(':').next().unwrap(),
            "#{pane_start_command}",
        ]);
        let command = String::from_utf8_lossy(&command.stdout).into_owned();
        host.close().unwrap();
        let seen = seen.expect("the pane never ran its program");
        let get = |key: &str| {
            seen.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(String::from)
        };
        println!(
            "profile ran: {}; child sees HOME={:?} USER={:?} KITCHEN_FAKE_TOKEN={:?} cwd={:?}",
            marker.exists(),
            get("HOME"),
            get("USER"),
            get("KITCHEN_FAKE_TOKEN"),
            seen.lines().last()
        );
        println!(
            "pane_start_command has the token: {}",
            command.contains("sekrit-4711")
        );
        assert!(marker.exists(), "the login profile didn't run");
        for (key, value) in &vars {
            assert_eq!(get(key).as_ref(), Some(value), "{key}");
        }
        assert!(get("TERM").is_some());
        assert_eq!(seen.lines().last(), Some(work.to_str().unwrap()));
        assert!(
            !command.is_empty() && !command.contains("sekrit-4711"),
            "{command}"
        );
        assert!(!home.join("agents/x1/agy-env.json").exists());
    }

    #[test]
    fn readiness_needs_a_settled_composer_and_reports_sign_out_and_exit() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let pane = |screen: &str, composer: bool, signing_in: bool| Seen::Pane {
            screen: screen.into(),
            composer,
            signing_in,
        };
        let mut s = Startup::default();
        for (ms, seen, want) in [
            (0, pane("a", true, false), Step::Wait),
            (200, pane("a", true, false), Step::Wait),
            // Newer tap evidence or a changed screen starts the wait again.
            (400, pane("a", false, false), Step::Wait),
            (500, pane("a", true, false), Step::Wait),
            (700, pane("b", true, false), Step::Wait),
            (900, pane("b", true, false), Step::Wait),
            (1000, pane("b", true, false), Step::Ready),
        ] {
            assert_eq!(step(&mut s, at(ms), seen), want, "at {ms} ms");
        }
        let mut s = Startup::default();
        assert_eq!(step(&mut s, at(0), pane("a", false, true)), Step::Wait);
        assert_eq!(step(&mut s, at(9_000), pane("a", false, false)), Step::Wait);
        assert_eq!(step(&mut s, at(10_000), pane("a", false, true)), Step::Wait);
        assert_eq!(
            step(&mut s, at(20_000), pane("a", false, true)),
            Step::SignedOut
        );
        let Step::Exited(text) = step(&mut s, at(21_000), Seen::Gone) else {
            panic!()
        };
        assert_eq!(
            text,
            "agy exited before it was ready. Its last screen lines:\na"
        );
        let Step::Exited(text) = step(&mut Startup::default(), at(0), Seen::Gone) else {
            panic!()
        };
        assert!(text.contains("tmux has already removed its pane"), "{text}");
    }

    #[test]
    fn resuming_keeps_the_cook_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let error = Agy::default()
            .launch(dir.path(), &agent(dir.path(), json!({})), true)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("stays stopped and keeps its queued tickets"),
            "{error}"
        );
    }

    #[test]
    fn only_the_empty_composer_counts_as_ready() {
        let fixture =
            |name: &str| fs::read_to_string(format!("tests/agy-1.5.14/screen-{name}.txt")).unwrap();
        for (name, empty, line) in [
            ("start", Some(8), Some(START_HINT)),
            ("empty", Some(8), Some(">")),
            ("draft", None, Some("> abc draft")),
            ("multiline", None, Some("> line one")),
            (
                "collapsed",
                None,
                Some("> Kitchen ticket abc12345[Pasted text #1 4000 chars]"),
            ),
            ("help", None, None),
            ("permission", None, None),
        ] {
            let screen = fixture(name);
            assert_eq!(
                empty_composer(screen.trim_end()).is_some(),
                empty.is_some(),
                "{name}"
            );
            assert_eq!(composer(&screen).map(|c| c.0).as_deref(), line, "{name}");
        }
        assert_eq!(
            empty_composer(&START.replace("? for shortcuts", "esc to cancel")),
            None
        );
        assert_eq!(empty_composer(""), None);
    }
}
