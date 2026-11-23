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
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// The agy release kitchen's pinned formats come from.
const TESTED: &str = "1.5.14";
/// What `agy models` prints when nobody is signed in.
const SIGN_IN: &str = "Please sign in to view available models";
/// The placeholder agy's composer shows until the first key, in place of a bare `>`.
const START_HINT: &str = "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)";
const ROLE_LINES: &str = "\nYou are running in Antigravity CLI. Tickets arrive as messages whose first line is `Kitchen ticket <id>`; your final reply to a ticket is its report. When a ticket names a tool or command, use exactly that one.\n";

#[derive(Default)]
pub struct Agy {
    warnings: Vec<String>,
}

fn program(path: &std::ffi::OsStr) -> Result<PathBuf> {
    platform::find_executable("agy", path).with_context(|| {
        format!(
            "agy not found in PATH {}; install Antigravity CLI",
            path.to_string_lossy()
        )
    })
}

fn agy() -> Result<PathBuf> {
    program(&env::var_os("PATH").unwrap_or_default())
}

fn gemini() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".gemini"))
}

fn version(agy: &Path) -> String {
    Command::new(agy)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|e| format!("unknown ({e})"))
}

fn untested(seen: &str) -> Option<String> {
    (seen != TESTED).then(|| format!("agy {seen} is untested; kitchen was tested with {TESTED}"))
}

