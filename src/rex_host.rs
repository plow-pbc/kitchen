//! A session host that runs agents in Rex terminals instead of tmux panes, through the `rex` CLI.
//!
//! Each kitchen gets one Rex session of its own; each agent is one tab in it. A handle is
//! `SESSION|BLOCK|PID`, where PID is the agent's own process: Rex starts a terminal's program
//! under `/usr/bin/login`, so the block's reported process is login and the agent is its child.
use crate::session::{Host, Launch};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const FLAVOR: &str = "com.superlogical.terminal.shell";
/// Where the Rex app keeps its CLI on macOS, for a supervisor whose PATH lacks `rex`.
const BUNDLED: &str = "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex";

pub struct RexHost {
    /// Holds the ID of this kitchen's Rex session once the first agent starts.
    record: PathBuf,
    label: String,
    program: std::ffi::OsString,
}

struct Target<'a> {
    session: &'a str,
    block: &'a str,
    pid: u32,
}
fn parse(handle: &str) -> Result<Target<'_>> {
    let mut parts = handle.split('|');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(session), Some(block), Some(pid), None) => Ok(Target {
            session,
            block,
            pid: pid.parse().context("bad pid in Rex handle")?,
        }),
        _ => bail!("not a Rex handle: {handle}"),
    }
}

/// The rex CLI: `rex` on PATH, else the one inside the Rex app.
fn program() -> std::ffi::OsString {
    let on_path = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("rex").is_file()));
    let bundled = std::env::var_os("HOME").map(|home| Path::new(&home).join(BUNDLED));
    match bundled {
        Some(bundled) if !on_path && bundled.is_file() => bundled.into(),
        _ => "rex".into(),
    }
}

/// Whether kitchen `home` runs its agents in Rex: its settings say `host = "rex"`, or it has a
/// Rex session already, which it keeps until it closes whatever the setting says now. Broken
/// settings choose tmux here; open and hire report them.
pub fn chosen(home: &Path) -> bool {
    crate::settings::for_kitchen(home).is_ok_and(|s| s.host == crate::settings::Host::Rex)
        || fs::read_to_string(home.join(RECORD)).is_ok_and(|id| !id.trim().is_empty())
}

const RECORD: &str = "rex-host";

