//! The experimental Antigravity CLI (`agy`) backend. agy's own TUI runs in the cook's pane, the
//! role reaches it as an always-on rule in a kitchen folder added to its workspace, and turn state
//! comes from the pane's OSC 7501 status tap.
mod scan;

use crate::session::{self, Adapter, Backend, Events, Handle, Host, Launch, Lifecycle};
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

#[derive(Default)]
pub struct Agy {
    warnings: Vec<String>,
    starting: HashMap<String, Startup>,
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

/// The pane's launch: agy with exactly `vars`, in `cwd`, and with the pane's own TERM. The pane
/// starts through a login shell, which may change HOME, USER, PATH or the folder; `env -i` and
/// `cd` undo whatever it set, so agy sees what its checks saw.
fn pinned(
    agy: &Path,
    vars: &BTreeMap<String, String>,
    args: Vec<String>,
    cwd: &Path,
) -> Vec<String> {
    let mut argv: Vec<String> = [
        "-c",
        "cd \"$1\" || exit 1; shift; exec /usr/bin/env -i TERM=\"$TERM\" \"$@\"",
        "agy",
    ]
    .map(String::from)
    .into();
    argv.push(cwd.display().to_string());
    argv.extend(vars.iter().map(|(k, v)| format!("{k}={v}")));
    argv.push(agy.display().to_string());
    argv.extend(args);
    argv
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
    let settings = json!({
        "trustedWorkspaces": [agent.cwd.display().to_string(), &dir, &notes, &wiki],
        "permissions": {"allow": allow},
    });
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
    /// One readiness step for a starting cook. It is ready on positive evidence only: the tap's
    /// last record is idle or done, and the pane has shown the same empty composer, with the
    /// cursor in it, for `SETTLE` across ticks.
    fn starting(
        &mut self,
        a: &Agent,
        host: &dyn Host,
        handle: &str,
    ) -> Option<(String, Lifecycle<'static>)> {
        let s = self.starting.entry(a.execution.clone()).or_default();
        let status = match host.status(handle, 0) {
            Ok(status) => status,
            Err(e) => {
                let text = match (e.downcast_ref::<tap::TapError>(), &s.screen) {
                    (Some(fault), _) => format!(
                        "agy {fault} (agy {}; kitchen was tested with {TESTED}); check the pane, then kitchen unpause {}",
                        program(&env::var_os("PATH").unwrap_or_default())
                            .and_then(|p| version(Command::new(p).arg("--version").output().map_err(Into::into)))
                            .unwrap_or_else(|e| format!("version unknown: {e:#}")),
                        a.name
                    ),
                    (None, Some(screen)) => format!(
                        "agy exited before it was ready. Its last screen lines:\n{}",
                        screen.lines().rev().take(10).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
                    ),
                    (None, None) => "agy exited before it was ready, and tmux has already removed its pane, so there are no screen lines to show.".into(),
                };
                return Some(notice(
                    a,
                    if text.starts_with("agy exited") {
                        "exited"
                    } else {
                        "tap"
                    },
                    text,
                ));
            }
        };
        let last = status.records.last();
        if last.is_some_and(|r| r.kind == Some(tap::Kind::Auth)) {
            if s.signing_in.get_or_insert_with(Instant::now).elapsed() >= SIGN_IN_GRACE {
                return Some(notice(
                    a,
                    "auth",
                    "agy is not signed in; run agy once and sign in, then hire again.".into(),
                ));
            }
        } else {
            s.signing_in = None;
        }
        let screen = host.screen(handle, false).ok()?;
        let composer = last.is_some_and(|r| matches!(r.state, tap::State::Idle | tap::State::Done))
            && empty_composer(&screen)
                .is_some_and(|row| host.cursor(handle).ok() == Some((2, row as u16)));
        let same = s.screen.as_deref() == Some(&screen);
        s.screen = Some(screen);
        match s.settled {
            Some(since) if composer && same && since.elapsed() >= SETTLE => {
                self.starting.remove(&a.execution);
                Some((a.name.clone(), Lifecycle::UiRead))
            }
            Some(_) if composer && same => None,
            _ => {
                s.settled = composer.then(Instant::now);
                None
            }
        }
    }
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
        let mut env = session::environment(home, &agent.name, &agent.execution)?;
        env.insert(tap::OSC_ENV.into(), "on".into());
        Ok(Launch {
            program: "/bin/sh".into(),
            args: pinned(&agy, &vars, args, &agent.cwd),
            env,
            cwd: agent.cwd.clone(),
        })
    }
    fn turns_outlive_ui(&self) -> bool {
        false
    }
    fn accepts_tickets(&self, _: &Agent) -> bool {
        false
    }
    fn deliver(&mut self, _: &Path, _: &Agent, _: &Ticket) -> Result<Option<String>> {
        bail!("invariant: agy cooks don't accept tickets yet")
    }
    fn poll(&mut self, _: &Path, _: &State) -> Result<Events<'static>> {
        Ok(vec![])
    }
    fn observe(&mut self, _: &Path, host: &dyn Host, state: &State) -> Result<Events<'static>> {
        let mut events = Vec::new();
        let mut seen = Vec::new();
        for a in state.agents.values() {
            let Handle::Hosted(handle) = &a.handle else {
                continue;
            };
            if a.backend == Backend::Agy && a.startup_deadline.is_some() && a.paused.is_none() {
                seen.push(a.execution.clone());
                events.extend(self.starting(a, host, handle));
            }
        }
        self.starting
            .retain(|execution, _| seen.contains(execution));
        Ok(events)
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
    const EMPTY: &str = include_str!("../tests/agy-1.5.14/screen-empty.txt");
    const DRAFT: &str = include_str!("../tests/agy-1.5.14/screen-draft.txt");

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
    fn the_pane_gets_the_environment_the_checks_used() {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap().join("kh/kitchens/k1");
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("project.json"),
            json!({"name":"k","cwd":home}).to_string(),
        )
        .unwrap();
        let vars = environment(&home, &agent(&home, json!({}))).unwrap();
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
        let argv = pinned(
            Path::new("/x/agy"),
            &vars,
            vec!["--flag".into()],
            Path::new("/w"),
        );
        assert_eq!(
            argv[..4],
            [
                "-c",
                "cd \"$1\" || exit 1; shift; exec /usr/bin/env -i TERM=\"$TERM\" \"$@\"",
                "agy",
                "/w"
            ]
        );
        let assigned: BTreeMap<_, _> = argv[4..4 + vars.len()]
            .iter()
            .map(|kv| {
                kv.split_once('=')
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .unwrap()
            })
            .collect();
        assert_eq!(assigned, vars);
        assert_eq!(argv[4 + vars.len()..], ["/x/agy", "--flag"]);
    }

    #[test]
    #[ignore = "live host check: requires tmux"]
    fn a_login_shell_cannot_change_what_agy_sees() {
        use crate::session::Host;
        let root = tempfile::Builder::new()
            .prefix("env-test-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = fs::canonicalize(root.path()).unwrap();
        let (profile, work) = (root.join("profile"), root.join("work"));
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&work).unwrap();
        // A login profile that moves HOME, USER, PATH and the folder.
        fs::write(
            profile.join(".bash_profile"),
            "export HOME=/elsewhere USER=other PATH=/nowhere; cd /\n",
        )
        .unwrap();
        let mut host = crate::host::Multiplexer::new(&root).unwrap();
        let sleeper = Launch {
            program: "/bin/sleep".into(),
            args: vec!["30".into()],
            env: BTreeMap::new(),
            cwd: work.clone(),
        };
        host.start(&sleeper).unwrap();
        let socket = crate::runtime::socket_path(&root, "host.sock").unwrap();
        let tmux = Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .args(["set-environment", "-g", "HOME"])
            .arg(&profile)
            .status();
        assert!(tmux.unwrap().success());
        let vars: BTreeMap<_, _> = ["HOME", "USER", "PATH"]
            .map(|k| (k.to_owned(), env::var(k).unwrap()))
            .into();
        let dump = |name: &str| {
            format!(
                "{{ /usr/bin/env; /bin/pwd; }} > {0}.tmp && /bin/mv {0}.tmp {0}; exec /bin/sleep 30",
                root.join(name).display()
            )
        };
        let pinned_launch = Launch {
            program: "/bin/sh".into(),
            args: pinned(
                Path::new("/bin/sh"),
                &vars,
                vec!["-c".into(), dump("pinned")],
                &work,
            ),
            env: BTreeMap::new(),
            cwd: work.clone(),
        };
        let plain = Launch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), dump("plain")],
            env: BTreeMap::new(),
            cwd: work.clone(),
        };
        host.start(&pinned_launch).unwrap();
        host.start(&plain).unwrap();
        let read = |name: &str| {
            for _ in 0..250 {
                if let Ok(text) = fs::read_to_string(root.join(name)) {
                    return text;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("{name} never written");
        };
        let (pinned_env, plain_env) = (read("pinned"), read("plain"));
        host.close().unwrap();
        let get = |text: &str, key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(String::from)
        };
        println!(
            "login shell alone: HOME={:?} USER={:?} PATH={:?} pwd={:?}",
            get(&plain_env, "HOME"),
            get(&plain_env, "USER"),
            get(&plain_env, "PATH"),
            plain_env.lines().last()
        );
        println!(
            "pinned launch:     HOME={:?} USER={:?} PATH={:?} pwd={:?}",
            get(&pinned_env, "HOME"),
            get(&pinned_env, "USER"),
            get(&pinned_env, "PATH"),
            pinned_env.lines().last()
        );
        assert_eq!(
            get(&plain_env, "HOME").as_deref(),
            Some("/elsewhere"),
            "the profile didn't run"
        );
        for (key, value) in &vars {
            assert_eq!(get(&pinned_env, key).as_ref(), Some(value), "{key}");
        }
        assert_eq!(pinned_env.lines().last(), Some(work.to_str().unwrap()));
        assert!(get(&pinned_env, "TERM").is_some());
    }

    /// A pane whose tap, screen and cursor a test sets.
    #[derive(Default)]
    struct Pane {
        records: std::cell::RefCell<Vec<&'static str>>,
        screen: std::cell::RefCell<Option<String>>,
    }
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
            self.screen.borrow().clone().context("stale session handle")
        }
        fn cursor(&self, _: &str) -> Result<(u16, u16)> {
            Ok((2, 8))
        }
        fn status(&self, _: &str, _: u64) -> Result<tap::Tap> {
            self.screen
                .borrow()
                .as_ref()
                .context("stale session handle")?;
            let records = self
                .records
                .borrow()
                .iter()
                .map(|r| tap::parse(r).unwrap())
                .collect();
            Ok(tap::Tap { records, offset: 0 })
        }
    }

    #[test]
    fn readiness_needs_a_settled_composer_across_ticks_and_current_tap_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let a = agent(
            dir.path(),
            json!({"handle":{"Hosted":"%1:1"},"startup_deadline":1}),
        );
        let pane = Pane::default();
        *pane.screen.borrow_mut() = Some(START.trim_end().into());
        *pane.records.borrow_mut() = vec![
            "state=blocked:kind=auth:app=antigravity",
            "state=idle:app=antigravity",
        ];
        let mut agy = Agy::default();
        let step = |agy: &mut Agy| {
            agy.starting(&a, &pane, "%1:1")
                .map(|(_, fact)| matches!(fact, Lifecycle::UiRead))
        };
        assert_eq!(step(&mut agy), None);
        assert_eq!(step(&mut agy), None, "ready before the screen settled");
        std::thread::sleep(SETTLE);
        pane.records
            .borrow_mut()
            .push("state=working:app=antigravity");
        assert_eq!(step(&mut agy), None, "ready although the tap moved on");
        pane.records.borrow_mut().push("state=idle:app=antigravity");
        assert_eq!(step(&mut agy), None);
        std::thread::sleep(SETTLE);
        assert_eq!(step(&mut agy), Some(true));
        // A sign-in record that outlasts its grace is reported, not waited on.
        *pane.records.borrow_mut() = vec!["state=blocked:kind=auth:app=antigravity"];
        assert_eq!(step(&mut agy), None);
        agy.starting.get_mut("x1").unwrap().signing_in = Some(Instant::now() - SIGN_IN_GRACE);
        let Some((_, Lifecycle::Notice { text, .. })) = agy.starting(&a, &pane, "%1:1") else {
            panic!()
        };
        assert_eq!(
            text,
            "agy is not signed in; run agy once and sign in, then hire again."
        );
        // A pane gone before ready shows the last screen it had.
        *pane.screen.borrow_mut() = None;
        let Some((_, Lifecycle::Notice { text, .. })) = agy.starting(&a, &pane, "%1:1") else {
            panic!()
        };
        assert!(text.starts_with("agy exited before it was ready. Its last screen lines:\n") && text.ends_with("? for shortcuts                                                                                                auto · Gemini 3.8 Flash · low"), "{text}");
        let Some((_, Lifecycle::Notice { text, .. })) = Agy::default().starting(&a, &pane, "%1:1")
        else {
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
        assert_eq!(empty_composer(START.trim_end()), Some(8));
        assert_eq!(empty_composer(EMPTY.trim_end()), Some(8));
        assert_eq!(empty_composer(DRAFT.trim_end()), None);
        assert_eq!(
            empty_composer(&START.replace("? for shortcuts", "esc to cancel")),
            None
        );
        assert_eq!(empty_composer(""), None);
    }
}
