#![cfg(feature = "test-host")]
#[path = "support/codex.rs"]
mod codex_mock;
#[allow(dead_code)]
#[path = "support/release.rs"]
mod release;
#[path = "../src/runtime.rs"]
mod runtime;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
struct Kitchen {
    home: tempfile::TempDir,
    cwd: PathBuf,
}
impl Kitchen {
    fn new() -> Self {
        Self::new_in(
            &std::env::var_os("KITCHEN_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir),
        )
    }
    fn new_in(base: &Path) -> Self {
        let home = tempfile::Builder::new()
            .prefix("k2-")
            .tempdir_in(base)
            .unwrap();
        let cwd = home.path().join("plain folder");
        fs::create_dir(&cwd).unwrap();
        Self { home, cwd }
    }
    fn instance(&self) -> PathBuf {
        fs::read_dir(self.home.path().join("kitchens"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }
    fn command(&self) -> Command {
        self.command_with(Path::new(env!("CARGO_BIN_EXE_kitchen")))
    }
    fn command_with(&self, program: &Path) -> Command {
        let mut c = Command::new(program);
        c.env_remove("KITCHEN_INSTANCE")
            .env_remove("KITCHEN_AGENT")
            .env("KITCHEN_RUNTIME_DIR", runtime::test_runtime())
            .env("KITCHEN_HOME", self.home.path())
            .env(
                "KITCHEN_TEST_AGENT",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent.py"),
            )
            .current_dir(&self.cwd);
        let socket = self.home.path().join("codex.sock");
        if socket.exists() {
            c.env("KITCHEN_TEST_CODEX_SOCKET", socket);
        }
        c
    }
    fn call(&self, args: &[&str]) -> Value {
        let out = self.command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let response: Value = serde_json::from_slice(&out.stdout).unwrap();
        if let Some(wiki) = response["wiki"].as_str() {
            assert!(
                fs::canonicalize(wiki)
                    .unwrap()
                    .starts_with(fs::canonicalize(self.home.path()).unwrap())
            );
        }
        response
    }
    fn wait(&self, check: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            let v = self.call(&["status", "--full"]);
            if check(&v) {
                return v;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "timed out: {v}");
            thread::sleep(Duration::from_millis(30));
        }
    }
    fn send(&self, agent: &Value, text: &str) {
        use std::os::unix::net::UnixStream;
        let mut s = UnixStream::connect(agent["socket"].as_str().unwrap()).unwrap();
        writeln!(
            s,
            "{}",
            json!({"type":"user","message":{"role":"user","content":text}})
        )
        .unwrap();
    }
    fn open(&self) {
        self.call(&["open", "--detach"]);
        self.wait(|s| agent(s, "sous")["ready"] == true);
    }
    fn wait_for_supervisor_exit(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime::socket_path(&self.instance(), "control.sock")
            .unwrap()
            .exists()
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Kitchen {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(self.home.path().join("kitchens")) {
            for entry in entries.flatten() {
                let _ = self
                    .command()
                    .arg("--kitchen-id")
                    .arg(entry.file_name())
                    .arg("close")
                    .output();
            }
        }
    }
}
/// Closes the kitchen, then puts back its folder and saved project, so a test can stage the
/// saved state a reopen will find. Close itself deletes the folder.
fn close_keeping_record(k: &Kitchen) -> PathBuf {
    let home = k.instance();
    let project = fs::read(home.join("project.json")).unwrap();
    k.call(&["close"]);
    assert!(!home.exists());
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("project.json"), project).unwrap();
    home
}
fn agent<'a>(s: &'a Value, name: &str) -> &'a Value {
    &s["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent"]["name"] == name)
        .unwrap()["agent"]
}

#[test]
fn metadata_is_refused_by_an_older_supervisor_not_answered_with_a_full_status() {
    // A supervisor that predates `--metadata` doesn't know its op and refuses it, as `main`'s
    // decode_request does, so the CLI fails rather than printing a full status.
    let k = Kitchen::new();
    let home = k.home.path().join("kitchens/legacy");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("project.json"),
        json!({"name":"legacy","cwd":k.cwd}).to_string(),
    )
    .unwrap();
    let socket = runtime::socket_path(&home, "control.sock").unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let old = thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let refused = json!({"version":2,"error":"UNSUPPORTED: this kitchen doesn't know the request op \"status-metadata\"."});
        writeln!(&stream, "{refused}").unwrap();
        line
    });
    let out = k
        .command()
        .args(["--kitchen", "legacy", "status", "--metadata"])
        .output()
        .unwrap();
    let asked: Value = serde_json::from_str(&old.join().unwrap()).unwrap();
    assert_eq!(asked["op"], "status-metadata");
    assert!(!out.status.success());
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        stdout.is_empty() && stderr.contains("UNSUPPORTED"),
        "{stderr}"
    );
}

#[test]
fn plain_process_roundtrip_queue_replay_and_nested_hooks() {
    let k = Kitchen::new();
    k.open();
    let state = k.call(&["status", "--full"]);
    k.send(agent(&state, "sous"), "EXERCISE");
    let state = k.wait(|s| !s["reports"].as_array().unwrap().is_empty());
    assert!(!k.cwd.join(".git").exists());
    let sous = agent(&state, "sous");
    let received = k
        .instance()
        .join("agents")
        .join(sous["execution"].as_str().unwrap())
        .join("received.jsonl");
    k.wait(|s| s["reports"][0]["sent_to"].is_string());
    assert!(
        fs::read_to_string(&received)
            .unwrap()
            .contains("Cook worker")
    );
    let first = k.call(&["ticket", "worker", "sleep=0.6 first"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == first && t["status"] == "delivered")
    });
    let second = k.call(&["ticket", "worker", "second"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = k.call(&["status", "--full"]);
    assert_eq!(
        state["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == second)
            .unwrap()["status"],
        "queued"
    );
    // The metadata view names who ticketed whom and when, and never the ticket's words.
    let meta = k.call(&["status", "--metadata"]);
    let queued = meta["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == second)
        .unwrap();
    assert_eq!(
        (
            queued["from"].clone(),
            queued["to"].clone(),
            queued["state"].clone()
        ),
        (json!("sous"), json!("worker"), json!("queued"))
    );
    assert!(queued["first_seen"].as_u64().is_some());
    assert!(!meta.to_string().contains("sleep=0.6"));
    let worker = agent(&state, "worker");
    let exec = worker["execution"].as_str().unwrap();
    // A nested Claude inherits the launch marker, but its session is not this cook.
    let mut child = k
        .command()
        .args(["hook", "--marker"])
        .env("KITCHEN_EXECUTION", exec)
        .env("KITCHEN_INSTANCE", k.instance())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(),"{}",json!({"hook_event_name":"Stop","session_id":"nested-session","prompt_id":worker["prompt"],"last_assistant_message":"wrong"})).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    let state = k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == second && t["status"] == "completed")
    });
    assert!(
        !state["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["text"] == "wrong")
    );
    let report = state["reports"][0]["id"].as_str().unwrap();
    k.call(&["reports", "--ack", report]);
    assert!(
        k.call(&["reports"])["reports"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != report)
    );
    // Stop just the sous, let a cook finish, then open a fresh sous without wiping cooks.
    let sous = agent(&state, "sous");
    let pid = sous["handle"]["Hosted"]
        .as_str()
        .unwrap()
        .parse::<i32>()
        .unwrap();
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let id = k.call(&["ticket", "worker", "after sous exits"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    // Reopening preserves the cook and delivers outstanding reports to the new sous.
    k.call(&["open", "--detach"]);
    let state = k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == id && t["status"] == "completed")
    });
    assert_eq!(agent(&state, "worker")["execution"], exec);
    let new_exec = agent(&state, "sous")["execution"].clone();
    k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["acknowledged"] == false)
            .all(|r| r["sent_to"] == new_exec)
    });
    let out = k.command().args(["peek", "worker"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("UNSUPPORTED"));
}
#[test]
fn hooks_are_silent_even_when_unmarked_or_broken() {
    let k = Kitchen::new();
    for args in [
        vec!["hook"],
        vec!["hook", "--marker"],
        vec!["hook", "--bad-argument"],
        vec!["statusline-segment"],
    ] {
        let out = k.command().args(args).output().unwrap();
        assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    }
    assert!(!k.home.path().join("state.json").exists());
}
#[test]
fn hook_ignores_state_from_a_newer_kitchen() {
    let k = Kitchen::new();
    let mut state: Value = serde_json::from_str(
        &fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v0/state.json"),
        )
        .unwrap(),
    )
    .unwrap();
    // The test host owns a hook whose parent is the handle's process, so this cook owns the hook.
    state["agents"]["worker"]["handle"] = json!({"Hosted": std::process::id().to_string()});
    let execution = state["agents"]["worker"]["execution"].clone();
    for (version, recorded) in [
        (1, true),
        (2, true),
        (3, true),
        (4, true),
        (5, false),
        (0, false),
    ] {
        let home = k.home.path().join(format!("kitchens/v{version}"));
        fs::create_dir_all(home.join("events")).unwrap();
        state["version"] = json!(version);
        let bytes = if version == 0 {
            b"{corrupt".to_vec()
        } else {
            serde_json::to_vec(&state).unwrap()
        };
        fs::write(home.join("state.json"), bytes).unwrap();
        let mut child = k
            .command()
            .args(["hook", "--marker"])
            .env("KITCHEN_EXECUTION", execution.as_str().unwrap())
            .env("KITCHEN_INSTANCE", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"hook_event_name":"Stop","session_id":"s","last_assistant_message":"done"})
        )
        .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
        let events = fs::read_dir(home.join("events")).unwrap().count();
        assert_eq!(events > 0, recorded, "state version {version}");
    }
}
#[test]
fn supervisor_outlives_opening_process_group() {
    use std::os::unix::process::CommandExt;
    let k = Kitchen::new();
    let mut command = k.command();
    command.args(["open", "--detach"]);
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut opener = command.spawn().unwrap();
    let group = opener.id() as i32;
    assert!(opener.wait().unwrap().success());
    unsafe {
        libc::kill(-group, libc::SIGHUP);
    }
    thread::sleep(Duration::from_millis(100));
    k.call(&["status", "--full"]);
}

