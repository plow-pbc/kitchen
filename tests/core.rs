#![cfg(feature = "test-host")]
#[path = "../src/runtime.rs"]
mod runtime;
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
            .tempdir_in(
                std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
            )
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
        c.env("KITCHEN_RUNTIME_DIR", runtime::test_runtime())
            .env("KITCHEN_HOME", self.home.path())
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
            let v = self.call(&["status"]);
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
    let state = k.call(&["status"]);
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
    let state = k.call(&["status"]);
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
    k.call(&["status"]);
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
        .env("KITCHEN_RUNTIME_DIR", runtime::test_runtime())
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
    let first = k.call(&["status"]);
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
        .arg("status")
        .output()
        .unwrap();
    let second: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(
        agent(&first, "sous")["execution"],
        agent(&second, "sous")["execution"]
    );
    let out = k
        .command()
        .args(["--kitchen", "second-project", "status"])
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
    let second_state = k.call(&["--kitchen", "second-project", "status"]);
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
        k.call(&["status"])["supervisor_pid"],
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
    let state = k.call(&["status"]);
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
    let mut stream =
        UnixStream::connect(runtime::socket_path(&k.instance(), "control.sock").unwrap()).unwrap();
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
fn fixture_cleanup_stops_agents_when_supervisor_is_unavailable() {
    let k = Kitchen::new();
    k.open();
    let state = k.call(&["status"]);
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
    let state = k.call(&["status"]);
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
        agent(&k.call(&["status"]), "worker")["cwd"],
        fs::canonicalize(target).unwrap().to_str().unwrap()
    );
}

#[test]
fn buffered_completion_survives_supervisor_restart() {
    let k = Kitchen::new();
    k.open();
    k.call(&["hire", "worker"]);
    k.wait(|s| agent(s, "worker")["ready"] == true);
    let id = k.call(&["ticket", "worker", "sleep=0.8 buffered completion"])["ticket"].clone();
    let state = k.wait(|s| agent(s, "worker")["prompt"].is_string());
    unsafe {
        libc::kill(
            state["supervisor_pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
    }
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
    k.call(&["open", "--detach"]);
    let state = k.call(&["status"]);
    let report = state["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ticket"] == id)
        .unwrap();
    assert_eq!(report["outcome"], "completed");
}