impl RexHost {
    pub fn new(home: &Path) -> Result<Self> {
        Self::with_program(home, program())
    }
    fn with_program(home: &Path, program: std::ffi::OsString) -> Result<Self> {
        let record = home.join(RECORD);
        if !record.exists() {
            fs::write(&record, "")?;
        }
        let name = crate::project::read(home).map_or_else(
            |_| {
                home.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
            |p| p.name,
        );
        Ok(Self {
            record,
            label: format!("kitchen {name}"),
            program,
        })
    }
    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        // The supervisor may have been started from a Rex terminal; its pane is not ours to target.
        for var in ["REX_BLOCK", "REX_SESSION", "REX_CLIENT", "OSC7577_TOKEN"] {
            command.env_remove(var);
        }
        command.arg("--autostart=false");
        command
    }
    fn rex(&self, args: &[&str], input: Option<&Value>) -> Result<String> {
        let mut command = self.command();
        command
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().context("can't run rex")?;
        if let Some(input) = input {
            // On stdin, so typed text never shows in a process list.
            child
                .stdin
                .take()
                .context("rex stdin")?
                .write_all(&serde_json::to_vec(input)?)?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            bail!("rex: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
    fn api(&self, method: &str, args: &Value) -> Result<Value> {
        Ok(serde_json::from_str(
            &self.rex(&["api", "call", method, "-"], Some(args))?,
        )?)
    }
    fn block(&self, block: &str, method: &str, args: Value) -> Result<Value> {
        Ok(serde_json::from_str(&self.rex(
            &["block", "call", "-b", block, method, &args.to_string()],
            None,
        )?)?)
    }
    /// The command that shows `session`, at `window` if given, in the Rex app on this Mac.
    fn select(&self, session: &str, window: Option<&str>) -> Result<Vec<String>> {
        let clients = self.api("client.list", &json!({}))?;
        let apps: Vec<_> = clients["clients"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["info"]["kind"] == "app")
            .collect();
        let local: Vec<_> = apps
            .iter()
            .filter(|c| c["principal"]["transport"] == "unix")
            .copied()
            .collect();
        let app = match (&apps[..], &local[..]) {
            ([only], _) | (_, [only]) => only["client_id"].as_str().context("client id")?,
            ([], _) => bail!("no Rex app is connected to show the kitchen in"),
            _ => bail!("several Rex apps are open on this Mac; kitchen can't tell which to use"),
        };
        let mut argv: Vec<String> = [self.program.to_string_lossy().as_ref(), "--autostart=false"]
            .into_iter()
            .chain(["-C", app, "do", "session.select"])
            .map(String::from)
            .collect();
        argv.push(format!("session_id={session}"));
        if let Some(window) = window {
            argv.push(format!("window_id={window}"));
        }
        Ok(argv)
    }
    fn session(&self) -> Option<String> {
        let id = fs::read_to_string(&self.record).ok()?.trim().to_owned();
        (!id.is_empty()).then_some(id)
    }
    fn session_alive(&self, id: &str) -> bool {
        self.api("session.view", &json!({ "session_id": id }))
            .is_ok()
    }
    /// The agent's process: the child of the `login` that Rex runs the terminal's program under.
    fn agent_pid(&self, block: &str) -> Result<u32> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let process = self.block(block, "process", json!({}))?;
            if !process["last_exit"].is_null() {
                bail!(
                    "the agent's terminal exited at once: {}",
                    process["last_exit"]
                );
            }
            if let Some(login) = process["child"]["pid"].as_u64() {
                let children = Command::new("pgrep")
                    .args(["-P", &login.to_string()])
                    .output()?;
                let children = String::from_utf8_lossy(&children.stdout);
                if let Some(pid) = children.lines().next().and_then(|p| p.trim().parse().ok()) {
                    return Ok(pid);
                }
            }
            if Instant::now() > deadline {
                bail!("the agent's process never appeared in its Rex terminal");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Host for RexHost {
    fn process(&self, handle: &str) -> Option<crate::platform::Process> {
        let t = parse(handle).ok()?;
        crate::platform::Process::capture(t.pid).ok()
    }
    fn start(&mut self, launch: &Launch) -> Result<String> {
        let name = launch
            .env
            .get("KITCHEN_AGENT")
            .map(String::as_str)
            .unwrap_or("agent");
        let mut env = serde_json::Map::new();
        if let Some(path) = std::env::var_os("PATH") {
            env.insert("PATH".into(), json!(path.to_string_lossy()));
        }
        let block = json!({
            "flavor": FLAVOR,
            "label": name,
            "options": {
                "shell": "none",
                "command": ["bash", "-lc", launch.shell()],
                "cwd": launch.cwd,
                "env": env,
                "size": {"columns": 140, "rows": 45},
                "exit": {"on_completion": true, "quick_exit_threshold_ms": 0},
            },
        });
        let window = json!({"window_label": name, "layout": {"block": block}});
        let (session, block) = match self.session().filter(|s| self.session_alive(s)) {
            Some(session) => {
                let made = self.api(
                    "session.new_window",
                    &json!({"session_id": session, "window_label": name, "layout": window["layout"], "focus": false}),
                )?;
                (
                    session,
                    made["block_ids"][0]
                        .as_str()
                        .context("no block")?
                        .to_owned(),
                )
            }
            None => {
                let made = self.api(
                    "session.create",
                    &json!({"label": self.label, "initial_windows": [window]}),
                )?;
                let session = made["session_id"]
                    .as_str()
                    .context("no session")?
                    .to_owned();
                fs::write(&self.record, &session)?;
                let block = made["initial_windows"][0]["block_ids"][0]
                    .as_str()
                    .context("no block")?
                    .to_owned();
                (session, block)
            }
        };
        match self.agent_pid(&block) {
            Ok(pid) => Ok(format!("{session}|{block}|{pid}")),
            Err(e) => {
                let _ = self.api(
                    "block.close",
                    &json!({"session_id": session, "block_id": block}),
                );
                Err(e)
            }
        }
    }
    fn alive(&mut self, handle: &str) -> bool {
        let Ok(t) = parse(handle) else { return false };
        crate::platform::alive(t.pid)
            && self
                .block(t.block, "process", json!({}))
                .is_ok_and(|p| p["last_exit"].is_null())
    }
    fn owns_hook(&self, handle: &str, parent: u32) -> bool {
        parse(handle).is_ok_and(|t| crate::platform::owned_hook(parent, t.pid))
    }
    fn stop(&mut self, handle: &str) -> Result<()> {
        let t = parse(handle)?;
        let closed = self.api(
            "block.close",
            &json!({"session_id": t.session, "block_id": t.block}),
        );
        if let Err(e) = closed
            && !e.to_string().contains("not_found")
        {
            return Err(e);
        }
        Ok(())
    }
    fn view(&self, _handle: &str) -> String {
        format!(
            "a tab in the Rex session {:?}; kitchen attach shows it",
            self.label
        )
    }
    fn attach(&self, handle: &str) -> Result<Vec<String>> {
        let t = parse(handle)?;
        let view = self.api("session.view", &json!({ "session_id": t.session }))?;
        let block = json!(t.block);
        let window = view["windows"]
            .as_array()
            .and_then(|windows| {
                windows
                    .iter()
                    .find(|w| w.to_string().contains(&block.to_string()))
            })
            .and_then(|w| w["window_id"].as_str())
            .context("the agent's Rex tab is gone")?;
        self.select(t.session, Some(window))
    }
    fn attach_kitchen(&self) -> Result<Vec<String>> {
        let Some(session) = self.session().filter(|s| self.session_alive(s)) else {
            bail!("no agent in this kitchen is running in Rex yet");
        };
        self.select(&session, None)
    }
    fn screen(&self, handle: &str, full: bool) -> Result<String> {
        let t = parse(handle)?;
        let text = self.block(t.block, "format", json!({"trim": true}))?;
        let text = text["content"].as_str().unwrap_or_default();
        let text = text.trim_end_matches('\n');
        if full {
            return Ok(text.to_owned());
        }
        // The reply is scrollback then screen; the screen is its last `rows` lines.
        let rows = self.block(t.block, "size", json!({}))?["rows"]
            .as_u64()
            .unwrap_or(45) as usize;
        let lines: Vec<_> = text.lines().collect();
        Ok(lines[lines.len().saturating_sub(rows)..].join("\n"))
    }
    fn press(&self, handle: &str, key: &str) -> Result<()> {
        let t = parse(handle)?;
        let named = match key {
            "Enter" => "enter",
            "Escape" => "escape",
            "Up" => "up",
            "Down" => "down",
            "Left" => "left",
            "Right" => "right",
            "Tab" => "tab",
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                // send-key reads letters case-insensitively, so exact text goes through send.
                self.rex(&["send", "-b", t.block, k], None)?;
                return Ok(());
            }
            _ => bail!(
                "unsupported key; choose a single letter/digit, Enter, Escape, Up, Down, Left, Right or Tab"
            ),
        };
        self.rex(&["send-key", "-b", t.block, named], None)?;
        Ok(())
    }
    fn type_text(&self, handle: &str, text: &str) -> Result<()> {
        if text.contains(['\n', '\r']) {
            bail!(
                "type takes one line of text; send Enter with kitchen press NAME Enter --expect TEXT"
            );
        }
        let t = parse(handle)?;
        // A paste event, which Rex brackets when the program asks for bracketed paste.
        self.api(
            "block.event",
            &json!({"session_id": t.session, "block_id": t.block,
                    "event": {"type": "paste", "payload": {"text": text}}}),
        )?;
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        if let Some(session) = self.session()
            && self.session_alive(&session)
        {
            self.api("session.destroy", &json!({ "session_id": session }))?;
        }
        fs::write(&self.record, "")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};

    /// A stand-in `rex` that logs each call's arguments, saves each API call's input under the
    /// method's name, and answers like a Rex server with one session, `session:s`.
    const FAKE: &str = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
[ "$5" = - ] && cat > "$dir/in-$4"
case "$2 $3 $4 $5" in
"api call session.create -") echo '{"session_id":"session:s","initial_windows":[{"window_id":"window:a","block_ids":["block:a"]}]}' ;;
"api call session.new_window -") echo '{"window_id":"window:b","block_ids":["block:b"]}' ;;
"api call session.view -") [ -e "$dir/destroyed" ] && exit 1
  echo '{"windows":[{"window_id":"window:a","layout":{"block":{"block_id":"block:a"}}},{"window_id":"window:b","layout":{"block":{"block_id":"block:b"}}}]}' ;;
"api call session.destroy -") touch "$dir/destroyed"; echo '{}' ;;
"api call client.list -") echo '{"clients":[{"client_id":"client:cli"},{"client_id":"client:far","info":{"kind":"app"},"principal":{"transport":"tailscale"}},{"client_id":"client:here","info":{"kind":"app"},"principal":{"transport":"unix"}}]}' ;;
"block call -b block:"*) case "$6" in
  process) echo "{\"last_exit\":null,\"child\":{\"pid\":$(cat "$dir/login")}}" ;;
  format) printf '{"content":"old\\nline 1\\nline 2\\n"}\n' ;;
  size) echo '{"rows":2}' ;;
  esac ;;
