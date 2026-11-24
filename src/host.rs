//! The tmux backend owns all server, pane, and key details.
use crate::{
    platform::quote,
    session::{Host, Launch, NotPasted},
};
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Kitchen's own tmux look and feel, set on its private server before the first window opens
/// so they apply whether or not the user has a tmux.conf. Each entry is one set-option call.
const SETTINGS: &[&[&str]] = &[
    // Clickable window tabs, and the wheel scrolls back through an agent's output.
    &["-g", "mouse", "on"],
    &["-g", "status", "on"],
    &["-g", "history-limit", "10000"],
    // Window numbers in the tab bar start at 1.
    &["-g", "base-index", "1"],
    &["-gw", "pane-base-index", "1"],
    // Tabs keep the agent names kitchen gives them.
    &["-g", "allow-rename", "off"],
    // Escape reaches the agent at once instead of waiting for a key sequence.
    &["-s", "escape-time", "10"],
    // A quiet status bar: kitchen on the left, plain tabs, the current tab bold cyan.
    &["-g", "status-style", "bg=default,fg=white"],
    &["-g", "status-left", "#[bold] #S "],
    &["-g", "status-right", ""],
    &["-g", "window-status-format", " #W "],
    &["-g", "window-status-current-format", "#[bold,fg=cyan] #W "],
];

/// The tmux session of viewer `viewer`, whose name the caller chose.
fn viewer_session(viewer: &str) -> Result<String> {
    if viewer.is_empty()
        || !viewer
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        bail!("invalid viewer name {viewer:?}; use letters, digits and dashes");
    }
    Ok(format!("view-{viewer}"))
}

/// The board viewer sessions in a `list-sessions` listing of `name attached-count` lines that
/// no client is attached to.
fn unattached_board_viewers(listing: &str) -> Vec<&str> {
    listing
        .lines()
        .filter_map(|line| line.rsplit_once(' '))
        .filter(|(name, attached)| name.starts_with("view-board-") && *attached == "0")
        .map(|(name, _)| name)
        .collect()
}

