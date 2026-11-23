//! agy (Antigravity CLI) cooks. The stock agy TUI runs in the pane; kitchen talks to the
//! language server that TUI runs on localhost. Kitchen picks the server's CSRF token at launch
//! and reads the server's port from the log file it names.
use crate::platform::quote;
use crate::session::{Adapter, Events, Launch, Lifecycle};
use crate::settings::Permissions;
use crate::state::{Agent, State, Ticket};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

const LS: &str = "exa.language_server_pb.LanguageServerService";
const CONVERSATIONS: &str = "jetski.product.v1.ConversationService";
const POLL_EVERY: Duration = Duration::from_secs(1);
/// When each cook's server was last polled; the supervisor ticks far more often than turns change.
static POLLED: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

pub struct Agy;

fn dir(home: &Path, agent: &Agent) -> PathBuf {
    home.join("agents").join(&agent.execution)
}

struct Server {
    port: u16,
    token: String,
}
impl Server {
    /// The cook's server once agy has logged its port; `None` while it is still starting.
    fn find(dir: &Path) -> Result<Option<Self>> {
        let token = fs::read_to_string(dir.join("token")).context("agy token file is missing")?;
        let log = fs::read_to_string(dir.join("agy.log")).unwrap_or_default();
        let port = log.lines().rev().find_map(|l| {
            l.strip_suffix(" for HTTP")?
                .rsplit(' ')
                .next()?
                .parse()
                .ok()
        });
        Ok(port.map(|port| Self {
            port,
            token: token.trim().into(),
        }))
    }
    /// One Connect unary call. curl reads the token and body from stdin, so neither is in argv.
    fn call(&self, service: &str, method: &str, body: Value) -> Result<Value> {
        let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let config = format!(
            "url = \"http://127.0.0.1:{}/{service}/{method}\"\nheader = \"x-antigravity-csrf-token: {}\"\ndata = \"{}\"\n",
            self.port,
            escape(&self.token),
            escape(&body.to_string())
        );
        let mut child = Command::new("curl")
            .args([
                "--silent",
                "--show-error",
                "--max-time",
                "10",
                "--config",
                "-",
            ])
            .args(["-H", "Content-Type: application/json"])
            .args(["-H", "Connect-Protocol-Version: 1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot run curl")?;
        child.stdin.take().unwrap().write_all(config.as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!(
                "agy server on port {} did not answer {method}: {}",
                self.port,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let v: Value = serde_json::from_slice(&out.stdout)
            .with_context(|| format!("agy server answered {method} with non-JSON"))?;
        if let (Some(code), Some(message)) = (v["code"].as_str(), v["message"].as_str()) {
            bail!("agy server refused {method}: {code}: {message}");
        }
        Ok(v)
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Cursor {
    /// Finished turns already reported, as an index into the conversation's executor metadata.
    turns: u64,
    /// First step not yet read.
    step: u64,
}

fn finished_turns(server: &Server, id: &str, offset: u64) -> Result<Vec<Value>> {
    let v = server.call(
        LS,
        "GetCascadeTrajectoryExecutorMetadatas",
        json!({"cascadeId": id, "executorMetadataOffset": offset}),
    )?;
    let all = v["executorMetadata"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok(all
        .into_iter()
        .take_while(|m| m["terminationReason"].is_string())
        .collect())
}

/// Facts from one cook's server: its check-in, then each turn that finished since the last call.
fn observe(home: &Path, agent: &Agent) -> Result<Events<'static>> {
    let d = dir(home, agent);
    let server = Server::find(&d)?.context("agy has not logged its server port in agy.log")?;
    let name = agent.name.clone();
    if !agent.ready {
        let id = match agent.session.as_deref().filter(|s| *s != agent.execution) {
            Some(id) => id.to_owned(),
            None => {
                let line = fs::read_to_string(d.join("conversation")).unwrap_or_default();
                match line.trim().strip_prefix("\"conversation_id\":\"") {
                    Some(id) if id.len() > 1 => id.trim_end_matches('"').to_owned(),
                    _ => return Ok(vec![]),
                }
            }
        };
        let conversation = server.call(
            CONVERSATIONS,
            "GetConversation",
            json!({"conversationId": id}),
        )?;
        let turns = finished_turns(&server, &id, 0)?;
        if conversation["state"]["runState"] != "RUN_STATE_IDLE" || turns.is_empty() {
            return Ok(vec![]);
        }
        let step = turns.last().unwrap()["lastStepIdx"].as_u64().unwrap_or(0) + 1;
        let cursor = Cursor {
            turns: turns.len() as u64,
            step,
        };
        fs::write(d.join("cursor.json"), serde_json::to_vec(&cursor)?)?;
        // Lifecycle borrows the session id; one short string per check-in is leaked to lend it.
        let session: &'static str = Box::leak(id.into_boxed_str());
        return Ok(vec![(
            name,
            Lifecycle::Started {
                session,
                socket: None,
            },
        )]);
    }
    let id = agent
        .session
        .as_deref()
        .context("agy cook has no conversation")?;
    let mut cursor: Cursor = serde_json::from_slice(&fs::read(d.join("cursor.json"))?)?;
    let mut events = Vec::new();
    for turn in finished_turns(&server, id, cursor.turns)? {
        let last = turn["lastStepIdx"].as_u64().unwrap_or(0);
        let v = server.call(
            LS,
            "GetCascadeTrajectorySteps",
            json!({"cascadeId": id, "stepOffset": cursor.step}),
        )?;
        let steps: Vec<&Value> = v["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .take((last + 1).saturating_sub(cursor.step) as usize)
            .collect();
        let prompt = steps
            .iter()
            .find_map(|s| s["userInput"]["clientMessageId"].as_str())
            .or(turn["executionId"].as_str())
            .unwrap_or("agy-turn")
            .to_owned();
        let text = steps
            .iter()
            .rev()
            .find_map(|s| {
                s["plannerResponse"]["response"]
                    .as_str()
                    .filter(|r| !r.is_empty())
            })
            .unwrap_or("the turn ended before agy replied")
            .to_owned();
        let reason = turn["terminationReason"].as_str().unwrap_or_default();
        let outcome = match reason {
            "EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL" => "completed",
            "EXECUTOR_TERMINATION_REASON_USER_CANCELED" => "interrupted",
            _ => "failed",
        };
        let text = if outcome == "failed" {
            format!("agy turn ended with {reason}: {text}")
        } else {
            text
        };
        events.push((name.clone(), Lifecycle::TurnStarted(prompt.clone())));
        events.push((
            name.clone(),
            Lifecycle::TurnFinished {
                silent: text == "SILENT",
                id: prompt,
                outcome: outcome.into(),
                text,
            },
        ));
        cursor = Cursor {
            turns: cursor.turns + 1,
            step: last + 1,
        };
    }
    fs::write(d.join("cursor.json"), serde_json::to_vec(&cursor)?)?;
    Ok(events)
}

impl Adapter for Agy {
    fn hire(&mut self, home: &Path, _: &State, agent: &mut Agent) -> Result<Option<Launch>> {
        if agent.name == "sous" {
            bail!("the sous cannot be an agy cook; hire agy cooks under a Claude sous");
        }
        self.launch(home, agent, false).map(Some)
    }
    fn reopen(&mut self, _: &Path, _: &State, agent: &Agent) -> Result<()> {
        match agent.session.as_deref() {
            Some(id) if id != agent.execution => Ok(()),
            _ => bail!("agy never reported a conversation to resume"),
        }
    }
    fn launch(&mut self, home: &Path, agent: &Agent, resume: bool) -> Result<Launch> {
        let d = dir(home, agent);
        let rules = d.join("agy/.agents/rules");
        fs::create_dir_all(&rules)?;
        let token = format!("kt-{}", uuid::Uuid::new_v4().simple());
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(d.join("token"))?
            .write_all(token.as_bytes())?;
        let role = fs::read_to_string(home.join(format!("plugin/roles/{}.md", agent.role)))?;
        fs::write(
            rules.join("kitchen-role.md"),
            format!(
                "---\ntrigger: always_on\n---\nYou are kitchen cook {}.\n\n{role}",
                agent.name
            ),
        )?;
        let [notes, wiki] = crate::session::shared_dirs(home)?;
        let dirs = [d.join("agy"), notes, wiki];
        let conversation = quote(&d.join("conversation").to_string_lossy());
        let settings = json!({
            "trustedWorkspaces": [&agent.cwd, &dirs[0], &dirs[1], &dirs[2]],
            // agy pipes its state to this command; kitchen keeps only the conversation id.
            "statusLine": {"command": format!("tr -d ' \\n' | grep -o '\"conversation_id\":\"[^\"]*\"' > {conversation}; true"), "stack_with_default": true},
        });
        let mut args = vec![
            "-c".into(),
            // The token reaches agy through its environment, read from a private file.
            "ANTIGRAVITY_SERVER_CSRF_TOKEN=\"$(cat \"$0\")\" && export ANTIGRAVITY_SERVER_CSRF_TOKEN && exec agy \"$@\"".into(),
            d.join("token").display().to_string(),
            "--log-file".into(),
            d.join("agy.log").display().to_string(),
            "--settings".into(),
            settings.to_string(),
        ];
        for dir in &dirs {
            args.extend(["--add-dir".into(), dir.display().to_string()]);
        }
        for (flag, value) in [("--model", &agent.model), ("--effort", &agent.effort)] {
            if let Some(value) = value {
                args.extend([flag.into(), value.clone()]);
            }
        }
        if agent.permissions == Permissions::Yolo {
            args.push("--dangerously-skip-permissions".into());
        }
        match agent.session.as_deref().filter(|s| resume && *s != agent.execution) {
            Some(id) => args.extend(["--conversation".into(), id.into()]),
            None => args.extend(["-i".into(), format!("You are kitchen cook {}. Reply with the single word READY, then wait for tickets.", agent.name)]),
        }
        Ok(Launch {
            program: "sh".into(),
            args,
            env: crate::session::environment(home, &agent.name, &agent.execution)?,
            cwd: agent.cwd.clone(),
        })
    }
    fn turns_outlive_ui(&self) -> bool {
        false
    }
    fn accepts_tickets(&self, agent: &Agent) -> bool {
        agent
            .session
            .as_deref()
            .is_some_and(|s| s != agent.execution)
    }
    fn deliver(&mut self, home: &Path, agent: &Agent, t: &Ticket) -> Result<Option<String>> {
        let server = Server::find(&dir(home, agent))?.context("agy server has no port yet")?;
        let text = format!("Kitchen ticket {}\n{}", crate::state::short(&t.id), t.text);
        server.call(
            LS,
            "SendUserCascadeMessage",
            json!({
                "cascadeId": agent.session,
                "items": [{"text": text}],
                "clientMessageId": t.id,
                // A ticket that races a human's prompt waits for that turn instead of steering it.
                "deliveryStrategy": "MESSAGE_DELIVERY_STRATEGY_WHEN_IDLE",
            }),
        )?;
        Ok(Some(t.id.clone()))
    }
    fn poll(&mut self, home: &Path, state: &State) -> Result<Events<'static>> {
        let mut events = Vec::new();
        let mut polled = POLLED.lock().unwrap();
        for a in state
            .agents
            .values()
            .filter(|a| a.backend == crate::session::Backend::Agy)
        {
            // A stopped cook is neither ready nor starting; its old server is gone.
            if matches!(a.handle, crate::session::Handle::Starting)
                || !(a.ready || a.startup_deadline.is_some())
            {
                continue;
            }
            match polled.iter_mut().find(|(e, _)| *e == a.execution) {
                Some((_, at)) if at.elapsed() < POLL_EVERY => continue,
                Some((_, at)) => *at = Instant::now(),
                None => polled.push((a.execution.clone(), Instant::now())),
            }
            match observe(home, a) {
                Ok(facts) => events.extend(facts),
                // A ready cook's odd states are for the sous to read in its pane.
                Err(_) if a.ready => {}
                // A starting agy may not have logged its port or created its conversation yet.
                Err(_) if a.startup_deadline.is_some_and(|d| crate::pause::now() + 10 < d) => {}
                // The launch is refused once, so a dead server does not repeat every second.
                Err(e) if fs::create_dir(dir(home, a).join("refused")).is_ok() => {
                    events.push((
                        a.name.clone(),
                        Lifecycle::Notice {
                            key: format!("{}:agy-server", a.execution),
                            text: format!("agy cook {0} did not start: its local agy server did not answer: {e:#}. Check kitchen peek {0}, then clock it out and hire it again.", a.name),
                            outcome: "blocked",
                        },
                    ))
                }
                Err(_) => {}
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc::Receiver;

    type Answer = fn(&str, &Value) -> Value;

    /// A stand-in agy server: `answer` gives each call's JSON from its method and body, and every
    /// request is recorded as (method, csrf token, body).
    fn server(answer: Answer) -> (u16, Receiver<(String, String, Value)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut line, mut token, mut length) = (String::new(), String::new(), 0);
                reader.read_line(&mut line).unwrap();
                let method = line.split(' ').nth(1).unwrap().rsplit('/').next().unwrap();
                let method = method.to_owned();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let lower = header.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    } else if lower.starts_with("x-antigravity-csrf-token:") {
                        token = header[25..].trim().to_owned();
                    } else if header.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                let reply = answer(&method, &body).to_string();
                tx.send((method, token, body)).unwrap();
                let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close";
                write!(
                    stream,
                    "{head}\r\nContent-Length: {}\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        (port, rx)
    }

    fn kitchen() -> (tempfile::TempDir, PathBuf, Agent) {
        let root = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(root.path()).unwrap().join("kitchens/k");
        fs::create_dir_all(home.join("plugin/roles")).unwrap();
        let project = json!({"name":"k","cwd":home,"wiki":"w"});
        fs::write(home.join("project.json"), project.to_string()).unwrap();
        fs::write(
            home.join("plugin/roles/eng.md"),
            "Report with a STATUS line.",
        )
        .unwrap();
        let agent = json!({"name":"basil","role":"eng","backend":"agy","cwd":home,"execution":"e1",
            "handle":{"Hosted":"%1:1"},"ready":false,"busy":false,"session":"e1",
            "startup_deadline":crate::pause::now() + 30});
        (root, home, serde_json::from_value(agent).unwrap())
    }

    /// Launches `agent` as far as kitchen's files go and logs `port` the way agy does.
    fn up(home: &Path, agent: &Agent, port: u16) {
        Agy.launch(home, agent, false).unwrap();
        let log = format!(
            "I] Language server listening on random port at 1 for HTTPS (gRPC)\nI] Language server listening on random port at {port} for HTTP\n"
        );
        fs::write(dir(home, agent).join("agy.log"), log).unwrap();
        let id = "\"conversation_id\":\"c1\"";
        fs::write(dir(home, agent).join("conversation"), id).unwrap();
    }

    fn steps() -> Vec<Value> {
        let input = |id: Option<&str>| json!({"userInput":{"clientMessageId":id}});
        let reply = |text: &str| json!({"plannerResponse":{"response":text}});
        vec![
            input(None),
            reply("READY"),
            input(Some("t1abcdef99")),
            reply("ONE\nSTATUS: DONE"),
            input(Some("t2")),
            json!({"status":"CORTEX_STEP_STATUS_CANCELED"}),
            input(None),
            reply("HUMAN"),
        ]
    }

    /// The conversation after the bootstrap, a ticket, an Esc and a typed prompt, with a fifth
    /// turn still running.
    fn conversation(method: &str, body: &Value) -> Value {
        let turn = |reason: &str, last: u64| json!({"terminationReason":reason,"lastStepIdx":last,"executionId":format!("x{last}")});
        let turns = [
            turn("EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL", 1),
            turn("EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL", 3),
            turn("EXECUTOR_TERMINATION_REASON_USER_CANCELED", 5),
            turn("EXECUTOR_TERMINATION_REASON_NO_TOOL_CALL", 7),
            json!({"lastStepIdx":9}),
        ];
        let from = |key: &str| body[key].as_u64().unwrap_or(0) as usize;
        match method {
            "GetConversation" => json!({"state":{"runState":"RUN_STATE_IDLE"}}),
            "GetCascadeTrajectoryExecutorMetadatas" => {
                json!({"executorMetadata": turns[from("executorMetadataOffset")..]})
            }
            "GetCascadeTrajectorySteps" => json!({"steps": steps()[from("stepOffset")..]}),
            "SendUserCascadeMessage" => json!({}),
            _ => json!({"code":"unimplemented","message":"no such method"}),
        }
    }

    #[test]
    fn launch_reads_the_token_from_a_private_file_and_loads_the_role_as_a_rule() {
        let (_root, home, mut agent) = kitchen();
        let fresh = Agy.launch(&home, &agent, false).unwrap();
        let d = dir(&home, &agent);
        let token = fs::read_to_string(d.join("token")).unwrap();
        let mode = fs::metadata(d.join("token")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!fresh.shell().contains(&token));
        let has = |args: &[String], flag: &str, value: &str| {
            args.windows(2)
                .any(|w| w[0] == flag && w[1].contains(value))
        };
        assert!(has(&fresh.args, "-i", "cook basil"));
        assert!(has(
            &fresh.args,
            "--add-dir",
            &d.join("agy").to_string_lossy()
        ));
        let rule = fs::read_to_string(d.join("agy/.agents/rules/kitchen-role.md")).unwrap();
        assert!(rule.starts_with("---\ntrigger: always_on\n---\n") && rule.contains("STATUS"));
        agent.session = Some("c1".into());
        let resumed = Agy.launch(&home, &agent, true).unwrap();
        assert!(has(&resumed.args, "--conversation", "c1"));
        assert!(!resumed.args.contains(&"-i".to_string()));
    }

    #[test]
    fn checks_in_then_reports_a_ticket_reply_an_esc_and_a_human_turn() {
        let (_root, home, mut agent) = kitchen();
        // At check-in only the bootstrap turn has finished.
        let (port, requests) = server(|method, body| match method {
            "GetCascadeTrajectoryExecutorMetadatas" => {
                json!({"executorMetadata": conversation(method, body)["executorMetadata"].as_array().unwrap()[..1]})
            }
            _ => conversation(method, body),
        });
        up(&home, &agent, port);
        let checked = observe(&home, &agent).unwrap();
        assert!(matches!(
            &checked[..],
            [(
                _,
                Lifecycle::Started {
                    session: "c1",
                    socket: None
                }
            )]
        ));
        let token = fs::read_to_string(dir(&home, &agent).join("token")).unwrap();
        assert!(requests.try_iter().all(|(_, t, _)| t == token));

        agent.session = Some("c1".into());
        agent.ready = true;
        let (port, requests) = server(conversation);
        fs::write(
            dir(&home, &agent).join("agy.log"),
            format!("at {port} for HTTP\n"),
        )
        .unwrap();
        let ticket = json!({"id":"t1abcdef99","cook":"basil","text":"say ONE","status":"queued"});
        let ticket: Ticket = serde_json::from_value(ticket).unwrap();
        let sent = Agy.deliver(&home, &agent, &ticket).unwrap();
        assert_eq!(sent.as_deref(), Some("t1abcdef99"));
        let (_, _, body) = requests.recv().unwrap();
        assert_eq!(body["cascadeId"], "c1");
        assert_eq!(body["clientMessageId"], "t1abcdef99");
        assert_eq!(
            body["deliveryStrategy"],
            "MESSAGE_DELIVERY_STRATEGY_WHEN_IDLE"
        );
        assert_eq!(body["items"][0]["text"], "Kitchen ticket t1abcdef\nsay ONE");

        let finished: Vec<_> = observe(&home, &agent)
            .unwrap()
            .into_iter()
            .filter_map(|(_, f)| match f {
                Lifecycle::TurnFinished {
                    id, outcome, text, ..
                } => Some((id, outcome, text)),
                _ => None,
            })
            .collect();
        let row = |id: &str, outcome: &str, text: &str| (id.into(), outcome.into(), text.into());
        assert_eq!(
            finished,
            [
                row("t1abcdef99", "completed", "ONE\nSTATUS: DONE"),
                row("t2", "interrupted", "the turn ended before agy replied"),
                row("x7", "completed", "HUMAN"),
            ]
        );
        assert!(
            observe(&home, &agent).unwrap().is_empty(),
            "each turn is reported once"
        );
    }

    #[test]
    fn a_server_that_never_answers_refuses_the_launch_once() {
        let (_root, home, agent) = kitchen();
        let (port, _requests) =
            server(|_, _| json!({"code":"unauthenticated","message":"invalid CSRF token"}));
        up(&home, &agent, port);
        let mut state = State::default();
        state.agents.insert("basil".into(), agent);
        assert!(
            Agy.poll(&home, &state).unwrap().is_empty(),
            "still starting"
        );
        let basil = state.agents.get_mut("basil").unwrap();
        basil.startup_deadline = Some(crate::pause::now());
        basil.ready = true;
        POLLED.lock().unwrap().clear();
        let ready = Agy.poll(&home, &state).unwrap();
        assert!(
            ready.is_empty(),
            "a ready cook's odd states stay in its pane"
        );
        state.agents.get_mut("basil").unwrap().ready = false;
        for expected in [1, 0] {
            POLLED.lock().unwrap().clear();
            let notices = Agy.poll(&home, &state).unwrap();
            assert_eq!(notices.len(), expected);
            if let [(_, Lifecycle::Notice { text, outcome, .. })] = &notices[..] {
                assert_eq!(*outcome, "blocked");
                assert!(
                    text.contains("refused GetConversation: unauthenticated"),
                    "{text}"
                );
            }
        }
    }
}
