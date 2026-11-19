#![cfg(feature = "test-host")]
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
struct Kitchen {
    home: tempfile::TempDir,
    cwd: PathBuf,
}
impl Kitchen {
    fn new() -> Self {
        let home = tempfile::Builder::new()
            .prefix("k2-")
            .tempdir_in("/tmp")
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
        let mut c = Command::new(env!("CARGO_BIN_EXE_kitchen"));
        c.env("KITCHEN_HOME", self.home.path())
            .env(
                "KITCHEN_TEST_AGENT",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent.py"),
            )
            .current_dir(&self.cwd);
        c
    }
    fn call(&self, args: &[&str]) -> Value {
        let out = self.command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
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
}
impl Drop for Kitchen {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(self.home.path().join("kitchens")) {
            for entry in entries.flatten() {
                let _ = self
                    .command()
                    .arg("--kitchen")
                    .arg(entry.file_name())
                    .arg("close")
                    .output();
            }
        }
    }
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
fn confirmed_delivery_survives_restart_and_reopen_works_via_agent_path() {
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
    thread::sleep(Duration::from_millis(50));
    let output = Command::new(k.instance().join("bin/kitchen"))
        .args(["open", "--detach"])
        .env("KITCHEN_HOME", k.home.path())
        .env(
            "KITCHEN_TEST_AGENT",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent.py"),
        )
        .current_dir(&k.cwd)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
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
fn durable_stop_is_replayed_before_recovery() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    let id = k.call(&["ticket", "worker", "sleep=0.4 durable final report"])["ticket"].clone();
    let state = k.wait(|s| agent(s, "worker")["ticket_prompt"].is_string());
    unsafe {
        libc::kill(
            state["supervisor_pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
    }
    thread::sleep(Duration::from_millis(700));
    assert!(fs::read_dir(k.instance().join("events")).unwrap().any(|e| {
        fs::read_to_string(e.unwrap().path())
            .unwrap()
            .contains("durable final report")
    }));
    k.call(&["open", "--detach"]);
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
    k.call(&["open", "--detach"]);
    let state = k.wait(|s| !s["reports"].as_array().unwrap().is_empty());
    assert_eq!(state["reports"][0]["outcome"], "interrupted");
    let received = k
        .instance()
        .join("agents")
        .join(agent(&state, "worker")["execution"].as_str().unwrap())
        .join("received.jsonl");
    assert!(!received.exists());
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
    let output = k.command().args(["attach", "sous"]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("UNSUPPORTED"));
}

#[test]
fn launch_preserves_remote_name_model_and_effort() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker", "--model", "sonnet", "--effort", "low"]);
    let state = k.wait(|s| agent(s, "worker")["ready"] == true);
    let path = k
        .instance()
        .join("agents")
        .join(agent(&state, "worker")["execution"].as_str().unwrap())
        .join("launch-args.json");
    let args: Vec<String> = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(args.contains(&"--remote-control=plain folder/worker".to_owned()));
    assert!(args.windows(2).any(|pair| pair == ["--model", "sonnet"]));
    assert!(args.windows(2).any(|pair| pair == ["--effort", "low"]));
}

#[test]
fn control_request_can_arrive_after_accept() {
    use std::{io::Read, os::unix::net::UnixStream};
    let k = Kitchen::new();
    k.open();
    let mut stream = UnixStream::connect(k.instance().join("control.sock")).unwrap();
    thread::sleep(Duration::from_millis(200));
    stream.write_all(b"{\"op\":\"wake\"}\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&response).unwrap(),
        json!({"ok":true})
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
    k.call(&["close"]);
    k.open();
    assert!(wiki.join("keep.md").exists());
    assert!(!notes.join("discard.md").exists());
    let error = k
        .command()
        .args(["ticket", "nobody", "task"])
        .output()
        .unwrap();
    let error = String::from_utf8(error.stderr).unwrap();
    assert!(error.contains("available:") && error.contains("kitchen hire"));
}

#[test]
fn sous_to_sous_ticket_returns_one_report_to_origin() {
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
    let id = k.call(&["ticket", "sous", "peer work", "--kitchen", "peer"])["ticket"].clone();
    let state = k.wait(|s| {
        s["reports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ticket"] == id)
    });
    assert_eq!(state["reports"][0]["cook"], "peer/sous");
    assert!(
        state["reports"][0]["text"]
            .as_str()
            .unwrap()
            .contains("peer work")
    );
    k.call(&[
        "reports",
        "--ack",
        state["reports"][0]["id"].as_str().unwrap(),
    ]);
    thread::sleep(Duration::from_millis(150));
    assert_eq!(
        k.call(&["status", "--full"])["reports"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