pub struct Multiplexer {
    socket: PathBuf,
}
impl Multiplexer {
    pub fn new(home: &Path) -> Result<Self> {
        Ok(Self {
            socket: crate::runtime::socket_path(home, "host.sock")?,
        })
    }
    fn attach_args(&self, h: &str) -> Vec<String> {
        [
            "tmux",
            "-S",
            &self.socket.to_string_lossy(),
            "select-window",
            "-t",
            h.split(':').next().unwrap_or(h),
            ";",
            "attach-session",
            "-t",
            "=kitchen",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }
    fn target(&self, handle: &str) -> Result<String> {
        let pane = handle.split(':').next().unwrap_or(handle);
        if self.run(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{pane_id}:#{pane_pid}:#{pane_dead}",
        ])? != format!("{handle}:0")
        {
            bail!("stale session handle");
        }
        Ok(pane.to_owned())
    }
    fn run(&self, args: &[&str]) -> Result<String> {
        let output = Command::new("tmux")
            .args(["-S"])
            .arg(&self.socket)
            .args(args)
            .output()?;
        if !output.status.success() {
            bail!("tmux: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned())
    }
}
impl Host for Multiplexer {
    fn process(&self, handle: &str) -> Option<crate::platform::Process> {
        self.target(handle).ok()?;
        crate::platform::Process::capture(handle.split_once(':')?.1.parse().ok()?).ok()
    }
    fn start(&mut self, launch: &Launch) -> Result<String> {
        let script = format!("unset TMUX TMUX_PANE; {}", launch.shell());
        let command = format!("exec bash -lc {}", quote(&script));
        let cwd = launch.cwd.to_string_lossy();
        let name = launch
            .env
            .get("KITCHEN_AGENT")
            .map(String::as_str)
            .unwrap_or("agent");
        let result = if self.run(&["has-session", "-t", "=kitchen"]).is_ok() {
            self.run(&[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}:#{pane_pid}",
                "-t",
                "kitchen:",
                "-n",
                name,
                "-c",
                &cwd,
                &command,
            ])?
        } else {
            let mut args = vec!["start-server"];
            for setting in SETTINGS {
                args.push(";");
                args.push("set-option");
                args.extend_from_slice(setting);
            }
            args.push(";");
            let pane = self.run(
                &[
                    &args[..],
                    &[
                        "new-session",
                        "-d",
                        "-P",
                        "-F",
                        "#{pane_id}:#{pane_pid}",
                        "-s",
                        "kitchen",
                        "-x",
                        "140",
                        "-y",
                        "45",
                        "-n",
                        name,
                        "-c",
                        &cwd,
                        &command,
                    ],
                ]
                .concat(),
            )?;
            // A test process can die without unwinding; its server, and whatever runs in it, go too.
            #[cfg(test)]
            self.run(&[
                "run-shell",
                "-b",
                &format!(
                    "while kill -0 {} 2>/dev/null; do sleep 1; done; tmux -S {} kill-server",
                    std::process::id(),
                    quote(&self.socket.to_string_lossy())
                ),
            ])?;
            pane
        };
        self.run(&[
            "set-window-option",
            "-t",
            result.split(':').next().unwrap(),
            "automatic-rename",
            "off",
        ])?;
        Ok(result)
    }
    fn alive(&mut self, h: &str) -> bool {
        self.target(h).is_ok()
    }
    fn owns_hook(&self, h: &str, parent: u32) -> bool {
        h.split_once(':')
            .and_then(|(_, pid)| pid.parse().ok())
            .is_some_and(|pid| crate::platform::owned_hook(parent, pid))
    }
    fn stop(&mut self, h: &str) -> Result<()> {
        if let Ok(pane) = self.target(h) {
            self.run(&["kill-pane", "-t", &pane])?;
        }
        Ok(())
    }
    fn view(&self, h: &str) -> String {
        self.attach_args(h)
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(" ")
    }
    fn attach(&self, h: &str) -> Result<Vec<String>> {
        self.target(h)?;
        Ok(self.attach_args(h))
    }
    fn attach_kitchen(&self) -> Result<Vec<String>> {
        if self.run(&["has-session", "-t", "=kitchen"]).is_err() {
            bail!(
                "no agent in this kitchen is running in the background yet; hire a cook, or start the kitchen with kitchen open --detach"
            );
        }
        // The status line holds the window list, so turn it on; its look stays the user's own.
        Ok([
            "tmux",
            "-S",
            &self.socket.to_string_lossy(),
            "set-option",
            "-t",
            "=kitchen:",
            "status",
            "on",
            ";",
            "attach-session",
            "-t",
            "=kitchen",
        ]
        .into_iter()
        .map(String::from)
        .collect())
    }
    fn jump(&self, h: &str, viewer: &str) -> Result<Vec<String>> {
        let pane = self.target(h)?;
        let session = viewer_session(viewer)?;
        let window = self.run(&["display-message", "-p", "-t", &pane, "#{window_id}"])?;
        // A session grouped with the kitchen's shares its windows but has its own current
        // window, so selecting the agent's window here moves no other viewer, and an
        // ignore-size client leaves every window at the size its other viewers give it. tmux
        // runs the chain at once and stops at a failing command; the viewer's caller ends the
        // session with `end_view` whatever happened.
        Ok([
            "tmux",
            "-S",
            &self.socket.to_string_lossy(),
            "new-session",
            "-f",
            "ignore-size",
            "-t",
            "=kitchen",
            "-s",
            &session,
            ";",
            // set-option takes no `=` exact-match target; the name is unique to this viewer.
            "set-option",
            "-t",
            &session,
            "destroy-unattached",
            "on",
            ";",
            "select-window",
            "-t",
            &format!("={session}:{window}"),
        ]
        .into_iter()
        .map(String::from)
        .collect())
    }
    fn viewing(&self, h: &str, viewer: &str) -> Result<bool> {
        let pane = self.target(h)?;
        let session = viewer_session(viewer)?;
        let window = self.run(&["display-message", "-p", "-t", &pane, "#{window_id}"])?;
        let Ok(shown) = self.run(&[
            "list-clients",
            "-t",
            &format!("={session}"),
            "-F",
            "#{window_id}",
        ]) else {
            return Ok(false);
        };
        Ok(shown.lines().any(|w| w == window))
    }
    fn tell(&self, viewer: &str, text: &str) -> Result<()> {
        let session = viewer_session(viewer)?;
        let clients = self.run(&[
            "list-clients",
            "-t",
            &format!("={session}"),
            "-F",
            "#{client_name}",
        ])?;
        // `#` starts a tmux format; doubled, it is shown as itself.
        let text = text.replace('#', "##");
        for client in clients.lines() {
            self.run(&["display-message", "-c", client, "-d", "6000", &text])?;
        }
        Ok(())
    }
    fn end_view(&self, viewer: &str) -> Result<()> {
        let session = viewer_session(viewer)?;
        if self
            .run(&["has-session", "-t", &format!("={session}")])
            .is_ok()
        {
            self.run(&["kill-session", "-t", &format!("={session}")])?;
        }
        Ok(())
    }
    fn sweep_views(&self) -> Result<usize> {
        let Ok(listing) = self.run(&["list-sessions", "-F", "#{session_name} #{session_attached}"])
        else {
            // No server, so no viewers.
            return Ok(0);
        };
        let orphans = unattached_board_viewers(&listing);
        for session in &orphans {
            self.run(&["kill-session", "-t", &format!("={session}")])?;
        }
        Ok(orphans.len())
    }
    fn paste(&self, h: &str, text: &str) -> Result<(), NotPasted> {
        // A paste is text only: tmux would turn a newline into Enter.
        if text.chars().any(char::is_control) {
            return Err(anyhow::anyhow!("refusing to paste control characters").into());
        }
        let pane = self.target(h)?;
        // Only an agent that turned bracketed paste on reads a paste as text, not keys.
        if self.run(&[
            "display-message",
            "-p",
            "-t",
            &pane,
            "#{bracket_paste_flag}",
        ])? != "1"
        {
            return Err(anyhow::anyhow!("the agent has not turned on bracketed paste").into());
        }
        self.run(&[
            "set-buffer",
            "-b",
            "kitchen-paste",
            "--",
            text,
            ";",
            "paste-buffer",
            "-p",
            "-d",
            "-b",
            "kitchen-paste",
            "-t",
            &pane,
        ])
        .map_err(NotPasted::Unknown)?;
        Ok(())
    }
    fn screen(&self, h: &str, full: bool) -> Result<String> {
        self.run(&[
            "capture-pane",
            "-p",
            "-t",
            &self.target(h)?,
            "-S",
            if full { "-" } else { "0" },
        ])
    }
    fn press(&self, h: &str, key: &str) -> Result<()> {
        if !["Enter", "Escape", "Up", "Down", "Left", "Right", "Tab"].contains(&key)
            && !(key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric())
        {
            bail!(
                "unsupported key; choose a single letter/digit, Enter, Escape, Up, Down, Left, Right or Tab"
            );
        }
        self.run(&["send-keys", "-t", &self.target(h)?, key])?;
        Ok(())
    }
    fn type_text(&self, h: &str, text: &str) -> Result<()> {
        // A line break would submit before the separate Enter in agents that don't take pastes.
        if text.contains(['\n', '\r']) {
            bail!(
                "type takes one line of text; send Enter with kitchen press NAME Enter --expect TEXT"
            );
        }
        let target = self.target(h)?;
        // On stdin, so the text never shows in a process list.
        let mut load = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .args(["load-buffer", "-b", "kitchen-type", "-"])
            .stdin(Stdio::piped())
            .spawn()?;
        load.stdin
            .take()
            .context("tmux stdin")?
            .write_all(text.as_bytes())?;
        if !load.wait()?.success() {
            bail!("tmux could not load the text");
        }
        // A bracketed paste where the agent asks for one.
        self.run(&["paste-buffer", "-dp", "-b", "kitchen-type", "-t", &target])?;
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        if self.run(&["has-session", "-t", "=kitchen"]).is_ok() {
            self.run(&["kill-server"])?;
        }
        if self.socket.exists() {
            fs::remove_file(&self.socket)?;
        }
        Ok(())
    }
}

/// A test that panics still takes its server down.
#[cfg(test)]
impl Drop for Multiplexer {
    fn drop(&mut self) {
        if self.socket.exists() {
            let _ = self.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweep_ends_only_board_viewers_nobody_is_attached_to() {
        let listing = "kitchen 1\nview-board-0a1b2c3d4e5f 0\nview-board-ffffffffffff 1\nview-other 0\nboard-0a1b 0";
        assert_eq!(
            unattached_board_viewers(listing),
            ["view-board-0a1b2c3d4e5f"]
        );
        assert!(unattached_board_viewers("").is_empty());
    }
    use std::collections::BTreeMap;
    #[test]
    #[ignore = "live host check: requires the installed session host"]
    fn handles_windows_and_socket_cleanup() {
        let root = std::env::temp_dir();
        let home = tempfile::Builder::new()
            .prefix(&format!("host-test-{}", "x".repeat(100)))
            .tempdir_in(root)
            .unwrap();
        let execution = "test";
        fs::create_dir_all(home.path().join("agents").join(execution)).unwrap();
        let launch = Launch {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "i=0; while [ $i -lt 250 ]; do echo line-$i; i=$((i + 1)); done; exec sleep 60"
                    .into(),
            ],
            env: BTreeMap::from([
                ("KITCHEN_EXECUTION".into(), execution.into()),
                ("KITCHEN_AGENT".into(), "cook-name".into()),
            ]),
            cwd: home.path().into(),
        };
        let mut host = Multiplexer::new(home.path()).unwrap();
        let first = host.start(&launch).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let short_screen = host.screen(&first, false).unwrap();
        let full_screen = host.screen(&first, true).unwrap();
        let pane = first.split(':').next().unwrap();
        let settings: Vec<_> = SETTINGS
            .iter()
            .map(|setting| {
                host.run(&["show-options", "-v", setting[0], setting[1]])
                    .unwrap()
            })
            .collect();
        let first_window = host
            .run(&["display-message", "-p", "-t", pane, "#{window_index}"])
            .unwrap();
        let window_name = host
            .run(&["display-message", "-p", "-t", pane, "#{window_name}"])
            .unwrap();
        let automatic = host
            .run(&["show-window-options", "-v", "-t", pane, "automatic-rename"])
            .unwrap();
        assert!(host.attach(&first).unwrap().contains(&pane.to_owned()));
        let active = host
            .run(&["display-message", "-p", "#{window_id}"])
            .unwrap();
        let second = host.start(&launch).unwrap();
        assert_ne!(first, second);
        // A tmux.conf that hides the status line and styles it.
        host.run(&["set-option", "-g", "status", "off"]).unwrap();
        host.run(&["set-option", "-g", "window-status-format", " #W "])
            .unwrap();
        let whole = host.attach_kitchen().unwrap();
        let commands: Vec<_> = whole[3..].split(|a| a == ";").collect();
        assert_eq!(
            commands.last().unwrap(),
            &["attach-session", "-t", "=kitchen"]
        );
        for command in &commands[..commands.len() - 1] {
            host.run(&command.iter().map(String::as_str).collect::<Vec<_>>())
                .unwrap();
        }
        let status = host
            .run(&["show-options", "-v", "-t", "=kitchen:", "status"])
            .unwrap();
        let session_options = host.run(&["show-options", "-t", "=kitchen:"]).unwrap();
        let windows = host
            .run(&["list-windows", "-t", "=kitchen", "-F", "#{window_name}"])
            .unwrap();
        assert_eq!(
            host.run(&["display-message", "-p", "#{window_id}"])
                .unwrap(),
            active
        );
        host.close().unwrap();
        assert!(!host.socket.exists());
        assert!(host.attach_kitchen().is_err());
        std::thread::sleep(std::time::Duration::from_millis(100));
        let next = host.start(&launch).unwrap();
        let old_alive = host.alive(&first);
        host.stop(&next).unwrap();
        host.close().unwrap();
        assert!(full_screen.contains("line-0\n"));
        assert!(!short_screen.contains("line-0\n"));
        assert!(full_screen.lines().count() > short_screen.lines().count());
        println!(
            "screen lines: recent={} full={}",
            short_screen.lines().count(),
            full_screen.lines().count()
        );
        assert_eq!(status, "on");
        for (setting, value) in SETTINGS.iter().zip(&settings) {
            assert_eq!(value, setting[2].trim_end(), "{setting:?}");
        }
        assert_eq!(first_window, "1");
        assert!(
            !session_options.contains("status-format")
                && !session_options.contains("window-status"),
            "{session_options}"
        );
        assert_eq!(windows, "cook-name\ncook-name");
        assert_eq!(window_name, "cook-name");
        assert_eq!(automatic, "off");
        assert!(!old_alive, "a recycled pane must not revive an old handle");
    }
    #[test]
    #[ignore = "live screen regression: uses a disposable host"]
    fn current_screen_excludes_old_popup_scrollback() {
        let root = PathBuf::from(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
        );
        fs::create_dir_all(&root).unwrap();
        let home = tempfile::Builder::new()
            .prefix("screen-test-")
            .tempdir_in(root)
            .unwrap();
        fs::create_dir_all(home.path().join("agents/test")).unwrap();
        let launch=Launch{program:"/bin/sh".into(),args:vec!["-c".into(),"echo OLD_POPUP; read answer; i=0; while [ $i -lt 60 ]; do echo cleared-$i; i=$((i+1)); done; read answer".into()],env:BTreeMap::from([("KITCHEN_EXECUTION".into(),"test".into())]),cwd:home.path().into()};
        let mut host = Multiplexer::new(home.path()).unwrap();
        let h = host.start(&launch).unwrap();
        for _ in 0..100 {
            if host.screen(&h, false).unwrap().contains("OLD_POPUP") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        host.press(&h, "Enter").unwrap();
        for _ in 0..100 {
            if host.screen(&h, false).unwrap().contains("cleared-59") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let visible = host.screen(&h, false).unwrap();
        let full = host.screen(&h, true).unwrap();
        host.close().unwrap();
        assert!(full.contains("OLD_POPUP"));
        assert!(
            !visible.contains("OLD_POPUP"),
            "old popup remains in the press guard's screen"
        );
    }

    #[test]
    fn typed_text_must_be_one_line() {
        let home = disposable_home("type-line-test-");
        let host = Multiplexer::new(home.path()).unwrap();
        for text in ["code\n", "a\rb"] {
            let error = host.type_text("%1:@1", text).unwrap_err().to_string();
            assert!(
                error.contains("one line") && error.contains("press"),
                "{error}"
            );
        }
    }
    #[test]
    #[ignore = "live host check: requires tmux"]
    fn typed_text_waits_for_enter() {
        let home = disposable_home("type-test-");
        let launch = Launch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "read line; echo got:$line; read line".into()],
            env: BTreeMap::new(),
            cwd: home.path().into(),
        };
        let mut host = Multiplexer::new(home.path()).unwrap();
        let h = host.start(&launch).unwrap();
        let shows = |text| host.screen(&h, false).unwrap().contains(text);
        host.type_text(&h, "code 'a b'").unwrap();
        wait_for("typed text", || shows("code 'a b'"));
        assert!(!shows("got:"));
        host.press(&h, "Enter").unwrap();
        wait_for("submit", || shows("got:code 'a b'"));
        host.close().unwrap();
    }
    fn disposable_home(prefix: &str) -> tempfile::TempDir {
        // Under /tmp, whatever KITCHEN_HOME says, so the socket path stays short.
        let home = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .unwrap();
        fs::create_dir_all(home.path().join("agents/test")).unwrap();
        home
    }
    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..250 {
            if done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("timed out waiting for {what}");
    }
    /// Run by `a_test_that_dies_takes_its_server_down`: starts a pane in the folder it is
    /// given, writes its server's socket and pid there, then panics or waits to be killed.
    #[test]
    #[ignore = "helper: run by a_test_that_dies_takes_its_server_down"]
    fn dying_test() {
        let Some(dir) = std::env::var_os("KITCHEN_DYING_TEST").map(PathBuf::from) else {
            return;
        };
        let mut host = Multiplexer::new(&dir).unwrap();
        host.start(&Launch {
            program: "/bin/sleep".into(),
            args: vec!["60".into()],
            env: BTreeMap::new(),
            cwd: dir.clone(),
        })
        .unwrap();
        let pid = host.run(&["display-message", "-p", "#{pid}"]).unwrap();
        let seen = format!("{}\n{pid}", host.socket.display());
        fs::write(dir.join("seen.tmp"), seen).unwrap();
        fs::rename(dir.join("seen.tmp"), dir.join("seen")).unwrap();
        if dir.ends_with("panic") {
            panic!("dying on purpose");
        }
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[test]
    #[ignore = "live host check: requires tmux"]
    fn a_test_that_dies_takes_its_server_down() {
        let root = disposable_home("dying-");
        for how in ["panic", "kill"] {
            let dir = root.path().join(how);
            fs::create_dir_all(&dir).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["host::tests::dying_test", "--exact", "--ignored"])
                .env("KITCHEN_DYING_TEST", &dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            wait_for("the helper's server", || dir.join("seen").exists());
            let seen = fs::read_to_string(dir.join("seen")).unwrap();
            let (socket, pid) = seen.split_once('\n').unwrap();
            if how == "kill" {
                child.kill().unwrap();
            }
            child.wait().unwrap();
            let alive = || {
                std::process::Command::new("kill")
                    .args(["-0", pid])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            };
            wait_for(&format!("the {how} helper's server to stop"), || !alive());
            let _ = fs::remove_dir_all(Path::new(socket).parent().unwrap());
        }
    }
}