*) echo '{}' ;;
esac
"#;

    struct Fake {
        dir: tempfile::TempDir,
        host: RexHost,
        /// Stands in for the `login` Rex runs a terminal's program under; its child is the agent.
        login: std::process::Child,
    }
    impl Fake {
        fn new() -> Fake {
            let dir = tempfile::tempdir().unwrap();
            let rex = dir.path().join("rex");
            fs::write(&rex, FAKE).unwrap();
            fs::set_permissions(&rex, fs::Permissions::from_mode(0o755)).unwrap();
            let login = Command::new("sh")
                .args(["-c", "sleep 60; :"])
                .spawn()
                .unwrap();
            fs::write(dir.path().join("login"), login.id().to_string()).unwrap();
            let host = RexHost::with_program(dir.path(), rex.into()).unwrap();
            Fake { dir, host, login }
        }
        fn calls(&self) -> Vec<String> {
            let calls = fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default();
            calls.lines().map(String::from).collect()
        }
        fn input(&self, method: &str) -> Value {
            serde_json::from_slice(&fs::read(self.dir.path().join(format!("in-{method}"))).unwrap())
                .unwrap()
        }
        fn launch(&self, name: &str) -> Launch {
            Launch {
                program: "claude".into(),
                args: vec![],
                env: BTreeMap::from([("KITCHEN_AGENT".into(), name.into())]),
                cwd: self.dir.path().into(),
            }
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.login.kill();
            let _ = self.login.wait();
        }
    }

    #[test]
    fn agents_open_as_tabs_of_one_session_the_kitchen_keeps() {
        let mut fake = Fake::new();
        let first = fake.host.start(&fake.launch("sous")).unwrap();
        let create = fake.input("session.create");
        let cook = fake.host.start(&fake.launch("cook")).unwrap();
        let window = fake.input("session.new_window");
        let agent = Command::new("pgrep")
            .args(["-P", &fake.login.id().to_string()])
            .output()
            .unwrap();
        let agent = String::from_utf8_lossy(&agent.stdout).trim().to_owned();
        assert_eq!(first, format!("session:s|block:a|{agent}"));
        assert_eq!(cook, format!("session:s|block:b|{agent}"));
        assert_eq!(create["initial_windows"][0]["window_label"], "sous");
        let block = &create["initial_windows"][0]["layout"]["block"];
        assert_eq!(block["options"]["shell"], "none");
        assert_eq!(
            block["options"]["command"],
            json!(["bash", "-lc", fake.launch("sous").shell()])
        );
        assert_eq!(block["options"]["cwd"], json!(fake.dir.path()));
        assert_eq!(
            (window["session_id"].clone(), window["focus"].clone()),
            (json!("session:s"), json!(false))
        );
        assert_eq!(window["window_label"], "cook");
        assert!(
            chosen(fake.dir.path()),
            "a kitchen with a Rex session stays on Rex"
        );
        assert!(fake.host.alive(&cook));
        assert!(fake.host.process(&cook).is_some());
        assert!(!fake.host.alive("session:s|block:b|not-a-pid"));
        assert!(
            fake.calls()
                .iter()
                .all(|c| c.starts_with("--autostart=false "))
        );
    }

    #[test]
    fn keys_text_and_screens_reach_the_agents_tab() {
        let fake = Fake::new();
        let h = "session:s|block:b|1";
        fake.host.press(h, "Enter").unwrap();
        fake.host.press(h, "G").unwrap();
        assert!(fake.host.press(h, "F1").is_err());
        fake.host.type_text(h, "a secret").unwrap();
        assert!(fake.host.type_text(h, "two\nlines").is_err());
        let calls = fake.calls();
        assert!(calls.contains(&"--autostart=false send-key -b block:b enter".into()));
        assert!(calls.contains(&"--autostart=false send -b block:b G".into()));
        assert!(!calls.iter().any(|c| c.contains("secret")), "{calls:?}");
        assert_eq!(
            fake.input("block.event"),
            json!({"session_id":"session:s","block_id":"block:b",
                   "event":{"type":"paste","payload":{"text":"a secret"}}})
        );
        assert_eq!(fake.host.screen(h, true).unwrap(), "old\nline 1\nline 2");
        assert_eq!(fake.host.screen(h, false).unwrap(), "line 1\nline 2");
    }

    #[test]
    fn attach_shows_the_agents_tab_in_this_macs_app() {
        let mut fake = Fake::new();
        let cook = {
            fake.host.start(&fake.launch("sous")).unwrap();
            fake.host.start(&fake.launch("cook")).unwrap()
        };
        let rex = fake.dir.path().join("rex").display().to_string();
        let show = |window: &[&str]| {
            [
                &rex,
                "--autostart=false",
                "-C",
                "client:here",
                "do",
                "session.select",
            ]
            .iter()
            .chain([&"session_id=session:s"])
            .chain(window)
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
        };
        assert_eq!(
            fake.host.attach(&cook).unwrap(),
            show(&["window_id=window:b"])
        );
        assert_eq!(fake.host.attach_kitchen().unwrap(), show(&[]));
    }

    #[test]
    fn stop_closes_a_tab_and_close_ends_the_session() {
        let mut fake = Fake::new();
        let cook = fake.host.start(&fake.launch("cook")).unwrap();
        fake.host.stop(&cook).unwrap();
        assert_eq!(
            fake.input("block.close"),
            json!({"session_id":"session:s","block_id":"block:a"})
        );
        fake.host.close().unwrap();
        assert_eq!(
            fake.input("session.destroy"),
            json!({"session_id":"session:s"})
        );
        assert!(!chosen(fake.dir.path()));
        assert!(fake.host.attach_kitchen().is_err());
    }

    #[test]
    fn the_host_setting_chooses_rex() {
        let root = tempfile::tempdir().unwrap();
        let (home, project) = (root.path().join("kitchens/k"), root.path().join("project"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(project.join(".kitchen")).unwrap();
        let saved = json!({"name":"project","cwd":project});
        fs::write(home.join("project.json"), saved.to_string()).unwrap();
        let config = project.join(".kitchen/config.toml");
        for (global, local, rex) in [
            (None, None, false),
            (Some("host = \"rex\""), None, true),
            (Some("host = \"rex\""), Some("host = \"tmux\""), false),
            (None, Some("host = \"rex\""), true),
            (None, Some("host = \"bogus\""), false),
        ] {
            let _ = fs::remove_file(root.path().join("config.toml"));
            let _ = fs::remove_file(&config);
            if let Some(text) = global {
                fs::write(root.path().join("config.toml"), text).unwrap();
            }
            if let Some(text) = local {
                fs::write(&config, text).unwrap();
            }
            assert_eq!(chosen(&home), rex, "{global:?} {local:?}");
        }
        fs::write(home.join(RECORD), "session:s").unwrap();
        assert!(chosen(&home), "a live Rex session outlasts the setting");
    }
}