/// Reads `agy models`, which lists models only for a signed-in account.
fn signed_in(models: &Output) -> Result<()> {
    let stdout = String::from_utf8_lossy(&models.stdout);
    let stderr = String::from_utf8_lossy(&models.stderr);
    if stdout.contains(SIGN_IN) || stderr.contains(SIGN_IN) {
        bail!("agy is not signed in; run agy once and sign in");
    }
    if !models.status.success() {
        bail!("cannot check agy sign-in: {}", stderr.trim());
    }
    if !stdout.lines().any(|line| line.contains('\t')) {
        bail!("agy lists no models; check the account or quota");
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
    let hooks = json!({"kitchen":{"SessionStart":hook,"PreInvocation":hook,"Stop":hook}});
    fs::write(
        dir.join(".agents/hooks.json"),
        serde_json::to_vec_pretty(&hooks)?,
    )?;
    let role = fs::read_to_string(home.join(format!("plugin/roles/{}.md", agent.role)))?;
    fs::write(
        dir.join(".agents/rules/kitchen-role.md"),
        format!("---\ntrigger: always_on\n---\n{role}{ROLE_LINES}"),
    )?;
    Ok(dir)
}

/// The workspace flags: the kitchen folder, notes and wiki, and the session-only settings.
fn workspace(home: &Path, agent: &Agent, dir: &Path) -> Result<Vec<String>> {
    let [notes, wiki] = session::shared_dirs(home)?;
    let shared = [notes.display().to_string(), wiki.display().to_string()];
    // Rules use agy's own `read_file(<dir>)` / `write_file(<dir>)` grammar, read from the agy
    // binary. agy accepts any rule string without complaint, so a rule it doesn't understand
    // would grant nothing; notes and wiki are trusted workspaces either way.
    let settings = json!({
        "trustedWorkspaces": [agent.cwd.display().to_string(), dir.display().to_string(), &shared[0], &shared[1]],
        "permissions": {"allow": shared.iter().flat_map(|d| [format!("read_file({d})"), format!("write_file({d})")]).collect::<Vec<_>>()},
    });
    let path = home
        .join("agents")
        .join(&agent.execution)
        .join("agy-settings.json");
    fs::write(&path, serde_json::to_vec_pretty(&settings)?)?;
    let mut args = Vec::new();
    for added in [
        dir.display().to_string(),
        shared[0].clone(),
        shared[1].clone(),
    ] {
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

/// Whether the pane shows positive evidence that agy is ready: its last status record is idle or
/// done, and two captures 300 ms apart show the same empty composer with the cursor in it.
fn ready(host: &dyn Host, handle: &str) -> Result<bool> {
    let status = host.status(handle, 0)?;
    if !status
        .records
        .last()
        .is_some_and(|r| matches!(r.state, tap::State::Idle | tap::State::Done))
    {
        return Ok(false);
    }
    let screen = host.screen(handle, false)?;
    let Some(row) = empty_composer(&screen) else {
        return Ok(false);
    };
    if host.cursor(handle)? != (2, row as u16) {
        return Ok(false);
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(host.screen(handle, false)? == screen)
}

impl Adapter for Agy {
    fn hire(&mut self, home: &Path, _: &State, agent: &mut Agent) -> Result<Option<Launch>> {
        if agent.name == "sous" {
            bail!("the sous must use Claude");
        }
        let agy = agy()?;
        let mut warnings = Vec::new();
        warnings.extend(untested(&version(&agy)));
        signed_in(&Command::new(&agy).arg("models").output()?)?;
        let plugins = Command::new(&agy)
            .args(["plugin", "list", "--json"])
            .output()?;
        warnings.extend(scan::global_tools(
            &gemini()?,
            &String::from_utf8_lossy(&plugins.stdout),
        ));
        // Only agy names the conversation, once it starts.
        agent.session = None;
        let launch = self.launch(home, agent, false).inspect_err(|_| {
            let _ = fs::remove_dir_all(home.join("agents").join(&agent.execution));
        })?;
        self.warnings = warnings;
        Ok(Some(launch))
    }
    fn reopen(&mut self, _: &Path, _: &State, _: &Agent) -> Result<()> {
        bail!("agy conversations don't resume in this kitchen build")
    }
    fn launch(&mut self, home: &Path, agent: &Agent, _: bool) -> Result<Launch> {
        let agy = agy()?;
        scan::global_hooks(&gemini()?)?;
        let dir = write_folder(home, agent)?;
        let [notes, wiki] = session::shared_dirs(home)?;
        let user = env::var("USER").ok().or_else(|| {
            platform::account_home()?
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        });
        scan::project(
            &[agent.cwd.clone(), dir.clone(), notes, wiki],
            &dir,
            &user.context("cannot tell the user's name for agy's personal folder")?,
        )?;
        let mut args = workspace(home, agent, &dir)?;
        let listing = Command::new(&agy)
            .args(&args)
            .args(["-p", "/hooks"])
            .current_dir(&agent.cwd)
            .output()?;
        if !listing.status.success() {
            bail!(
                "cannot check agy hooks: {}",
                String::from_utf8_lossy(&listing.stderr).trim()
            );
        }
        scan::hooks(
            &String::from_utf8_lossy(&listing.stdout),
            &hook_command(home),
        )?;
        args.extend(options(agent));
        let mut vars = session::environment(home, &agent.name, &agent.execution)?;
        vars.remove("KITCHEN_USER_STATUSLINE");
        vars.insert(tap::OSC_ENV.into(), "on".into());
        Ok(Launch {
            program: agy.display().to_string(),
            args,
            env: vars,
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
        for a in state.agents.values() {
            let Handle::Hosted(handle) = &a.handle else {
                continue;
            };
            if a.backend != Backend::Agy || a.startup_deadline.is_none() || a.paused.is_some() {
                continue;
            }
            match ready(host, handle) {
                Ok(true) => events.push((a.name.clone(), Lifecycle::UiRead)),
                Ok(false) => {}
                Err(e) => {
                    if let Some(fault) = e.downcast_ref::<tap::TapError>() {
                        let text = format!(
                            "agy {fault} (agy {}; kitchen tested {TESTED}); check the pane, then kitchen unpause {}",
                            agy().map_or_else(|e| e.to_string(), |p| version(&p)),
                            a.name
                        );
                        let key = format!("{}:tap", a.execution);
                        events.push((
                            a.name.clone(),
                            Lifecycle::Notice {
                                key,
                                text,
                                outcome: "blocked",
                            },
                        ));
                    }
                }
            }
        }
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
        let mut args = workspace(&home, &a, &folder).unwrap();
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
            "agy not found in PATH /nonexistent; install Antigravity CLI"
        );
        let models = "Fetching available models...\ngemini-3.8-flash-low\tGemini 3.8 Flash (Low)\n";
        signed_in(&output(0, models, "")).unwrap();
        for (out, want) in [
            (
                output(1, "", "network down\n"),
                "cannot check agy sign-in: network down",
            ),
            (
                output(0, "Fetching available models...\n", ""),
                "agy lists no models; check the account or quota",
            ),
            (
                output(
                    1,
                    "Please sign in to view available models. Launch the CLI without arguments to sign in.\n",
                    "",
                ),
                "agy is not signed in; run agy once and sign in",
            ),
        ] {
            assert_eq!(signed_in(&out).unwrap_err().to_string(), want);
        }
    }

    #[test]
    fn other_agy_versions_warn() {
        assert_eq!(untested("1.5.14"), None);
        assert_eq!(
            untested("1.6.0").unwrap(),
            "agy 1.6.0 is untested; kitchen was tested with 1.5.14"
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
