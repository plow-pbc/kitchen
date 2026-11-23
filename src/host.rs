//! The tmux backend owns all server, pane, and key details.
use crate::{
    platform::quote,
    session::{Host, Launch},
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

/// The pane option that names a pane's status tap file.
const TAP_OPTION: &str = "@kitchen_tap";

/// Whether a tmux version is at least 3.7, the first release with the `pane_pipe_pid` and
/// `bracket_paste_flag` formats that a status tap and `paste` rely on.
fn tap_capable(version: &str) -> bool {
    let number = version
        .trim()
        .trim_start_matches("tmux ")
        .trim_start_matches("next-");
    let mut parts = number.split('.').map(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u32>()
            .ok()
    });
    matches!((parts.next(), parts.next()), (Some(Some(major)), Some(Some(minor))) if (major, minor) >= (3, 7))
}

pub struct Multiplexer {
    socket: PathBuf,
    home: PathBuf,
}
impl Multiplexer {
    pub fn new(home: &Path) -> Result<Self> {
        Ok(Self {
            socket: crate::runtime::socket_path(home, "host.sock")?,
            home: fs::canonicalize(home)?,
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
        self.run_with_input(args, None)
    }
    fn run_with_input(&self, args: &[&str], input: Option<&str>) -> Result<String> {
        let mut command = Command::new("tmux");
        command.args(["-S"]).arg(&self.socket).args(args);
        let output = match input {
            None => command.output()?,
            Some(input) => {
                let mut child = command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;
                child
                    .stdin
                    .take()
                    .expect("stdin is piped")
                    .write_all(input.as_bytes())?;
                child.wait_with_output()?
            }
        };
        if !output.status.success() {
            bail!("tmux: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned())
    }
    /// Pipes a new pane's output to the `kitchen pane-status` filter, records the tap file on
    /// the pane, then lets the pane's program start.
    fn tap(&self, handle: &str, dir: &Path, gate: &str) -> Result<()> {
        let (pane, pid) = handle.split_once(':').context("invalid pane handle")?;
        // tmux expands formats and strftime escapes in the filter command, so the file name
        // keeps no `%`, and the command escapes both.
        let id = pane.trim_start_matches('%');
        let file = dir.join(format!("status-{id}-{pid}.jsonl"));
        crate::tap::create(&file)?;
        let filter = format!(
            "exec {} pane-status {}",
            quote(&self.home.join("bin/kitchen").to_string_lossy()),
            quote(&file.to_string_lossy())
        )
        .replace('%', "%%")
        .replace('#', "##");
        let file = file.to_string_lossy();
        self.run(&["pipe-pane", "-o", "-t", pane, &filter])?;
        self.run(&["set-option", "-p", "-t", pane, TAP_OPTION, &file])?;
        self.run(&["wait-for", "-S", gate])?;
        Ok(())
    }
}
impl Host for Multiplexer {
    fn process(&self, handle: &str) -> Option<crate::platform::Process> {
        self.target(handle).ok()?;
        crate::platform::Process::capture(handle.split_once(':')?.1.parse().ok()?).ok()
    }
    /// Starts the launch in a new window. A launch that asks its program for OSC 7501 status
    /// (`crate::tap::OSC_ENV`) also gets a status tap, and its program starts only once the tap
    /// is in place, so no early record is missed.
    fn start(&mut self, launch: &Launch) -> Result<String> {
        let tap = match launch.env.get("KITCHEN_EXECUTION") {
            _ if launch
                .env
                .get(crate::tap::OSC_ENV)
                .is_none_or(|v| v != "on") =>
            {
                None
            }
            Some(execution) => {
                // The running server decides which formats work, whatever the client's version.
                let version =
                    self.run(&["start-server", ";", "display-message", "-p", "#{version}"])?;
                if !tap_capable(&version) {
                    bail!("agy cooks need tmux 3.7 or later; found {version}");
                }
                let gate = format!("kitchen-tap-{}", uuid::Uuid::new_v4());
                Some((self.home.join("agents").join(execution), gate))
            }
            None => bail!("a tapped launch needs KITCHEN_EXECUTION"),
        };
        // A wait-for signal sent before the pane waits is kept, so the order doesn't matter. The
        // pane's login shell may not have tmux on its PATH, so it gets this process's tmux.
        let wait = match &tap {
            Some((_, gate)) => format!(
                "{} -S {} wait-for {gate} || exit 1; ",
                quote(&crate::platform::executable("tmux")?.to_string_lossy()),
                quote(&self.socket.to_string_lossy())
            ),
            None => String::new(),
        };
        let script = format!("unset TMUX TMUX_PANE; {wait}{}", launch.shell());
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
            // A test process can die without unwinding; its server, and agy in it, go too.
            #[cfg(test)]
            self.run(&[
                "run-shell",
                "-b",
                &format!(
                    "while kill -0 {} 2>/dev/null; do sleep 1; done; {} -S {} kill-server",
                    std::process::id(),
                    quote(&crate::platform::executable("tmux")?.to_string_lossy()),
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
        if let Some((dir, gate)) = tap
            && let Err(e) = self.tap(&result, &dir, &gate)
        {
            let pane = result.split(':').next().unwrap();
            let screen = self
                .run(&["capture-pane", "-p", "-t", pane])
                .unwrap_or_default();
            let _ = self.run(&["kill-pane", "-t", pane]);
            return Err(e.context(format!(
                "cannot tap the agent's pane; its last screen lines:\n{screen}"
            )));
        }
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
    fn newline(&self, h: &str) -> Result<()> {
        self.run(&["send-keys", "-t", &self.target(h)?, "C-j"])
            .map(drop)
    }
    fn paste(&self, h: &str, text: &str) -> Result<()> {
        let pane = self.target(h)?;
        let buffer = format!("kitchen-paste-{}", uuid::Uuid::new_v4());
        self.run_with_input(&["load-buffer", "-b", &buffer, "-"], Some(text))?;
        // Without bracketed paste, a newline in the text would press Enter. The check and the
        // paste run in one command queue, so the program can't turn it off in between.
        let pasted = self.run(&[
            "if-shell",
            "-F",
            "-t",
            &pane,
            "#{bracket_paste_flag}",
            &format!("paste-buffer -d -p -b {buffer} -t {pane}"),
            &format!("delete-buffer -b {buffer} ; display-message -p refused"),
        ]);
        match pasted {
            Ok(reply) if reply == "refused" => {
                bail!("the agent's pane has not turned on bracketed paste")
            }
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = self.run(&["delete-buffer", "-b", &buffer]);
                Err(e)
            }
        }
    }
    fn status(&self, h: &str, from: u64) -> Result<crate::tap::Tap> {
        let pane = self.target(h)?;
        let info = self.run(&[
            "display-message",
            "-p",
            "-t",
            &pane,
            &format!("#{{pane_pipe}}:#{{pane_pipe_pid}}:#{{{TAP_OPTION}}}"),
        ])?;
        let mut fields = info.splitn(3, ':');
        let (pipe, pid, file) = (fields.next(), fields.next(), fields.next().unwrap_or(""));
        if file.is_empty() {
            bail!("the agent's pane has no status tap");
        }
        // tmux notices a dead filter only when the pane next prints, so check the process too.
        let running = pid
            .and_then(|pid| pid.parse().ok())
            .is_some_and(crate::platform::alive);
        if pipe != Some("1") || !running {
            return Err(crate::tap::TapError::Lost.into());
        }
        crate::tap::read(Path::new(file), from)
    }
    fn cursor(&self, h: &str) -> Result<(u16, u16)> {
        let pane = self.target(h)?;
        let reply = self.run(&[
            "display-message",
            "-p",
            "-t",
            &pane,
            "#{cursor_x}:#{cursor_y}",
        ])?;
        let (x, y) = reply.split_once(':').context("unexpected tmux reply")?;
        Ok((x.parse()?, y.parse()?))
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
    fn tap_needs_tmux_3_7() {
        for (version, capable) in [
            ("3.8", true),
            ("tmux 3.8\n", true),
            ("tmux 3.7a", true),
            ("tmux next-3.9", true),
            ("tmux 4.0", true),
            ("tmux 3.6b", false),
            ("tmux 2.9", false),
            ("tmux master", false),
            ("", false),
        ] {
            assert_eq!(tap_capable(version), capable, "{version}");
        }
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
    #[test]
    #[ignore = "live host check: requires tmux and the built kitchen binary"]
    fn status_tap_paste_and_cursor() {
        let home = disposable_home("tap-test-");
        // The filter runs as <home>/bin/kitchen, as the supervisor installs it.
        let exe = std::env::current_exe().unwrap();
        let kitchen = exe.parent().unwrap().parent().unwrap().join("kitchen");
        fs::create_dir_all(home.path().join("bin")).unwrap();
        std::os::unix::fs::symlink(&kitchen, home.path().join("bin/kitchen")).unwrap();
        // The record is printed at once, so it reaches the tap only if the program waits for
        // it. Like a TUI, the program doesn't end a line at a carriage return.
        let script = r#"
            printf '\033]7501;state=idle:app=antigravity\007'
            stty -icrnl
            printf '\033[?2004hready>'
            IFS= read -r line
            printf '\033]7501;state=sleeping:app=antigravity\007'
            exec sleep 60
        "#;
        let launch = Launch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: BTreeMap::from([
                ("KITCHEN_EXECUTION".into(), "test".into()),
                (crate::tap::OSC_ENV.into(), "on".into()),
            ]),
            cwd: home.path().into(),
        };
        let mut host = Multiplexer::new(home.path()).unwrap();
        let h = host.start(&launch).unwrap();
        let pane = h.split(':').next().unwrap().to_owned();
        let mut first = None;
        wait_for("the first record", || {
            first = Some(host.status(&h, 0).unwrap()).filter(|t| !t.records.is_empty());
            first.is_some() && host.screen(&h, false).unwrap().contains("ready>")
        });
        let first = first.unwrap();
        // The gate names tmux by its full path; the pane's login shell may not find it.
        let started = host
            .run(&[
                "display-message",
                "-p",
                "-t",
                &pane,
                "#{pane_start_command}",
            ])
            .unwrap();
        let tmux = crate::platform::executable("tmux").unwrap();
        assert!(
            tmux.is_absolute() && started.contains(&format!("{}'", tmux.display())),
            "{started}"
        );
        let screen = host.screen(&h, false).unwrap();
        let row = screen.lines().position(|l| l.contains("ready>")).unwrap();
        let cursor = host.cursor(&h).unwrap();
        host.paste(&h, "hello\nkitchen").unwrap();
        wait_for("the paste", || {
            host.screen(&h, false).unwrap().contains("[201~")
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let pasted = host.screen(&h, false).unwrap();
        let unsubmitted = host.status(&h, first.offset).unwrap();
        host.run(&["send-keys", "-t", &pane, "C-j"]).unwrap();
        let mut incompatible = None;
        wait_for("the unknown state", || {
            incompatible = host.status(&h, first.offset).err().map(|e| e.to_string());
            incompatible.is_some()
        });
        let pipe = host
            .run(&["display-message", "-p", "-t", &pane, "#{pane_pipe_pid}"])
            .unwrap();
        crate::platform::stop(pipe.parse().unwrap());
        let mut lost = None;
        wait_for("the lost tap", || {
            lost = host
                .status(&h, first.offset)
                .unwrap_err()
                .downcast::<crate::tap::TapError>()
                .ok();
            lost == Some(crate::tap::TapError::Lost)
        });
        host.close().unwrap();
        assert_eq!(
            first.records,
            [crate::tap::parse("state=idle:app=antigravity").unwrap()]
        );
        assert_eq!(cursor, (6, row as u16), "{screen}");
        // tmux turns the newline into a carriage return inside the brackets, which the
        // terminal echoes as ^M, and the paste submitted nothing.
        assert!(
            pasted.contains("ready>^[[200~hello^Mkitchen^[[201~"),
            "{pasted}"
        );
        assert!(unsubmitted.records.is_empty());
        let incompatible = incompatible.unwrap();
        assert_eq!(
            incompatible,
            "status tap incompatible: state=sleeping:app=antigravity"
        );
        println!(
            "first record: {:?} (offset {})",
            first.records, first.offset
        );
        println!("cursor before paste: {cursor:?}; prompt row {row}");
        println!(
            "pasted line: {}",
            pasted.lines().find(|l| l.contains("ready>")).unwrap()
        );
        println!("after the line feed: {incompatible}");
        println!("after killing pipe pid {pipe}: {lost:?}");
    }
    #[test]
    #[ignore = "live host check: requires tmux"]
    fn paste_never_lands_unbracketed() {
        let home = disposable_home("paste-test-");
        // The program keeps turning bracketed paste on and off, as a TUI that is redrawing may.
        let script = r#"
            stty -icrnl
            while :; do printf '\033[?2004h'; sleep 0.001; printf '\033[?2004l'; sleep 0.001; done
        "#;
        let launch = Launch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: BTreeMap::from([("KITCHEN_EXECUTION".into(), "test".into())]),
            cwd: home.path().into(),
        };
        let mut host = Multiplexer::new(home.path()).unwrap();
        let h = host.start(&launch).unwrap();
        let pane = h.split(':').next().unwrap().to_owned();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut refused = 0;
        for n in 0..40 {
            match host.paste(&h, &format!("p{n};")) {
                Ok(()) => {}
                Err(e) if e.to_string().contains("bracketed paste") => refused += 1,
                Err(e) => panic!("{e:#}"),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        let screen = host
            .run(&["capture-pane", "-p", "-J", "-t", &pane])
            .unwrap();
        let buffers = host
            .run(&["list-buffers", "-F", "#{buffer_name}"])
            .unwrap_or_default();
        host.close().unwrap();
        let raw: Vec<_> = (0..40)
            .map(|n| format!("p{n};"))
            .filter(|t| {
                screen.matches(t.as_str()).count()
                    != screen.matches(&format!("^[[200~{t}^[[201~")).count()
            })
            .collect();
        println!("refused {refused} of 40 pastes; unbracketed: {raw:?}");
        assert!(raw.is_empty(), "{screen}");
        assert!(refused < 40, "no paste landed");
        assert!(buffers.is_empty(), "{buffers}");
    }
    #[test]
    #[ignore = "live screen regression: uses a disposable host"]
    fn current_screen_excludes_old_popup_scrollback() {
        let root = std::env::temp_dir();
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
