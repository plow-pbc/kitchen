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
/// How many 50 ms checks a tapped pane makes for its tap before exiting without starting its
/// program.
const TAP_GATE_TRIES: u32 = 200;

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
    /// the pane, then opens the pane's gate.
    fn tap(&self, handle: &str, dir: &Path, gate: &Path) -> Result<()> {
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
        fs::write(gate, "")?;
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
            _ if !launch.env.contains_key(crate::tap::OSC_ENV) => None,
            Some(execution) => {
                let dir = self.home.join("agents").join(execution);
                let gate = dir.join(format!("tap-gate-{}", uuid::Uuid::new_v4()));
                Some((dir, gate))
            }
            None => bail!("a tapped launch needs KITCHEN_EXECUTION"),
        };
        let wait = match &tap {
            Some((_, gate)) => format!(
                "gate={}; i=0; while [ ! -e \"$gate\" ]; do i=$((i + 1)); \
                 if [ $i -gt {TAP_GATE_TRIES} ]; then echo 'kitchen: status tap did not start' >&2; exit 1; fi; \
                 sleep 0.05; done; rm -f \"$gate\"; ",
                quote(&gate.to_string_lossy())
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
            self.run(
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
            )?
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
            let _ = self.run(&["kill-pane", "-t", result.split(':').next().unwrap()]);
            return Err(e.context("cannot tap the agent's pane"));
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
    fn paste(&self, h: &str, text: &str) -> Result<()> {
        let pane = self.target(h)?;
        // Without bracketed paste, a newline in the text would press Enter.
        if self.run(&[
            "display-message",
            "-p",
            "-t",
            &pane,
            "#{bracket_paste_flag}",
        ])? != "1"
        {
            bail!("the agent's pane has not turned on bracketed paste");
        }
        let buffer = format!("kitchen-paste-{}", uuid::Uuid::new_v4());
        self.run_with_input(&["load-buffer", "-b", &buffer, "-"], Some(text))?;
        let pasted = self.run(&["paste-buffer", "-d", "-p", "-b", &buffer, "-t", &pane]);
        if pasted.is_err() {
            let _ = self.run(&["delete-buffer", "-b", &buffer]);
        }
        pasted.map(drop)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    #[test]
    #[ignore = "live host check: requires the installed session host"]
    fn handles_windows_and_socket_cleanup() {
        let root = PathBuf::from(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
        );
        fs::create_dir_all(&root).unwrap();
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
    #[ignore = "live host check: requires tmux and the built kitchen binary"]
    fn status_tap_paste_and_cursor() {
        // The filter runs as <home>/bin/kitchen, as the supervisor installs it.
        let exe = std::env::current_exe().unwrap();
        let kitchen = exe.parent().unwrap().parent().unwrap().join("kitchen");
        assert!(kitchen.exists(), "build the kitchen binary first");
        let root = PathBuf::from(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
        );
        fs::create_dir_all(&root).unwrap();
        let home = tempfile::Builder::new()
            .prefix("tap-test-")
            .tempdir_in(root)
            .unwrap();
        fs::create_dir_all(home.path().join("agents/test")).unwrap();
        fs::create_dir_all(home.path().join("bin")).unwrap();
        std::os::unix::fs::symlink(&kitchen, home.path().join("bin/kitchen")).unwrap();
        // The first record is printed at once, so it reaches the tap only if the program waits
        // for it. The second is split across writes. Like a TUI, the program doesn't take a
        // carriage return as the end of a line, so only a line feed submits it.
        let script = r#"
            printf '\033]7501;state=blocked:kind=auth:app=antigravity:msg=U2lnbiBpbiByZXF1aXJlZA==\007'
            printf '\033]7501;state=wor'; sleep 0.2; printf 'king:app=antigravity\007'
            printf '\033]7501;state=done:app=antigravity:msg=UE9ORw==\033\\'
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
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            for _ in 0..250 {
                if done() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("timed out waiting for {what}");
        };
        let records = std::cell::RefCell::new(Vec::new());
        let offset = std::cell::Cell::new(0);
        wait("three records", &|| {
            let tap = host.status(&h, offset.get()).unwrap();
            records.borrow_mut().extend(tap.records);
            offset.set(tap.offset);
            records.borrow().len() == 3
        });
        wait("the prompt", &|| {
            host.screen(&h, false).unwrap().contains("ready>")
        });
        let screen = host.screen(&h, false).unwrap();
        let row = screen.lines().position(|l| l.contains("ready>")).unwrap();
        let cursor = host.cursor(&h).unwrap();
        host.paste(&h, "hello\nkitchen").unwrap();
        wait("the paste", &|| {
            host.screen(&h, false).unwrap().contains("^[[200~hello")
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let pasted = host.screen(&h, false).unwrap();
        let unsubmitted = host.status(&h, offset.get()).unwrap();
        host.run(&["send-keys", "-t", h.split(':').next().unwrap(), "C-j"])
            .unwrap();
        let incompatible = std::cell::RefCell::new(None);
        wait("the unknown state", &|| {
            match host.status(&h, offset.get()) {
                Ok(tap) => assert!(tap.records.is_empty(), "{tap:?}"),
                Err(e) => *incompatible.borrow_mut() = Some(e.to_string()),
            }
            incompatible.borrow().is_some()
        });
        let pipe = host
            .run(&[
                "display-message",
                "-p",
                "-t",
                h.split(':').next().unwrap(),
                "#{pane_pipe_pid}",
            ])
            .unwrap();
        crate::platform::stop(pipe.parse().unwrap());
        let lost = std::cell::RefCell::new(None);
        wait("the lost tap", &|| {
            *lost.borrow_mut() = host
                .status(&h, offset.get())
                .err()
                .and_then(|e| e.downcast_ref::<crate::tap::TapError>().cloned());
            lost.borrow().as_ref() == Some(&crate::tap::TapError::Lost)
        });
        let file = home
            .path()
            .join("agents/test")
            .join(format!("status-{}.jsonl", h[1..].replace(':', "-")));
        let gates: Vec<_> = fs::read_dir(home.path().join("agents/test"))
            .unwrap()
            .filter_map(|e| e.unwrap().file_name().into_string().ok())
            .filter(|n| n.starts_with("tap-gate-"))
            .collect();
        host.close().unwrap();
        use crate::tap::{Kind, ProgramStatus, State};
        let record = |state, kind, msg: Option<&str>| ProgramStatus {
            state,
            kind,
            msg: msg.map(String::from),
            app: "antigravity".into(),
        };
        assert_eq!(
            *records.borrow(),
            [
                record(State::Blocked, Some(Kind::Auth), Some("Sign in required")),
                record(State::Working, None, None),
                record(State::Done, None, Some("PONG")),
            ]
        );
        let written = fs::read_to_string(&file).unwrap();
        assert_eq!(
            offset.get() as usize,
            written.find(r#"{"osc":"state=sleeping"#).unwrap(),
            "{written}"
        );
        assert_eq!(cursor, (6, row as u16), "{screen}");
        // tmux turns each newline into a carriage return inside the brackets, which the
        // terminal echoes as ^M, and the paste submitted nothing.
        assert!(
            pasted.contains("ready>^[[200~hello^Mkitchen^[[201~"),
            "{pasted}"
        );
        assert!(unsubmitted.records.is_empty());
        let incompatible = incompatible.into_inner().unwrap();
        assert_eq!(
            incompatible,
            "status tap incompatible: state=sleeping:app=antigravity"
        );
        assert!(gates.is_empty(), "{gates:?}");
        println!("records: {:?}", records.borrow());
        println!("cursor before paste: {cursor:?}; prompt row {row}");
        println!(
            "pasted line: {}",
            pasted.lines().find(|l| l.contains("ready>")).unwrap()
        );
        println!("after the line feed: {incompatible}");
        println!("after killing pipe pid {pipe}: {:?}", lost.borrow());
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
}