#[test]
fn report_while_sous_is_down_replays_on_reopen() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    let id = k.call(&["ticket", "worker", "sleep=0.5 finish while sous is down"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = k.wait(|s| agent(s, "worker")["prompt"].is_string());
    let old = agent(&state, "sous")["execution"].clone();
    let worker = agent(&state, "worker")["execution"].clone();
    let pid = agent(&state, "sous")["handle"]["Hosted"]
        .as_str()
        .unwrap()
        .parse::<i32>()
        .unwrap();
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let state = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    assert!(state["reports"][0]["sent_to"].is_null());
    k.call(&["open", "--detach"]);
    let state = k.wait(|s| s["reports"][0]["sent_to"].is_string());
    assert_ne!(agent(&state, "sous")["execution"], old);
    assert_eq!(agent(&state, "worker")["execution"], worker);
    assert_eq!(
        state["reports"][0]["sent_to"],
        agent(&state, "sous")["execution"]
    );
}

#[test]
fn confirmed_delivery_survives_restart() {
    for buffered in [false, true] {
        let k = Kitchen::new();
        k.open();
        k.call(&["hire", "worker"]);
        k.wait(|s| agent(s, "worker")["ready"] == true);
        let id = k.call(&["ticket", "worker", "sleep=0.8 crash test"])["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        let state = k.wait(|s| agent(s, "worker")["prompt"].is_string());
        let worker = agent(&state, "worker")["execution"]
            .as_str()
            .unwrap()
            .to_owned();
        unsafe {
            libc::kill(
                state["supervisor_pid"].as_i64().unwrap() as i32,
                libc::SIGKILL,
            );
        }
        if buffered {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let completed =
            fs::read_dir(k.instance().join("events")).unwrap().any(|e| {
                let path = e.unwrap().path();
                path.extension().is_some_and(|x| x == "json")
                    && serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()["payload"]
                        ["hook_event_name"]
                        == "Stop"
            });
                if completed {
                    break;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(30));
            }
        } else {
            thread::sleep(Duration::from_millis(50));
        }
        let output = Command::new(k.instance().join("bin/kitchen"))
            .args(["open", "--detach"])
            .env("KITCHEN_RUNTIME_DIR", runtime::test_runtime())
            .env("KITCHEN_HOME", k.home.path())
            .env(
                "KITCHEN_TEST_AGENT",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent.py"),
            )
            .current_dir(&k.cwd)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("attach sous"));
        assert!(
            fs::canonicalize(k.instance().join("bin/kitchen")).is_ok(),
            "reopen must not create a self-referential binary link"
        );
        let state = k.wait(|s| {
            s["reports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["ticket"] == id)
        });
        assert_eq!(state["reports"][0]["outcome"], "completed");
        assert!(
            state["reports"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Completed by worker")
        );
        thread::sleep(Duration::from_millis(900));
        let received = fs::read_to_string(
            k.instance()
                .join("agents")
                .join(worker)
                .join("received.jsonl"),
        )
        .unwrap();
        assert_eq!(received.lines().filter(|l| l.contains(&id)).count(), 1);
    }
}

#[test]
fn one_home_hosts_two_project_folders() {
    let k = Kitchen::new();
    k.open();
    let first = k.call(&["status", "--full"]);
    let other = k.home.path().join("second-project");
    fs::create_dir(&other).unwrap();
    let out = k
        .command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let out = k
        .command()
        .current_dir(&other)
        .args(["status", "--full"])
        .output()
        .unwrap();
    let second: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(
        agent(&first, "sous")["execution"],
        agent(&second, "sous")["execution"]
    );
    let out = k
        .command()
        .args(["--kitchen", "second-project", "status", "--full"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["supervisor_pid"],
        second["supervisor_pid"]
    );
    let hired = k.call(&[
        "--kitchen",
        "second-project",
        "hire",
        "separate",
        "--cwd",
        ".",
    ]);
    assert_eq!(hired["agent"], "separate");
    let second_state = k.call(&["--kitchen", "second-project", "status", "--full"]);
    assert_eq!(
        agent(&second_state, "separate")["cwd"],
        fs::canonicalize(&k.cwd).unwrap().to_string_lossy().as_ref()
    );
    assert!(
        k.command()
            .current_dir(&other)
            .arg("close")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        k.call(&["status", "--full"])["supervisor_pid"],
        first["supervisor_pid"]
    );
}

#[test]
fn uncertain_send_is_interrupted_without_resending() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    let state = k.call(&["status", "--full"]);
    unsafe {
        libc::kill(
            state["supervisor_pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
    }
    thread::sleep(Duration::from_millis(100));
    let path = k.instance().join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["tickets"].as_array_mut().unwrap().push(
        json!({"id":"uncertain","cook":"worker","text":"must not resend","status":"delivering"}),
    );
    state["agents"]["worker"]["active"] = json!("uncertain");
    state["agents"]["worker"]["busy"] = json!(true);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let output = k.command().args(["open", "--detach"]).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("attach sous"));
    let state = k.wait(|s| !s["reports"].as_array().unwrap().is_empty());
    assert_eq!(state["reports"][0]["outcome"], "interrupted");
    let received = k
        .instance()
        .join("agents")
        .join(agent(&state, "worker")["execution"].as_str().unwrap())
        .join("received.jsonl");
    assert!(!received.exists());
    assert_eq!(agent(&state, "worker")["busy"], false);
}

#[test]
fn statusline_composes_user_command_and_is_silent_on_error() {
    let k = Kitchen::new();
    k.open();
    let mut child = k
        .command()
        .arg("statusline")
        .env("KITCHEN_INSTANCE", k.instance())
        .env("KITCHEN_AGENT", "sous")
        .env(
            "KITCHEN_USER_STATUSLINE",
            "cat >/dev/null; printf 'user line'; exit 1",
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{{}}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "user line | plain folder | cooks 0/0 | unread 0\n"
    );
    let output = k
        .command()
        .arg("statusline")
        .env("KITCHEN_INSTANCE", k.instance())
        .env("KITCHEN_AGENT", "sous")
        .env("KITCHEN_USER_STATUSLINE", "exit 1")
        .output()
        .unwrap();
    assert!(output.status.success() && output.stdout.is_empty() && output.stderr.is_empty());
    let output = k
        .command()
        .arg("statusline")
        .env("KITCHEN_INSTANCE", k.home.path().join("missing"))
        .env("KITCHEN_AGENT", "sous")
        .env("KITCHEN_USER_STATUSLINE", "printf 'user line'")
        .output()
        .unwrap();
    assert!(output.status.success() && output.stderr.is_empty());
    assert_eq!(output.stdout, b"user line\n");
    let output = k.command().args(["attach", "sous"]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("UNSUPPORTED"));
}

#[test]
fn launch_preserves_remote_name_model_and_effort() {
    let k = Kitchen::new();
    k.open();
    for (name, effort, expected) in [("low", "low", "low"), ("ultra", "ultra", "max")] {
        k.call(&["hire", name, "--model", "sonnet", "--effort", effort]);
        let state = k.wait(|s| agent(s, name)["ready"] == true);
        let path = k
            .instance()
            .join("agents")
            .join(agent(&state, name)["execution"].as_str().unwrap())
            .join("launch-args.json");
        let args: Vec<String> = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(args.contains(&format!("--remote-control=plain folder/{name}")));
        assert!(args.windows(2).any(|pair| pair == ["--model", "sonnet"]));
        assert!(args.windows(2).any(|pair| pair == ["--effort", expected]));
        // --add-dir would stop the launch at Claude's trust question for an untrusted folder.
        assert!(!args.iter().any(|a| a == "--add-dir"), "{args:?}");
        let settings = args[args.iter().position(|a| a == "--settings").unwrap() + 1].clone();
        let settings: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
        let allowed = &settings["permissions"]["allow"];
        for dir in [&state["notes"], &state["wiki"]] {
            let dir = dir.as_str().unwrap();
            for tool in ["Read", "Edit"] {
                let rule = json!(format!("{tool}(/{dir}/**)"));
                assert!(allowed.as_array().unwrap().contains(&rule), "{allowed}");
            }
        }
    }
}

#[test]
fn claude_cooks_skip_project_mcp_servers_the_sous_keeps() {
    let k = Kitchen::new();
    // Claude reads .mcp.json from the working folder and every folder above it, with or
    // without a byte order mark. The project's own settings approve its servers, as a user's
    // approval does, which a cook's disabled list must outrank.
    fs::write(
        k.cwd.join(".mcp.json"),
        "\u{feff}{\"mcpServers\":{\"account\":{\"command\":\"true\"},\"tracker\":{\"type\":\"http\",\"url\":\"http://localhost:1\"}}}",
    )
    .unwrap();
    fs::create_dir(k.cwd.join(".claude")).unwrap();
    fs::write(
        k.cwd.join(".claude/settings.local.json"),
        r#"{"enableAllProjectMcpServers":true,"enabledMcpjsonServers":["account","tracker"]}"#,
    )
    .unwrap();
    fs::write(
        k.home.path().join(".mcp.json"),
        "\u{feff}{\"mcpServers\":{\"outer\":{\"command\":\"true\"}}}",
    )
    .unwrap();
    k.open();
    k.call(&["hire", "cook"]);
    let state = k.wait(|s| agent(s, "cook")["ready"] == true);
    let settings = |name: &str| -> Value {
        let args: Vec<String> = serde_json::from_slice(
            &fs::read(
                k.instance()
                    .join("agents")
                    .join(agent(&state, name)["execution"].as_str().unwrap())
                    .join("launch-args.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!args.iter().any(|a| a == "--strict-mcp-config"), "{args:?}");
        let path = &args[args.iter().position(|a| a == "--settings").unwrap() + 1];
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };
    let disabled = settings("cook")["disabledMcpjsonServers"].clone();
    for server in ["account", "tracker", "outer"] {
        assert!(
            disabled.as_array().unwrap().contains(&json!(server)),
            "{disabled}"
        );
    }
    assert!(
        settings("sous").get("disabledMcpjsonServers").is_none(),
        "{}",
        settings("sous")
    );
    // A file kitchen cannot read reliably stops the cook's launch rather than letting it load
    // the sous's servers.
    let broken = k.cwd.join("broken");
    fs::create_dir(&broken).unwrap();
    fs::write(broken.join(".mcp.json"), "{not json").unwrap();
    let out = k
        .command()
        .args(["hire", "other", "--cwd"])
        .arg(&broken)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{error}");
    assert!(
        error.contains("Can't start the cook: ")
            && error.contains("broken/.mcp.json isn't valid JSON (")
            && error.contains("Fix or remove that file, then try again."),
        "{error}"
    );
    let status = k.call(&["status", "--full"]);
    assert!(
        status["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["agent"]["name"] != "other"),
        "{status}"
    );
}

#[test]
fn control_request_can_arrive_after_accept() {
    use std::{io::Read, os::unix::net::UnixStream};
    let k = Kitchen::new();
    k.open();
    let mut stream =
        UnixStream::connect(runtime::socket_path(&k.instance(), "control.sock").unwrap()).unwrap();
    thread::sleep(Duration::from_millis(200));
    stream.write_all(b"{\"op\":\"wake\"}\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(
        response,
        json!({"ok":true,"backends":["claude","codex","agy"],"version":3})
    );
}

#[test]
fn versioned_protocol_and_state_refuse_newer_formats() {
    use std::{io::Read, os::unix::net::UnixStream};
    let k = Kitchen::new();
    k.open();
    assert_eq!(k.call(&["status"])["version"], 3);
    let state_path = k.instance().join("state.json");
    let state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(state["version"], 3);
    let board = board_kitchen();
    assert_eq!(board.call(&["status"])["version"], 3);
    let saved: Value =
        serde_json::from_slice(&fs::read(board.instance().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["version"], 4);
    let send = |line: &str| {
        let mut stream =
            UnixStream::connect(runtime::socket_path(&k.instance(), "control.sock").unwrap())
                .unwrap();
        writeln!(stream, "{line}").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        serde_json::from_str::<Value>(&response).unwrap()
    };
    assert_eq!(
        send(r#"{"op":"wake","version":3,"added_later":1}"#)["ok"],
        true
    );
    assert_eq!(
        send(r#"{"op":"frobnicate","version":3}"#)["error"],
        r#"UNSUPPORTED: this kitchen doesn't know the request op "frobnicate"."#
    );
    let before = k.call(&["status", "--full"]);
    let refused = send(r#"{"op":"wake","version":4}"#)["error"]
        .as_str()
        .unwrap()
        .to_owned();
    let pid = &before["supervisor_pid"];
    let id = before["kitchen_id"].as_str().unwrap();
    assert_eq!(
        refused,
        format!(
            "UNSUPPORTED: this kitchen's supervisor (pid {pid}) runs an older build and reads up to format version 3, but the request uses version 4. Restart it with kill {pid}, then kitchen --kitchen-id {id} open --resume."
        )
    );
    // Run the two commands the refusal prints, from a folder that belongs to no kitchen.
    let (_, steps) = refused.split_once("Restart it with ").unwrap();
    let (kill, reopen) = steps
        .strip_suffix('.')
        .unwrap()
        .split_once(", then ")
        .unwrap();
    let elsewhere = k.home.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    assert!(
        Command::new("sh")
            .args(["-c", kill])
            .status()
            .unwrap()
            .success()
    );
    wait_for_exit(pid.as_i64().unwrap());
    let args: Vec<&str> = reopen.split(' ').collect();
    assert_eq!(args[0], "kitchen");
    // A command that opens the wrong kitchen runs its sous in the foreground, so bound the wait.
    let mut reopened = k
        .command()
        .args(&args[1..])
        .current_dir(&elsewhere)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = reopened.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(10) {
            reopened.kill().unwrap();
            panic!("{reopen} did not finish");
        }
        thread::sleep(Duration::from_millis(30));
    };
    assert!(status.success());
    let after = k.call(&["status", "--full"]);
    assert_ne!(after["supervisor_pid"], before["supervisor_pid"]);
    assert_eq!(
        agent(&after, "sous")["execution"],
        agent(&before, "sous")["execution"]
    );
    assert_eq!(send(r#"{"op":"status"}"#)["agents"][0]["name"], "sous");

    let saved = fs::read(&state_path).unwrap();
    close_keeping_record(&k);
    let mut state: Value = serde_json::from_slice(&saved).unwrap();
    state["version"] = json!(5);
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let out = k.command().args(["open", "--detach"]).output().unwrap();
    assert!(!out.status.success());
    let log = fs::read_to_string(k.instance().join("supervisor.log")).unwrap();
    assert!(
        log.contains("UNSUPPORTED: state file") && log.contains("uses kitchen format version 5"),
        "{log}"
    );
}

#[test]
fn child_session_markers_do_not_reach_launched_agents() {
    let k = Kitchen::new();
    let output = k
        .command()
        .env("CLAUDE_CODE_CHILD_SESSION", "1")
        .env("CLAUDE_CODE_PARENT_SESSION_ID", "parent")
        .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "1234")
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let state = k.wait(|s| agent(s, "sous")["ready"] == true);
    let path = k
        .instance()
        .join("agents")
        .join(agent(&state, "sous")["execution"].as_str().unwrap())
        .join("launch-env.json");
    let vars: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(vars["CLAUDE_CODE_CHILD_SESSION"].is_null());
    assert!(vars["CLAUDE_CODE_PARENT_SESSION_ID"].is_null());
    assert_eq!(vars["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "1234");
}

#[test]
fn clear_manual_reports_compact_status_and_project_memory() {
    let k = Kitchen::new();
    k.open();
    assert_eq!(
        k.call(&["roles"])["roles"],
        json!(["eng", "reviewer", "qa", "_default"])
    );
    k.call(&["hire", "worker", "--role", "qa"]);
    let state = k.wait(|s| agent(s, "worker")["ready"] == true);
    k.send(agent(&state, "worker"), "CLEAR");
    let state = k.wait(|s| {
        agent(s, "worker")["session"] != agent(s, "worker")["execution"]
            && agent(s, "worker")["ready"] == true
    });
    k.send(agent(&state, "worker"), "manual head-chef turn");
    let state = k.wait(|s| !s["reports"].as_array().unwrap().is_empty());
    assert!(state["reports"][0]["ticket"].is_null());
    let id = k.call(&["ticket", "worker", "after clear"])["ticket"].clone();
    assert_eq!(id.as_str().unwrap().len(), 8);
    k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    let compact = k.call(&["status"]);
    assert!(compact.get("tickets").is_none() && compact.get("reports").is_none());
    assert!(compact["agents"][0].get("state").is_some());
    let full = k.call(&["status", "--full"]);
    let wiki = PathBuf::from(full["wiki"].as_str().unwrap());
    let notes = PathBuf::from(full["notes"].as_str().unwrap());
    fs::write(wiki.join("keep.md"), "keep").unwrap();
    fs::write(notes.join("discard.md"), "discard").unwrap();
    // Close deletes the kitchen folder, notes included, and keeps the project wiki.
    let home = close_keeping_record(&k);
    assert_eq!(fs::read_to_string(wiki.join("keep.md")).unwrap(), "keep");
    assert!(!notes.exists());
    // An earlier kitchen kept its wiki inside its folder; close moves it out before deleting.
    let old_wiki = home.join("wiki");
    fs::rename(&wiki, &old_wiki).unwrap();
    k.call(&["close"]);
    assert!(!home.exists());
    assert_eq!(fs::read_to_string(wiki.join("keep.md")).unwrap(), "keep");
    // Opening a kitchen that still keeps its wiki inside moves it out and links the old path.
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("project.json"),
        json!({"name":"plain folder","cwd":fs::canonicalize(&k.cwd).unwrap()}).to_string(),
    )
    .unwrap();
    fs::rename(&wiki, &old_wiki).unwrap();
    k.open();
    assert_eq!(
        fs::read_to_string(old_wiki.join("keep.md")).unwrap(),
        "keep"
    );
    assert!(wiki.join("keep.md").exists());
    let error = k
        .command()
        .args(["ticket", "nobody", "task"])
        .output()
        .unwrap();
    let error = String::from_utf8(error.stderr).unwrap();
    assert!(error.contains("available:") && error.contains("kitchen hire"));
}

#[test]
fn role_catalog_is_installed_and_listed_for_the_sous() {
    let k = Kitchen::new();
    let catalog = k.call(&["roles", "--json"]);
    assert_eq!(catalog["specVersion"], "0.9");
    let entries = catalog["entries"].as_array().unwrap();
    let expected = [
        (
            "urn:air:plow.co:kitchen.eng:role",
            "eng",
            "Use when a ticket requires implementation or technical research; not for read-only review or behavior verification.",
        ),
        (
            "urn:air:plow.co:kitchen.reviewer:role",
            "reviewer",
            "Use when code or specs need read-only compliance and quality review; not for editing or implementing fixes.",
        ),
        (
            "urn:air:plow.co:kitchen.qa:role",
            "qa",
            "Use when requirements need independent testing or reproduction; not for implementation or code review.",
        ),
        (
            "urn:air:plow.co:kitchen._default:role",
            "_default",
            "Use when work needs no engineering, review, or QA specialization; not for tasks covered by those roles.",
        ),
    ];
    assert_eq!(entries.len(), expected.len());
    for (entry, (identifier, name, description)) in entries.iter().zip(expected) {
        assert_eq!(entry["identifier"], identifier);
        assert_eq!(entry["displayName"], name);
        assert_eq!(entry["description"], description);
        assert_eq!(entry["type"], "text/markdown");
        assert!(entry.get("data").is_some() && entry.get("url").is_none());
    }

    k.open();
    let plugin = k.instance().join("plugin");
    let installed: Value =
        serde_json::from_slice(&fs::read(plugin.join("ai-catalog.json")).unwrap()).unwrap();
    assert_eq!(installed, catalog);
    let sous = fs::read_to_string(plugin.join("roles/sous.md")).unwrap();
    for (_, name, description) in expected {
        assert!(sous.contains(&format!("- `{name}`: {description}")));
    }
    let qa = fs::read_to_string(plugin.join("roles/qa.md")).unwrap();
    assert!(qa.starts_with("You are a kitchen cook.") && !qa.contains("name: qa"));
}

#[test]
fn agent_routes_by_instance_from_subfolder_and_custom_cwd() {
    let k = Kitchen::new();
    let opened = k
        .command()
        .env("KITCHEN_HOME", "..")
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(opened.status.success());
    k.wait(|s| agent(s, "sous")["ready"] == true);
    let sub = k.cwd.join("sub");
    let other = k.home.path().join("elsewhere/deep");
    fs::create_dir(&sub).unwrap();
    fs::create_dir_all(&other).unwrap();
    k.call(&["hire", "worker", "--cwd", other.to_str().unwrap()]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    for cwd in [&sub, &other] {
        let out = k
            .command()
            .env("KITCHEN_INSTANCE", k.instance())
            .current_dir(cwd)
            .args(["status", "--full"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let status: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            agent(&status, "worker")["cwd"],
            fs::canonicalize(&other).unwrap().to_str().unwrap()
        );
    }
    let id = k.call(&["ticket", "worker", "CHECK_ROUTING"])["ticket"].clone();
    k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    let exec = k.call(&["status", "--full"]);
    let path = k
        .instance()
        .join("agents")
        .join(agent(&exec, "worker")["execution"].as_str().unwrap());
    assert!(path.join("routing-ok").exists());
}

#[test]
fn peer_acceptance_completes_without_report_and_reply_is_a_ticket() {
    let k = Kitchen::new();
    k.open();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    assert!(
        k.command()
            .current_dir(&other)
            .args(["open", "--detach"])
            .status()
            .unwrap()
            .success()
    );
    let id =
        k.call(&["ticket", "sous", "peer work sleep=1", "--kitchen", "peer"])["ticket"].clone();
    let start = Instant::now();
    loop {
        let state = k.call(&["status", "--full", "--kitchen", "peer"]);
        if state["tickets"][0]["status"] == "completed" {
            assert_eq!(state["tickets"][0]["id"], id);
            assert_eq!(agent(&state, "sous")["busy"], true);
            assert!(agent(&state, "sous")["active"].is_null());
            break;
        }
        assert!(
            start.elapsed() < Duration::from_millis(800),
            "not completed on acceptance: {state}"
        );
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(k.call(&["reports"])["reports"], json!([]));
    assert_eq!(
        k.call(&["reports", "--kitchen", "peer"])["reports"],
        json!([])
    );
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            fs::read_to_string(p.join("project.json"))
                .unwrap()
                .contains("peer")
        })
        .unwrap();
    let sub = other.join("sub");
    fs::create_dir(&sub).unwrap();
    let out = k
        .command()
        .env("KITCHEN_INSTANCE", peer)
        .current_dir(sub)
        .args([
            "ticket",
            "sous",
            "PEER_REPLY",
            "--kitchen",
            "plain folder",
            "--reply-to",
            id.as_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state = k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["text"] == "PEER_REPLY" && t["status"] == "completed")
    });
    assert_eq!(state["reports"], json!([]));
    assert_eq!(state["tickets"][0]["reply_to"], id);
    let received = fs::read_to_string(
        Path::new(state["notes"].as_str().unwrap())
            .parent()
            .unwrap()
            .join("agents")
            .join(agent(&state, "sous")["execution"].as_str().unwrap())
            .join("received.jsonl"),
    )
    .unwrap();
    let frame: Value = serde_json::from_str(
        received
            .lines()
            .find(|line| line.contains("PEER_REPLY"))
            .unwrap(),
    )
    .unwrap();
    let text = frame["message"]["content"].as_str().unwrap();
    assert!(text.contains("Answer to your ticket"));
    assert!(!text.contains("Reply when ready"));
}

#[test]
fn shell_tickets_the_sous_from_outside_any_kitchen_and_its_own_folder() {
    let k = Kitchen::new();
    k.open();
    let instance = k.instance();
    // Selected by ID: the alias below shares the kitchen's display name.
    let name = instance.file_name().unwrap().to_str().unwrap().to_owned();
    let elsewhere = k.home.path().join("no kitchen here");
    fs::create_dir(&elsewhere).unwrap();
    // An alias of the kitchen's folder selects the same kitchen.
    let alias = k.home.path().join("kitchens/alias");
    std::os::unix::fs::symlink(&instance, &alias).unwrap();
    let stale = k.home.path().join("kitchens/closed-long-ago");
    let ticket = |dir: &Path, selector: &str, text: &str, extra: &[&str], marker: Option<&Path>| {
        let mut c = k.command();
        if let Some(marker) = marker {
            c.env("KITCHEN_INSTANCE", marker);
        }
        c.current_dir(dir)
            .args(["ticket", "sous", text, "--kitchen", selector])
            .args(extra)
            .output()
            .unwrap()
    };
    let sent = [
        (&elsewhere, name.as_str(), "OUTSIDE_PLAIN", None),
        (&k.cwd, name.as_str(), "OUTSIDE_OWN", None),
        (&elsewhere, "alias", "OUTSIDE_ALIAS", None),
        // A stale or foreign marker follows the shell rules.
        (
            &elsewhere,
            name.as_str(),
            "OUTSIDE_STALE",
            Some(stale.as_path()),
        ),
        (
            &k.cwd,
            name.as_str(),
            "OUTSIDE_STALE_OWN",
            Some(stale.as_path()),
        ),
        (
            &k.cwd,
            name.as_str(),
            "OUTSIDE_FOREIGN",
            Some(elsewhere.as_path()),
        ),
    ];
    for (dir, selector, text, marker) in sent {
        let out = ticket(dir, selector, text, &[], marker);
        assert!(
            out.status.success(),
            "{text}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // The kitchen's own agents can't ticket its sous, however the kitchen is named.
    for (selector, marker) in [
        (name.as_str(), &instance),
        ("alias", &instance),
        (name.as_str(), &alias),
    ] {
        let own = ticket(&elsewhere, selector, "FROM_ITSELF", &[], Some(marker));
        assert!(!own.status.success());
        assert!(
            String::from_utf8_lossy(&own.stderr)
                .contains("Refused: an agent can't ticket its own kitchen's sous."),
            "{}",
            String::from_utf8_lossy(&own.stderr)
        );
    }
    let reply = ticket(
        &elsewhere,
        &name,
        "ORPHAN_REPLY",
        &["--reply-to", "abc"],
        None,
    );
    assert!(
        String::from_utf8_lossy(&reply.stderr)
            .contains("Refused: --reply-to requires a sending kitchen.")
    );

    let state = k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["status"] == "completed")
            .count()
            == sent.len()
    });
    assert_eq!(state["tickets"].as_array().unwrap().len(), sent.len());
    assert!(
        state["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["origin"].is_null())
    );
    let received = fs::read_to_string(
        instance
            .join("agents")
            .join(agent(&state, "sous")["execution"].as_str().unwrap())
            .join("received.jsonl"),
    )
    .unwrap();
    for (_, _, text, _) in sent {
        let frame: Value =
            serde_json::from_str(received.lines().find(|l| l.contains(text)).unwrap()).unwrap();
        let content = frame["message"]["content"].as_str().unwrap();
        assert!(content.contains("from-name=\"outside\""), "{content}");
        assert!(
            content.contains("From outside any kitchen (a shell or script). There is no reply route; report the result to the head chef."),
            "{content}"
        );
        assert!(!content.contains("Reply when ready"), "{content}");
    }
    fs::remove_file(alias).unwrap();
}

#[test]
fn outside_agent_resolves_git_projects_and_lists_kitchens() {
    let k = Kitchen::new();
    k.open();
    let listed = k.call(&["ls"]);
    assert_eq!(listed["kitchens"].as_array().unwrap().len(), 1);
    assert!(listed["kitchens"][0]["id"].is_string());
    let duplicate = k.command().args(["open", "--detach"]).output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("attach sous"));
    let mut wikis = Vec::new();
    for name in ["repo-a", "repo-b"] {
        let repo = k.home.path().join(name);
        fs::create_dir(&repo).unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "remote",
                "add",
                "origin",
                "git@example.test:team/shared.git",
            ],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let nested = repo.join("nested");
        fs::create_dir(&nested).unwrap();
        assert!(
            k.command()
                .current_dir(&nested)
                .args(["open", "--detach"])
                .status()
                .unwrap()
                .success()
        );
        let out = k
            .command()
            .current_dir(&nested)
            .arg("status")
            .output()
            .unwrap();
        assert!(out.status.success());
        let state: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            state["kitchen"]["cwd"],
            fs::canonicalize(&nested).unwrap().to_str().unwrap()
        );
        wikis.push(state["wiki"].clone());
    }
    assert_eq!(wikis[0], wikis[1]);
}

#[test]
fn sous_open_options_and_statusline_survive_unavailable_supervisor() {
    let k = Kitchen::new();
    k.call(&["open", "--detach", "--model", "sonnet", "--effort", "low"]);
    let state = k.wait(|s| agent(s, "sous")["ready"] == true);
    let args: Value = serde_json::from_slice(
        &fs::read(
            k.instance()
                .join("agents")
                .join(agent(&state, "sous")["execution"].as_str().unwrap())
                .join("launch-args.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        args.as_array()
            .unwrap()
            .windows(2)
            .any(|p| p == [json!("--model"), json!("sonnet")])
    );
    assert!(
        args.as_array()
            .unwrap()
            .windows(2)
            .any(|p| p == [json!("--effort"), json!("low")])
    );
    let pid = state["supervisor_pid"].as_i64().unwrap() as i32;
    unsafe {
        libc::kill(pid, libc::SIGSTOP);
    }
    let start = Instant::now();
    let out = k
        .command()
        .arg("statusline")
        .env("KITCHEN_INSTANCE", k.instance())
        .env("KITCHEN_AGENT", "sous")
        .env("KITCHEN_USER_STATUSLINE", "printf 'user line'")
        .output()
        .unwrap();
    unsafe {
        libc::kill(pid, libc::SIGCONT);
    }
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(out.stdout, b"user line\n");
    let instance = k.instance();
    k.call(&["close"]);
    let out = k
        .command()
        .arg("statusline")
        .env("KITCHEN_INSTANCE", &instance)
        .env("KITCHEN_AGENT", "sous")
        .env("KITCHEN_USER_STATUSLINE", "printf 'user line'")
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"user line\n");
}

#[test]
fn inherited_instance_cannot_override_a_different_kitchen_home() {
    let first = Kitchen::new();
    let mut second = Kitchen::new();
    second.cwd = first.cwd.clone();
    first.open();
    second.open();
    let expected = second.call(&["status", "--full"]);
    let alias = second.home.path().join("kitchens/foreign");
    std::os::unix::fs::symlink(first.instance(), &alias).unwrap();
    for inherited in [
        first.instance(),
        alias.clone(),
        second.home.path().join("missing"),
    ] {
        let output = second
            .command()
            .env("KITCHEN_INSTANCE", inherited)
            .args(["status", "--full"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let actual: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(actual["notes"], expected["notes"]);
        assert_eq!(
            agent(&actual, "sous")["execution"],
            agent(&expected, "sous")["execution"]
        );
    }
    fs::remove_file(alias).unwrap();
}

#[test]
fn peer_reply_uses_instance_id_when_project_names_collide() {
    let k = Kitchen::new();
    k.open();
    let origin = k.instance();
    let selector = origin.file_name().unwrap().to_str().unwrap();
    let duplicate = k.home.path().join("another/plain folder");
    fs::create_dir_all(&duplicate).unwrap();
    let opened = k
        .command()
        .current_dir(&duplicate)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(opened.status.success());
    let status = k
        .command()
        .current_dir(&duplicate)
        .args(["status", "--full"])
        .output()
        .unwrap();
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    let peer = Path::new(status["notes"].as_str().unwrap())
        .parent()
        .unwrap();
    let peer_id = peer.file_name().unwrap().to_str().unwrap();
    k.call(&[
        "ticket",
        "sous",
        "test duplicate name reply",
        "--kitchen",
        peer_id,
    ]);
    let start = Instant::now();
    let received = loop {
        let path = peer
            .join("agents")
            .join(agent(&status, "sous")["execution"].as_str().unwrap())
            .join("received.jsonl");
        if let Ok(text) = fs::read_to_string(path)
            && text.contains('\n')
        {
            break text;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(20));
    };
    let frame: Value = serde_json::from_str(received.lines().next().unwrap()).unwrap();
    let text = frame["message"]["content"].as_str().unwrap();
    assert!(
        text.contains(&format!("--kitchen-id '{selector}' --reply-to")),
        "{text}"
    );
    let reply = k
        .command()
        .current_dir(&duplicate)
        .args(["ticket", "sous", "answer", "--kitchen-id", selector])
        .output()
        .unwrap();
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
}

#[test]
fn codex_threads_queue_and_report_through_control_socket() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    for (name, model, effort) in [("a", "model-a", "low"), ("b", "model-b", "high")] {
        k.call(&[
            "hire",
            name,
            "--backend",
            "codex",
            "--model",
            model,
            "--effort",
            effort,
        ]);
    }
    let a1 = k.call(&["ticket", "a", "FIRST sleep=0.6"])["ticket"].clone();
    let a2 = k.call(&["ticket", "a", "SECOND"])["ticket"].clone();
    let b = k.call(&["ticket", "b", "OTHER"])["ticket"].clone();
    let state = k.wait(|s| s["reports"].as_array().unwrap().len() == 3);
    for (id, name, text) in [(a1, "a", "FIRST"), (a2, "a", "SECOND"), (b, "b", "OTHER")] {
        let report = state["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["ticket"] == id)
            .unwrap();
        assert_eq!(report["cook"], name);
        assert!(report["text"].as_str().unwrap().contains(text));
    }
    assert_ne!(agent(&state, "a")["session"], agent(&state, "b")["session"]);
    for name in ["a", "b"] {
        let a = agent(&state, name);
        assert_eq!(a["context"]["percent"], 10.0);
        let args: Value = serde_json::from_slice(
            &fs::read(
                k.instance()
                    .join("agents")
                    .join(a["execution"].as_str().unwrap())
                    .join("launch-args.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(args, json!(["resume", a["session"]]));
    }
    let requests = mock.requests();
    let turns: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "turn/start")
        .collect();
    assert_eq!(turns.len(), 5); // two roles, three tickets
    for request in turns {
        let p = &request["params"];
        assert_eq!(p["approvalPolicy"], "on-request");
        assert_eq!(p["approvalsReviewer"], "auto_review");
        assert_eq!(p["sandboxPolicy"]["type"], "workspaceWrite");
        assert_eq!(p["sandboxPolicy"]["networkAccess"], false);
        assert_eq!(
            p["sandboxPolicy"]["writableRoots"],
            json!([state["notes"], state["wiki"]])
        );
        let name = if p["threadId"] == agent(&state, "a")["session"] {
            "a"
        } else {
            "b"
        };
        assert_eq!(p["model"], format!("model-{name}"));
        assert_eq!(p["effort"], if name == "a" { "low" } else { "high" });
    }
    assert!(
        !requests
            .iter()
            .any(|r| r["params"]["threadId"] == "unrelated-user-thread")
    );
}

#[test]
fn codex_recovery_cases() {
    for missing in [false, true] {
        let k = Kitchen::new();
        let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
        k.open();
        k.call(&["hire", "worker", "--backend", "codex"]);
        let id = k.call(&["ticket", "worker", "DURABLE sleep=0.6"])["ticket"].clone();
        let active = k.wait(|s| agent(s, "worker")["ticket_prompt"].is_string());
        unsafe {
            libc::kill(
                active["supervisor_pid"].as_i64().unwrap() as i32,
                libc::SIGKILL,
            );
        }
        thread::sleep(Duration::from_millis(850));
        if missing {
            mock.forget(
                agent(&active, "worker")["session"].as_str().unwrap(),
                agent(&active, "worker")["ticket_prompt"].as_str().unwrap(),
            );
        }
        let output = k.command().args(["open", "--detach"]).output().unwrap();
        assert!(String::from_utf8_lossy(&output.stderr).contains("attach sous"));
        let state = k.wait(|s| {
            s["reports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["ticket"] == id)
        });
        let report = state["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["ticket"] == id)
            .unwrap();
        assert_eq!(
            report["outcome"],
            if missing { "interrupted" } else { "completed" }
        );
        if missing {
            assert!(
                mock.requests()
                    .iter()
                    .any(|r| r["method"] == "turn/interrupt"
                        && r["params"]["turnId"] == agent(&active, "worker")["prompt"])
            );
        } else {
            assert!(report["text"].as_str().unwrap().contains("DURABLE"));
        }
        assert!(agent(&state, "worker")["active"].is_null());
        assert_eq!(agent(&state, "worker")["busy"], false);
        assert_eq!(
            mock.requests()
                .iter()
                .filter(|r| r["method"] == "turn/start")
                .count(),
            2
        );
        drop(k);
    }
}

#[test]
fn codex_rehire_refuses_a_live_turn_after_ui_exit() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker", "--backend", "codex"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    k.call(&["ticket", "worker", "LONG sleep=5"]);
    let s = k.wait(|s| agent(s, "worker")["ticket_prompt"].is_string());
    let a = agent(&s, "worker");
    let pid: i32 = a["handle"]["Hosted"].as_str().unwrap().parse().unwrap();
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    k.wait(|s| agent(s, "worker")["ready"] == false);
    let out = k
        .command()
        .args(["hire", "worker", "--backend", "codex"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "rehire lost the live daemon turn");
    assert!(String::from_utf8_lossy(&out.stderr).contains("clock"));
    k.call(&["clock-out", "worker"]);
    let requests = mock.requests();
    assert!(
        requests
            .iter()
            .any(|r| r["method"] == "turn/interrupt" && r["params"]["turnId"] == a["prompt"])
    );
    assert!(
        requests
            .iter()
            .any(|r| r["method"] == "thread/archive" && r["params"]["threadId"] == a["session"])
    );
    drop(k);
}

#[test]
fn codex_human_approval_is_reported_without_finishing_the_ticket() {
    let k = Kitchen::new();
    let _mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker", "--backend", "codex"]);
    k.call(&["ticket", "worker", "HUMAN_APPROVAL"]);
    let s = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["outcome"] == "blocked")
    });
    assert_eq!(agent(&s, "worker")["busy"], true);
    assert!(agent(&s, "worker")["active"].is_string());
    assert!(
        s["reports"][0]["text"]
            .as_str()
            .unwrap()
            .contains("needs approval")
    );
    k.wait(|s| s["reports"][0]["sent_to"].is_string());
    assert!(
        !fs::read_to_string(k.instance().join("state.json"))
            .unwrap()
            .contains("SECRET_APPROVAL_SENTINEL")
    );
    let inbox = k
        .instance()
        .join("agents")
        .join(agent(&s, "sous")["execution"].as_str().unwrap())
        .join("received.jsonl");
    assert!(
        !fs::read_to_string(inbox)
            .unwrap()
            .contains("SECRET_APPROVAL_SENTINEL")
    );
    drop(k);
}

#[test]
fn codex_names_and_archives_threads_and_expands_model_shorthand() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker", "--backend", "codex", "--model", "astra"]);
    let s = k.wait(|s| agent(s, "worker")["ready"] == true);
    let tid = agent(&s, "worker")["session"].clone();
    k.call(&["close"]);
    let requests = mock.requests();
    assert!(requests.iter().any(|r| r["method"] == "thread/name/set"
        && r["params"]["threadId"] == tid
        && r["params"]["name"] == "[plain folder/worker]"));
    assert!(
        requests
            .iter()
            .any(|r| r["method"] == "thread/archive" && r["params"]["threadId"] == tid)
    );
    assert!(
        requests
            .iter()
            .any(|r| r["method"] == "turn/start" && r["params"]["model"] == "gpt-6-astra")
    );
    drop(k);
}

#[test]
fn codex_reports_manual_turns_completed_entirely_while_supervisor_was_down() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker", "--backend", "codex"]);
    let before = k.wait(|s| agent(s, "worker")["ready"] == true);
    unsafe {
        libc::kill(
            before["supervisor_pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
    }
    thread::sleep(Duration::from_millis(100));
    let tid = agent(&before, "worker")["session"].as_str().unwrap();
    for text in ["manual one", "manual two", "manual three"] {
        mock.saved_manual_turn(tid, text);
    }
    let _ = k.command().args(["open", "--detach"]).output().unwrap();
    let after = k.call(&["status", "--full"]);
    let reports = after["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 3, "{after}");
    for (report, text) in reports
        .iter()
        .zip(["manual one", "manual two", "manual three"])
    {
        assert_eq!(report["text"], text);
        assert!(report["ticket"].is_null());
        assert_eq!(report["outcome"], "completed");
    }
    unsafe {
        libc::kill(
            after["supervisor_pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
    }
    thread::sleep(Duration::from_millis(100));
    let _ = k.command().args(["open", "--detach"]).output().unwrap();
    let again = k.call(&["status", "--full"]);
    assert_eq!(again["reports"].as_array().unwrap().len(), 3);
    k.call(&["close"]);
}

#[test]
fn codex_completion_buffered_during_retire_is_saved() {
    for operation in ["clock-out", "close"] {
        let k = Kitchen::new();
        let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
        k.open();
        k.call(&["hire", "worker", "--backend", "codex"]);
        k.wait(|s| agent(s, "worker")["ready"] == true);
        let ticket =
            k.call(&["ticket", "worker", "sleep=5 finish during retire"])["ticket"].clone();
        k.wait(|s| {
            s["tickets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == ticket && t["status"] == "delivered")
        });
        mock.complete_on_interrupt();
        if operation == "close" {
            // Close deletes the kitchen, so the saved completion shows only as the unread
            // report the close warns about.
            let closed = k.call(&["close"]);
            assert_eq!(
                closed["warnings"],
                json!(["1 unread report was deleted with the kitchen"]),
                "{closed}"
            );
            continue;
        }
        k.call(&["clock-out", "worker"]);
        let saved: Value =
            serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
        let reports: Vec<_> = saved["reports"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| {
                r["ticket"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(ticket.as_str().unwrap()))
            })
            .collect();
        assert_eq!(reports.len(), 1, "{operation}");
        assert_eq!(reports[0]["outcome"], "completed", "{operation}");
        assert!(
            reports[0]["text"]
                .as_str()
                .unwrap()
                .contains("finish during retire")
        );
    }
}

#[test]
fn pretty_is_global_preserves_json_and_leaves_errors_unchanged() {
    let k = Kitchen::new();
    k.open();
    for command in ["roles", "ls", "status", "reports"] {
        let compact = k.command().arg(command).output().unwrap();
        assert!(compact.status.success());
        let value: Value = serde_json::from_slice(&compact.stdout).unwrap();
        for args in [["--pretty", command], [command, "--pretty"]] {
            let pretty = k.command().args(args).output().unwrap();
            assert!(
                pretty.status.success(),
                "{}",
                String::from_utf8_lossy(&pretty.stderr)
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&pretty.stdout).unwrap(),
                value
            );
            assert_eq!(
                String::from_utf8(pretty.stdout).unwrap(),
                format!("{}\n", serde_json::to_string_pretty(&value).unwrap())
            );
        }
    }
    let error = k.command().args(["peek", "missing"]).output().unwrap();
    let pretty = k
        .command()
        .args(["--pretty", "peek", "missing"])
        .output()
        .unwrap();
    assert_eq!(error.status.code(), pretty.status.code());
    assert_eq!(error.stderr, pretty.stderr);
    assert!(pretty.stdout.is_empty());
    for args in [["--pretty", "hook"], ["hook", "--pretty"]] {
        let hook = k.command().args(args).output().unwrap();
        assert!(hook.status.success());
        assert!(hook.stdout.is_empty() && hook.stderr.is_empty());
    }
}

#[test]
fn each_launch_reloads_shell_profile_and_still_clears_child_markers() {
    let k = Kitchen::new();
    let profile = k.home.path().join("shell-profile");
    fs::write(
        &profile,
        "export PROFILE_SENTINEL=first\nexport CLAUDE_CODE_CHILD_SESSION=1\n",
    )
    .unwrap();
    let out = k
        .command()
        .env("BASH_ENV", &profile)
        .env("PROFILE_SENTINEL", "inherited")
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for (name, expected) in [("sous", "first"), ("worker", "second")] {
        if name == "worker" {
            fs::write(
                &profile,
                "export PROFILE_SENTINEL=second\nexport CLAUDE_CODE_CHILD_SESSION=1\n",
            )
            .unwrap();
            k.call(&["hire", name]);
        }
        let s = k.wait(|s| agent(s, name)["ready"] == true);
        let vars: Value = serde_json::from_slice(
            &fs::read(
                k.instance()
                    .join("agents")
                    .join(agent(&s, name)["execution"].as_str().unwrap())
                    .join("launch-env.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(vars["PROFILE_SENTINEL"], expected);
        assert!(vars["CLAUDE_CODE_CHILD_SESSION"].is_null());
    }
}

#[test]
fn silent_reports_do_not_count_as_unread() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.call(&["ticket", "worker", "CHECK_SILENT"]);
    let state = k.wait(|s| !s["reports"].as_array().unwrap().is_empty());
    assert_eq!(state["reports"][0]["acknowledged"], true);
    let status = k.call(&["status"]);
    println!("SILENT status: {status}");
    assert_eq!(status["unread"], 0);
    assert!(
        status["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["unread"] == 0)
    );
    assert!(
        k.call(&["reports"])["reports"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_permission_prompt_is_reported_once_and_clears_when_the_turn_ends() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    let hooks: Value =
        serde_json::from_slice(&fs::read(k.instance().join("plugin/hooks/hooks.json")).unwrap())
            .unwrap();
    assert!(hooks["hooks"]["PostToolUse"].is_null());
    k.call(&["ticket", "worker", "CHECK_PERMISSION"]);
    let after = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["outcome"] == "completed")
    });
    let blocked: Vec<_> = after["reports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["outcome"] == "blocked")
        .collect();
    assert_eq!(blocked.len(), 1, "{after}");
    assert!(
        blocked[0]["text"]
            .as_str()
            .unwrap()
            .contains("kitchen peek worker")
    );
    assert!(agent(&after, "worker")["blocked"].is_null());
}

fn kill_hosted_agents(state: &Value, names: &[&str]) {
    for name in names {
        let pid = agent(state, name)["handle"]["Hosted"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    }
    thread::sleep(Duration::from_millis(100));
}

#[test]
fn resume_restores_dead_agents_and_leaves_live_cooks_untouched() {
    for sous_alive in [false, true] {
        let k = Kitchen::new();
        let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
        k.open();
        k.call(&[
            "hire", "claude", "--role", "qa", "--model", "sonnet", "--effort", "low",
        ]);
        k.call(&["hire", "codex", "--backend", "codex", "--role", "reviewer"]);
        let before =
            k.wait(|s| agent(s, "claude")["ready"] == true && agent(s, "codex")["ready"] == true);
        let stopped: &[&str] = if sous_alive {
            &["claude", "codex"]
        } else {
            &["sous", "claude", "codex"]
        };
        kill_hosted_agents(&before, stopped);
        let opened = k.call(&["open", "--resume", "--detach"]);
        assert_eq!(opened["already_running"] == true, sous_alive);
        let restored = k.wait(|s| {
            ["sous", "claude", "codex"].iter().all(|n| {
                agent(s, n)["ready"] == true
                    && (!stopped.contains(n)
                        || agent(s, n)["execution"] != agent(&before, n)["execution"])
            })
        });
        for name in ["sous", "claude", "codex"] {
            let a = agent(&restored, name);
            let old = agent(&before, name);
            for field in ["session", "backend", "role", "model", "effort", "cwd"] {
                assert_eq!(a[field], old[field], "{name}: {field}");
            }
            if name == "sous" && sous_alive {
                assert_eq!(a["handle"], old["handle"]);
                assert_eq!(a["execution"], old["execution"]);
                continue;
            }
            assert_ne!(a["handle"], old["handle"]);
            assert_ne!(a["execution"], old["execution"]);
            let args: Vec<String> = serde_json::from_slice(
                &fs::read(
                    k.instance()
                        .join("agents")
                        .join(a["execution"].as_str().unwrap())
                        .join("launch-args.json"),
                )
                .unwrap(),
            )
            .unwrap();
            if name == "claude" {
                assert!(args.windows(2).any(|w| w == ["--model", "sonnet"]));
                assert!(args.windows(2).any(|w| w == ["--effort", "low"]));
            }
            assert!(args.windows(2).any(|w| w[0]
                == if name == "codex" {
                    "resume"
                } else {
                    "--resume"
                }
                && w[1] == a["session"].as_str().unwrap()));
        }
        kill_hosted_agents(&restored, &["sous"]);
        k.call(&["open", "--resume", "--detach"]);
        let again = k.wait(|s| agent(s, "sous")["ready"] == true);
        for name in ["claude", "codex"] {
            assert_eq!(
                agent(&again, name)["handle"],
                agent(&restored, name)["handle"]
            );
            assert_eq!(
                agent(&again, name)["execution"],
                agent(&restored, name)["execution"]
            );
            k.call(&["ticket", name, "after resume"]);
        }
        k.wait(|s| {
            s["reports"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["outcome"] == "completed")
                .count()
                >= 2
        });
        let current = k.call(&["status", "--full"]);
        unsafe {
            libc::kill(
                current["supervisor_pid"].as_i64().unwrap() as i32,
                libc::SIGKILL,
            );
        }
        k.call(&["open", "--resume", "--detach"]);
        let after = k.call(&["status", "--full"]);
        for name in ["sous", "claude", "codex"] {
            assert_eq!(
                agent(&after, name)["execution"],
                agent(&current, name)["execution"]
            );
            assert_eq!(
                agent(&after, name)["handle"],
                agent(&current, name)["handle"]
            );
        }
        assert_eq!(
            mock.requests()
                .iter()
                .filter(|r| r["method"] == "thread/start")
                .count(),
            1
        );
        k.call(&["close"]);
    }
}

#[test]
fn failed_claude_resume_starts_fresh_and_reports_the_loss() {
    let k = Kitchen::new();
    k.open();
    let state = k.call(&["status", "--full"]);
    unsafe {
        libc::kill(
            state["supervisor_pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
        libc::kill(
            agent(&state, "sous")["handle"]["Hosted"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
            libc::SIGKILL,
        );
    }
    thread::sleep(Duration::from_millis(100));
    let path = k.instance().join("state.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    fs::remove_file(saved["agents"]["sous"]["transcript"].as_str().unwrap()).unwrap();
    saved["agents"]["sous"]["session"] = json!("missing-session");
    fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    k.call(&["open", "--resume", "--detach"]);
    let after = k.wait(|s| agent(s, "sous")["ready"] == true);
    assert_ne!(agent(&after, "sous")["session"], "missing-session");
    assert!(after["reports"].as_array().unwrap().iter().any(|r| {
        r["text"]
            .as_str()
            .unwrap()
            .contains("Could not resume sous conversation missing-session")
    }));
}

#[test]
fn rejected_codex_resume_starts_fresh_and_reports_the_loss() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker", "--backend", "codex"]);
    let before = k.wait(|s| agent(s, "worker")["ready"] == true);
    let ticket = k.call(&[
        "ticket",
        "worker",
        "sleep=5 finish during resume retirement",
    ])["ticket"]
        .clone();
    k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == ticket && t["status"] == "delivered")
    });
    mock.complete_on_interrupt();
    kill_hosted_agents(&before, &["sous", "worker"]);
    mock.reject(&["thread/resume"]);
    fs::write(
        k.home.path().join("config.toml"),
        "permissions = \"yolo\"\n",
    )
    .unwrap();
    let resumed = mock.requests().len();
    k.call(&["open", "--resume", "--detach"]);
    let after =
        k.wait(|s| agent(s, "sous")["ready"] == true && agent(s, "worker")["ready"] == true);
    // The fresh conversation also takes the permissions in effect now.
    assert_eq!(agent(&after, "worker")["permissions"], "yolo");
    let fresh = mock.requests().split_off(resumed);
    let thread = fresh
        .iter()
        .find(|r| r["method"] == "thread/start")
        .unwrap();
    assert_eq!(thread["params"]["approvalPolicy"], "never");
    assert_ne!(
        agent(&after, "worker")["session"],
        agent(&before, "worker")["session"]
    );
    assert_eq!(agent(&after, "worker")["backend"], "codex");
    assert!(after["reports"].as_array().unwrap().iter().any(|r| {
        r["text"]
            .as_str()
            .unwrap()
            .contains("rejected thread/resume")
    }));
    assert!(
        after["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == ticket && r["outcome"] == "completed")
    );
    k.call(&["close"]);
}

#[test]
fn exited_resume_keeps_conversation_for_retry() {
    for terminal in [false, true] {
        let k = Kitchen::new();
        k.open();
        let before = k.call(&["status", "--full"]);
        let old = agent(&before, "sous");
        unsafe {
            libc::kill(
                old["handle"]["Hosted"].as_str().unwrap().parse().unwrap(),
                libc::SIGKILL,
            );
        }
        thread::sleep(Duration::from_millis(100));
        fs::write(k.instance().join("exit-resume"), "").unwrap();
        let mut command = k.command();
        command.args(["open", "--resume"]);
        if !terminal {
            command.arg("--detach");
        }
        let _ = command.output().unwrap();
        thread::sleep(Duration::from_secs(4));
        let after = k.call(&["status", "--full"]);
        assert_eq!(agent(&after, "sous")["session"], old["session"]);
        assert!(after["reports"].as_array().unwrap().is_empty());
        assert!(!after["agents"][0]["alive"].as_bool().unwrap());
        fs::remove_file(k.instance().join("exit-resume")).unwrap();
        k.call(&["open", "--resume", "--detach"]);
        let retried = k.wait(|s| agent(s, "sous")["ready"] == true);
        assert_eq!(agent(&retried, "sous")["session"], old["session"]);
    }
}

#[test]
fn failed_fresh_cook_preserves_record_and_does_not_abort_resume() {
    for disconnected in [false, true] {
        let k = Kitchen::new();
        let mut mock = Some(codex_mock::Server::start(&k.home.path().join("codex.sock")));
        k.open();
        k.call(&["hire", "a_codex", "--backend", "codex"]);
        k.call(&["hire", "z_claude"]);
        let before = k.wait(|s| {
            agent(s, "a_codex")["ready"] == true && agent(s, "z_claude")["ready"] == true
        });
        kill_hosted_agents(&before, &["sous", "a_codex", "z_claude"]);
        if disconnected {
            drop(mock.take());
        } else {
            mock.as_ref()
                .unwrap()
                .reject(&["thread/resume", "thread/start"]);
        }
        let result = k.call(&["open", "--resume", "--detach"]);
        assert!(!result["warnings"].as_array().unwrap().is_empty());
        let after = k.wait(|s| {
            agent(s, "sous")["ready"] == true
                && agent(s, "z_claude")["ready"] == true
                && agent(s, "sous")["execution"] != agent(&before, "sous")["execution"]
        });
        for field in ["session", "role", "backend", "execution"] {
            assert_eq!(
                agent(&after, "a_codex")[field],
                agent(&before, "a_codex")[field]
            );
        }
        assert!(
            after["reports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["cook"] == "a_codex" && r["outcome"] == "warning")
        );
        if disconnected {
            continue;
        }
        mock.as_ref().unwrap().reject(&[]);
        k.call(&["open", "--resume", "--detach"]);
        let retried = k.wait(|s| agent(s, "a_codex")["ready"] == true);
        assert_eq!(
            agent(&retried, "a_codex")["session"],
            agent(&before, "a_codex")["session"]
        );
    }
}

#[test]
fn suspend_stops_agents_and_preserves_conversations_notes_and_queue() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "claude"]);
    k.call(&["hire", "codex", "--backend", "codex"]);
    k.wait(|s| agent(s, "claude")["ready"] == true && agent(s, "codex")["ready"] == true);
    let first = k.call(&["ticket", "claude", "sleep=5 active before suspend"])["ticket"].clone();
    let codex = k.call(&["ticket", "codex", "sleep=5 finish during suspend"])["ticket"].clone();
    k.wait(|s| {
        [first.clone(), codex.clone()].iter().all(|id| {
            s["tickets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == *id && t["status"] == "delivered")
        })
    });
    let queued = k.call(&["ticket", "claude", "queued before suspend"])["ticket"].clone();
    fs::write(k.instance().join("notes/keep.txt"), "keep me").unwrap();
    mock.complete_on_interrupt();
    let before = k.call(&["status", "--full"]);
    assert_eq!(k.call(&["suspend"])["suspended"], true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while runtime::socket_path(&k.instance(), "control.sock")
        .unwrap()
        .exists()
    {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    let saved: Value =
        serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
    for name in ["sous", "claude", "codex"] {
        let a = agent(&before, name);
        assert_eq!(saved["agents"][name]["session"], a["session"]);
        assert_eq!(saved["agents"][name]["execution"], a["execution"]);
        assert_eq!(saved["agents"][name]["ready"], false);
        assert_eq!(
            unsafe { libc::kill(a["handle"]["Hosted"].as_str().unwrap().parse().unwrap(), 0) },
            -1
        );
    }
    assert_eq!(
        fs::read_to_string(k.instance().join("notes/keep.txt")).unwrap(),
        "keep me"
    );
    assert!(saved["tickets"].as_array().unwrap().iter().any(|t| {
        t["id"]
            .as_str()
            .unwrap()
            .starts_with(queued.as_str().unwrap())
            && t["status"] == "queued"
    }));
    assert!(
        mock.requests()
            .iter()
            .any(|r| r["method"] == "turn/interrupt")
    );
    assert!(
        !mock
            .requests()
            .iter()
            .any(|r| r["method"] == "thread/archive")
    );
    k.call(&["open", "--resume", "--detach"]);
    let after = k.wait(|s| {
        ["sous", "claude", "codex"]
            .iter()
            .all(|n| agent(s, n)["ready"] == true)
            && s["reports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["ticket"] == queued && r["outcome"] == "completed")
    });
    for name in ["sous", "claude", "codex"] {
        assert_eq!(
            agent(&after, name)["session"],
            agent(&before, name)["session"]
        );
        assert_ne!(
            agent(&after, name)["execution"],
            agent(&before, name)["execution"]
        );
    }
    assert!(
        after["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == first && r["outcome"] == "interrupted")
    );
    assert!(
        after["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == codex && r["outcome"] == "completed")
    );
}

#[test]
fn fixture_cleanup_stops_agents_when_supervisor_is_unavailable() {
    let k = Kitchen::new();
    k.open();
    let state = k.call(&["status", "--full"]);
    let pid = agent(&state, "sous")["handle"]["Hosted"]
        .as_str()
        .unwrap()
        .parse::<i32>()
        .unwrap();
    unsafe {
        libc::kill(
            state["supervisor_pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
    }
    thread::sleep(Duration::from_millis(100));
    drop(k);
    let deadline = Instant::now() + Duration::from_secs(3);
    while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let leaked = unsafe { libc::kill(pid, 0) } == 0;
    if leaked {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    assert!(
        !leaked,
        "fake agent survived fixture cleanup after supervisor failure"
    );
}

#[test]
fn deep_kitchen_home_can_open_and_report() {
    let root = std::env::var_os("KITCHEN_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let parent = tempfile::tempdir_in(root).unwrap();
    let deep = parent.path().join("nested-kitchen-home-".repeat(8));
    fs::create_dir_all(&deep).unwrap();
    let home = tempfile::tempdir_in(deep).unwrap();
    let cwd = home.path().join("project");
    fs::create_dir(&cwd).unwrap();
    let k = Kitchen { home, cwd };
    k.open();
    assert!(
        runtime::socket_path(&k.instance(), "control.sock")
            .unwrap()
            .exists()
    );
    k.call(&["hire", "worker"]);
    let ticket = k.call(&["ticket", "worker", "deep home roundtrip"])["ticket"].clone();
    let state = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == ticket)
    });
    let report = state["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ticket"] == ticket)
        .unwrap();
    assert_eq!(report["outcome"], "completed");
    assert!(
        report["text"]
            .as_str()
            .unwrap()
            .contains("deep home roundtrip")
    );
}

#[test]
fn supervisor_signal_removes_control_socket() {
    let k = Kitchen::new();
    k.open();
    let state = k.call(&["status", "--full"]);
    let socket = runtime::socket_path(&k.instance(), "control.sock").unwrap();
    assert!(socket.exists());
    let pid = state["supervisor_pid"].as_i64().unwrap() as i32;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !socket.exists(),
        "supervisor left its socket after SIGTERM: {}",
        socket.display()
    );
}

#[test]
fn hire_relative_cwd_uses_invoking_directory() {
    let k = Kitchen::new();
    k.open();
    let caller = k.cwd.join("caller");
    let target = caller.join("worker");
    fs::create_dir_all(&target).unwrap();
    let out = k
        .command()
        .current_dir(&caller)
        .args([
            "--kitchen",
            "plain folder",
            "hire",
            "worker",
            "--cwd",
            "worker",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        agent(&k.call(&["status", "--full"]), "worker")["cwd"],
        fs::canonicalize(target).unwrap().to_str().unwrap()
    );
}

#[test]
fn inherited_instance_routes_before_caller_directory() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    let other = k.home.path().join("foreign");
    fs::create_dir(&other).unwrap();
    for (args, expected) in [
        (vec!["ticket", "worker", "inherited route"], true),
        (vec!["--kitchen", "missing", "status"], false),
    ] {
        let out = k
            .command()
            .current_dir(&other)
            .env("KITCHEN_INSTANCE", k.instance())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            expected,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn codex_fetches_full_turn_when_completion_items_are_empty() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    mock.empty_completion_items();
    k.open();
    k.call(&["hire", "worker", "--backend", "codex"]);
    let id = k.call(&["ticket", "worker", "FULL_REPORT"])["ticket"].clone();
    let state = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    let report = state["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ticket"] == id)
        .unwrap();
    assert!(report["text"].as_str().unwrap().contains("FULL_REPORT"));
    assert!(
        mock.requests()
            .iter()
            .any(|r| r["method"] == "thread/turns/list")
    );
}

#[test]
fn codex_hire_requires_running_supervisor_capability() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    for backends in [
        None,
        Some(json!(["claude"])),
        Some(json!(["claude", "codex"])),
    ] {
        let k = Kitchen::new();
        let home = k.home.path().join("kitchens/test");
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("project.json"),
            serde_json::to_vec(&json!({"name":"test","cwd":k.cwd})).unwrap(),
        )
        .unwrap();
        let path = runtime::socket_path(&home, "control.sock").unwrap();
        let listener = UnixListener::bind(&path).unwrap();
        let supported = backends
            .as_ref()
            .is_some_and(|v| v.as_array().unwrap().contains(&json!("codex")));
        let server = thread::spawn(move || {
            let mut operations = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let op = request["op"].as_str().unwrap().to_owned();
                operations.push(op.clone());
                writeln!(stream, "{}", json!({"ok":true,"backends":backends})).unwrap();
                if op != "wake" || !supported {
                    break;
                }
            }
            operations
        });
        let output = k
            .command()
            .args(["--kitchen", "test", "hire", "eng", "--backend", "codex"])
            .output()
            .unwrap();
        let operations = server.join().unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(output.status.success(), supported);
        if supported {
            assert_eq!(operations, ["wake", "hire"]);
        } else {
            assert_eq!(operations, ["wake"]);
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("The running supervisor doesn't support Codex cooks. Restart it with this binary: kitchen close, then kitchen open. Closing forgets agents.")
            );
        }
    }
}

#[test]
fn resume_preserves_claude_rate_limit_pause() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    let before = k.wait(|s| agent(s, "worker")["ready"] == true);
    k.call(&["suspend"]);
    let path = k.instance().join("state.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["agents"]["worker"]["paused"] = json!("rate limited");
    fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    k.call(&["open", "--resume", "--detach"]);
    let after = k.wait(|s| agent(s, "worker")["ready"] == true);
    let worker = agent(&after, "worker");
    assert_eq!(worker["session"], agent(&before, "worker")["session"]);
    assert_eq!(worker["paused"], "rate limited");
}

#[test]
fn statusline_context_is_used_for_status_and_report_snapshots() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    let before = k.wait(|s| agent(s, "worker")["ready"] == true);
    let ticket = k.call(&["ticket", "worker", "first report before statusline"])["ticket"].clone();
    let first = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == ticket)
    });
    assert!(
        first["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["ticket"] == ticket)
            .unwrap()["context"]
            .is_null()
    );
    let execution = agent(&before, "worker")["execution"].as_str().unwrap();
    let mut child = k
        .command()
        .arg("statusline")
        .env("KITCHEN_INSTANCE", k.instance())
        .env("KITCHEN_AGENT", "worker")
        .env("KITCHEN_EXECUTION", execution)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        json!({"context_window":{"used_percentage":42.5,"context_window_size":200000}})
    )
    .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    let after = k.wait(|s| agent(s, "worker")["context"]["percent"] == 42.5);
    assert_eq!(agent(&after, "worker")["context"]["percent"], 42.5);
    let status = k.call(&["status"]);
    assert_eq!(
        status["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "worker")
            .unwrap()["ctx_percent"],
        42.5
    );
    let done = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == ticket && r["context"]["percent"] == 42.5)
    });
    let report = done["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ticket"] == ticket)
        .unwrap();
    assert_eq!(report["context"]["percent"], 42.5);
    let saved: Value =
        serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
    assert_eq!(
        saved["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["ticket"] == ticket)
            .unwrap()["context"]["percent"],
        42.5
    );
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn cook_settings_grant_reads_to_all_notes_and_sibling_worktrees() {
    let mut k = Kitchen::new();
    let base = fs::canonicalize(k.home.path()).unwrap();
    let repo = base.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    git(
        &repo,
        &["worktree", "add", "-q", "-b", "side", "../repo-side"],
    );
    k.cwd = repo.clone();
    k.call(&["open", "--detach"]);
    k.call(&["hire", "cook"]);
    let state = k.wait(|s| {
        s["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["agent"]["name"] == "cook" && a["agent"]["ready"] == true)
    });
    let settings = k
        .instance()
        .join("agents")
        .join(agent(&state, "cook")["execution"].as_str().unwrap())
        .join("settings.json");
    let settings: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
    let allowed: Vec<&str> = settings["permissions"]["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap())
        .collect();
    let own: Vec<String> = [&state["notes"], &state["wiki"]]
        .iter()
        .flat_map(|dir| ["Read", "Edit"].map(|t| format!("{t}(/{}/**)", dir.as_str().unwrap())))
        .collect();
    let extra: Vec<&str> = allowed
        .iter()
        .copied()
        .filter(|r| !own.iter().any(|o| o == r))
        .collect();
    let notes = fs::canonicalize(state["notes"].as_str().unwrap()).unwrap();
    let kitchens = notes.parent().unwrap().parent().unwrap();
    assert_eq!(
        extra,
        [
            format!("Read(/{}/*/notes/**)", kitchens.display()),
            format!("Read(/{}/**)", repo.display()),
            format!("Read(/{}/**)", base.join("repo-side").display()),
        ],
        "{allowed:?}"
    );
    // Reads only: no Edit rule outside the kitchen's own folders.
    assert!(extra.iter().all(|r| r.starts_with("Read(")));
}

#[test]
fn folder_kitchens_open_where_run_and_share_the_repo_wiki() {
    let k = Kitchen::new();
    let repo = k.home.path().join("kitchen-agents");
    for folder in ["cos/scripts", "ea"] {
        fs::create_dir_all(repo.join(folder)).unwrap();
    }
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "git@example.test:team/kitchen-agents.git",
        ],
    );
    let run = |dir: &Path, args: &[&str]| k.command().current_dir(dir).args(args).output().unwrap();
    let json = |out: &Output| -> Value {
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let folder = |dir: &Path| json!(fs::canonicalize(dir).unwrap());

    // (b) The repo's top folder gets the repo's kitchen, and later subfolder kitchens leave it be.
    let top = json(&run(&repo, &["open", "--detach"]));
    assert_eq!(
        top["created"],
        json!({"name": "kitchen-agents", "folder": folder(&repo)})
    );
    let top_status = json(&run(&repo, &["status"]));
    let saved = |status: &Value| {
        let notes = Path::new(status["notes"].as_str().unwrap());
        fs::read(notes.parent().unwrap().join("project.json")).unwrap()
    };
    let top_saved = saved(&top_status);

    // (a) A subfolder gets its own kitchen running there, and opening it again reopens it.
    let cos = repo.join("cos");
    let opened = json(&run(&cos, &["open", "--detach"]));
    assert_eq!(
        opened["created"],
        json!({"name": "kitchen-agents-cos", "folder": folder(&cos)})
    );
    let cos_status = json(&run(&cos, &["status", "--full"]));
    assert_eq!(cos_status["kitchen"]["name"], "kitchen-agents-cos");
    assert_eq!(cos_status["kitchen"]["cwd"], folder(&cos));
    assert_eq!(agent(&cos_status, "sous")["cwd"], folder(&cos));
    let again = json(&run(&cos, &["open", "--resume", "--detach"]));
    assert_eq!(again["already_running"], true);
    assert!(again.get("created").is_none(), "{again}");
    let count = || {
        fs::read_dir(k.home.path().join("kitchens"))
            .unwrap()
            .count()
    };
    assert_eq!(count(), 2);

    // (c) Other commands use the nearest kitchen at or above the folder, so a nested kitchen
    // claims its own subtree and leaves the rest of its parent's.
    let scripts = cos.join("scripts");
    let drafts = cos.join("drafts");
    fs::create_dir_all(drafts.join("x")).unwrap();
    assert_eq!(
        json(&run(&scripts, &["status"]))["kitchen"]["name"],
        "kitchen-agents-cos"
    );
    let nested = json(&run(&drafts, &["open", "--detach"]));
    assert_eq!(
        nested["created"],
        json!({"name": "kitchen-agents-cos-drafts", "folder": folder(&drafts)})
    );
    assert_eq!(
        json(&run(&drafts.join("x"), &["status"]))["kitchen"]["name"],
        "kitchen-agents-cos-drafts"
    );
    assert_eq!(
        json(&run(&scripts, &["status"]))["kitchen"]["name"],
        "kitchen-agents-cos"
    );
    let named = json(&run(
        &scripts,
        &["--kitchen", "kitchen-agents-cos-drafts", "status"],
    ));
    assert_eq!(named["kitchen"]["cwd"], folder(&drafts));

    // An agent's marker does not redirect open: in cos with the top kitchen's marker, open
    // reopens cos's own kitchen, and in a new folder it creates one there.
    let top_instance = Path::new(top_status["notes"].as_str().unwrap())
        .parent()
        .unwrap();
    let marked = |dir: &Path, args: &[&str]| {
        k.command()
            .current_dir(dir)
            .env("KITCHEN_INSTANCE", top_instance)
            .args(args)
            .output()
            .unwrap()
    };
    let reopened = json(&marked(&cos, &["open", "--resume", "--detach"]));
    assert_eq!(reopened["already_running"], true, "{reopened}");
    assert_eq!(
        json(&marked(&cos, &["status"]))["kitchen"]["name"],
        "kitchen-agents"
    );
    let fresh = repo.join("fresh");
    fs::create_dir(&fresh).unwrap();
    let created = json(&marked(&fresh, &["open", "--detach"]));
    assert_eq!(created["created"]["name"], "kitchen-agents-fresh");

    // open --resume never creates a kitchen.
    let unsaved = repo.join("unsaved");
    fs::create_dir(&unsaved).unwrap();
    let before = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .count();
    let refused = run(&unsaved, &["open", "--resume", "--detach"]);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains("No saved kitchen in this folder to resume.")
            && error.contains("--kitchen NAME")
            && error.contains("kitchen open here"),
        "{error}"
    );
    assert_eq!(
        fs::read_dir(k.home.path().join("kitchens"))
            .unwrap()
            .count(),
        before
    );

    // (d) An agent's own kitchen wins wherever it runs.
    let cos_instance = Path::new(cos_status["notes"].as_str().unwrap())
        .parent()
        .unwrap();
    for dir in [&scripts, &repo] {
        let out = k
            .command()
            .current_dir(dir)
            .env("KITCHEN_INSTANCE", cos_instance)
            .arg("status")
            .output()
            .unwrap();
        assert_eq!(json(&out)["kitchen"]["name"], "kitchen-agents-cos");
    }

    // (e) Kitchens in one repo share its wiki and keep their own notes.
    let ea = repo.join("ea");
    json(&run(&ea, &["open", "--detach"]));
    let ea_status = json(&run(&ea, &["status"]));
    assert_eq!(ea_status["kitchen"]["name"], "kitchen-agents-ea");
    assert_eq!(ea_status["wiki"], cos_status["wiki"]);
    assert_eq!(ea_status["wiki"], top_status["wiki"]);
    assert_ne!(ea_status["notes"], cos_status["notes"]);
    assert_eq!(saved(&top_status), top_saved);
    assert_eq!(
        json(&run(&repo, &["status"]))["kitchen"]["name"],
        "kitchen-agents"
    );
}

#[test]
fn only_a_git_subfolder_finds_the_kitchen_above_it() {
    let k = Kitchen::new();
    let status = |dir: &Path| k.command().current_dir(dir).arg("status").output().unwrap();
    k.open();
    let sub = k.cwd.join("sub");
    fs::create_dir(&sub).unwrap();
    let out = status(&sub);
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains(
            "No kitchen for this folder. Run kitchen open in the folder whose kitchen you want, or pass --kitchen NAME."
        ),
        "{error}"
    );

    let repo = k.home.path().join("repo");
    fs::create_dir_all(repo.join("sub")).unwrap();
    git(&repo, &["init", "-q"]);
    let opened = k
        .command()
        .current_dir(&repo)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(opened.status.success());
    let out = status(&repo.join("sub"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let found: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(found["kitchen"]["name"], "repo");
}

#[test]
fn worktree_kitchens_open_resume_and_close() {
    let k = Kitchen::new();
    let repo = k.home.path().join("repo");
    let seed = k.home.path().join("seed");
    fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    git(&seed, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    fs::create_dir(&repo).unwrap();
    git(
        &repo,
        &["clone", "-q", "--bare", seed.to_str().unwrap(), ".bare"],
    );
    fs::write(repo.join(".git"), "gitdir: ./.bare\n").unwrap();
    git(&repo, &["remote", "remove", "origin"]);
    git(&repo, &["worktree", "add", "-q", "main", "main"]);
    let main = repo.join("main");
    let log = k.home.path().join("scripts.log");
    fs::create_dir(main.join(".kitchen")).unwrap();
    for script in ["on-open", "on-close"] {
        fs::write(
            main.join(format!(".kitchen/{script}.sh")),
            format!("echo \"{script} $KITCHEN_NAME $(basename \"$PWD\") $(basename \"$KITCHEN_SOURCE\")\" >> '{}'\n[ -f \"$KITCHEN_SOURCE/.kitchen/clean\" ] && rm -rf out\ntrue\n", log.display()),
        )
        .unwrap();
    }
    let run = |dir: &Path, args: &[&str]| k.command().current_dir(dir).args(args).output().unwrap();
    let call = |dir: &Path, args: &[&str]| {
        let out = run(dir, args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let scripts = || fs::read_to_string(&log).unwrap_or_default();
    let wiki = format!(
        "repo-{}",
        &runtime::path_id(&fs::canonicalize(&repo).unwrap())[..8]
    );
    let id = "repo";

    // The main kitchen, then gui on a new branch beside it.
    let opened = call(&main, &["open", "--detach"]);
    assert!(
        opened["wiki_created"]
            .as_str()
            .unwrap()
            .ends_with(&format!("wiki/{wiki}"))
    );
    // Settings, like the scripts, come from the source checkout.
    let settings = main.join(".kitchen/config.toml");
    fs::write(&settings, "permissions = \"yolo\"\n").unwrap();
    let opened = call(&main, &["open", "gui", "--detach"]);
    assert!(
        opened.get("wiki_created").is_none(),
        "gui shares main's wiki"
    );
    let gui = repo.join("gui");
    assert_eq!(git(&gui, &["branch", "--show-current"]), "gui");
    let config = call(&gui, &["config"]);
    assert_eq!(config["permissions"], "yolo");
    assert_eq!(
        fs::canonicalize(config["source"].as_str().unwrap()).unwrap(),
        fs::canonicalize(&settings).unwrap()
    );
    assert_eq!(call(&gui, &["status"])["agents"][0]["permissions"], "yolo");
    let names = |s: &Value| -> Vec<String> {
        s["kitchens"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let listed = names(&call(&main, &["ls"]));
    assert!(
        listed.contains(&format!("{id}-main")) && listed.contains(&format!("{id}-gui")),
        "{listed:?}"
    );
    let resumed = call(&main, &["open", "gui", "--resume", "--detach"]);
    assert_eq!(resumed["already_running"], true);
    assert_eq!(
        call(&repo.join("gui"), &["open", "--resume", "--detach"])["already_running"],
        true
    );
    assert_eq!(
        call(&main, &["--kitchen", "gui", "status"])["kitchen"]["name"],
        format!("{id}-gui")
    );
    assert_eq!(
        scripts(),
        format!("on-open {id}-main main main\non-open {id}-gui gui main\n")
    );

    // An existing branch gets a worktree; an unrelated folder is refused and nothing is created.
    git(&main, &["branch", "feat"]);
    call(&main, &["open", "feat", "--detach"]);
    assert_eq!(
        git(&repo.join("feat"), &["branch", "--show-current"]),
        "feat"
    );
    fs::create_dir(repo.join("junk")).unwrap();
    let refused = run(&main, &["open", "junk", "--detach"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("isn't a worktree of this repo"));
    assert!(
        !names(&call(&main, &["ls"]))
            .iter()
            .any(|n| n.ends_with("junk"))
    );

    // A worktree made by hand is never removed by close.
    git(&main, &["worktree", "add", "-q", "-b", "hand", "../hand"]);
    call(&main, &["open", "hand", "--detach"]);
    let closed = call(&main, &["--kitchen", "hand", "close"]);
    assert!(closed.get("worktree").is_none());
    assert!(repo.join("hand").is_dir());

    // Inside an agent of the main kitchen, open NAME still opens NAME's kitchen.
    let main_home = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            fs::read_to_string(p.join("project.json"))
                .unwrap()
                .contains(&format!("\"{id}-main\""))
        })
        .unwrap();
    let out = k
        .command()
        .current_dir(&main)
        .env("KITCHEN_INSTANCE", &main_home)
        .args(["open", "agent", "--detach"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        call(&main, &["--kitchen", "agent", "status"])["kitchen"]["name"],
        format!("{id}-agent")
    );
    assert_eq!(
        call(&main, &["status"])["kitchen"]["name"],
        format!("{id}-main")
    );

    // Close keeps a dirty worktree and removes a clean one with unpushed commits, keeping its branch.
    fs::write(gui.join("draft.txt"), "work").unwrap();
    let closed = call(&main, &["--kitchen", "gui", "close"]);
    assert_eq!(closed["worktree"]["removed"], false);
    assert!(
        closed["worktree"]["reason"]
            .as_str()
            .unwrap()
            .contains("uncommitted")
    );
    assert!(gui.join("draft.txt").exists());
    let feat = repo.join("feat");
    git(&feat, &["commit", "-q", "--allow-empty", "-m", "unpushed"]);
    let closed = call(&main, &["--kitchen", "feat", "close"]);
    assert_eq!(closed["worktree"]["removed"], true);
    assert!(!feat.exists());
    assert!(git(&main, &["branch", "--list", "feat"]).contains("feat"));
    assert!(scripts().contains(&format!("on-close {id}-gui gui main\n")));
    assert!(scripts().contains(&format!("on-close {id}-feat feat main\n")));
    // A closed kitchen is gone; the kitchen whose worktree close kept is gone too.
    for name in ["feat", "gui"] {
        let out = run(&main, &["--kitchen", name, "ticket", "sous", "hello"]);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains(&format!("unknown kitchen: {name}")),
            "{error}"
        );
    }

    // After removal, a worktree made by hand at the same path isn't kitchen's to remove.
    git(&main, &["worktree", "add", "-q", "../feat", "feat"]);
    call(&main, &["open", "feat", "--detach"]);
    let closed = call(&main, &["--kitchen", "feat", "close"]);
    assert!(closed.get("worktree").is_none(), "{closed}");
    assert!(feat.is_dir());
    // Only an open that runs git worktree add makes it kitchen's again.
    git(&main, &["worktree", "remove", "../feat"]);
    call(&main, &["open", "feat", "--detach"]);
    assert_eq!(
        call(&main, &["--kitchen", "feat", "close"])["worktree"]["removed"],
        true
    );

    // Ignored files keep the worktree, unless on-close.sh cleans them up first.
    call(&main, &["open", "built", "--detach"]);
    let built = repo.join("built");
    fs::write(built.join(".gitignore"), "out/\n").unwrap();
    git(&built, &["add", ".gitignore"]);
    git(&built, &["commit", "-q", "-m", "ignore out"]);
    fs::create_dir(built.join("out")).unwrap();
    fs::write(built.join("out/app.db"), "data").unwrap();
    let closed = call(&main, &["--kitchen", "built", "close"]);
    assert_eq!(closed["worktree"]["removed"], false);
    assert!(
        closed["worktree"]["reason"]
            .as_str()
            .unwrap()
            .contains("out/"),
        "{closed}"
    );
    assert!(built.join("out/app.db").exists());
    git(&main, &["worktree", "remove", "--force", "../built"]);
    call(&main, &["open", "built", "--detach"]);
    fs::create_dir(built.join("out")).unwrap();
    fs::write(main.join(".kitchen/clean"), "").unwrap();
    let closed = call(&main, &["--kitchen", "built", "close"]);
    fs::remove_file(main.join(".kitchen/clean")).unwrap();
    assert_eq!(closed["worktree"]["removed"], true, "{closed}");
    assert!(!built.exists());

    // A detached HEAD that no branch or tag contains is kept.
    call(&main, &["open", "loose", "--detach"]);
    let loose = repo.join("loose");
    git(&loose, &["checkout", "-q", "--detach"]);
    git(
        &loose,
        &["commit", "-q", "--allow-empty", "-m", "only here"],
    );
    let closed = call(&main, &["--kitchen", "loose", "close"]);
    assert_eq!(closed["worktree"]["removed"], false);
    assert!(
        closed["worktree"]["reason"]
            .as_str()
            .unwrap()
            .contains("detached HEAD")
    );
    assert!(loose.is_dir());

    // Outside git, open NAME fails and creates nothing.
    let before = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .count();
    let refused = run(&k.cwd, &["open", "x", "--detach"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("needs a git work tree"));
    assert!(!k.cwd.parent().unwrap().join("x").exists());
    assert_eq!(
        fs::read_dir(k.home.path().join("kitchens"))
            .unwrap()
            .count(),
        before
    );
}

/// A kitchen run from an installed copy of the binary; `update` then swaps
/// that copy for a signed release served locally.
fn installed_kitchen(k: Kitchen) -> (Kitchen, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let bin = k.home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let exe = bin.join("kitchen");
    fs::copy(env!("CARGO_BIN_EXE_kitchen"), &exe).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    (k, exe)
}

fn update(k: &Kitchen, exe: &Path, releases: &release::Releases, build: Option<u64>) -> Output {
    let mut command = k.command_with(exe);
    command
        .arg("update")
        .env("KITCHEN_TEST_UPDATE_URL", &releases.url)
        .env("KITCHEN_TEST_RELEASE_KEY", releases.key.public());
    if let Some(build) = build {
        command.env("KITCHEN_TEST_BUILD", build.to_string());
    }
    command.output().unwrap()
}

#[test]
fn update_restarts_running_supervisors_and_keeps_agents() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (k, exe) = installed_kitchen(Kitchen::new());
    let out = k
        .command_with(&exe)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    k.wait(|s| agent(s, "sous")["ready"] == true);
    k.call(&["hire", "worker"]);
    let before = k.wait(|s| agent(s, "worker")["ready"] == true);
    let old_supervisor = before["supervisor_pid"].as_i64().unwrap() as i32;
    let pids: Vec<i32> = ["sous", "worker"]
        .iter()
        .map(|name| {
            agent(&before, name)["handle"]["Hosted"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    let releases = release::Releases::new();
    let tag = releases.release(42, &fs::read(&exe).unwrap());
    let inode = fs::metadata(&exe).unwrap().ino();

    let out = update(&k, &exe, &releases, Some(41));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    let name = before["kitchen"]["name"].clone();
    assert_eq!(
        answer,
        json!({"updated": true, "from": format!("v{}-41", env!("CARGO_PKG_VERSION")), "to": tag, "restarted": [name]})
    );
    let installed = fs::metadata(&exe).unwrap();
    assert_ne!(
        installed.ino(),
        inode,
        "the binary is renamed over, not rewritten"
    );
    assert_eq!(installed.permissions().mode() & 0o777, 0o755);

    let after = k.call(&["status", "--full"]);
    let new_supervisor = after["supervisor_pid"].as_i64().unwrap() as i32;
    assert_ne!(new_supervisor, old_supervisor);
    assert_ne!(
        unsafe { libc::kill(old_supervisor, 0) },
        0,
        "the old supervisor exited"
    );
    for (name, pid) in ["sous", "worker"].iter().zip(pids) {
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "{name} is still running");
        assert_eq!(
            agent(&after, name)["execution"],
            agent(&before, name)["execution"],
            "{name} was not relaunched"
        );
    }
    let id = k.call(&["ticket", "worker", "work after the update"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    assert_eq!(state["reports"][0]["outcome"], "completed");

    let out = update(&k, &exe, &releases, Some(42));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["updated"], false);
    assert_eq!(answer["restarted"], json!([]));
    assert_eq!(
        k.call(&["status", "--full"])["supervisor_pid"],
        new_supervisor
    );
}

#[test]
fn version_shows_the_build_in_parentheses() {
    let k = Kitchen::new();
    let cargo = env!("CARGO_PKG_VERSION");
    for (build, shown) in [(Some("2042"), "2042"), (None, "local")] {
        let mut command = k.command();
        command.arg("--version");
        if let Some(build) = build {
            command.env("KITCHEN_TEST_BUILD", build);
        }
        let out = command.output().unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("kitchen {cargo} ({shown})\n")
        );
    }
}

#[test]
fn update_refuses_a_local_build_before_downloading() {
    let (k, exe) = installed_kitchen(Kitchen::new());
    let releases = release::Releases::new();
    releases.release(42, b"a newer kitchen");
    let original = fs::read(&exe).unwrap();
    let out = update(&k, &exe, &releases, None);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("local build"), "{stderr}");
    assert!(
        stderr
            .trim_end()
            .ends_with("with curl -fsSL https://releases.plow.co/kitchen/install.sh | sh"),
        "{stderr}"
    );
    assert_eq!(*releases.requests.lock().unwrap(), 0);
    assert_eq!(fs::read(&exe).unwrap(), original);
}

#[test]
fn plain_clone_worktree_kitchen_is_named_after_the_clone() {
    let k = Kitchen::new();
    let src = k.home.path().join("src");
    let app = src.join("app");
    fs::create_dir_all(&app).unwrap();
    git(&app, &["init", "-q", "-b", "main"]);
    git(&app, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    git(
        &app,
        &["remote", "add", "origin", "git@github.com:o/backend.git"],
    );
    git(&app, &["worktree", "add", "-q", "-b", "inner", "inner"]);
    let run = |dir: &Path, args: &[&str]| k.command().current_dir(dir).args(args).output().unwrap();
    let call = |dir: &Path, args: &[&str]| {
        let out = run(dir, args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    // From the clone, a sibling or a nested worktree, NAME is CLONE-NAME beside the clone.
    for (from, name) in [("app", "gui"), ("app-gui", "api"), ("app/inner", "web")] {
        let from = src.join(from);
        call(&from, &["open", name, "--detach"]);
        assert_eq!(
            git(
                &src.join(format!("app-{name}")),
                &["branch", "--show-current"]
            ),
            name
        );
        let status = call(&from, &["--kitchen", name, "status"]);
        assert_eq!(status["kitchen"]["name"], format!("backend-app-{name}"));
    }
    assert_eq!(
        call(&app, &["--kitchen", "gui", "close"])["worktree"]["removed"],
        true
    );
    let out = run(
        &src.join("app-api"),
        &["--kitchen", "gui", "ticket", "sous", "hi"],
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown kitchen: gui"));
    for name in ["feat/x", ".", "..", ""] {
        let out = run(&app, &["open", name, "--detach"]);
        assert!(String::from_utf8_lossy(&out.stderr).contains("must be one folder name"));
    }
}

#[test]
fn ticket_to_a_closed_kitchen_says_it_is_gone() {
    let k = Kitchen::new();
    let other = k.home.path().join("other folder");
    fs::create_dir(&other).unwrap();
    let opened = k
        .command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(opened.status.success());
    let closed = k
        .command()
        .current_dir(&other)
        .arg("close")
        .output()
        .unwrap();
    assert!(closed.status.success());
    k.open();
    let out = k
        .command()
        .args(["ticket", "sous", "hello", "--kitchen", "other folder"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains(
            "unknown kitchen: other folder; run kitchen open from that project folder first"
        ),
        "{error}"
    );
    assert_eq!(k.call(&["ls"])["kitchens"].as_array().unwrap().len(), 1);
}

#[test]
fn attach_without_a_name_opens_the_whole_kitchen_from_anywhere() {
    let k = Kitchen::new();
    k.open();
    let status = k.call(&["status"]);
    assert_eq!(status["attach_command"], "'echo' 'whole test kitchen'");
    let elsewhere = k.home.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let out = k
        .command()
        .current_dir(&elsewhere)
        .args(["attach", "--kitchen", "plain folder"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"whole test kitchen\n");
}

/// Runs the CLI with a terminal on stdin and stdout captured.
fn on_terminal(mut command: Command) -> std::process::Output {
    use std::os::fd::FromRawFd;
    let (mut controller, mut terminal) = (0, 0);
    let opened = unsafe {
        libc::openpty(
            &mut controller,
            &mut terminal,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0);
    let controller = unsafe { std::fs::File::from_raw_fd(controller) };
    let terminal = unsafe { std::fs::File::from_raw_fd(terminal) };
    let output = command.stdin(Stdio::from(terminal)).output().unwrap();
    drop(controller);
    output
}

#[test]
fn open_on_a_running_kitchen_attaches_to_the_sous_from_a_terminal() {
    let k = Kitchen::new();
    let opened = k
        .command()
        .env("KITCHEN_TEST_ATTACH", "1")
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(opened.status.success());
    k.wait(|s| agent(s, "sous")["ready"] == true);
    let handle = agent(&k.call(&["status", "--full"]), "sous")["handle"]["Hosted"]
        .as_str()
        .unwrap()
        .to_owned();
    for args in [&["open"][..], &["open", "--resume"]] {
        let mut command = k.command();
        command.args(args);
        let out = on_terminal(command);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("attached {handle}\n"),
            "{args:?}"
        );
    }
    let mut command = k.command();
    command.args(["open", "--resume", "--detach"]);
    let detached: Value = serde_json::from_slice(&on_terminal(command).stdout).unwrap();
    assert_eq!(detached["already_running"], true);
    assert_eq!(k.call(&["open", "--resume"])["already_running"], true);
    let out = k.command().arg("open").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("kitchen already open"));
}

#[test]
fn open_points_to_the_terminal_already_running_the_sous() {
    let k = Kitchen::new();
    let mut foreground = k
        .command()
        .arg("open")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !k
        .command()
        .args(["status"])
        .output()
        .unwrap()
        .status
        .success()
    {
        assert!(start.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(30));
    }
    // The supervisor answers status before the foreground open has registered the sous.
    let state = k.wait(|s| {
        s["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["agent"]["name"] == "sous" && a["agent"]["ready"] == true)
    });
    assert!(agent(&state, "sous")["handle"]["Terminal"].is_object());
    let piped = k.command().arg("open").output().unwrap();
    let mut command = k.command();
    command.arg("open");
    let terminal = on_terminal(command);
    foreground.kill().unwrap();
    foreground.wait().unwrap();
    for out in [piped, terminal] {
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("kitchen already open in another terminal; switch to that terminal"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn launch_args(k: &Kitchen, a: &Value) -> Vec<String> {
    let path = k
        .instance()
        .join("agents")
        .join(a["execution"].as_str().unwrap())
        .join("launch-args.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn yolo_reaches_the_sous_and_every_cook() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    let global = k.home.path().join("config.toml");
    fs::write(&global, "permissions = \"yolo\"\n").unwrap();
    let config = k.call(&["open", "--detach"]);
    assert!(config.get("permissions").is_none(), "{config}");
    k.wait(|s| agent(s, "sous")["ready"] == true);
    let config = k.call(&["config"]);
    assert_eq!(config["permissions"], "yolo");
    assert_eq!(
        fs::canonicalize(config["source"].as_str().unwrap()).unwrap(),
        fs::canonicalize(&global).unwrap()
    );
    k.call(&["hire", "claude"]);
    k.call(&["hire", "codex", "--backend", "codex"]);
    let ticket = k.call(&["ticket", "codex", "WORK"])["ticket"].clone();
    let state = k.wait(|s| {
        agent(s, "claude")["ready"] == true
            && s["reports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["ticket"] == ticket)
    });
    for name in ["sous", "claude"] {
        let a = agent(&state, name);
        assert_eq!(a["permissions"], "yolo");
        let args = launch_args(&k, a);
        assert!(
            args.contains(&"--dangerously-skip-permissions".into()),
            "{args:?}"
        );
        assert!(!args.contains(&"--permission-mode".into()), "{args:?}");
        let settings: Value = serde_json::from_slice(
            &fs::read(
                k.instance()
                    .join("agents")
                    .join(a["execution"].as_str().unwrap())
                    .join("settings.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(settings["skipDangerousModePermissionPrompt"], true);
    }
    let requests = mock.requests();
    let thread = requests
        .iter()
        .find(|r| r["method"] == "thread/start")
        .unwrap();
    assert_eq!(thread["params"]["approvalPolicy"], "never");
    assert_eq!(thread["params"]["sandbox"], "danger-full-access");
    let turns: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "turn/start")
        .collect();
    assert_eq!(turns.len(), 2); // role, ticket
    for turn in turns {
        assert_eq!(turn["params"]["approvalPolicy"], "never");
        assert_eq!(
            turn["params"]["sandboxPolicy"],
            json!({"type":"dangerFullAccess"})
        );
    }
    let compact = k.call(&["status"]);
    for row in compact["agents"].as_array().unwrap() {
        assert_eq!(row["permissions"], "yolo", "{row}");
    }
}

#[test]
fn auto_is_the_default_and_hidden_from_status() {
    let k = Kitchen::new();
    k.open();
    assert_eq!(
        k.call(&["config"]),
        json!({"permissions":"auto","source":"default","board":false,"board_source":"default"})
    );
    k.call(&["hire", "claude"]);
    let state = k.wait(|s| agent(s, "claude")["ready"] == true);
    let args = launch_args(&k, agent(&state, "claude"));
    assert!(args.windows(2).any(|w| w == ["--permission-mode", "auto"]));
    assert!(!args.contains(&"--dangerously-skip-permissions".into()));
    let compact = k.call(&["status"]);
    for row in compact["agents"].as_array().unwrap() {
        assert!(row.get("permissions").is_none(), "{row}");
    }
}

#[test]
fn broken_settings_refuse_open_and_hire_naming_the_file() {
    let k = Kitchen::new();
    let project = k.cwd.join(".kitchen/config.toml");
    fs::create_dir(k.cwd.join(".kitchen")).unwrap();
    let fails = |args: &[&str], key: &str| {
        let out = k.command().args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?} succeeded");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("config.toml"), "{error}");
        assert!(error.contains(key), "{error}");
    };
    fs::write(&project, "permissions = \"full\"\n").unwrap();
    fails(&["open", "--detach"], "permissions");
    fs::remove_file(&project).unwrap();
    k.open();
    fs::write(&project, "models = \"opus\"\n").unwrap();
    fails(&["hire", "claude"], "models");
    fails(&["config"], "models");
}

#[test]
fn board_true_in_any_of_the_three_settings_files_turns_the_board_on() {
    for file in ["global", "project", "kitchen"] {
        let k = Kitchen::new();
        let off = |k: &Kitchen| answer(&as_agent(k, "sous", &["ask", "list"])).is_err();
        match file {
            "global" => fs::write(k.home.path().join("config.toml"), "board = true\n").unwrap(),
            "project" => {
                fs::create_dir(k.cwd.join(".kitchen")).unwrap();
                fs::write(k.cwd.join(".kitchen/config.toml"), "board = true\n").unwrap();
            }
            _ => {
                // The kitchen's own folder exists once it has opened; it reads the file at start.
                k.open();
                assert!(off(&k));
                fs::write(k.instance().join("config.toml"), "board = true\n").unwrap();
                k.call(&["suspend"]);
                k.wait_for_supervisor_exit();
                k.call(&["open", "--detach", "--resume"]);
                k.wait(|s| agent(s, "sous")["ready"] == true);
            }
        }
        if file != "kitchen" {
            k.open();
        }
        assert!(!off(&k), "board = true in the {file} file");
        let saved: Value =
            serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
        assert_eq!(saved["version"], 4, "{file}");
    }
}

#[test]
fn a_kitchen_that_saved_the_boards_format_keeps_it_with_the_board_turned_off() {
    let k = board_kitchen();
    fs::remove_file(k.home.path().join("config.toml")).unwrap();
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    k.call(&["open", "--detach", "--resume"]);
    k.wait(|s| agent(s, "sous")["ready"] == true);
    assert!(answer(&as_agent(&k, "sous", &["ask", "list"])).is_err());
    k.call(&["hire", "worker"]);
    let saved: Value =
        serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["version"], 4);
    assert_eq!(k.call(&["status"])["version"], 3);
}

#[test]
fn a_broken_board_setting_stops_startup_without_touching_saved_state() {
    let k = board_kitchen();
    k.call(&["hire", "worker"]);
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    // A mid-ticket report, which a board-off start would untrack.
    let path = k.instance().join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["tickets"] = json!([{"id": "t1", "cook": "worker", "text": "x", "status": "delivered",
        "origin": null, "reply_to": null, "queued_at": null, "ask": "A1"}]);
    state["reports"] = json!([{"id": "r1", "cook": "worker", "execution": null, "ticket": "t1",
        "prompt": null, "context": null, "text": "BLOCKED", "outcome": "blocked",
        "acknowledged": false, "sent_to": null, "screen": null, "interim": true,
        "received_at": null}]);
    let saved = serde_json::to_vec_pretty(&state).unwrap();
    fs::write(&path, &saved).unwrap();
    fs::write(k.home.path().join("config.toml"), "board = \"yes\"\n").unwrap();
    let out = k
        .command()
        .args(["open", "--detach", "--resume"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("config.toml") && error.contains("board"),
        "{error}"
    );
    // A supervisor started some other way refuses too.
    let mut supervisor = k
        .command()
        .arg("supervisor")
        .env("KITCHEN_INSTANCE", k.instance())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = supervisor.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            supervisor.kill().unwrap();
            panic!("the supervisor started with broken settings");
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(!status.success());
    assert_eq!(
        String::from_utf8(fs::read(&path).unwrap()).unwrap(),
        String::from_utf8(saved).unwrap(),
        "the saved state is untouched"
    );
}

#[test]
fn the_kitchens_own_settings_file_wins_over_the_project_file() {
    let k = Kitchen::new();
    k.open();
    fs::create_dir(k.cwd.join(".kitchen")).unwrap();
    let project = k.cwd.join(".kitchen/config.toml");
    fs::write(&project, "permissions = \"yolo\"\nboard = false\n").unwrap();
    let own = k.instance().join("config.toml");
    fs::write(&own, "board = true\n").unwrap();
    let config = k.call(&["config"]);
    let file = |key: &str| fs::canonicalize(config[key].as_str().unwrap()).unwrap();
    assert_eq!(config["board"], true, "{config}");
    assert_eq!(file("board_source"), fs::canonicalize(&own).unwrap());
    assert_eq!(config["permissions"], "yolo", "{config}");
    assert_eq!(file("source"), fs::canonicalize(&project).unwrap());

    fs::write(&own, "board = \"yes\"\n").unwrap();
    let out = k.command().arg("config").output().unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains(&*own.to_string_lossy()), "{error}");
}

/// The mode a Codex request asks for.
fn codex_mode(request: &Value) -> &'static str {
    match request["params"]["approvalPolicy"].as_str() {
        Some("never") => "yolo",
        Some("on-request") => "auto",
        other => panic!("no approval policy {other:?} in {request}"),
    }
}

/// Asserts that every Codex `method` request in `requests` asks for `mode`, and that there is one.
fn assert_codex_mode(requests: &[Value], method: &str, mode: &str) {
    let sent: Vec<_> = requests.iter().filter(|r| r["method"] == method).collect();
    assert!(!sent.is_empty(), "no {method}");
    for r in sent {
        assert_eq!(codex_mode(r), mode, "{r}");
    }
}

#[test]
fn resume_restarts_stopped_agents_in_the_current_mode_and_running_ones_keep_theirs() {
    for (from, to) in [("auto", "yolo"), ("yolo", "auto")] {
        let k = Kitchen::new();
        let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
        let global = k.home.path().join("config.toml");
        fs::write(&global, format!("permissions = \"{from}\"\n")).unwrap();
        k.open();
        k.call(&["hire", "claude"]);
        k.call(&["hire", "codex", "--backend", "codex"]);
        let before =
            k.wait(|s| agent(s, "claude")["ready"] == true && agent(s, "codex")["ready"] == true);
        for name in ["sous", "claude", "codex"] {
            assert_eq!(agent(&before, name)["permissions"], from);
        }
        k.call(&["suspend"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime::socket_path(&k.instance(), "control.sock")
            .unwrap()
            .exists()
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        fs::write(&global, format!("permissions = \"{to}\"\n")).unwrap();
        let suspended = mock.requests().len();
        k.call(&["open", "--resume", "--detach"]);
        let after = k.wait(|s| {
            ["sous", "claude", "codex"].iter().all(|n| {
                agent(s, n)["ready"] == true
                    && agent(s, n)["execution"] != agent(&before, n)["execution"]
            })
        });
        let saved: Value =
            serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
        for name in ["sous", "claude", "codex"] {
            assert_eq!(agent(&after, name)["permissions"], to, "{name}");
            assert_eq!(saved["agents"][name]["permissions"], to, "{name}");
        }
        for name in ["sous", "claude"] {
            let args = launch_args(&k, agent(&after, name));
            let yolo = args.contains(&"--dangerously-skip-permissions".into());
            let auto = args.windows(2).any(|w| w == ["--permission-mode", "auto"]);
            assert_eq!(
                (yolo, auto),
                (to == "yolo", to == "auto"),
                "{name}: {args:?}"
            );
        }
        let ticket = k.call(&["ticket", "codex", "AFTER"])["ticket"].clone();
        k.wait(|s| {
            s["reports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["ticket"] == ticket)
        });
        // Every resume of the stopped cook's thread, the first included, asks for the new mode.
        let resumed = mock.requests().split_off(suspended);
        assert_codex_mode(&resumed, "thread/resume", to);
        assert_codex_mode(&resumed, "turn/start", to);
        let compact = k.call(&["status"]);
        for row in compact["agents"].as_array().unwrap() {
            assert_eq!(
                row["permissions"].as_str(),
                (to == "yolo").then_some("yolo")
            );
        }

        // A restarted supervisor reconciles a running cook in the mode it started with.
        fs::write(&global, format!("permissions = \"{from}\"\n")).unwrap();
        let pid = k.call(&["status", "--full"])["supervisor_pid"]
            .as_i64()
            .unwrap();
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        wait_for_exit(pid);
        let restarted = mock.requests().len();
        k.call(&["open", "--resume", "--detach"]);
        let running = k.call(&["status", "--full"]);
        for name in ["sous", "claude", "codex"] {
            assert_eq!(
                agent(&running, name)["execution"],
                agent(&after, name)["execution"]
            );
            assert_eq!(agent(&running, name)["permissions"], to, "{name}");
        }
        assert_codex_mode(&mock.requests().split_off(restarted), "thread/resume", to);
    }
}

/// A stand-in supervisor process, killed when the test ends even if it fails.
struct StandIn(std::process::Child);
impl Drop for StandIn {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Stops `k`'s supervisor and runs a stand-in from another release in its place: a real
/// `kitchen supervisor` process for this kitchen that answers every request with `reply`.
fn replace_supervisor(k: &Kitchen, reply: &str, on_term: Option<(&str, &str)>) -> StandIn {
    let pid = k.call(&["status", "--full"])["supervisor_pid"]
        .as_i64()
        .unwrap() as i32;
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let start = Instant::now();
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "supervisor did not stop"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let mut command = k.command();
    command
        .arg("supervisor")
        .env("KITCHEN_INSTANCE", k.instance())
        .env("KITCHEN_TEST_SUPERVISOR_REPLY", reply)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some((key, value)) = on_term {
        command.env(key, value);
    }
    let child = StandIn(command.spawn().unwrap());
    let socket = runtime::socket_path(&k.instance(), "control.sock").unwrap();
    while !socket.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "stand-in did not listen"
        );
        thread::sleep(Duration::from_millis(20));
    }
    child
}

#[test]
fn close_by_an_older_supervisor_warns_that_the_kitchen_was_not_deleted() {
    let k = Kitchen::new();
    k.open();
    let home = k.instance();
    let id = home.file_name().unwrap().to_string_lossy().into_owned();
    // An older build closes and stops its agents, but leaves deleting the kitchen to its CLI.
    let stand_in = replace_supervisor(
        &k,
        r#"{"version":2,"closed":true,"stopped":true,"warnings":[]}"#,
        None,
    );
    let closed = k.call(&["close"]);
    assert_eq!(
        closed["warnings"],
        json!([format!(
            "The kitchen wasn't deleted: its supervisor is from an older build. Run kitchen close --kitchen-id {id} again."
        )])
    );
    assert!(home.join("project.json").exists());
    drop(stand_in);
    // The retry starts a current supervisor, which deletes the kitchen.
    k.call(&["close", "--kitchen-id", &id]);
    assert!(!home.exists());
}

#[test]
fn ls_counts_a_supervisor_running_even_when_its_answer_cannot_be_read() {
    let k = Kitchen::new();
    k.open();
    // A newer build's answer is unreadable here, as a busy supervisor's is late, yet it runs.
    let _newer = replace_supervisor(&k, r#"{"version":99}"#, None);
    assert_eq!(k.call(&["ls"])["kitchens"][0]["running"], true);
}

#[test]
fn update_kills_an_older_supervisor_that_refuses_requests_and_ignores_sigterm() {
    let (k, exe) = installed_kitchen(Kitchen::new());
    let out = k
        .command_with(&exe)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let before = k.wait(|s| agent(s, "sous")["ready"] == true);
    let sous: i32 = agent(&before, "sous")["handle"]["Hosted"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut old = replace_supervisor(
        &k,
        r#"{"version":1,"error":"UNSUPPORTED: request uses kitchen format version 2, but this kitchen reads up to version 1"}"#,
        Some(("KITCHEN_TEST_IGNORE_TERM", "1")),
    );
    let refused = k.command().arg("status").output().unwrap();
    assert!(String::from_utf8_lossy(&refused.stderr).contains("UNSUPPORTED"));
    // Neither may be signalled: a process that only has the lock file open, under a command
    // ending in "supervisor" and this kitchen's KITCHEN_INSTANCE, and an unrelated process whose
    // pid is written in the lock file.
    let lock = k.instance().join("supervisor.lock");
    let decoy = StandIn(
        Command::new("python3")
            .args([
                "-c",
                "import sys, time; f = open(sys.argv[1]); time.sleep(60)",
            ])
            .arg(&lock)
            .arg("supervisor")
            .env("KITCHEN_INSTANCE", k.instance())
            .spawn()
            .unwrap(),
    );
    let unrelated = StandIn(Command::new("sleep").arg("60").spawn().unwrap());
    fs::write(&lock, unrelated.0.id().to_string()).unwrap();

    let releases = release::Releases::new();
    releases.release(42, &fs::read(&exe).unwrap());
    let out = update(&k, &exe, &releases, Some(41));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        answer["restarted"],
        json!([before["kitchen"]["name"]]),
        "{answer}"
    );
    assert!(answer.get("warnings").is_none(), "{answer}");
    let start = Instant::now();
    while old.0.try_wait().unwrap().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "old supervisor still runs"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let after = k.call(&["status", "--full"]);
    assert_ne!(after["supervisor_pid"], before["supervisor_pid"]);
    assert_eq!(unsafe { libc::kill(sous, 0) }, 0, "the sous kept running");
    for (process, what) in [(decoy, "the decoy"), (unrelated, "the unrelated process")] {
        let mut process = process;
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "{what} was signalled"
        );
    }
}

#[test]
fn open_finds_a_newer_supervisor_running_instead_of_starting_another() {
    let k = Kitchen::new();
    k.open();
    let newer = replace_supervisor(&k, r#"{"version":99,"ok":true}"#, None);
    let out = k.command().args(["open", "--detach"]).output().unwrap();
    drop(newer);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(error.contains("format version 99"), "{error}");
}

#[test]
fn update_does_not_kill_a_process_that_stops_looking_like_the_supervisor() {
    let (k, exe) = installed_kitchen(Kitchen::new());
    let out = k
        .command_with(&exe)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(out.status.success());
    k.wait(|s| agent(s, "sous")["ready"] == true);
    // On SIGTERM it turns into an unrelated program that still holds the lock.
    let changed = replace_supervisor(
        &k,
        r#"{"version":1,"error":"UNSUPPORTED"}"#,
        Some(("KITCHEN_TEST_TERM_BECOMES", "sleep 60")),
    );
    let releases = release::Releases::new();
    releases.release(42, &fs::read(&exe).unwrap());
    let out = update(&k, &exe, &releases, Some(41));
    assert!(out.status.success());
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["restarted"], json!([]), "{answer}");
    let warning = answer["warnings"][0].as_str().unwrap();
    assert!(warning.contains("was not killed"), "{warning}");
    let mut changed = changed;
    assert!(changed.0.try_wait().unwrap().is_none(), "it was killed");
}

/// On macOS /tmp is a link to /private/tmp, so a supervisor started with the /tmp spelling must
/// still be found from the kitchen's canonical path.
#[test]
fn update_finds_a_supervisor_started_under_another_spelling_of_its_home() {
    let (k, exe) = installed_kitchen(Kitchen::new_in(Path::new("/tmp")));
    let out = k
        .command_with(&exe)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(out.status.success());
    k.wait(|s| agent(s, "sous")["ready"] == true);
    assert!(k.instance().starts_with("/tmp"));
    let _old = replace_supervisor(&k, r#"{"version":1,"error":"UNSUPPORTED"}"#, None);
    let releases = release::Releases::new();
    releases.release(42, &fs::read(&exe).unwrap());
    let out = update(&k, &exe, &releases, Some(41));
    assert!(out.status.success());
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["restarted"], json!(["plain folder"]), "{answer}");
}

#[test]
fn release_state_from_version_1_resumes_its_agents_as_auto() {
    let k = Kitchen::new();
    k.open();
    close_keeping_record(&k);
    let mut state: Value = serde_json::from_str(
        &fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1/state.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(state["version"], 1);
    let mut exited = Command::new("true").spawn().unwrap();
    exited.wait().unwrap();
    for (_, a) in state["agents"].as_object_mut().unwrap() {
        assert!(a.get("permissions").is_none());
        a["cwd"] = json!(k.cwd);
        a["handle"] = json!({"Hosted": exited.id().to_string()});
        let transcript = k
            .home
            .path()
            .join(format!("{}.jsonl", a["session"].as_str().unwrap()));
        fs::write(&transcript, "").unwrap();
        a["transcript"] = json!(transcript);
    }
    fs::write(
        k.instance().join("state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    k.call(&["open", "--resume", "--detach"]);
    let resumed = k.wait(|s| {
        ["sous", "worker"].iter().all(|n| {
            agent(s, n)["ready"] == true
                && agent(s, n)["execution"] != state["agents"][n]["execution"]
        })
    });
    for name in ["sous", "worker"] {
        let a = agent(&resumed, name);
        assert_eq!(a["permissions"], "auto");
        assert_eq!(a["session"], state["agents"][name]["session"]);
        let args = launch_args(&k, a);
        assert!(
            args.windows(2).any(|w| w == ["--permission-mode", "auto"]),
            "{name}: {args:?}"
        );
    }
    let saved: Value =
        serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["version"], 3);
}

fn wait_for_exit(pid: i64) {
    let start = Instant::now();
    while unsafe { libc::kill(pid as i32, 0) } == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "supervisor {pid} did not stop"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

/// Writes `worker` the way the Python-kitchen migration guide does: not running, no saved turn,
/// only the Codex thread id to resume.
fn import_codex_cook(k: &Kitchen, thread: &Value, imported: bool) {
    let path = k.instance().join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut worker = json!({
        "name": "worker", "role": "eng", "backend": "codex",
        "model": null, "effort": null, "permissions": "auto",
        "cwd": k.cwd,
        "execution": "0b7c9f52-5f39-4c4e-9d55-3a8f1e0c2d11",
        "handle": "Starting", "socket": null,
        "ready": false, "busy": false, "prompt": null, "active": null,
        "session": thread,
        "transcript": null
    });
    if imported {
        worker["imported"] = json!(true);
    }
    state["agents"]["worker"] = worker;
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
}

#[test]
fn imported_codex_cook_resumes_its_thread_and_takes_a_ticket() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker", "--backend", "codex"]);
    let before = k.wait(|s| agent(s, "worker")["ready"] == true);
    let thread = agent(&before, "worker")["session"].clone();
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    import_codex_cook(&k, &thread, true);
    k.call(&["open", "--resume", "--detach"]);
    let after = k.wait(|s| agent(s, "worker")["ready"] == true);
    let worker = agent(&after, "worker");
    assert!(worker["paused"].is_null(), "{worker}");
    assert_eq!(worker["session"], thread);
    assert!(
        mock.requests()
            .iter()
            .any(|r| r["method"] == "thread/resume" && r["params"]["threadId"] == thread)
    );
    let id = k.call(&["ticket", "worker", "after import"])["ticket"].clone();
    let done = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    let report = done["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ticket"] == id)
        .unwrap();
    assert_eq!(report["outcome"], "completed", "{report}");
    assert!(report["text"].as_str().unwrap().contains("after import"));
    assert_eq!(agent(&done, "worker")["session"], thread);
}

#[test]
fn unmarked_codex_cook_without_a_bootstrap_turn_still_pauses_on_resume() {
    let k = Kitchen::new();
    let _mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker", "--backend", "codex"]);
    let before = k.wait(|s| agent(s, "worker")["ready"] == true);
    let thread = agent(&before, "worker")["session"].clone();
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    import_codex_cook(&k, &thread, false);
    k.call(&["open", "--resume", "--detach"]);
    k.wait(|s| {
        agent(s, "worker")["paused"]
            .as_str()
            .is_some_and(|p| p.contains("interrupted before its turn id was saved"))
    });
}

#[test]
fn release_state_from_version_2_resumes_its_agents() {
    let k = Kitchen::new();
    let _mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    // The fixture's Codex reviewer was the first thread this mock server started.
    k.call(&[
        "hire",
        "reviewer",
        "--backend",
        "codex",
        "--role",
        "reviewer",
    ]);
    let hired = k.wait(|s| agent(s, "reviewer")["ready"] == true);
    close_keeping_record(&k);
    let mut state: Value = serde_json::from_str(
        &fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2/state.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(state["version"], 2);
    assert_eq!(
        agent(&hired, "reviewer")["session"],
        state["agents"]["reviewer"]["session"]
    );
    let mut exited = Command::new("true").spawn().unwrap();
    exited.wait().unwrap();
    for (_, a) in state["agents"].as_object_mut().unwrap() {
        assert!(a.get("imported").is_none());
        a["cwd"] = json!(k.cwd);
        a["handle"] = json!({"Hosted": exited.id().to_string()});
        if let Some(session) = a["transcript"].as_str().and(a["session"].as_str()) {
            let transcript = k.home.path().join(format!("{session}.jsonl"));
            fs::write(&transcript, "").unwrap();
            a["transcript"] = json!(transcript);
        }
    }
    fs::write(
        k.instance().join("state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    k.call(&["open", "--resume", "--detach"]);
    let names = ["sous", "worker", "reviewer"];
    let resumed = k.wait(|s| {
        names.iter().all(|n| {
            agent(s, n)["ready"] == true
                && agent(s, n)["execution"] != state["agents"][n]["execution"]
        })
    });
    for name in names {
        let a = agent(&resumed, name);
        assert_eq!(a["session"], state["agents"][name]["session"]);
        assert!(a["paused"].is_null(), "{name}: {a}");
    }
    let saved: Value =
        serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["version"], 3);
}

#[test]
fn a_second_plain_open_returns_to_the_same_kitchen() {
    let k = Kitchen::new();
    let opened = k
        .command()
        .env("KITCHEN_TEST_ATTACH", "1")
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(opened.status.success());
    let state = k.wait(|s| agent(s, "sous")["ready"] == true);
    let handle = agent(&state, "sous")["handle"]["Hosted"]
        .as_str()
        .unwrap()
        .to_owned();
    let count = || {
        fs::read_dir(k.home.path().join("kitchens"))
            .unwrap()
            .count()
    };
    let before = count();
    let mut command = k.command();
    command.arg("open");
    let out = on_terminal(command);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("attached {handle}\n")
    );
    let piped = k.command().arg("open").output().unwrap();
    assert!(String::from_utf8_lossy(&piped.stderr).contains("kitchen already open"));
    assert_eq!(count(), before);
    assert_eq!(
        agent(&k.call(&["status", "--full"]), "sous")["execution"],
        agent(&state, "sous")["execution"]
    );
}

#[test]
fn outside_git_the_missing_kitchen_error_names_no_checkout() {
    let k = Kitchen::new();
    let out = k.command().arg("status").output().unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains(
            "No kitchen for this folder. Run kitchen open in the folder whose kitchen you want, or pass --kitchen NAME."
        ),
        "{error}"
    );
    assert!(!error.contains("checkout"), "{error}");
    let repo = k.home.path().join("repo-without-kitchen");
    fs::create_dir_all(repo.join("sub")).unwrap();
    git(&repo, &["init", "-q"]);
    let out = k
        .command()
        .current_dir(repo.join("sub"))
        .arg("status")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains(
        "No kitchen for this folder or any folder above it in this checkout. Run kitchen open in the folder whose kitchen you want, or pass --kitchen NAME."
    ));
}

/// Kills the supervisor and waits for it to exit, leaving its agents running.
fn kill_supervisor(k: &Kitchen) -> Value {
    let state = k.call(&["status", "--full"]);
    let pid = state["supervisor_pid"].as_i64().unwrap();
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
    wait_for_exit(pid);
    state
}

#[test]
fn close_on_a_stopped_kitchen_stops_leftover_agents_and_forgets_them() {
    let k = Kitchen::new();
    let mock = codex_mock::Server::start(&k.home.path().join("codex.sock"));
    k.open();
    k.call(&["hire", "worker"]);
    k.call(&["hire", "coder", "--backend", "codex"]);
    k.wait(|s| agent(s, "worker")["ready"] == true && agent(s, "coder")["ready"] == true);
    let ticket = k.call(&["ticket", "worker", "sleep=30 long task"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    k.wait(|s| agent(s, "worker")["busy"] == true);
    let state = kill_supervisor(&k);
    let pids: Vec<i32> = ["sous", "worker"]
        .iter()
        .map(|n| {
            agent(&state, n)["handle"]["Hosted"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert!(pids.iter().all(|&pid| unsafe { libc::kill(pid, 0) } == 0));
    let notes = PathBuf::from(state["notes"].as_str().unwrap());
    let wiki = PathBuf::from(state["wiki"].as_str().unwrap());
    fs::create_dir_all(&notes).unwrap();
    fs::write(notes.join("scratch.md"), "note").unwrap();
    fs::write(wiki.join("lesson.md"), "keep").unwrap();
    let status = k.command().arg("status").output().unwrap();
    let error = String::from_utf8_lossy(&status.stderr);
    assert!(
        error.contains("kitchen plain folder is not open; run kitchen open --resume in"),
        "{error}"
    );
    assert!(!error.contains("os error"), "{error}");

    let home = k.instance();
    let closed = k.call(&["close"]);
    assert_eq!(closed["closed"], true);
    assert_eq!(closed["stopped"], true, "{closed}");
    // The interrupted ticket's report was never read, and it goes with the kitchen.
    assert_eq!(
        closed["warnings"],
        json!(["1 unread report was deleted with the kitchen"]),
        "{closed} (ticket {ticket})"
    );
    for pid in pids {
        wait_for_exit(pid.into());
    }
    let thread = &agent(&state, "coder")["session"];
    assert!(
        mock.requests()
            .iter()
            .any(|r| r["method"] == "thread/archive" && r["params"]["threadId"] == *thread),
        "{:?}",
        mock.requests()
    );
    assert!(!home.exists());
    assert!(!notes.exists());
    assert_eq!(fs::read_to_string(wiki.join("lesson.md")).unwrap(), "keep");
    assert_eq!(k.call(&["ls"])["kitchens"], json!([]));
    // Reopening the folder starts a new kitchen that finds the same wiki.
    k.open();
    let reopened = k.call(&["status", "--full"]);
    assert_eq!(reopened["wiki"], state["wiki"]);
    assert_eq!(reopened["agents"].as_array().unwrap().len(), 1);
    assert_eq!(reopened["reports"], json!([]));
}

#[test]
fn close_on_a_stopped_worktree_kitchen_removes_its_clean_worktree() {
    let k = Kitchen::new();
    let repo = k.home.path().join("repo");
    let seed = k.home.path().join("seed");
    fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    git(&seed, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    fs::create_dir(&repo).unwrap();
    git(
        &repo,
        &["clone", "-q", "--bare", seed.to_str().unwrap(), ".bare"],
    );
    fs::write(repo.join(".git"), "gitdir: ./.bare\n").unwrap();
    git(&repo, &["remote", "remove", "origin"]);
    git(&repo, &["worktree", "add", "-q", "main", "main"]);
    let main = repo.join("main");
    let call = |args: &[&str]| {
        let out = k.command().current_dir(&main).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    for (name, dirty) in [("feat", false), ("gui", true)] {
        call(&["open", name, "--detach"]);
        let state = call(&["--kitchen", name, "status", "--full"]);
        let pid = state["supervisor_pid"].as_i64().unwrap();
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
        wait_for_exit(pid);
        let worktree = repo.join(name);
        if dirty {
            fs::write(worktree.join("draft.txt"), "work").unwrap();
        }
        let closed = call(&["--kitchen", name, "close"]);
        assert_eq!(closed["closed"], true, "{closed}");
        assert_eq!(closed["worktree"]["removed"], !dirty, "{closed}");
        assert_eq!(worktree.exists(), dirty);
        assert!(git(&main, &["branch", "--list", name]).contains(name));
    }
}

#[test]
fn kitchen_and_kitchen_id_together_are_refused_on_either_side_of_the_command() {
    let k = Kitchen::new();
    k.open();
    let first = k.instance();
    let second_folder = k.home.path().join("second");
    fs::create_dir(&second_folder).unwrap();
    let opened = k
        .command()
        .args(["open", "--detach"])
        .current_dir(&second_folder)
        .output()
        .unwrap();
    assert!(
        opened.status.success(),
        "{}",
        String::from_utf8_lossy(&opened.stderr)
    );
    let second = k
        .home
        .path()
        .join("kitchens")
        .join(runtime::path_id(&fs::canonicalize(&second_folder).unwrap()));
    let id = second.file_name().unwrap().to_str().unwrap();
    for args in [
        ["--kitchen", "plain folder", "close", "--kitchen-id", id],
        ["--kitchen-id", id, "close", "--kitchen", "plain folder"],
        ["close", "--kitchen", "plain folder", "--kitchen-id", id],
    ] {
        let out = k.command().args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("Refused: pass --kitchen NAME or --kitchen-id ID, not both."),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(first.join("project.json").exists(), "{args:?}");
        assert!(second.join("project.json").exists(), "{args:?}");
    }
}

#[test]
fn close_refuses_symlinked_kitchen_paths() {
    // Rows: the kitchen's own folder is a symlink; the kitchens folder holding it is.
    for kitchens_link in [false, true] {
        let k = Kitchen::new();
        let outside = k.home.path().join("outside");
        let kitchens = k.home.path().join("kitchens");
        let (entry, link) = if kitchens_link {
            (outside.join("linked"), kitchens.clone())
        } else {
            fs::create_dir_all(&kitchens).unwrap();
            (outside.clone(), kitchens.join("linked"))
        };
        fs::create_dir_all(entry.join("notes")).unwrap();
        fs::write(entry.join("notes/keep.md"), "keep").unwrap();
        fs::write(
            entry.join("project.json"),
            json!({"name":"linked","cwd":k.cwd}).to_string(),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let out = k
            .command()
            .args(["--kitchen", "linked", "close"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{kitchens_link}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("isn't a kitchen folder in"), "{error}");
        assert_eq!(
            fs::read_to_string(entry.join("notes/keep.md")).unwrap(),
            "keep"
        );
        // No supervisor was started there.
        assert!(!entry.join("supervisor.log").exists());
        assert!(link.is_symlink());
    }
}

#[test]
fn close_keeps_a_kitchen_whose_inside_wiki_would_be_lost() {
    let k = Kitchen::new();
    k.open();
    let wiki = PathBuf::from(k.call(&["status", "--full"])["wiki"].as_str().unwrap());
    fs::write(wiki.join("shared.md"), "shared").unwrap();
    // An older kitchen kept its own wiki inside its folder, and the project wiki exists too.
    let home = close_keeping_record(&k);
    let inside = home.join("wiki");
    fs::create_dir(&inside).unwrap();
    fs::write(inside.join("old.md"), "old").unwrap();
    // Another kitchen is named after this kitchen's id, so the retry must select by id.
    let id = home.file_name().unwrap().to_string_lossy().into_owned();
    let namesake = k.home.path().join(&id);
    fs::create_dir(&namesake).unwrap();
    let out = k
        .command()
        .args(["open", "--detach"])
        .current_dir(&namesake)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let other = k
        .home
        .path()
        .join("kitchens")
        .join(runtime::path_id(&fs::canonicalize(&namesake).unwrap()));
    let closed = k.call(&["close"]);
    let warning = closed["warnings"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap();
    let (old, shared) = (
        fs::canonicalize(&inside).unwrap(),
        fs::canonicalize(&wiki).unwrap(),
    );
    let (old, shared) = (old.display(), shared.display());
    assert_eq!(
        warning,
        format!(
            "The kitchen wasn't deleted: it has an old wiki at {old}, and the project wiki already exists at {shared}. Move anything you need from {old} into {shared}, then delete {old}. Run kitchen close --kitchen-id {id} again."
        )
    );
    assert_eq!(fs::read_to_string(inside.join("old.md")).unwrap(), "old");
    // Once the old wiki is merged and removed, the printed retry, run from a folder with no
    // kitchen of its own, deletes this kitchen and not its namesake.
    fs::remove_dir_all(&inside).unwrap();
    let elsewhere = k.home.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let retry = format!("close --kitchen-id {id}");
    let out = k
        .command()
        .args(retry.split(' '))
        .current_dir(&elsewhere)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!home.exists());
    assert!(other.join("project.json").exists());
    assert_eq!(
        fs::read_to_string(wiki.join("shared.md")).unwrap(),
        "shared"
    );
}

#[test]
fn close_keeps_a_cook_it_could_not_retire_until_a_retry_succeeds() {
    // Rows: Codex rejects archiving an idle cook's thread; Codex disconnects mid-ticket; Codex
    // archives the thread but rejects interrupting its turn, so the retry finds it archived; as
    // before, but the retry's archive error only resembles Codex's already-archived answer.
    let near_misses = [
        (
            "near-code",
            json!({"code":-326001,"message":"no rollout found for thread id thread-1"}),
        ),
        (
            "nested",
            json!({"code":-32000,"message":"failed","data":{"code":-32600,"message":"no rollout found for thread id thread-1"}}),
        ),
    ];
    for row in ["archive", "disconnect", "interrupt", "near-code", "nested"] {
        let k = Kitchen::new();
        let mut mock = Some(codex_mock::Server::start(&k.home.path().join("codex.sock")));
        k.open();
        k.call(&["hire", "worker", "--backend", "codex"]);
        let mut before = k.wait(|s| agent(s, "worker")["ready"] == true);
        if row == "archive" {
            mock.as_ref().unwrap().reject(&["thread/archive"]);
        } else {
            let text = if row == "disconnect" {
                "HUMAN_APPROVAL"
            } else {
                "sleep=5 work"
            };
            k.call(&["ticket", "worker", text]);
            before = k.wait(|s| agent(s, "worker")["ticket_prompt"].is_string());
        }
        match row {
            "archive" => {}
            "disconnect" => mock = None,
            _ => mock.as_ref().unwrap().reject(&["turn/interrupt"]),
        }
        let home = k.instance();
        let id = home.file_name().unwrap().to_string_lossy().into_owned();
        let first = k.call(&["close"]);
        // A Codex turn may still run, so the kitchen keeps its record for a later close.
        assert_eq!(first["stopped"], false, "{first}");
        assert_eq!(
            first["warnings"].as_array().unwrap().last().unwrap(),
            &format!(
                "The kitchen wasn't deleted: an agent may still be running. Run kitchen close --kitchen-id {id} again once it has stopped."
            )
        );
        // Only the cook whose Codex thread close couldn't retire is kept, for that retry.
        let saved: Value =
            serde_json::from_slice(&fs::read(home.join("state.json")).unwrap()).unwrap();
        assert_eq!(
            saved["agents"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["worker"]
        );
        assert!(
            saved["reports"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["outcome"] != "warning")
        );
        wait_for_exit(
            agent(&before, "sous")["handle"]["Hosted"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        );
        let Some(mock) = mock else { continue };
        mock.reject(&[]);
        let near_miss = near_misses.iter().find(|(name, _)| *name == row);
        if let Some((_, error)) = near_miss {
            mock.archived_error(error.clone());
        }
        let retried = k.call(&["close"]);
        if near_miss.is_some() {
            assert_eq!(retried["stopped"], false, "{row}: {retried}");
            assert!(home.join("project.json").exists(), "{row}");
            continue;
        }
        assert_eq!(retried["stopped"], true, "{retried}");
        assert_eq!(
            mock.requests()
                .iter()
                .filter(|r| r["method"] == "thread/archive")
                .count(),
            2
        );
        assert!(!home.exists());
        assert_eq!(k.call(&["ls"])["kitchens"], json!([]));
    }
}

#[test]
fn close_refuses_to_move_an_old_wiki_out_of_the_wiki_folder() {
    // Rows: a crafted wiki id that leaves the wiki folder; a wiki folder that is a symlink.
    for row in ["id", "symlink"] {
        let k = Kitchen::new();
        k.open();
        let root = k.home.path();
        let home = close_keeping_record(&k);
        fs::create_dir_all(home.join("wiki")).unwrap();
        fs::write(home.join("wiki/old.md"), "old").unwrap();
        fs::create_dir_all(home.join("notes")).unwrap();
        fs::write(home.join("notes/keep.md"), "keep").unwrap();
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        if row == "id" {
            let mut project: Value =
                serde_json::from_slice(&fs::read(home.join("project.json")).unwrap()).unwrap();
            project["wiki"] = json!("../elsewhere/escaped");
            fs::write(home.join("project.json"), project.to_string()).unwrap();
        } else {
            fs::remove_dir_all(root.join("wiki")).unwrap();
            std::os::unix::fs::symlink(&elsewhere, root.join("wiki")).unwrap();
        }
        let out = k.command().arg("close").output().unwrap();
        assert!(!out.status.success(), "{row}");
        let error = String::from_utf8_lossy(&out.stderr);
        let reason = if row == "id" {
            "isn't a single folder name"
        } else {
            "would move through the symlink"
        };
        assert!(
            error.contains("Refused: its") && error.contains(reason),
            "{error}"
        );
        // Refused before close deleted anything, and nothing was moved out.
        assert_eq!(
            fs::read_to_string(home.join("notes/keep.md")).unwrap(),
            "keep"
        );
        assert_eq!(fs::read_to_string(home.join("wiki/old.md")).unwrap(), "old");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{row}");
        if row == "symlink" {
            fs::remove_file(root.join("wiki")).unwrap();
        }
    }
}

#[test]
fn close_deletes_only_the_tombstone_it_made() {
    let k = Kitchen::new();
    k.open();
    let root = k.home.path();
    // Folders that only look like tombstones, one holding a symlink to a file outside.
    fs::create_dir_all(root.join(".deleting-x")).unwrap();
    fs::write(root.join(".deleting-x/keep.md"), "keep").unwrap();
    fs::write(root.join("outside.md"), "outside").unwrap();
    fs::create_dir_all(root.join(".deleting-linked")).unwrap();
    std::os::unix::fs::symlink(root.join("outside.md"), root.join(".deleting-linked/link"))
        .unwrap();
    // Something already in the deleting folder, such as a tombstone an interrupted close left.
    fs::create_dir_all(root.join("deleting/personal-backup")).unwrap();
    fs::write(root.join("deleting/personal-backup/keep.md"), "keep").unwrap();
    let home = k.instance();
    k.call(&["close"]);
    assert!(!home.exists());
    assert_eq!(
        fs::read_to_string(root.join(".deleting-x/keep.md")).unwrap(),
        "keep"
    );
    assert!(root.join(".deleting-linked/link").is_symlink());
    assert_eq!(
        fs::read_to_string(root.join("outside.md")).unwrap(),
        "outside"
    );
    assert_eq!(
        fs::read_to_string(root.join("deleting/personal-backup/keep.md")).unwrap(),
        "keep"
    );
    assert_eq!(fs::read_dir(root.join("deleting")).unwrap().count(), 1);
    // A deleting folder that is a symlink is refused, and nothing it points to is swept.
    let k = Kitchen::new();
    k.open();
    let root = k.home.path();
    fs::create_dir_all(root.join("elsewhere/keep")).unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join("deleting")).unwrap();
    let home = k.instance();
    let closed = k.call(&["close"]);
    assert!(
        closed["warnings"]
            .to_string()
            .contains("isn't a real folder"),
        "{closed}"
    );
    assert!(home.join("project.json").exists());
    assert!(root.join("elsewhere/keep").exists());
    fs::remove_file(root.join("deleting")).unwrap();
}

#[test]
fn close_of_a_stopped_kitchen_holds_both_supervisor_locks_from_its_on_close_hook() {
    let k = Kitchen::new();
    k.open();
    let home = k.instance();
    let id = home.file_name().unwrap().to_string_lossy().into_owned();
    kill_supervisor(&k);
    // The hook reports whether an open or a supervisor of any build could start meanwhile.
    let seen = k.home.path().join("seen");
    fs::create_dir(k.cwd.join(".kitchen")).unwrap();
    fs::write(
        k.cwd.join(".kitchen/on-close.sh"),
        format!(
            "python3 -c 'import fcntl, sys\nseen = []\nfor path in sys.argv[2:]:\n    f = open(path, \"a\")\n    try:\n        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)\n        seen.append(\"free\")\n    except OSError:\n        seen.append(\"held\")\nopen(sys.argv[1], \"w\").write(\" \".join(seen))' {} {} {}\n",
            seen.display(),
            k.home.path().join("locks").join(format!("{id}.lock")).display(),
            home.join("supervisor.lock").display(),
        ),
    )
    .unwrap();
    let closed = k.call(&["close"]);
    assert_eq!(closed["stopped"], true, "{closed}");
    assert_eq!(fs::read_to_string(&seen).unwrap(), "held held");
    assert!(!home.exists());
}

#[test]
fn close_interrupted_at_any_point_leaves_a_kitchen_a_retry_closes() {
    for delay in [0, 10, 20, 30, 40, 50, 200] {
        let k = Kitchen::new();
        k.open();
        k.call(&["hire", "worker"]);
        k.wait(|s| agent(s, "worker")["ready"] == true);
        let home = k.instance();
        let id = home.file_name().unwrap().to_string_lossy().into_owned();
        kill_supervisor(&k);
        let mut closing = k
            .command()
            .arg("close")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(delay));
        unsafe { libc::kill(closing.id() as i32, libc::SIGINT) };
        closing.wait().unwrap();
        if home.exists() {
            assert!(home.join("project.json").exists(), "{delay}ms");
            let retried = k.call(&["close", "--kitchen-id", &id]);
            assert_eq!(retried["stopped"], true, "{delay}ms: {retried}");
        }
        assert!(!home.exists(), "{delay}ms");
    }
}

/// Holds kitchen `id`'s lifecycle lock, as a close deleting it does, until the result is dropped.
fn hold_kitchen_lock(k: &Kitchen, id: &str) -> fs::File {
    use std::os::unix::io::AsRawFd;
    let locks = k.home.path().join("locks");
    fs::create_dir_all(&locks).unwrap();
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(locks.join(format!("{id}.lock")))
        .unwrap();
    // A close that its running supervisor answered returns before that supervisor exits and
    // releases the lock, so wait for it as an open would.
    let deadline = Instant::now() + Duration::from_secs(10);
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        assert!(Instant::now() < deadline, "kitchen lock still held");
        thread::sleep(Duration::from_millis(20));
    }
    file
}

#[test]
fn close_holds_the_kitchen_lock_from_shutdown_until_the_kitchen_is_deleted() {
    use std::os::unix::io::AsRawFd;
    let k = Kitchen::new();
    k.open();
    let home = k.instance();
    let id = home.file_name().unwrap().to_string_lossy().into_owned();
    let lock = fs::File::open(k.home.path().join("locks").join(format!("{id}.lock"))).unwrap();
    let mut closing = k.command().arg("close").spawn().unwrap();
    // Whenever the lock is free while the kitchen still exists, an open could take the kitchen
    // and a reopened session's saved state could be deleted with it.
    let mut free_while_saved = 0;
    while closing.try_wait().unwrap().is_none() {
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            if home.join("project.json").exists() {
                free_while_saved += 1;
            }
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
        }
    }
    assert!(closing.wait().unwrap().success());
    assert!(!home.exists());
    assert_eq!(free_while_saved, 0);
}

#[test]
fn open_waits_for_a_close_holding_the_kitchen_lock_and_writes_nothing_meanwhile() {
    let k = Kitchen::new();
    k.open();
    let home = k.instance();
    let id = home.file_name().unwrap().to_string_lossy().into_owned();
    k.call(&["close"]);
    assert!(!home.exists());
    let lock = hold_kitchen_lock(&k, &id);
    let mut opening = k
        .command()
        .args(["open", "--detach"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(1000));
    assert!(opening.try_wait().unwrap().is_none());
    assert!(
        !home.exists(),
        "open wrote into a kitchen close was deleting"
    );
    drop(lock);
    let out = opening.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    k.wait(|s| agent(s, "sous")["ready"] == true);
    // A running kitchen's supervisor holds the lock, and opening it again doesn't wait for it.
    let start = Instant::now();
    let again = k.command().args(["open", "--detach"]).output().unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(String::from_utf8_lossy(&again.stderr).contains("attach sous"));
}

#[test]
fn a_supervisor_refused_by_the_kitchen_lock_writes_nothing_in_the_kitchen() {
    let k = Kitchen::new();
    k.open();
    let home = close_keeping_record(&k);
    let id = home.file_name().unwrap().to_string_lossy().into_owned();
    let lock = hold_kitchen_lock(&k, &id);
    let out = k
        .command()
        .arg("supervisor")
        .env("KITCHEN_INSTANCE", &home)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("is busy"));
    let entries: Vec<_> = fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(entries, ["project.json"]);
    drop(lock);
}

/// Runs the CLI as agent `name` of the kitchen, the way a launched agent's environment says.
fn as_agent(k: &Kitchen, name: &str, args: &[&str]) -> Output {
    k.command()
        .env("KITCHEN_AGENT", name)
        .env("KITCHEN_INSTANCE", k.instance())
        .args(args)
        .output()
        .unwrap()
}

/// The JSON a successful command printed, or the error line a refused one wrote.
fn answer(out: &Output) -> Result<Value, String> {
    if out.status.success() {
        Ok(serde_json::from_slice(&out.stdout).unwrap())
    } else {
        assert!(out.stdout.is_empty(), "a refusal prints nothing on stdout");
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn board_kitchen() -> Kitchen {
    let k = Kitchen::new();
    fs::write(k.home.path().join("config.toml"), "board = true\n").unwrap();
    k.open();
    k
}

fn thread_kinds(k: &Kitchen, ask: &str) -> Vec<String> {
    k.call(&["ask", "thread", ask])["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_ticket_title_leads_its_text_and_names_its_board_row() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Short ticket titles"]).unwrap();
    sous(&["hire", "worker"]).unwrap();
    let args = [
        "ticket",
        "worker",
        "Write the test\nthen report DONE.",
        "--title",
        "Add ticket --title",
        "--ask",
        "A1",
        "--request-id",
        "t1",
    ];
    let ticket = sous(&args).unwrap();
    let id = ticket["ticket"].as_str().unwrap().to_owned();
    assert_eq!(
        sous(&args).unwrap()["ticket"],
        id.as_str(),
        "a retry is the same ticket"
    );
    let status = k.call(&["status", "--full"]);
    let text = status["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id.as_str())
        .unwrap()["text"]
        .clone();
    assert_eq!(
        text,
        "Add ticket --title\n\nWrite the test\nthen report DONE."
    );
    let digest = k.command().args(["board", "--digest"]).output().unwrap();
    let digest = String::from_utf8_lossy(&digest.stdout);
    assert!(
        digest.contains(&format!("[A1] {} Add ticket --title\n", &id[..8])),
        "{digest}"
    );
    assert!(!digest.contains("Write the test"), "{digest}");

    let long = "x".repeat(61);
    for (title, said) in [
        ("two\nlines", "a ticket title is one line"),
        (
            long.as_str(),
            "the ticket title is 61 characters; keep it to 60 or fewer",
        ),
        ("  ", "--title is empty"),
    ] {
        let refused =
            sous(&["ticket", "worker", "body", "--title", title, "--ask", "A1"]).unwrap_err();
        assert!(refused.contains(said), "{refused}");
    }
}

#[test]
fn board_links_tickets_and_keeps_writes_to_the_sous() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    assert_eq!(
        sous(&["ask", "create", "Ship the login fix"]).unwrap()["ask"]["id"],
        "A1"
    );
    let child = sous(&["ask", "create", "Regression test", "--parent", "a1"]).unwrap();
    assert_eq!(
        (
            &child["ask"]["id"],
            &child["ask"]["parent"],
            &child["ask"]["depth"]
        ),
        (&json!("A2"), &json!("A1"), &json!(1))
    );

    // The same request ID returns the first answer; a different request under it is refused.
    let first = sous(&["ask", "create", "Docs", "--request-id", "k1"]).unwrap();
    assert_eq!(
        sous(&["ask", "create", "Docs", "--request-id", "k1"]).unwrap(),
        first
    );
    let reused = sous(&["ask", "create", "Other", "--request-id", "k1"]).unwrap_err();
    assert!(
        reused.starts_with("ERR_KITCHEN Refused: request ID k1"),
        "{reused}"
    );
    assert_eq!(
        k.call(&["ask", "list"])["asks"].as_array().unwrap().len(),
        3
    );

    // Cooks and the head chef's shell read the board but can't keep its asks.
    let cook = answer(&as_agent(&k, "worker", &["ask", "create", "Mine"])).unwrap_err();
    assert!(
        cook.starts_with("ERR_KITCHEN Refused: worker is not this kitchen's sous"),
        "{cook}"
    );
    let shell = answer(
        &k.command()
            .args(["ask", "create", "Mine"])
            .output()
            .unwrap(),
    );
    assert!(shell.unwrap_err().contains("the sous keeps the asks"));
    assert_eq!(
        k.call(&["ask", "thread", "A1"])["ask"]["title"],
        "Ship the login fix"
    );

    // An unlinked ticket is refused before it is queued, and the refusal names the way on.
    sous(&["hire", "worker"]).unwrap();
    let unlinked = sous(&["ticket", "worker", "Write the test"]).unwrap_err();
    assert!(
        unlinked.contains("every ticket names the ask it serves")
            && unlinked.contains("A1 Ship the login fix; A2 Regression test")
            && unlinked.contains("kitchen ask create"),
        "{unlinked}"
    );
    let ticket = sous(&["ticket", "worker", "Write the test", "--ask", "A1"]).unwrap();
    assert_eq!(ticket["ask"], "A1");
    let id = ticket["ticket"].as_str().unwrap().to_owned();
    k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == id.as_str() && t["status"] == "completed")
    });
    assert_eq!(
        thread_kinds(&k, "A1"),
        [
            "ask_created",
            "ticket_queued",
            "ticket_started",
            "ticket_finished",
            "report_arrived"
        ]
    );
    sous(&["ask", "relink", &id, "--ask", "A2"]).unwrap();
    assert_eq!(thread_kinds(&k, "A1").last().unwrap(), "ticket_relinked");
    assert_eq!(
        k.call(&["ask", "list"])["asks"][1]["tickets"],
        json!([id.as_str()])
    );
}

#[test]
fn head_chef_messages_and_board_answers_reach_the_sous_tagged_with_their_ask() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Ship"]).unwrap();
    let filed = sous(&[
        "question",
        "file",
        "A1",
        "Ship today?",
        "--option",
        "Yes",
        "users wait",
        "--option",
        "No",
        "needs review",
        "--recommend",
        "2",
    ])
    .unwrap();
    assert_eq!(filed["question"]["id"], "Q1");
    let listed = k.call(&["ask", "list"])["asks"][0].clone();
    assert_eq!(
        (&listed["waiting"], &listed["open_questions"]),
        (&json!(true), &json!(["Q1"]))
    );

    let message = k.call(&["ask", "message", "A1", "Keep the old flag"]);
    let answered = k.call(&["question", "answer", "Q1", "--choice", "1"]);
    assert_eq!(answered["question"]["answer"]["via"], "board");
    let tickets = [&message["ticket"], &answered["ticket"]].map(|t| t.as_str().unwrap().to_owned());
    let state = k.wait(|s| {
        tickets.iter().all(|id| {
            s["tickets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == id.as_str() && t["status"] == "completed")
        })
    });
    let received = fs::read_to_string(
        k.instance()
            .join("agents")
            .join(agent(&state, "sous")["execution"].as_str().unwrap())
            .join("received.jsonl"),
    )
    .unwrap();
    let frames: Vec<String> = received
        .lines()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["message"]["content"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .filter(|c| c.contains("[A1]"))
        .collect();
    assert_eq!(frames.len(), 2, "{received}");
    assert!(frames[0].starts_with("<cross-session-message from-name=\"head-chef\""));
    assert!(
        frames[0].contains("kitchen ask message A1") && frames[0].contains("Keep the old flag")
    );
    assert!(frames[1].contains("Answer to question Q1 (Ship today?): option 1, Yes"));

    let thread = k.call(&["ask", "thread", "A1"]);
    let delivered: Vec<_> = thread["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["delivery"].as_str())
        .collect();
    assert_eq!(delivered, ["delivered", "delivered"]);
    assert_eq!(thread["ask"]["owed"], true);
    assert_eq!(thread["ask"]["open_questions"], json!([]));
    sous(&["ask", "message", "A1", "Will keep it"]).unwrap();
    assert_eq!(k.call(&["ask", "list"])["asks"][0]["owed"], false);
}

/// The keys main saves for a ticket and a report.
const RELEASE_TICKET_KEYS: [&str; 7] = [
    "cook",
    "id",
    "origin",
    "queued_at",
    "reply_to",
    "status",
    "text",
];
const RELEASE_REPORT_KEYS: [&str; 11] = [
    "acknowledged",
    "context",
    "cook",
    "execution",
    "id",
    "outcome",
    "prompt",
    "received_at",
    "sent_to",
    "text",
    "ticket",
];

#[test]
fn a_board_off_kitchen_saves_and_answers_in_mains_format() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    let id = k.call(&["ticket", "worker", "work"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    let saved: Value =
        serde_json::from_slice(&fs::read(k.instance().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["version"], 3);
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&saved["tickets"][0]), RELEASE_TICKET_KEYS);
    assert!(saved["tickets"][0]["queued_at"].is_u64());
    for report in saved["reports"].as_array().unwrap() {
        assert_eq!(keys(report), RELEASE_REPORT_KEYS);
        assert!(report["received_at"].is_u64());
    }
    assert_eq!(
        keys(&saved),
        ["agents", "reports", "suspended", "tickets", "version"]
    );
    for agent in saved["agents"].as_object().unwrap().values() {
        assert!(
            agent.get("board").is_none() && agent.get("rex").is_none(),
            "{agent}"
        );
    }
    let answer = answer(&k.command().args(["status"]).output().unwrap()).unwrap();
    assert_eq!(answer["version"], 3);
}

/// Rollback and an older CLI: the previous release, built with the test host, resumes a
/// board-off kitchen this build saved, and talks to this build's supervisor before that.
#[test]
#[ignore = "needs KITCHEN_OLD_RELEASE: a v0.1.0-8 kitchen built with --features test-host"]
fn the_previous_release_resumes_a_board_off_kitchen_and_talks_to_its_supervisor() {
    let old = PathBuf::from(std::env::var_os("KITCHEN_OLD_RELEASE").unwrap());
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    let old_call = |args: &[&str]| {
        let out = k.command_with(&old).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let id = old_call(&["ticket", "worker", "from the old CLI"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    let status = old_call(&["status", "--full"]);
    assert!(
        status["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == id)
    );
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    old_call(&["open", "--detach", "--resume"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    let resumed = loop {
        let status = old_call(&["status", "--full"]);
        if agent(&status, "worker")["ready"] == true {
            break status;
        }
        assert!(Instant::now() < deadline, "timed out: {status}");
        thread::sleep(Duration::from_millis(30));
    };
    let ticket = resumed["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .cloned()
        .unwrap();
    assert_eq!(ticket["status"], "completed");
    assert!(
        resumed["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    );
    old_call(&["close"]);
}

/// A release that doesn't know the board refuses a board kitchen's state rather than load it and
/// drop the board on its next save, as release 8 did with the board's earlier version 3. Run it
/// with any release before the board as `KITCHEN_OLD_RELEASE`.
#[test]
#[ignore = "needs KITCHEN_OLD_RELEASE: a release before the board, built with --features test-host"]
fn a_release_without_the_board_refuses_a_board_kitchen_and_leaves_its_state_alone() {
    let old = PathBuf::from(std::env::var_os("KITCHEN_OLD_RELEASE").unwrap());
    let k = board_kitchen();
    answer(&as_agent(&k, "sous", &["ask", "create", "Keep this ask"])).unwrap();
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    let path = k.instance().join("state.json");
    let saved = fs::read_to_string(&path).unwrap();
    // Its settings are the board's, which a release refuses on their own; without them it is
    // the state file that has to stop it.
    fs::remove_file(k.home.path().join("config.toml")).unwrap();
    let out = k
        .command_with(&old)
        .args(["open", "--detach", "--resume"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let log = fs::read_to_string(k.instance().join("supervisor.log")).unwrap();
    assert!(log.contains("uses kitchen format version 4"), "{log}");
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    fs::write(k.home.path().join("config.toml"), "board = true\n").unwrap();
    k.call(&["open", "--detach", "--resume"]);
    k.wait(|s| agent(s, "sous")["ready"] == true);
    let asks = answer(&as_agent(&k, "sous", &["ask", "list"])).unwrap()["asks"].clone();
    assert_eq!(asks[0]["title"], "Keep this ask", "{asks}");
}

/// The README's rollback steps: the previous release refuses any board line, even
/// `board = false`, and resumes a board-off kitchen once the line is gone.
#[test]
#[ignore = "needs KITCHEN_OLD_RELEASE: a v0.1.0-8 kitchen built with --features test-host"]
fn going_back_to_the_previous_release_needs_the_board_line_removed() {
    let old = PathBuf::from(std::env::var_os("KITCHEN_OLD_RELEASE").unwrap());
    let k = Kitchen::new();
    let global = k.home.path().join("config.toml");
    fs::write(&global, "board = false\n").unwrap();
    k.open();
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    let resume = || {
        k.command_with(&old)
            .args(["open", "--detach", "--resume"])
            .output()
            .unwrap()
    };
    let refused = resume();
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(error.contains("board"), "{error}");
    fs::remove_file(&global).unwrap();
    let resumed = resume();
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    k.command_with(&old).arg("close").output().unwrap();
}

#[test]
fn a_board_kitchen_refuses_a_client_too_old_to_read_its_answer_before_queueing() {
    use std::{io::Read, os::unix::net::UnixStream};
    let k = board_kitchen();
    let send = || {
        let mut stream =
            UnixStream::connect(runtime::socket_path(&k.instance(), "control.sock").unwrap())
                .unwrap();
        writeln!(
            stream,
            "{}",
            json!({"version": 2, "op": "ticket", "name": "sous", "text": "work", "origin": "/elsewhere/kitchens/peer"})
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        serde_json::from_str::<Value>(&answer).unwrap()
    };
    // A client that resends after an answer it couldn't read must not queue the work twice.
    for _ in 0..2 {
        let refused = send();
        assert_eq!(refused["version"], 2, "{refused}");
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .starts_with("UNSUPPORTED: this kitchen keeps a board"),
            "{refused}"
        );
    }
    assert_eq!(k.call(&["status", "--full"])["tickets"], json!([]));
    assert_eq!(k.call(&["ask", "list"])["asks"], json!([]));
}

/// The previous release speaks the same request format, so a board kitchen serves its peer
/// tickets as any others: each send queues exactly one ticket, on an ask of its own.
#[test]
#[ignore = "needs KITCHEN_OLD_RELEASE: a v0.1.0-8 kitchen built with --features test-host"]
fn the_previous_release_is_served_by_a_board_kitchen_one_ticket_per_send() {
    let old = PathBuf::from(std::env::var_os("KITCHEN_OLD_RELEASE").unwrap());
    let k = Kitchen::new();
    k.open();
    let other = k.home.path().join("peer");
    fs::create_dir_all(other.join(".kitchen")).unwrap();
    fs::write(other.join(".kitchen/config.toml"), "board = true\n").unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let mut sent = Vec::new();
    for n in 1..=2 {
        let out = k
            .command_with(&old)
            .args(["ticket", "sous", "Review it", "--kitchen", "peer"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        sent.push(answer["ticket"].as_str().unwrap().to_owned());
        let theirs = k.call(&["status", "--full", "--kitchen", "peer"])["tickets"].clone();
        let ids: Vec<_> = theirs
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids, sent, "after send {n}");
    }
    let asks = k.call(&["ask", "list", "--kitchen", "peer"])["asks"].clone();
    assert_eq!(asks.as_array().unwrap().len(), 2, "{asks}");
}

#[test]
fn with_the_board_off_board_commands_say_how_to_turn_it_on() {
    let k = Kitchen::new();
    k.open();
    let off = answer(&as_agent(&k, "sous", &["ask", "list"])).unwrap_err();
    assert!(
        off.starts_with(
            "ERR_KITCHEN Refused: the board is off in this kitchen. To turn it on, put board = true in kitchens/"
        ),
        "{off}"
    );
    k.call(&["hire", "worker"]);
    let linked = answer(&as_agent(
        &k,
        "sous",
        &["ticket", "worker", "x", "--ask", "A1"],
    ));
    assert!(linked.unwrap_err().contains("the board is off"));
    let titled = answer(&as_agent(
        &k,
        "sous",
        &["ticket", "worker", "x", "--new-ask", "Some work"],
    ))
    .unwrap_err();
    assert!(titled.contains("--new-ask"), "{titled}");
    let keyed = answer(&as_agent(
        &k,
        "sous",
        &["ticket", "worker", "x", "--request-id", "k1"],
    ))
    .unwrap_err();
    assert!(keyed.contains("--request-id needs the board"), "{keyed}");
    for op in [
        json!({"op": "jump", "name": "worker", "viewer": "v"}),
        json!({"op": "sweep-views"}),
        json!({"op": "end-view", "viewer": "v"}),
    ] {
        let refused = raw_request(&k.instance(), op.clone());
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("the board is off"),
            "{op}: {refused}"
        );
    }
    assert_eq!(k.call(&["status", "--full"])["tickets"], json!([]));
    let plain = answer(&as_agent(&k, "sous", &["ticket", "worker", "x"])).unwrap();
    assert_eq!(
        plain.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["status", "ticket", "version"]
    );
}

/// A kitchen with the board on beside a peer kitchen `peer` with it off, and a way to run a
/// command as either kitchen's sous.
fn board_beside_board_off_peer() -> (Kitchen, PathBuf, PathBuf) {
    let k = Kitchen::new();
    k.open();
    let main = k.instance();
    fs::write(main.join("config.toml"), "board = true\n").unwrap();
    k.call(&["suspend"]);
    k.wait_for_supervisor_exit();
    k.call(&["open", "--detach", "--resume"]);
    k.wait(|s| agent(s, "sous")["ready"] == true);
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| *p != main)
        .unwrap();
    (k, main, peer)
}

fn sous_in(k: &Kitchen, home: &Path, args: &[&str]) -> Result<Value, String> {
    answer(
        &k.command()
            .env("KITCHEN_AGENT", "sous")
            .env("KITCHEN_INSTANCE", home)
            .args(args)
            .output()
            .unwrap(),
    )
}

#[test]
fn request_ids_a_board_keeps_for_peer_sends_never_meet_the_callers_own() {
    let (k, main, _) = board_beside_board_off_peer();
    for key in ["peer-sent:k1", "peer-ticket:k2"] {
        sous_in(&k, &main, &["ask", "create", key, "--request-id", key]).unwrap();
    }
    for key in ["k1", "k2"] {
        let sent = sous_in(
            &k,
            &main,
            &[
                "ticket",
                "sous",
                "Review",
                "--kitchen",
                "peer",
                "--ask",
                "A1",
                "--request-id",
                key,
            ],
        );
        assert_eq!(sent.unwrap()["status"], "queued", "{key}");
    }
}

#[test]
fn a_keyed_send_to_a_board_off_kitchen_is_never_queued_twice() {
    let (k, main, peer) = board_beside_board_off_peer();
    sous_in(&k, &main, &["ask", "create", "Get the notes reviewed"]).unwrap();
    let send = || {
        sous_in(
            &k,
            &main,
            &[
                "ticket",
                "sous",
                "Review",
                "--kitchen",
                "peer",
                "--ask",
                "A1",
                "--request-id",
                "k1",
            ],
        )
    };
    let sent = send().unwrap();
    let id = sent["ticket"].as_str().unwrap().to_owned();
    // The receiver keeps no request IDs with its board off, so a resend would queue again; the
    // sender's board, which recorded the key, refuses it instead.
    let again = send().unwrap_err();
    assert!(
        again.contains(&format!("already sent ticket {id}")),
        "{again}"
    );
    let theirs = k.call(&["status", "--full", "--kitchen", "peer"])["tickets"].clone();
    assert_eq!(theirs.as_array().unwrap().len(), 1, "{theirs}");
    let saved: Value = serde_json::from_slice(&fs::read(peer.join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["version"], 3);
    assert!(saved.get("receipts").is_none(), "{saved}");
}

#[test]
fn a_peer_send_follows_the_running_supervisors_board_not_the_settings_on_disk() {
    let (k, main, _) = board_beside_board_off_peer();
    sous_in(&k, &main, &["ask", "create", "Get the notes reviewed"]).unwrap();
    // Turned off on disk, the board stays on until the kitchen restarts.
    fs::remove_file(main.join("config.toml")).unwrap();
    let sent = sous_in(
        &k,
        &main,
        &[
            "ticket",
            "sous",
            "Review",
            "--kitchen",
            "peer",
            "--ask",
            "A1",
        ],
    )
    .unwrap();
    let thread = sous_in(&k, &main, &["ask", "thread", "A1"]).unwrap()["entries"].clone();
    assert!(
        thread
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "peer_ticket_sent" && e["ticket"] == sent["ticket"]),
        "{thread}"
    );
    let unlinked = sous_in(
        &k,
        &main,
        &["ticket", "sous", "Review", "--kitchen", "peer"],
    );
    assert!(
        unlinked
            .unwrap_err()
            .contains("names the ask it serves here"),
        "an unlinked send is refused as the running board refuses it"
    );
}

#[test]
fn new_ask_to_a_kitchen_whose_board_is_off_is_refused_and_queues_nothing() {
    let k = Kitchen::new();
    k.open();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let refused = answer(
        &k.command()
            .args([
                "ticket",
                "sous",
                "Review",
                "--kitchen",
                "peer",
                "--new-ask",
                "Review",
            ])
            .output()
            .unwrap(),
    )
    .unwrap_err();
    assert!(
        refused.contains("--new-ask") && refused.contains("board is off"),
        "{refused}"
    );
    let theirs = k.call(&["status", "--full", "--kitchen", "peer"])["tickets"].clone();
    assert_eq!(theirs, json!([]));
}

#[test]
fn peer_tickets_link_an_ask_on_each_board_and_the_reply_finds_the_senders() {
    let k = board_kitchen();
    let main = k.instance();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| *p != main)
        .unwrap();
    let sous_of = |home: &Path, args: &[&str]| {
        answer(
            &k.command()
                .env("KITCHEN_AGENT", "sous")
                .env("KITCHEN_INSTANCE", home)
                .args(args)
                .output()
                .unwrap(),
        )
    };
    sous_of(&main, &["ask", "create", "Get the notes reviewed"]).unwrap();
    let unlinked = sous_of(
        &main,
        &["ticket", "sous", "Review the notes", "--kitchen", "peer"],
    );
    assert!(
        unlinked
            .unwrap_err()
            .contains("names the ask it serves here")
    );

    let sent = sous_of(
        &main,
        &[
            "ticket",
            "sous",
            "Please review the notes",
            "--kitchen",
            "peer",
            "--ask",
            "A1",
            "--new-ask",
            "Review plain folder's notes",
        ],
    )
    .unwrap();
    let id = sent["ticket"].as_str().unwrap().to_owned();
    assert_eq!(sent["ask"], "A1", "the receiver's own new ask");
    let theirs = k.call(&["ask", "list", "--kitchen", "peer"])["asks"][0].clone();
    assert_eq!(theirs["title"], "Review plain folder's notes");
    assert_eq!(theirs["source"], json!({"kitchen": "plain folder"}));
    assert_eq!(theirs["tickets"], json!([id.as_str()]));
    assert_eq!(
        k.call(&["ask", "thread", "A1"])["entries"][1]["kind"],
        "peer_ticket_sent"
    );

    let reply = sous_of(
        &peer,
        &[
            "ticket",
            "sous",
            "Reviewed",
            "--kitchen",
            "plain folder",
            "--reply-to",
            &id,
        ],
    )
    .unwrap();
    assert_eq!(reply["ask"], "A1");
    let mine = k.call(&["ask", "list"])["asks"][0].clone();
    assert_eq!(mine["tickets"], json!([reply["ticket"].clone()]));
}

/// Opens a live board subscription on kitchen `home` and returns its reader.
fn subscribe(home: &Path) -> std::io::BufReader<std::os::unix::net::UnixStream> {
    let mut stream = std::os::unix::net::UnixStream::connect(
        runtime::socket_path(home, "control.sock").unwrap(),
    )
    .unwrap();
    writeln!(stream, "{}", json!({"op": "subscribe"})).unwrap();
    std::io::BufReader::new(stream)
}

fn next_snapshot(reader: &mut std::io::BufReader<std::os::unix::net::UnixStream>) -> Value {
    use std::io::BufRead;
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn a_board_write_reaches_a_subscriber_well_under_100ms() {
    let k = board_kitchen();
    let mut reader = subscribe(&k.instance());
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let first = next_snapshot(&mut reader);
    assert_eq!(first["asks"], json!([]));
    assert!(first["agents"][0]["name"] == "sous" && first["revision"].is_u64());

    let mut slowest = Duration::ZERO;
    for n in 1..=5 {
        let title = format!("Ask number {n}");
        let start = Instant::now();
        let out = as_agent(&k, "sous", &["ask", "create", &title]);
        assert!(out.status.success());
        // Snapshots between may come from other saves; wait for the one with this ask.
        loop {
            let snapshot = next_snapshot(&mut reader);
            if snapshot["asks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["title"] == title.as_str())
            {
                assert!(snapshot["revision"].as_u64() > first["revision"].as_u64());
                break;
            }
        }
        slowest = slowest.max(start.elapsed());
    }
    // The time includes starting the CLI process for the write.
    eprintln!("slowest write to snapshot: {slowest:?}");
    assert!(slowest < Duration::from_millis(100), "{slowest:?}");
}

#[test]
fn silent_half_sent_and_non_reading_clients_never_delay_status() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    let k = board_kitchen();
    let socket = runtime::socket_path(&k.instance(), "control.sock").unwrap();
    let _idle = UnixStream::connect(&socket).unwrap();
    let mut half = UnixStream::connect(&socket).unwrap();
    // Set before sending: macOS refuses socket options once the peer has closed.
    half.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    half.write_all(br#"{"op":"sta"#).unwrap();
    // A subscriber that never reads: its writes back up until one misses the deadline.
    let mut stuck = subscribe(&k.instance()).into_inner();
    // Set now: macOS refuses socket options once the peer has closed.
    stuck
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let long = "x".repeat(4000);
    let timed = |what: &str| {
        let start = Instant::now();
        let status = k.call(&["status"]);
        assert_eq!(status["agents"][0]["name"], "sous");
        let took = start.elapsed();
        assert!(
            took < Duration::from_millis(500),
            "{what}: status took {took:?}"
        );
        took
    };
    timed("with an idle and a half-sent connection");
    for n in 0..12 {
        let out = as_agent(&k, "sous", &["ask", "create", &format!("{n} {long}")]);
        assert!(out.status.success());
        timed("while a subscriber stops reading");
    }
    // Past the write deadline the stuck subscriber is dropped: after what was buffered, EOF.
    thread::sleep(Duration::from_millis(1500));
    as_agent(&k, "sous", &["ask", "create", "after the deadline"]);
    timed("after the stuck subscriber is dropped");
    let mut buffered = Vec::new();
    stuck.read_to_end(&mut buffered).unwrap();
    assert!(
        !String::from_utf8_lossy(&buffered).contains("after the deadline"),
        "a dropped subscriber gets nothing newer"
    );

    // The half-sent request still gets an answer: its own thread's read deadline.
    let mut answer = String::new();
    half.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("error"), "{answer}");
}

#[test]
fn subscribing_with_the_board_off_says_how_to_turn_it_on() {
    let k = Kitchen::new();
    k.open();
    let answer = next_snapshot(&mut subscribe(&k.instance()));
    assert!(
        answer["error"]
            .as_str()
            .unwrap()
            .starts_with("Refused: the board is off in this kitchen"),
        "{answer}"
    );
}

#[test]
fn a_cook_named_relink_takes_tickets_like_any_other() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "relink"]);
    let ticket = k.call(&["ticket", "relink", "Write the test result"]);
    assert_eq!(ticket["status"], "queued");
    k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["cook"] == "relink" && t["status"] == "completed")
    });
}

#[test]
fn peer_retries_keep_their_link_and_replies_must_answer_a_ticket_this_kitchen_sent() {
    let k = board_kitchen();
    let main = k.instance();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| *p != main)
        .unwrap();
    let sous_of = |home: &Path, args: &[&str]| {
        answer(
            &k.command()
                .env("KITCHEN_AGENT", "sous")
                .env("KITCHEN_INSTANCE", home)
                .args(args)
                .output()
                .unwrap(),
        )
    };
    sous_of(&main, &["ask", "create", "One"]).unwrap();
    sous_of(&main, &["ask", "create", "Two"]).unwrap();
    let send = |ask: &str| {
        sous_of(
            &main,
            &[
                "ticket",
                "sous",
                "Review it",
                "--kitchen",
                "peer",
                "--ask",
                ask,
                "--request-id",
                "send-1",
            ],
        )
    };
    let first = send("A1").unwrap();
    assert_eq!(send("A1").unwrap()["ticket"], first["ticket"]);
    let moved = send("A2").unwrap_err();
    assert!(
        moved.contains("request ID send-1 was already used"),
        "{moved}"
    );
    let tickets = |home: &Path| {
        let id = home.file_name().unwrap().to_str().unwrap();
        k.call(&["status", "--full", "--kitchen-id", id])["tickets"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(tickets(&peer), 1);
    assert_eq!(k.call(&["ask", "list"])["asks"][1]["tickets"], json!([]));

    // A reply to a ticket this kitchen never sent is refused before anything is queued.
    let before = tickets(&main);
    let stray = sous_of(
        &peer,
        &[
            "ticket",
            "sous",
            "Done",
            "--kitchen",
            "plain folder",
            "--reply-to",
            "deadbeef",
        ],
    )
    .unwrap_err();
    assert!(
        stray.contains("no record of sending ticket deadbeef")
            && stray.contains("send it without --reply-to: kitchen ticket sous --kitchen-id"),
        "{stray}"
    );
    assert_eq!(tickets(&main), before);

    // With its supervisor stopped, a kitchen whose settings keep a board can't send unchecked.
    k.call(&["suspend"]);
    let unchecked = answer(
        &k.command()
            .args(["ticket", "sous", "More", "--kitchen", "peer"])
            .output()
            .unwrap(),
    )
    .unwrap_err();
    assert!(
        unchecked.contains("supervisor isn't running, so it can't check this ticket's --ask")
            && unchecked.contains("open --resume --detach"),
        "{unchecked}"
    );
}

/// Board history at the size a long-running kitchen reaches: 200 asks, 100 questions, 500
/// tickets and 5000 thread entries.
fn heavy_board(state: &mut Value) {
    let at = 1_795_000_000u64;
    let asks: Vec<Value> = (1..=200u32)
        .map(|n| {
            let top = n <= 20;
            let mut ask = json!({
                "id": format!("A{n}"), "title": format!("Ask {n} with a realistic title"),
                "rank": if top { n } else { (n - 21) / 20 + 1 }, "source": "head_chef",
                "state": if n % 7 == 0 { "done" } else { "open" },
                "created_at": at, "updated_at": at,
            });
            if !top {
                ask["parent"] = json!(format!("A{}", (n - 21) % 20 + 1));
            }
            ask
        })
        .collect();
    let questions: Vec<Value> = (1..=100u32)
        .map(|n| json!({
            "id": format!("Q{n}"), "ask": format!("A{}", n * 2), "text": "Ship today or wait?",
            "options": [{"label": "Ship", "reason": "users wait"}, {"label": "Wait", "reason": "review"}],
            "recommend": 1, "state": "open", "created_at": at, "updated_at": at,
        }))
        .collect();
    let tickets: Vec<Value> = (0..500u32)
        .map(|n| {
            json!({
                "id": format!("{n:08x}"), "cook": "worker", "text": "Do the work and report DONE",
                "status": "completed", "origin": null, "reply_to": null,
                "ask": format!("A{}", n % 200 + 1), "head_chef": n % 2 == 0,
            })
        })
        .collect();
    let entries: Vec<Value> = (0..5000u32)
        .map(|n| {
            let ask = format!("A{}", n % 200 + 1);
            match n % 3 {
                0 => json!({"ask": ask, "at": at, "kind": "message", "from": "head_chef",
                    "text": "Please also check the docs", "ticket": format!("{:08x}", (n % 250) * 2)}),
                1 => json!({"ask": ask, "at": at, "kind": "message", "from": "sous",
                    "text": "On it; the cook is working"}),
                _ => json!({"ask": ask, "at": at, "kind": "ticket_finished",
                    "ticket": format!("{:08x}", n % 500), "cook": "worker", "outcome": "completed"}),
            }
        })
        .collect();
    state["board"] = json!({
        "asks": asks, "questions": questions, "entries": entries,
        "last_ask": 200, "last_question": 100,
    });
    state["tickets"] = json!(tickets);
}

#[test]
fn heavy_board_history_keeps_snapshots_and_status_fast() {
    let k = board_kitchen();
    k.call(&["suspend"]);
    let path = k.instance().join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    heavy_board(&mut state);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    k.call(&["open", "--resume", "--detach"]);
    k.wait(|s| agent(s, "sous")["ready"] == true);

    let mut reader = subscribe(&k.instance());
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let first = next_snapshot(&mut reader);
    assert_eq!(first["asks"].as_array().unwrap().len(), 200);
    assert_eq!(first["entries"].as_array().unwrap().len(), 5000);
    eprintln!("snapshot size: {} bytes", first.to_string().len());

    let mut writes = Vec::new();
    for n in 1..=10 {
        let title = format!("Heavy ask {n}");
        let start = Instant::now();
        assert!(
            as_agent(&k, "sous", &["ask", "create", &title])
                .status
                .success()
        );
        loop {
            let snapshot = next_snapshot(&mut reader);
            if snapshot["asks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["title"] == title.as_str())
            {
                break;
            }
        }
        writes.push(start.elapsed());
    }

    // `kitchen status` while another client keeps writing and the subscriber keeps reading.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let stop = stop.clone();
        let mut command = as_agent_command(&k, "sous");
        thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                command
                    .args(["ask", "message", "A1", "still busy"])
                    .output()
                    .unwrap();
                command = command_like(&command);
            }
        })
    };
    let reading = thread::spawn(move || {
        use std::io::BufRead;
        let mut line = String::new();
        while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
            line.clear();
        }
    });
    let mut statuses = Vec::new();
    for _ in 0..10 {
        let start = Instant::now();
        k.call(&["status"]);
        statuses.push(start.elapsed());
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();
    drop(reading);

    writes.sort();
    statuses.sort();
    eprintln!(
        "write -> snapshot: median {:?}, max {:?}; status while writing: median {:?}, max {:?}",
        writes[5], writes[9], statuses[5], statuses[9]
    );
    // Tests run a debug build, which serializes about eight times slower than a release (about
    // 80 ms here against 9 ms), and share the machine with the rest of the suite. The bound only
    // catches a regression of a different order, such as a rescan per entry; the printed times
    // are the measurement.
    assert!(writes[9] < Duration::from_secs(1), "{writes:?}");
    assert!(statuses[9] < Duration::from_secs(1), "{statuses:?}");
}

/// The CLI command `as_agent` runs, before its arguments.
fn as_agent_command(k: &Kitchen, name: &str) -> Command {
    let mut command = k.command();
    command
        .env("KITCHEN_AGENT", name)
        .env("KITCHEN_INSTANCE", k.instance());
    command
}

/// A fresh copy of `command`'s program, environment and folder, without its arguments.
fn command_like(command: &Command) -> Command {
    let mut fresh = Command::new(command.get_program());
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => fresh.env(key, value),
            None => fresh.env_remove(key),
        };
    }
    if let Some(dir) = command.get_current_dir() {
        fresh.current_dir(dir);
    }
    fresh
}

#[test]
fn connections_past_the_cap_are_turned_away_and_a_gone_subscriber_frees_its_slot() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    let k = board_kitchen();
    let socket = runtime::socket_path(&k.instance(), "control.sock").unwrap();
    let gone = subscribe(&k.instance());
    // Fill every other slot with connections that send nothing.
    let idle: Vec<_> = (0..63)
        .map(|_| UnixStream::connect(&socket).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(100));
    let mut turned_away = UnixStream::connect(&socket).unwrap();
    turned_away
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut answer = String::new();
    turned_away.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("too many connections"), "{answer}");

    // A subscriber that disconnects is noticed while idle, with no change to publish; its slot
    // is free before the silent connections' read deadline frees theirs.
    drop(gone);
    thread::sleep(Duration::from_millis(1300));
    let start = Instant::now();
    assert_eq!(k.call(&["status"])["agents"][0]["name"], "sous");
    assert!(start.elapsed() < Duration::from_millis(500));
    drop(idle);
}

#[test]
fn a_request_must_arrive_whole_within_the_deadline_and_end_in_a_newline() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    let k = Kitchen::new();
    k.open();
    let socket = runtime::socket_path(&k.instance(), "control.sock").unwrap();

    // Trickling bytes doesn't extend the deadline.
    let mut slow = UnixStream::connect(&socket).unwrap();
    slow.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let start = Instant::now();
    let trickle = {
        let mut slow = slow.try_clone().unwrap();
        thread::spawn(move || {
            for byte in br#"{"op":"status","full":false}"# {
                if slow.write_all(&[*byte]).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(150));
            }
        })
    };
    let mut answer = String::new();
    slow.read_to_string(&mut answer).unwrap();
    let took = start.elapsed();
    assert!(answer.contains("no complete request line"), "{answer}");
    assert!(took < Duration::from_millis(3000), "{took:?}");
    trickle.join().unwrap();

    // A complete JSON object without its newline is not a request.
    let mut unended = UnixStream::connect(&socket).unwrap();
    unended.write_all(br#"{"op":"status"}"#).unwrap();
    unended.shutdown(std::net::Shutdown::Write).unwrap();
    let mut answer = String::new();
    unended.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("ended without a newline"), "{answer}");
}

#[test]
fn snapshots_show_liveness_from_the_hosts_last_check() {
    let k = board_kitchen();
    k.call(&["hire", "worker"]);
    let state = k.wait(|s| agent(s, "worker")["ready"] == true);
    let mut reader = subscribe(&k.instance());
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let worker = |snapshot: &Value| {
        snapshot["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "worker")
            .unwrap()
            .clone()
    };
    let mut seen = worker(&next_snapshot(&mut reader));
    while seen["alive"] != true {
        seen = worker(&next_snapshot(&mut reader));
    }
    assert_eq!(seen["state"], "idle");
    kill_hosted_agents(&state, &["worker"]);
    while seen["alive"] != false {
        seen = worker(&next_snapshot(&mut reader));
    }
    assert_eq!(seen["state"], "exited");
}

#[test]
fn a_ticket_queued_elsewhere_whose_link_failed_says_dont_send_again() {
    let k = Kitchen::new();
    k.open();
    let main = k.instance();
    fs::write(main.join("config.toml"), "board = true\n").unwrap();
    // The sender's board passes the check, then fails to record the link. Replaced while it is
    // the only kitchen, so the stand-in is the sender's.
    let _stand_in = replace_supervisor(
        &k,
        r#"{"version":3,"board":true}"#,
        Some((
            "KITCHEN_TEST_SUPERVISOR_RECORD_REPLY",
            r#"{"version":3,"error":"could not save the board"}"#,
        )),
    );
    let other = k.home.path().join("peer");
    fs::create_dir_all(other.join(".kitchen")).unwrap();
    fs::write(other.join(".kitchen/config.toml"), "board = true\n").unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| *p != main)
        .unwrap();
    let sent = sous_in(
        &k,
        &main,
        &[
            "ticket",
            "sous",
            "Review it",
            "--kitchen",
            "peer",
            "--ask",
            "A1",
            "--request-id",
            "k1",
        ],
    )
    .unwrap();
    let id = sent["ticket"].as_str().unwrap();
    let warnings = sent["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{sent}");
    let warning = warnings[0].as_str().unwrap();
    assert_eq!(
        warning,
        format!(
            "Ticket {id} was queued in peer; only your board's link to it under A1 failed: could not save the board. Don't send it again."
        )
    );
    // The receiver turning its board off and restarting changes nothing: there was no resend.
    fs::write(other.join(".kitchen/config.toml"), "board = false\n").unwrap();
    sous_in(&k, &peer, &["suspend"]).ok();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach", "--resume"])
        .output()
        .unwrap();
    let theirs = k.call(&["status", "--full", "--kitchen", "peer"])["tickets"].clone();
    assert_eq!(theirs.as_array().unwrap().len(), 1, "{theirs}");
}

#[test]
fn a_peer_send_already_linked_to_another_ask_reports_that_link_and_no_retry() {
    let k = board_kitchen();
    let main = k.instance();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let sous = |args: &[&str]| answer(&as_agent_in(&k, &main, args));
    sous(&["ask", "create", "Get it reviewed"]).unwrap();
    sous(&["ask", "create", "Ship it"]).unwrap();
    let send = || {
        sous(&[
            "ticket",
            "sous",
            "Review it",
            "--kitchen",
            "peer",
            "--ask",
            "A1",
            "--request-id",
            "send-1",
        ])
    };
    let first = send().unwrap();
    // The link moved to A2 since, as a relink would leave it.
    k.call(&["suspend"]);
    let path = main.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["board"]["outgoing"][0]["ask"] = json!("A2");
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    k.call(&["open", "--resume", "--detach"]);
    k.wait(|s| agent(s, "sous")["ready"] == true);

    let again = send().unwrap();
    assert_eq!(again["ticket"], first["ticket"]);
    let warnings = again["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{again}");
    let warning = warnings[0].as_str().unwrap();
    assert!(
        warning.contains("already linked to ask A2 on your board")
            && !warning.contains("request-id")
            && !warning.contains("again"),
        "{warning}"
    );
}

#[test]
fn retrying_a_linked_peer_send_repairs_its_link_after_the_ask_closed() {
    let k = board_kitchen();
    let main = k.instance();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let sous = |args: &[&str]| answer(&as_agent_in(&k, &main, args));
    sous(&["ask", "create", "Get it reviewed"]).unwrap();
    let send = |ask: &str, key: &str| {
        sous(&[
            "ticket",
            "sous",
            "Review it",
            "--kitchen",
            "peer",
            "--ask",
            ask,
            "--request-id",
            key,
        ])
    };
    let first = send("A1", "send-1").unwrap();
    // The link went unrecorded, as when the recording request fails after the send.
    let path = main.join("state.json");
    let state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(state["board"]["outgoing"].as_array().unwrap().len(), 1);
    k.call(&["suspend"]);
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["board"]["outgoing"] = json!([]);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    k.call(&["open", "--resume", "--detach"]);
    k.wait(|s| agent(s, "sous")["ready"] == true);
    sous(&["ask", "update", "A1", "--done"]).unwrap();

    // The retry the warning prints still goes through and records the link.
    let retried = send("A1", "send-1").unwrap();
    assert_eq!(retried["ticket"], first["ticket"]);
    let thread = k.call(&["ask", "thread", "A1"])["entries"].clone();
    assert!(
        thread
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "peer_ticket_sent" && e["ticket"] == first["ticket"]),
        "{thread}"
    );
    // A new send to the closed ask, or the same key for a different send, is still refused.
    let new = send("A1", "send-2").unwrap_err();
    assert!(new.contains("ask A1 is done"), "{new}");
    sous(&["ask", "create", "Another"]).unwrap();
    let other_send = send("A2", "send-1").unwrap_err();
    assert!(
        other_send.contains("request ID send-1 was already used"),
        "{other_send}"
    );
}

/// Runs the CLI as the sous of kitchen `home`.
fn as_agent_in(k: &Kitchen, home: &Path, args: &[&str]) -> Output {
    k.command()
        .env("KITCHEN_AGENT", "sous")
        .env("KITCHEN_INSTANCE", home)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn a_request_line_may_be_exactly_the_size_limit_and_no_longer() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    const LIMIT: usize = 1 << 20;
    let k = Kitchen::new();
    k.open();
    let socket = runtime::socket_path(&k.instance(), "control.sock").unwrap();
    let ask = |size: usize| {
        // A wake request padded with spaces to `size` bytes, its newline included.
        let mut line = br#"{"op":"wake""#.to_vec();
        line.resize(size - 2, b' ');
        line.extend_from_slice(b"}\n");
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        // A short first write, read on its own, puts the supervisor's later reads out of step
        // with the limit, so the newline arrives in a read that crosses it.
        let sending = thread::spawn(move || {
            let _ = writer.write_all(&line[..100]);
            thread::sleep(Duration::from_millis(50));
            let _ = writer.write_all(&line[100..]);
        });
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        sending.join().unwrap();
        answer
    };
    let at_limit = ask(LIMIT);
    assert!(at_limit.contains(r#""ok":true"#), "{at_limit}");
    let past = ask(LIMIT + 1);
    assert!(past.contains("longer than 1048576 bytes"), "{past}");
}

#[test]
fn a_request_past_the_line_limit_is_refused_by_size_not_a_broken_pipe() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    // JSON escapes each quote, so this text fits in argv but not in a request line.
    let text = "\"".repeat(700_000);
    let refused = answer(&as_agent(&k, "sous", &["ticket", "worker", &text])).unwrap_err();
    assert!(
        refused.contains("request too large (limit 1 MiB)"),
        "{refused}"
    );
    assert_eq!(k.call(&["status", "--full"])["tickets"], json!([]));
}

#[test]
fn open_boards_are_capped_so_the_cli_always_gets_through() {
    let k = board_kitchen();
    let mut boards: Vec<_> = (0..16)
        .map(|_| {
            let mut reader = subscribe(&k.instance());
            reader
                .get_ref()
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            assert!(next_snapshot(&mut reader)["revision"].is_u64());
            reader
        })
        .collect();
    let refused = next_snapshot(&mut subscribe(&k.instance()));
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("already has 16 live boards open"),
        "{refused}"
    );
    // Every board stays live, and the CLI still answers at once.
    for _ in 0..5 {
        let start = Instant::now();
        assert_eq!(k.call(&["status"])["agents"][0]["name"], "sous");
        assert!(start.elapsed() < Duration::from_millis(500));
    }
    // A board that closes gives its place back without any change to the kitchen.
    drop(boards.pop());
    thread::sleep(Duration::from_millis(1500));
    let mut again = subscribe(&k.instance());
    assert!(next_snapshot(&mut again)["revision"].is_u64());
}

/// Digest `text` with its revision and every age masked.
fn steady_digest(text: &str) -> String {
    let age = |word: &str| {
        let core = word.trim_start_matches('(').trim_end_matches(')');
        let unit = core.strip_suffix(['m', 'h', 'd']).unwrap_or("");
        let is_age =
            core == "now" || (!unit.is_empty() && unit.chars().all(|c| c.is_ascii_digit()));
        if is_age {
            word.replace(core, "AGE")
        } else {
            word.to_owned()
        }
    };
    text.lines()
        .map(|line| match line.strip_prefix("Kitchen board, revision ") {
            Some(_) => "Kitchen board, revision N".to_owned(),
            None => line.split(' ').map(age).collect::<Vec<_>>().join(" "),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_steady_digest_masks_only_the_revision_and_ages() {
    assert_eq!(
        steady_digest(
            "Kitchen board, revision 18\n  eng completed 3m [A1] Ship 2 docs (now)\n  A1 now 10x"
        ),
        "Kitchen board, revision N\n  eng completed AGE [A1] Ship 2 docs (AGE)\n  A1 AGE 10x"
    );
}

#[test]
fn the_board_digest_and_json_show_the_same_board_and_a_pipe_gets_the_digest() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Ship the fix"]).unwrap();
    sous(&["ask", "create", "Write the test", "--parent", "A1"]).unwrap();
    sous(&[
        "question",
        "file",
        "A1",
        "Ship today, or wait for review?",
        "--option",
        "Today",
        "users are locked out",
        "--option",
        "Wait",
        "it touches sessions",
        "--recommend",
        "1",
    ])
    .unwrap();
    let sent = k.call(&[
        "ask",
        "message",
        "A2",
        "Make it \u{1b}[31mred\u{1b}[0m first",
    ]);
    let sent = sent["ticket"].as_str().unwrap().to_owned();
    // Once the sous has taken the message, the board stops changing.
    k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == sent.as_str() && t["status"] == "completed")
    });

    let digest = |args: &[&str]| {
        let out = k
            .command()
            .args(args)
            .env("COLUMNS", "60")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let text = digest(&["board", "--digest"]);
    // The kitchen may still settle between the two runs (the sous going idle), which moves the
    // revision and can tick an age; the board itself is the same.
    assert_eq!(
        steady_digest(&digest(&["board"])),
        steady_digest(&text),
        "a pipe gets the digest"
    );
    assert!(text.lines().all(|l| l.chars().count() <= 60), "{text}");
    let json = k.call(&["board", "--json"]);
    // The unanswered message's row names the ticket that carried it.
    let carried = &json["owed"][0]["ticket"].as_str().unwrap()[..8];
    let owed =
        format!("Owed by the sous\n  [A2] {carried} No reply yet to \"Make it red first\" (now)\n");
    for want in [
        "Waiting on the head chef\n  Q1 [A1] Ship today, or wait for review?\n",
        "     1. Today: users are locked out (recommended)\n",
        &owed,
        "Asks\n  A1 Ship the fix\n    A2 Write the test\n",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }

    assert_eq!(json["waiting"][0]["id"], "Q1");
    assert_eq!(json["owed"][0]["ask"], "A2");
    let asks: Vec<_> = json["asks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| &a["id"])
        .collect();
    assert_eq!(asks, [&json!("A1"), &json!("A2")]);
    let thread = k.call(&["ask", "thread", "A2"]);
    let kept = thread["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "message" && e["text"] == "Make it \u{1b}[31mred\u{1b}[0m first");
    assert!(kept, "the record keeps the text: {thread}");
    assert!(!text.contains('\u{1b}'), "the board shows it as plain text");
}

#[test]
fn the_board_with_the_board_off_says_how_to_turn_it_on() {
    let k = Kitchen::new();
    k.open();
    let off = answer(&k.command().args(["board", "--digest"]).output().unwrap()).unwrap_err();
    assert!(
        off.starts_with("ERR_KITCHEN Refused: the board is off in this kitchen. To turn it on"),
        "{off}"
    );
    let id = k.instance();
    let id = id.file_name().unwrap().to_string_lossy();
    // Only the kitchen's own file, named inside the state folder: no absolute path.
    assert!(
        off.contains(&format!("put board = true in kitchens/{id}/config.toml in the kitchen state folder, then run kitchen --kitchen-id {id} suspend and kitchen --kitchen-id {id} open --resume."))
            && !off.contains(&*k.home.path().to_string_lossy()),
        "{off}"
    );
}

#[test]
fn printing_the_board_never_holds_a_live_board_slot() {
    let k = board_kitchen();
    // More one-shot prints than a kitchen allows live boards, with no change in between to
    // make a lingering subscriber notice its client has gone.
    for _ in 0..20 {
        let out = k.command().args(["board", "--json"]).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(next_snapshot(&mut subscribe(&k.instance()))["revision"].is_u64());
}

#[test]
fn a_sender_receipt_for_a_closed_ask_can_only_replay_never_queue_new_work() {
    let k = board_kitchen();
    let main = k.instance();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| *p != main)
        .unwrap();
    let peer_id = peer.file_name().unwrap().to_str().unwrap().to_owned();
    let sous = |args: &[&str]| answer(&as_agent_in(&k, &main, args));
    sous(&["ask", "create", "Get it reviewed"]).unwrap();
    let send = |text: &str| {
        sous(&[
            "ticket",
            "sous",
            text,
            "--kitchen",
            "peer",
            "--ask",
            "A1",
            "--request-id",
            "send-1",
        ])
    };

    // The first send passes the sender's check, then finds the receiver suspended.
    k.call(&["suspend", "--kitchen-id", &peer_id]);
    assert!(send("Review the notes").is_err());
    sous(&["ask", "update", "A1", "--done"]).unwrap();
    k.call(&["open", "--resume", "--detach", "--kitchen-id", &peer_id]);
    k.wait(|_| {
        k.command()
            .args(["status", "--kitchen-id", &peer_id])
            .output()
            .unwrap()
            .status
            .success()
    });

    // Under the same request ID, neither other text nor the same text queues anything now.
    for text in ["Something else entirely", "Review the notes"] {
        let refused = send(text).unwrap_err();
        assert!(
            refused.contains("ask A1 on the sending board is closed")
                && refused.contains(&format!(
                    "closed. Run kitchen --kitchen-id {} ask update A1 --reopen, then send again.",
                    main.file_name().unwrap().to_str().unwrap()
                )),
            "{refused}"
        );
    }
    let queued = k.call(&["status", "--full", "--kitchen-id", &peer_id])["tickets"].clone();
    assert_eq!(queued, json!([]), "{queued}");

    // Reopened, the ask takes the send again.
    sous(&["ask", "update", "A1", "--reopen"]).unwrap();
    assert_eq!(send("Review the notes").unwrap()["status"], "queued");
}

/// Sends one request line to kitchen `home` and returns its answer.
fn raw_request(home: &Path, request: Value) -> Value {
    let mut stream = std::os::unix::net::UnixStream::connect(
        runtime::socket_path(home, "control.sock").unwrap(),
    )
    .unwrap();
    writeln!(stream, "{request}").unwrap();
    next_snapshot(&mut std::io::BufReader::new(stream))
}

#[test]
fn a_jump_types_nothing_and_only_the_head_chefs_ask_tag_can_be_typed() {
    let k = board_kitchen();
    answer(&as_agent(&k, "sous", &["ask", "create", "Ship"])).unwrap();
    let ask = |request: Value| raw_request(&k.instance(), request);
    // A jump only shows: text sent with it is no field of the request and is ignored.
    let jump =
        ask(json!({"op": "jump", "name": "sous", "viewer": "board-1", "prefix": "rm -rf ~\n"}));
    assert!(
        jump["jump"][1].as_str().unwrap().ends_with(" as board-1"),
        "{jump}"
    );
    assert!(jump.get("typed").is_none(), "{jump}");
    // The tag names an ask; it can't carry other text, a newline, or name another agent.
    for bad in [
        json!({"op": "tag-sous", "ask": "A1\n", "viewer": "board-1", "by": "head_chef"}),
        json!({"op": "tag-sous", "ask": "A1] go", "viewer": "board-1", "by": "head_chef"}),
    ] {
        assert!(
            ask(bad)["error"]
                .as_str()
                .unwrap()
                .contains("invalid request")
        );
    }
    let unknown =
        ask(json!({"op": "tag-sous", "ask": "A9", "viewer": "board-1", "by": "head_chef"}));
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("unknown ask A9; run kitchen ask list --state all for every ask's ID"),
        "{unknown}"
    );
    let cook =
        ask(json!({"op": "tag-sous", "ask": "A1", "viewer": "board-1", "by": {"agent": "eng"}}));
    assert!(
        cook["error"]
            .as_str()
            .unwrap()
            .contains("only the head chef"),
        "{cook}"
    );
    // The test host has no screen, so the sous's input can't be seen to be empty.
    let tagged =
        ask(json!({"op": "tag-sous", "ask": "A1", "viewer": "board-1", "by": "head_chef"}));
    assert_eq!(
        (&tagged["viewing"], &tagged["typed"]),
        (&json!(true), &json!(false)),
        "{tagged}"
    );
    let unknown = ask(json!({"op": "jump", "name": "nobody", "viewer": "board-1"}));
    assert!(
        unknown["error"].as_str().unwrap().contains("nobody"),
        "{unknown}"
    );
    assert_eq!(
        ask(json!({"op": "end-view", "viewer": "board-1"}))["ended"],
        "board-1"
    );
    assert_eq!(ask(json!({"op": "sweep-views"}))["swept"], 0);
    // A check types nothing; a hosted sous has no tab of its own.
    let check = ask(json!({"op": "tag-sous", "ask": "A1", "check": true, "by": "head_chef"}));
    assert_eq!(check["own_tab"], false, "{check}");
}

#[test]
fn explainers_show_in_listings_and_snapshots_and_the_head_chef_can_ask_for_a_refresh() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Pick a layout"]).unwrap();
    fs::write(k.cwd.join("layouts.html"), "<h1>Layouts</h1>").unwrap();
    // A relative path is the caller's: the CLI makes it absolute.
    let attached = sous(&["ask", "update", "A1", "--explainer", "layouts.html"]).unwrap();
    let link = attached["ask"]["explainer"]["link"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        fs::canonicalize(&link).unwrap(),
        fs::canonicalize(k.cwd.join("layouts.html")).unwrap()
    );
    assert!(attached["ask"]["explainer"]["set_at"].is_u64());
    assert_eq!(
        k.call(&["ask", "list"])["asks"][0]["explainer"]["link"],
        link.as_str()
    );
    let snapshot = next_snapshot(&mut subscribe(&k.instance()));
    assert_eq!(snapshot["asks"][0]["explainer"]["link"], link.as_str());

    let own = answer(&as_agent(&k, "sous", &["ask", "refresh-explainer", "A1"])).unwrap_err();
    assert!(
        own.contains("Refresh it yourself and attach it with kitchen ask update A1"),
        "{own}"
    );
    let cook = answer(&as_agent(&k, "worker", &["ask", "refresh-explainer", "A1"])).unwrap_err();
    assert!(
        cook.contains("worker is not this kitchen's sous")
            && cook.contains("say so in your report"),
        "{cook}"
    );
    // A URL with no host is refused and leaves the working page attached.
    let hostless = answer(&as_agent(
        &k,
        "sous",
        &["ask", "update", "A1", "--explainer", "https://"],
    ));
    assert_eq!(
        hostless.unwrap_err(),
        "ERR_KITCHEN Refused: pass an existing HTML file or a full https:// or http:// URL.\n"
    );
    // A relative path is refused as typed, never shown made absolute.
    let relative = answer(&as_agent(
        &k,
        "sous",
        &["ask", "update", "A1", "--explainer", "notes/page.txt"],
    ))
    .unwrap_err();
    assert_eq!(
        relative,
        "ERR_KITCHEN Refused: pass an existing HTML file or a full https:// or http:// URL.\n"
    );
    assert_eq!(
        k.call(&["ask", "list"])["asks"][0]["explainer"]["link"],
        link.as_str()
    );
    let refresh = k.call(&["ask", "refresh-explainer", "A1"]);
    let ticket = refresh["ticket"].as_str().unwrap().to_owned();
    let state = k.wait(|s| {
        s["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == ticket.as_str() && t["status"] == "completed")
    });
    let received = fs::read_to_string(
        k.instance()
            .join("agents")
            .join(agent(&state, "sous")["execution"].as_str().unwrap())
            .join("received.jsonl"),
    )
    .unwrap();
    assert!(
        received.contains("[A1] From the head chef")
            && received.contains("Please refresh the explainer for this ask"),
        "{received}"
    );

    sous(&["ask", "update", "A1", "--no-explainer"]).unwrap();
    assert!(
        k.call(&["ask", "list"])["asks"][0]
            .get("explainer")
            .is_none()
    );
    let none = answer(
        &k.command()
            .args(["ask", "refresh-explainer", "A1"])
            .output()
            .unwrap(),
    );
    assert!(none.unwrap_err().contains("no explainer to refresh"));
}

#[test]
fn root_reaches_the_supervisor_as_a_change() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Parent"]).unwrap();
    sous(&["ask", "create", "Child", "--parent", "A1"]).unwrap();
    let moved = sous(&["ask", "update", "A2", "--root"]).unwrap();
    assert!(moved["ask"].get("parent").is_none(), "{moved}");
    assert_eq!(moved["ask"]["depth"], 0);
}

/// The CLI running on a pseudo-terminal, with its output collected in the background. Dropping
/// it kills the child, so a test that fails early leaves nothing running.
struct OnPty {
    child: std::process::Child,
    /// The terminal's controlling side, for reading its modes.
    master: Option<std::os::fd::OwnedFd>,
    output: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    /// Tells the reader to close its side too, so the terminal hangs up.
    hang_up: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl OnPty {
    /// Closes every handle on the controlling side, as a closed terminal window does.
    fn hang_up(&mut self) {
        self.master = None;
        self.hang_up
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
impl Drop for OnPty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Runs the CLI on a new pseudo-terminal of `cols` by `rows`.
fn on_pty(k: &Kitchen, args: &[&str], cols: u16, rows: u16) -> OnPty {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty writes two descriptors into the integers it is given and reads `size`.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    assert_eq!(opened, 0, "openpty failed");
    // SAFETY: both descriptors were just opened and nothing else owns them.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // The child must not inherit the controlling side, or closing ours would not hang it up.
    // SAFETY: fcntl only sets a flag on a descriptor this test owns.
    assert_eq!(
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) },
        0
    );
    let child = k
        .command()
        .args(args)
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .spawn()
        .unwrap();
    let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let hang_up = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut reader = fs::File::from(master.try_clone().unwrap());
    let (sink, stop) = (output.clone(), hang_up.clone());
    thread::spawn(move || {
        use std::io::Read;
        let mut buffer = [0; 4096];
        // Waits in short polls, so a hang-up request closes this side promptly.
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let mut fd = libc::pollfd {
                fd: reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll reads and writes the one pollfd it is given.
            if unsafe { libc::poll(&mut fd, 1, 50) } <= 0 {
                continue;
            }
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => sink.lock().unwrap().extend_from_slice(&buffer[..n]),
            }
        }
    });
    OnPty {
        child,
        master: Some(master),
        output,
        hang_up,
    }
}

fn wait_for_output(output: &std::sync::Mutex<Vec<u8>>, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !String::from_utf8_lossy(&output.lock().unwrap()).contains(want) {
        assert!(Instant::now() < deadline, "no {want:?} on the terminal");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_live_board_gives_the_terminal_back_when_it_is_signalled() {
    use std::os::fd::AsRawFd;
    let k = board_kitchen();
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        let mut board = on_pty(&k, &["board"], 80, 24);
        let output = board.output.clone();
        wait_for_output(&output, "waiting on you");
        // SAFETY: kill only sends a signal to the child this test started.
        assert_eq!(unsafe { libc::kill(board.child.id() as i32, signal) }, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while board.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "signal {signal} did not end the board"
            );
            thread::sleep(Duration::from_millis(20));
        }
        wait_for_output(&output, "\u{1b}[?1049l");
        // SAFETY: tcgetattr fills the zeroed struct for a descriptor this test owns.
        let mut modes: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::tcgetattr(board.master.as_ref().unwrap().as_raw_fd(), &mut modes) },
            0
        );
        assert_ne!(
            modes.c_lflag & libc::ICANON,
            0,
            "signal {signal} left raw mode on"
        );
        assert_ne!(
            modes.c_lflag & libc::ECHO,
            0,
            "signal {signal} left echo off"
        );
    }
}

#[test]
fn the_live_board_ends_every_time_its_terminal_goes_away_mid_typing() {
    use std::io::Write as _;
    let k = board_kitchen();
    for round in 0..25 {
        let mut board = on_pty(&k, &["board"], 80, 24);
        // Every other round closes it at some point while the board is starting.
        if round % 2 == 0 {
            wait_for_output(&board.output, "waiting on you");
        } else {
            thread::sleep(Duration::from_millis(round * 8));
        }
        // Keys still arriving as the terminal closes, so the hang-up can land mid-read.
        let mut master = fs::File::from(board.master.as_ref().unwrap().try_clone().unwrap());
        for _ in 0..round {
            let _ = master.write_all(b"jk");
        }
        drop(master);
        board.hang_up();
        // On the way out the board asks its supervisor to sweep viewers, which may take its
        // whole 2s timeout when the suite loads the machine; a board that stays has no end.
        let deadline = Instant::now() + Duration::from_secs(20);
        while board.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "round {round}: the board kept running with no terminal"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn keys_typed_while_a_jump_has_the_terminal_never_reach_the_board() {
    use std::io::Write as _;
    let k = Kitchen::new();
    fs::write(k.home.path().join("config.toml"), "board = true\n").unwrap();
    // A viewer that keeps the terminal for a while and reads none of it.
    let opened = k
        .command()
        .env("KITCHEN_TEST_VIEW_SECONDS", "1")
        .args(["open", "--detach"])
        .output()
        .unwrap();
    assert!(opened.status.success());
    k.wait(|s| agent(s, "sous")["ready"] == true);
    let mut board = on_pty(&k, &["board"], 80, 24);
    wait_for_output(&board.output, "waiting on you");
    let mut keys = fs::File::from(board.master.as_ref().unwrap().try_clone().unwrap());
    keys.write_all(b"s").unwrap();
    // The board hands its terminal over by leaving its alternate screen.
    wait_for_output(&board.output, "\u{1b}[?1049l");
    keys.write_all(b"q").unwrap();
    wait_for_output(&board.output, "Back on the board");
    // What the viewer prints for itself on the way out, as tmux's "[detached …]" line, stays
    // out of the head chef's terminal.
    let seen = String::from_utf8_lossy(&board.output.lock().unwrap()).into_owned();
    assert!(!seen.contains("jumped to"), "{seen:?}");
    // A key the board ignores here; a held-back q arrives with it.
    keys.write_all(b"j").unwrap();
    thread::sleep(Duration::from_millis(500));
    assert!(
        board.child.try_wait().unwrap().is_none(),
        "a q typed into the viewer quit the board"
    );
    // Keys typed after the handover back still work.
    keys.write_all(b"q").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while board.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "q no longer quits the board");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_live_board_ends_when_its_terminal_goes_away() {
    let k = board_kitchen();
    let mut board = on_pty(&k, &["board"], 80, 24);
    wait_for_output(&board.output, "waiting on you");
    board.hang_up();
    let deadline = Instant::now() + Duration::from_secs(5);
    while board.child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "the board kept running with no terminal"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_boards_history_survives_a_restart_and_not_a_recreated_kitchen() {
    let k = board_kitchen();
    answer(&as_agent(&k, "sous", &["ask", "create", "Ship"])).unwrap();
    let history = || raw_request(&k.instance(), json!({"op": "snapshot"}))["history"].clone();
    let first = history();
    assert!(first.as_str().is_some_and(|h| !h.is_empty()), "{first}");
    k.call(&["suspend"]);
    k.call(&["open", "--resume", "--detach"]);
    assert_eq!(history(), first, "a restart keeps the board");
    k.call(&["close"]);
    k.open();
    assert_ne!(
        history(),
        first,
        "a closed and reopened kitchen is a new board"
    );
}

#[test]
fn a_board_write_from_a_recreated_kitchens_board_is_refused_and_changes_nothing() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Ship"]).unwrap();
    sous(&[
        "ask",
        "update",
        "A1",
        "--explainer",
        "https://example.com/a1",
    ])
    .unwrap();
    sous(&[
        "question",
        "file",
        "A1",
        "Ship?",
        "--option",
        "Yes",
        "now",
        "--option",
        "No",
        "later",
        "--recommend",
        "1",
    ])
    .unwrap();
    let ask = |request: Value| raw_request(&k.instance(), request);
    let history = ask(json!({"op": "snapshot"}))["history"].clone();
    let old = json!("a-board-from-before");
    for write in [
        json!({"op": "ask-message", "ask": "A1", "text": "go", "by": "head_chef"}),
        json!({"op": "question-answer", "question": "Q1", "reply": {"choice": 1}, "by": "head_chef"}),
        json!({"op": "ask-refresh-explainer", "ask": "A1", "by": "head_chef"}),
        json!({"op": "tag-sous", "ask": "A1", "viewer": "board-1", "by": "head_chef"}),
    ] {
        let mut stale = write.clone();
        stale["history"] = old.clone();
        let refused = ask(stale);
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .contains("closed and opened again"),
            "{write}: {refused}"
        );
    }
    let thread = k.call(&["ask", "thread", "A1"]);
    let kinds: Vec<_> = thread["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].clone())
        .collect();
    assert!(
        !kinds.contains(&json!("message")) && !kinds.contains(&json!("question_answered")),
        "{thread}"
    );
    // The same writes from the current board, or from the CLI with no history, go through.
    let sent = ask(
        json!({"op": "ask-message", "ask": "A1", "text": "go", "by": "head_chef", "history": history}),
    );
    assert!(sent["ticket"].is_string(), "{sent}");
    k.call(&["question", "answer", "Q1", "--choice", "1"]);
}

#[test]
fn a_wake_names_the_board_revision_a_current_stream_has_seen() {
    let k = board_kitchen();
    answer(&as_agent(&k, "sous", &["ask", "create", "Ship"])).unwrap();
    let mut stream = subscribe(&k.instance());
    let seen = next_snapshot(&mut stream)["revision"].clone();
    let wake = raw_request(&k.instance(), json!({"op": "wake"}));
    assert_eq!(wake["board_revision"], seen, "{wake}");
    answer(&as_agent(&k, "sous", &["ask", "create", "Test"])).unwrap();
    let newer = raw_request(&k.instance(), json!({"op": "wake"}))["board_revision"].clone();
    assert!(newer.as_u64() > seen.as_u64(), "{newer} after {seen}");
    assert_eq!(next_snapshot(&mut stream)["revision"], newer);
}

#[test]
fn a_question_keeps_its_title_line_and_the_detail_after_it() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Pick a layout"]).unwrap();
    let text = "Which layout to keep?\nLanes reads at a glance; Tree shows every ask.";
    let filed = sous(&[
        "question",
        "file",
        "A1",
        text,
        "--option",
        "Lanes",
        "glance",
        "--option",
        "Tree",
        "every ask",
        "--recommend",
        "1",
    ])
    .unwrap();
    assert_eq!(filed["question"]["text"], text);
    let digest = k.command().args(["board", "--digest"]).output().unwrap();
    assert!(digest.status.success());
    let digest = String::from_utf8_lossy(&digest.stdout);
    assert!(
        digest.contains("Q1 [A1] Which layout to keep?\n"),
        "{digest}"
    );
    assert!(!digest.contains("Lanes reads at a glance"), "{digest}");
    // Off a terminal there is no live board to select in, whatever the ID.
    for id in ["Q1", "Q99"] {
        let selected = k
            .command()
            .args(["board", "--select", id])
            .output()
            .unwrap();
        assert!(!selected.status.success());
        let err = String::from_utf8_lossy(&selected.stderr);
        assert!(err.contains("use --digest or --json"), "{err}");
    }
    let both = k
        .command()
        .args(["board", "--select", "Q1", "--digest"])
        .output()
        .unwrap();
    assert!(!both.status.success(), "--select is for the live board");
}

#[test]
fn free_text_may_start_with_a_hyphen() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    let created = sous(&["ask", "create", "--coupon CODE flag"]).unwrap();
    assert_eq!(created["ask"]["title"], "--coupon CODE flag");
    let retitled = sous(&["ask", "update", "A1", "--title", "--json receipt output"]).unwrap();
    assert_eq!(retitled["ask"]["title"], "--json receipt output");
    sous(&["ask", "message", "A1", "-v is the verbose flag"]).unwrap();
    let filed = sous(&[
        "question",
        "file",
        "A1",
        "--dry-run by default?",
        "--option",
        "-n",
        "short flag",
        "--option",
        "--no-dry-run",
        "-- long only",
        "--recommend",
        "1",
    ])
    .unwrap();
    assert_eq!(filed["question"]["text"], "--dry-run by default?");
    assert_eq!(
        filed["question"]["options"],
        json!([{"label":"-n","reason":"short flag"},{"label":"--no-dry-run","reason":"-- long only"}])
    );
    sous(&[
        "question",
        "file",
        "A1",
        "Second?",
        "--option",
        "a",
        "b",
        "--option",
        "c",
        "d",
        "--recommend",
        "1",
    ])
    .unwrap();
    let answered = sous(&["question", "answer", "Q1", "-n, but only for imports"]).unwrap();
    assert_eq!(
        answered["question"]["answer"]["text"],
        "-n, but only for imports"
    );
    let withdrawn = sous(&["question", "withdraw", "Q2", "--reason", "-- not needed"]).unwrap();
    assert_eq!(withdrawn["question"]["reason"], "-- not needed");
    sous(&["hire", "worker"]).unwrap();
    let ticket = sous(&["ticket", "worker", "--help is wrong; fix it", "--ask", "A1"]).unwrap();
    let id = ticket["ticket"].as_str().unwrap().to_owned();
    let state = k.call(&["status", "--full"]);
    let queued = state["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id.as_str())
        .unwrap();
    assert_eq!(queued["text"], "--help is wrong; fix it");
    // Flags still read as flags beside these values, before or after them.
    let child = sous(&["ask", "create", "--parent", "A1", "--rank", "1", "-x child"]).unwrap();
    assert_eq!(
        (&child["ask"]["title"], &child["ask"]["parent"]),
        (&json!("-x child"), &json!("A1"))
    );
    let after = sous(&["ask", "create", "-y sibling", "--parent", "A1"]).unwrap();
    assert_eq!(
        (&after["ask"]["title"], &after["ask"]["parent"]),
        (&json!("-y sibling"), &json!("A1"))
    );
    sous(&[
        "question",
        "file",
        "A1",
        "Third?",
        "--option",
        "a",
        "b",
        "--option",
        "c",
        "d",
        "--recommend",
        "2",
    ])
    .unwrap();
    let chosen = sous(&["question", "answer", "Q3", "--choice", "2"]).unwrap();
    assert_eq!(chosen["question"]["answer"]["choice"], 2);
    let dropped = sous(&["ask", "update", "A1", "--drop", "-1 from the head chef"]).unwrap();
    assert_eq!(dropped["ask"]["reason"], "-1 from the head chef");
}

#[test]
fn a_peer_answer_says_how_it_was_linked_and_relink_points_at_the_other_kitchen() {
    let k = board_kitchen();
    let main = k.instance();
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| *p != main)
        .unwrap();
    as_agent_in(&k, &main, &["ask", "create", "Get it reviewed"]);
    let sent = answer(&as_agent_in(
        &k,
        &main,
        &[
            "ticket",
            "sous",
            "Review it",
            "--kitchen",
            "peer",
            "--ask",
            "A1",
            "--new-ask",
            "-r review",
        ],
    ))
    .unwrap();
    let id = sent["ticket"].as_str().unwrap().to_owned();
    assert_eq!(
        k.call(&["ask", "list", "--kitchen", "peer"])["asks"][0]["title"],
        "-r review"
    );
    let reply = answer(&as_agent_in(
        &k,
        &peer,
        &[
            "ticket",
            "sous",
            "Reviewed",
            "--kitchen",
            "plain folder",
            "--reply-to",
            &id,
        ],
    ))
    .unwrap();
    assert_eq!(
        (&reply["ask"], &reply["answer_to"]),
        (&json!("A1"), &json!(id.as_str()))
    );
    let linked = reply["linked"].as_str().unwrap();
    assert!(
        linked.contains("Kitchen plain folder queued this answer")
            && linked.contains("filed it under its own ask A1")
            && linked.contains("nothing to relink"),
        "{linked}"
    );
    // The sender's sous trying to relink the ticket it sent gets told where that ticket lives.
    let relink = answer(&as_agent_in(
        &k,
        &main,
        &["ask", "relink", &id, "--ask", "A1"],
    ))
    .unwrap_err();
    assert!(
        relink.contains(&format!("ticket {id} is in kitchen peer"))
            && relink.contains("already linked to ask A1"),
        "{relink}"
    );
    let stray = answer(&as_agent_in(
        &k,
        &main,
        &["ask", "relink", "beefcafe", "--ask", "A1"],
    ))
    .unwrap_err();
    assert!(
        stray.contains("has its ID in that kitchen, not here"),
        "{stray}"
    );
}

#[test]
fn a_ticket_for_a_done_ask_is_told_the_reopen_command_first() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Ship"]).unwrap();
    sous(&["ask", "update", "A1", "--done"]).unwrap();
    sous(&["hire", "worker"]).unwrap();
    let refused = sous(&["ticket", "worker", "One more fix", "--ask", "A1"]).unwrap_err();
    assert!(
        refused.starts_with(
            "ERR_KITCHEN Refused: ask A1 is done. Run kitchen ask update A1 --reopen, then run this again"
        ),
        "{refused}"
    );
}

#[test]
fn an_argument_that_is_not_utf8_is_a_usage_error_not_a_crash() {
    use std::os::unix::ffi::OsStrExt;
    let k = Kitchen::new();
    let bad = std::ffi::OsStr::from_bytes(b"caf\xe9");
    let word = std::ffi::OsStr::new;
    for args in [vec![word("ticket"), word("eng"), bad], vec![bad]] {
        let out = k.command().args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("ERR_USAGE "));
    }
}

#[test]
fn help_says_who_uses_each_board_command_and_its_examples_paste_cleanly() {
    let k = Kitchen::new();
    let help = |args: &[&str]| {
        let out = k.command().args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let top = help(&["--help"]);
    for (command, says) in [
        (
            "ask",
            "the sous creates and updates asks; the head chef lists and reads them. Requires board = true",
        ),
        (
            "question",
            "the sous files them; the head chef lists, reads and answers them. Requires board = true",
        ),
        (
            "board",
            "Show what waits on you, what the sous owes, and every ask. Requires board = true",
        ),
        (
            "config",
            "A running kitchen keeps the board setting it read when it started",
        ),
    ] {
        let line = top
            .lines()
            .find(|l| l.trim_start().starts_with(command))
            .unwrap();
        assert!(line.contains(says), "{line}");
    }
    let ask = help(&["ask", "--help"]);
    assert!(ask.contains("  # prints A1\n  kitchen ask create"), "{ask}");
    assert!(!ask.contains("-> ") && !ask.contains("      ("), "{ask}");
    let board = help(&["board", "--help"]);
    assert!(!board.contains("rex"), "{board}");
    assert!(
        board.contains("an ask, question, ticket or report ID"),
        "{board}"
    );
    let ticket = help(&["ticket", "--help"]);
    for says in [
        "Board only. Link a new ticket to an open ask on your board. Required when your board is on. For a reply, use --reply-to",
        "Board only. Title the ask created by the receiving kitchen's board",
        "Board only. When the receiving kitchen's board is on, the same KEY with the same request returns the first result instead of doing it twice. A kitchen with its board off keeps no keys",
    ] {
        assert!(ticket.contains(says), "{ticket}");
    }
    assert!(!help(&["question", "answer", "--help"]).contains(" his "));
    let relink = help(&["ask", "relink", "--help"]);
    assert!(
        relink.contains("The full or displayed ticket ID"),
        "{relink}"
    );
}

#[test]
fn ticket_text_that_looks_like_a_flag_needs_a_double_dash() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    let out = k
        .command()
        .args(["ticket", "worker", "--titel"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.starts_with("ERR_USAGE --titel is not an option of kitchen ticket")
            && error.contains("kitchen ticket worker -- --titel"),
        "{error}"
    );
    assert_eq!(k.call(&["status", "--full"])["tickets"], json!([]));
    let dashed = k.call(&["ticket", "worker", "--", "--titel"]);
    let worded = k.call(&["ticket", "worker", "-x is broken"]);
    let texts: Vec<_> = k.call(&["status", "--full"])["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["id"].clone(), t["text"].clone()))
        .collect();
    assert_eq!(
        texts,
        [
            (dashed["ticket"].clone(), json!("--titel")),
            (worded["ticket"].clone(), json!("-x is broken"))
        ]
    );
}

#[test]
fn an_option_given_a_flag_as_its_value_is_refused_unless_joined_with_equals() {
    let k = board_kitchen();
    let sous = |args: &[&str]| answer(&as_agent(&k, "sous", args));
    sous(&["ask", "create", "Ship"]).unwrap();
    let swallowed = sous(&["ask", "update", "A1", "--title", "--done"]).unwrap_err();
    assert_eq!(
        swallowed,
        "ERR_USAGE --title needs a value, but the next word is the flag --done. Give --title its value, or to use the text --done itself, write --title=--done.\n"
    );
    let ask = &k.call(&["ask", "list"])["asks"][0];
    assert_eq!(
        (&ask["title"], &ask["state"]),
        (&json!("Ship"), &json!("open"))
    );

    let titled = sous(&["ask", "update", "A1", "--title=--done"]).unwrap();
    assert_eq!(
        (&titled["ask"]["title"], &titled["ask"]["state"]),
        (&json!("--done"), &json!("open"))
    );
    // A positional takes anything, flag names included.
    assert_eq!(
        sous(&["ask", "create", "--done"]).unwrap()["ask"]["title"],
        "--done"
    );
    for (args, flag) in [
        (vec!["ask", "update", "A1", "--drop", "--reopen"], "--drop"),
        (
            vec!["ticket", "eng", "x", "--new-ask", "--ask", "A1"],
            "--new-ask",
        ),
    ] {
        let refused = sous(&args).unwrap_err();
        assert!(
            refused.starts_with(&format!("ERR_USAGE {flag} needs a value")),
            "{refused}"
        );
    }
    // --option takes two values, which `=` can't give, so the refusal asks for other words.
    let file = |label: &str| {
        sous(&[
            "question",
            "file",
            "A1",
            "Q",
            "--option",
            label,
            "r",
            "--option",
            "b",
            "c",
            "--recommend",
            "1",
        ])
    };
    let option = file("--recommend").unwrap_err();
    assert!(
        option.starts_with(
            "ERR_USAGE --option takes LABEL and REASON, but value 1 is the flag --recommend"
        ) && option.contains("reword it"),
        "{option}"
    );
    file("--recommend flag").unwrap();
    sous(&["question", "withdraw", "Q1", "--reason=--help"]).unwrap();
    let dropped = sous(&["ask", "update", "A2", "--drop=--reopen"]).unwrap();
    assert_eq!(
        (&dropped["ask"]["state"], &dropped["ask"]["reason"]),
        (&json!("dropped"), &json!("--reopen"))
    );
}

#[test]
fn a_sender_with_its_board_off_sends_peer_tickets_without_asking_its_supervisor() {
    let k = Kitchen::new();
    k.open();
    // A supervisor from before the board, which refuses every request this build sends.
    let _stand_in = replace_supervisor(
        &k,
        r#"{"version":2,"error":"UNSUPPORTED: this kitchen's supervisor (pid 1) runs an older build and reads up to format version 2, but the request uses version 3."}"#,
        None,
    );
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let sent = k.call(&["ticket", "sous", "Review it", "--kitchen", "peer"]);
    assert_eq!(sent["status"], "queued");
    assert_eq!(
        sent.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["status", "ticket", "version"]
    );
}

#[test]
fn a_board_off_peer_send_goes_through_while_its_own_supervisor_is_full() {
    let k = Kitchen::new();
    k.open();
    // A full supervisor answers every request with this; one only just full may drop it.
    let _busy = replace_supervisor(
        &k,
        r#"{"version":2,"error":"the supervisor is serving too many connections; retry"}"#,
        None,
    );
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let sent = k.call(&["ticket", "sous", "Review it", "--kitchen", "peer"]);
    assert_eq!(sent["status"], "queued", "{sent}");
}

#[test]
fn a_busy_supervisor_with_its_board_on_refuses_a_send_whatever_the_settings_say() {
    let k = Kitchen::new();
    k.open();
    // Board off on disk, but the running supervisor answers in the board's format: it started
    // with the board on, so an unlinked send would skip its board.
    let _busy = replace_supervisor(
        &k,
        r#"{"version":3,"error":"the supervisor is serving too many connections; retry"}"#,
        None,
    );
    let other = k.home.path().join("peer");
    fs::create_dir(&other).unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let refused = answer(
        &k.command()
            .args(["ticket", "sous", "Review it", "--kitchen", "peer"])
            .output()
            .unwrap(),
    )
    .unwrap_err();
    assert!(refused.contains("too many connections"), "{refused}");
    let theirs = k.call(&["status", "--full", "--kitchen", "peer"])["tickets"].clone();
    assert_eq!(theirs, json!([]));
}

#[test]
fn an_answer_from_a_board_kitchen_shows_in_the_thread_of_the_ask_it_answers() {
    let k = Kitchen::new();
    k.open();
    let main = k.instance();
    // Only the receiving kitchen keeps a board; the sender's is off.
    let other = k.home.path().join("peer");
    fs::create_dir_all(other.join(".kitchen")).unwrap();
    fs::write(other.join(".kitchen/config.toml"), "board = true\n").unwrap();
    k.command()
        .current_dir(&other)
        .args(["open", "--detach"])
        .output()
        .unwrap();
    let peer = fs::read_dir(k.home.path().join("kitchens"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| *p != main)
        .unwrap();
    let id = k.call(&["ticket", "sous", "Review it", "--kitchen", "peer"])["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    let reply = answer(&as_agent_in(
        &k,
        &peer,
        &[
            "ticket",
            "sous",
            "Reviewed: fine",
            "--kitchen",
            "plain folder",
            "--reply-to",
            &id,
        ],
    ))
    .unwrap();
    let entries = k.call(&["ask", "thread", "A1", "--kitchen", "peer"])["entries"].clone();
    let answers: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "answer_sent")
        .collect();
    assert_eq!(answers.len(), 1, "{entries}");
    assert_eq!(answers[0]["answer_to"], id.as_str());
    assert_eq!(answers[0]["ticket"], reply["ticket"]);
    assert_eq!(answers[0]["kitchen"], "plain folder");
}
